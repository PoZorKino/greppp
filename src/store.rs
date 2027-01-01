use crate::scan;
use crate::seg::{self, Builder, Doc, Segment, DELETED};
use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use rayon::prelude::*;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

pub const DEFAULT_MEM_MB: usize = 384;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub root: PathBuf,
    pub hidden: bool,
    pub compact: bool,
    pub no_ignore: bool,
    pub max_filesize: u64,
}

pub fn legacy_cache() -> bool {
    std::env::var_os("GPP_LEGACY_CACHE").is_some_and(|v| v == "1")
}

impl Config {
    pub fn new(root: PathBuf) -> Config {
        Config { root, hidden: false, compact: !legacy_cache(), no_ignore: false, max_filesize: 256 << 20 }
    }

    fn save(&self, dir: &Path) -> Result<()> {
        let s = format!(
            "root={}\nhidden={}\nno_ignore={}\ncompact={}\nmax_filesize={}\n",
            self.root.to_string_lossy(),
            self.hidden as u8,
            self.no_ignore as u8,
            self.compact as u8,
            self.max_filesize
        );
        let tmp = dir.join("config.tmp");
        std::fs::write(&tmp, s)?;
        std::fs::rename(tmp, dir.join("config"))?;
        Ok(())
    }

    fn load(dir: &Path) -> Result<Config> {
        let s = std::fs::read_to_string(dir.join("config")).with_context(|| format!("no config in {}", dir.display()))?;
        let mut c = Config::new(PathBuf::new());
        c.compact = false;
        for line in s.lines() {
            match line.split_once('=') {
                Some(("root", v)) => c.root = PathBuf::from(v),
                Some(("compact", v)) => c.compact = v == "1",
                Some(("hidden", v)) => c.hidden = v == "1",
                Some(("no_ignore", v)) => c.no_ignore = v == "1",
                Some(("max_filesize", v)) => c.max_filesize = v.parse().unwrap_or(c.max_filesize),
                _ => {}
            }
        }
        Ok(c)
    }
}

pub fn plain(p: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            let b = rest.as_bytes();
            if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\' && rest.len() < 260 {
                return PathBuf::from(rest.to_string());
            }
        }
    }
    p
}

pub fn canon(p: &Path) -> std::io::Result<PathBuf> {
    p.canonicalize().map(plain)
}

pub fn cache_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("GPP_INDEX_DIR") {
        return PathBuf::from(d);
    }
    if let Some(d) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(d).join("gpp");
    }
    if let Some(d) = std::env::var_os("XDG_CACHE_HOME") {
        return PathBuf::from(d).join("gpp");
    }
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
    PathBuf::from(home).join(".cache").join("gpp")
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn exact_case_exists(p: &Path) -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let Some(name) = p.file_name() else { return true };
        let Some(parent) = p.parent() else { return true };
        let Ok(rd) = std::fs::read_dir(parent) else { return true };
        return rd.flatten().any(|e| e.file_name() == name);
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = p;
        true
    }
}

pub fn store_dir(root: &Path) -> PathBuf {
    let s = root.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    cache_dir().join(format!("{:016x}", fnv(s)))
}

pub fn find(target: &Path) -> Option<PathBuf> {
    target.ancestors().find(|p| store_dir(p).join("MANIFEST").is_file()).map(|p| plain(p.to_path_buf()))
}

const BUILDING: &str = "building";

pub fn claim_build(root: &Path) -> Result<bool> {
    let dir = store_dir(root);
    std::fs::create_dir_all(&dir)?;
    let lock = lock_file(&dir.join("write.lock"))?;
    if lock.try_lock().is_err() || dir.join("MANIFEST").is_file() {
        return Ok(false);
    }
    let marker = dir.join(BUILDING);
    if std::fs::metadata(&marker).and_then(|m| m.modified()).ok()
        .and_then(|t| t.elapsed().ok()).is_some_and(|age| age < Duration::from_secs(30))
    {
        return Ok(false);
    }
    std::fs::write(marker, b"")?;
    Ok(true)
}

pub fn clear_building(root: &Path) {
    let _ = std::fs::remove_file(store_dir(root).join(BUILDING));
}

pub fn global_lock() -> Option<File> {
    std::fs::create_dir_all(cache_dir()).ok()?;
    File::options().read(true).write(true).create(true).truncate(false).open(cache_dir().join("daemon.lock")).ok()
}

pub fn ensure_daemon() -> bool {
    if std::env::var_os("GPP_NO_DAEMON").is_some() {
        return false;
    }
    let Some(f) = global_lock() else { return false };
    if f.try_lock().is_err() {
        return false;
    }
    drop(f);
    let Ok(exe) = std::env::current_exe() else { return false };
    let log = File::options().create(true).append(true).open(cache_dir().join("daemon.log"));
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("daemon").stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
    match log {
        Ok(l) => cmd.stderr(l),
        Err(_) => cmd.stderr(std::process::Stdio::null()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x00000008 | 0x00000200);
    }
    cmd.spawn().is_ok()
}

pub fn roots() -> Vec<(PathBuf, PathBuf)> {
    all().into_iter().filter_map(|d| Config::load(&d).ok().map(|c| (c.root, d))).collect()
}

pub fn ancestor(root: &Path) -> Option<PathBuf> {
    root.parent().and_then(find)
}

pub fn dir_size(dir: &Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum())
        .unwrap_or(0)
}

pub fn forget(root: &Path) -> Result<u64> {
    let dir = store_dir(root);
    if let Ok(st) = Store::open(&dir) {
        if st.daemon_running() {
            bail!("a daemon is watching {}, stop it first", root.display());
        }
    }
    let size = dir_size(&dir);
    std::fs::remove_dir_all(&dir).with_context(|| format!("can't remove {}", dir.display()))?;
    Ok(size)
}

pub fn drop_nested(root: &Path) -> Vec<PathBuf> {
    let mut gone = Vec::new();
    for (r, _) in roots() {
        if r != root && r.starts_with(root) {
            match forget(&r) {
                Ok(_) => gone.push(r),
                Err(e) => eprintln!("gpp: kept nested index {}: {e:#}", r.display()),
            }
        }
    }
    gone
}

pub fn all() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(cache_dir()) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.join("MANIFEST").is_file()).collect();
    v.sort();
    v
}

pub struct Delta {
    pub via: &'static str,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub secs: f64,
}

#[derive(Default)]
struct Counts {
    files: AtomicUsize,
    skipped: AtomicUsize,
    bytes: AtomicU64,
}

impl Counts {
    fn add(&self, b: &Builder) {
        for d in &b.docs {
            if d.flag == seg::LIVE {
                self.files.fetch_add(1, Ordering::Relaxed);
                self.bytes.fetch_add(d.size, Ordering::Relaxed);
            } else {
                self.skipped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

pub struct BuildReport {
    pub parts: usize,
    pub files: usize,
    pub skipped: usize,
    pub bytes: u64,
    pub write: seg::WriteStats,
    pub secs: f64,
}

pub struct Store {
    pub dir: PathBuf,
    pub cfg: Config,
    pub segs: Vec<Segment>,
}

fn read_manifest(dir: &Path) -> Result<Vec<String>> {
    Ok(std::fs::read_to_string(dir.join("MANIFEST"))?.lines().filter(|l| !l.is_empty()).map(String::from).collect())
}

fn write_manifest(dir: &Path, names: &[String]) -> Result<()> {
    let tmp = dir.join("MANIFEST.tmp");
    std::fs::write(&tmp, names.join("\n") + "\n")?;
    std::fs::rename(tmp, dir.join("MANIFEST"))?;
    Ok(())
}

fn load_segs(dir: &Path) -> Result<Vec<Segment>> {
    let mut last = None;
    for _ in 0..10 {
        let names = read_manifest(dir)?;
        match names.iter().map(|n| Segment::open(&dir.join(n))).collect::<Result<Vec<_>>>() {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(last.unwrap())
}

fn next_name(dir: &Path) -> String {
    format!("seg-{:010}.gpp", next_num(dir))
}

fn next_num(dir: &Path) -> u64 {
    let max = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.strip_prefix("seg-")?.split('.').next()?.parse::<u64>().ok()
                })
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0);
    max + 1
}

fn lock_file(path: &Path) -> Result<File> {
    Ok(File::options().read(true).write(true).create(true).truncate(false).open(path)?)
}

impl Store {
    pub fn open(dir: &Path) -> Result<Store> {
        let cfg = Config::load(dir)?;
        let segs = load_segs(dir)?;
        Ok(Store { dir: dir.to_path_buf(), cfg, segs })
    }

    pub fn open_root(root: &Path) -> Result<Store> {
        Store::open(&store_dir(root))
    }

    pub fn build(cfg: Config, mem_budget: usize) -> Result<(Store, BuildReport)> {
        let start = Instant::now();
        if !cfg.root.is_dir() {
            bail!("{} is not a directory", cfg.root.display());
        }
        let dir = store_dir(&cfg.root);
        std::fs::create_dir_all(&dir)?;
        let lock = lock_file(&dir.join("write.lock"))?;
        lock.lock()?;

        let first = next_num(&dir);
        let seq = AtomicU64::new(first);
        let names: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let failed: Mutex<Option<anyhow::Error>> = Mutex::new(None);
        let counts = Counts::default();
        let write_part = |mut b: Builder, pack: bool| {
            counts.add(&b);
            let name = format!("seg-{:010}.gpp", seq.fetch_add(1, Ordering::Relaxed));
            match seg::write_part(&dir.join(&name), std::slice::from_mut(&mut b), cfg.compact, pack) {
                Ok(_) => names.lock().unwrap().push(name),
                Err(e) => *failed.lock().unwrap() = Some(e),
            }
        };
        #[cfg(windows)]
        let usn_pos = crate::usn::position(&cfg.root);
        #[cfg(target_os = "linux")]
        let snapshot = crate::checkpoint::Snapshot::new();
        let rest = scan::full(&cfg, mem_budget, &|b| write_part(b, false), #[cfg(target_os = "linux")] &snapshot);
        let mut tail = Builder::default();
        for b in rest {
            tail.absorb(b);
        }
        let single = names.lock().unwrap().is_empty();
        if !tail.docs.is_empty() || single {
            write_part(tail, single);
        }
        if let Some(e) = failed.lock().unwrap().take() {
            return Err(e);
        }
        let mut names = names.into_inner().unwrap();
        names.sort();
        let parts = names.len();

        cfg.save(&dir)?;
        #[cfg(windows)]
        if let Some(p) = &usn_pos {
            crate::usn::save(&dir, p);
        }
        write_manifest(&dir, &names)?;
        let mut store = Store { dir, cfg, segs: Vec::new() };
        store.reload()?;
        let write = if parts > 1 {
            store.merge_locked(0)?
        } else {
            let s = &store.segs[0];
            seg::WriteStats { bytes: s.len() as u64, trigrams: s.ntri, postings: 0 }
        };
        store.gc();
        #[cfg(target_os = "linux")]
        snapshot.save(&store.dir, &store.cfg);
        clear_building(&store.cfg.root);
        Ok((
            store,
            BuildReport {
                files: counts.files.load(Ordering::Relaxed),
                skipped: counts.skipped.load(Ordering::Relaxed),
                bytes: counts.bytes.load(Ordering::Relaxed),
                parts,
                write,
                secs: start.elapsed().as_secs_f64(),
            },
        ))
    }

    pub fn reload(&mut self) -> Result<()> {
        self.segs = load_segs(&self.dir)?;
        Ok(())
    }

    pub fn daemon_running(&self) -> bool {
        match lock_file(&self.dir.join("daemon.lock")) {
            Ok(f) => f.try_lock().is_err(),
            Err(_) => false,
        }
    }

    pub fn daemon_lock(&self) -> Option<File> {
        let f = lock_file(&self.dir.join("daemon.lock")).ok()?;
        f.try_lock().ok()?;
        Some(f)
    }

    pub fn age(&self) -> Duration {
        std::fs::metadata(self.dir.join("MANIFEST"))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .unwrap_or_default()
    }

    pub fn live(&self) -> HashMap<String, (u64, i64)> {
        let mut live = HashMap::with_capacity(self.segs.first().map_or(0, |s| s.ndocs));
        for seg in &self.segs {
            for id in (0..seg.ndocs as u32).rev() {
                let doc = seg.doc(id);
                if doc.flag == DELETED {
                    live.remove(doc.path);
                } else {
                    live.insert(doc.path.to_owned(), (doc.size, doc.mtime));
                }
            }
        }
        live
    }

    pub fn live_files(&self) -> usize {
        let mut seen: HashSet<&str> = HashSet::new();
        let mut n = 0;
        for s in self.segs.iter().rev() {
            for id in 0..s.ndocs as u32 {
                let d = s.doc(id);
                if seen.insert(d.path) && d.flag == seg::LIVE {
                    n += 1;
                }
            }
        }
        n
    }

    pub fn repack(&mut self, compact: bool) -> Result<()> {
        let lock = lock_file(&self.dir.join("write.lock"))?;
        lock.lock()?;
        self.cfg = Config::load(&self.dir)?;
        self.reload()?;
        let modified = std::fs::metadata(self.dir.join("MANIFEST"))?.modified()?;
        self.cfg.compact = compact;
        self.merge_locked(0)?;
        self.cfg.save(&self.dir)?;
        File::options().write(true).open(self.dir.join("MANIFEST"))?.set_modified(modified)?;
        self.gc();
        Ok(())
    }

    pub fn commit(&mut self, b: &mut Builder) -> Result<()> {
        let lock = lock_file(&self.dir.join("write.lock"))?;
        lock.lock()?;
        self.cfg.compact = Config::load(&self.dir)?.compact;
        let name = next_name(&self.dir);
        seg::write_builders(&self.dir.join(&name), std::slice::from_mut(b), self.cfg.compact)?;
        let mut names = read_manifest(&self.dir)?;
        names.push(name);
        write_manifest(&self.dir, &names)?;
        self.reload()?;
        let base = self.segs[0].ndocs;
        let delta: usize = self.segs[1..].iter().map(|s| s.ndocs).sum();
        if delta > (base / 10).max(2000) {
            self.merge_locked(0)?;
        } else if self.segs.len() > 8 {
            self.merge_locked(1)?;
        }
        self.gc();
        Ok(())
    }

    fn merge_locked(&mut self, first: usize) -> Result<seg::WriteStats> {
        let segs = &self.segs[first..];
        let n = segs.len();
        let mut keep: Vec<Vec<bool>> = vec![Vec::new(); n];
        let mut shadow: HashSet<&str> = HashSet::new();
        for si in (0..n).rev() {
            let s = &segs[si];
            let mut k = vec![false; s.ndocs];
            for id in 0..s.ndocs as u32 {
                let d = s.doc(id);
                k[id as usize] = (first > 0 || d.flag != DELETED) && !shadow.contains(d.path);
            }
            if si > 0 {
                for id in 0..s.ndocs as u32 {
                    shadow.insert(s.doc(id).path);
                }
            }
            keep[si] = k;
        }

        let mut docs: Vec<Doc> = Vec::new();
        let mut maps = Vec::with_capacity(n);
        for (si, s) in segs.iter().enumerate() {
            let base = docs.len() as u32;
            let mut m = (keep[si].iter().any(|&x| !x)).then(|| vec![u32::MAX; s.ndocs]);
            for id in 0..s.ndocs as u32 {
                if keep[si][id as usize] {
                    if let Some(map) = &mut m { map[id as usize] = docs.len() as u32; }
                    let d = s.doc(id);
                    docs.push(Doc { path: d.path.to_string(), size: d.size, mtime: d.mtime, flag: d.flag });
                }
            }
            maps.push((base, m));
        }

        let keys: usize = segs.iter().map(|s| s.ntri).sum();
        let mut tris = Vec::with_capacity(keys.min(1 << 20));
        if keys > 128 * 1024 {
            let mut bits = vec![0u64; 1 << 18];
            for seg in segs {
                for i in 0..seg.ntri {
                    let t = seg.trigram_at(i) as usize;
                    if t > seg::SKIP_KEY as usize { bail!("invalid trigram in index"); }
                    bits[t / 64] |= 1 << (t % 64);
                }
            }
            for (i, mut word) in bits.into_iter().enumerate() {
                while word != 0 {
                    tris.push(i as u32 * 64 + word.trailing_zeros());
                    word &= word - 1;
                }
            }
        } else {
            tris.extend(segs.iter().flat_map(|s| (0..s.ntri).map(move |i| s.trigram_at(i))));
            tris.sort_unstable();
            tris.dedup();
        }
        if tris.last() != Some(&seg::SKIP_KEY) { tris.push(seg::SKIP_KEY); }
        let maps = &maps;
        let encode = |ts: &[u32]| {
            let mut cur: Vec<usize> = segs.iter().map(|s| s.lower_bound(ts[0])).collect();
            let mut raw = Vec::new();
            seg::encode_lists(ts, self.cfg.compact.then_some(docs.len()), |t, v| {
                if t == seg::SKIP_KEY {
                    // Some source segments may predate the skipped-file list.
                    v.extend(docs.iter().enumerate()
                        .filter_map(|(id, d)| (d.flag == seg::SKIPPED).then_some(id as u32)));
                    return;
                }
                for (si, s) in segs.iter().enumerate() {
                    let c = &mut cur[si];
                    while *c < s.ntri && s.trigram_at(*c) < t {
                        *c += 1;
                    }
                    if *c < s.ntri && s.trigram_at(*c) == t {
                        let (base, map) = &maps[si];
                        if let Some(map) = map {
                            raw.clear();
                            s.postings_at(*c, 0, &mut raw);
                            for &id in &raw {
                                let m = map[id as usize];
                                if m != u32::MAX { v.push(m); }
                            }
                        } else {
                            s.postings_at(*c, *base, v);
                        }
                        *c += 1;
                    }
                }
            })
        };
        let batch = 2048 * rayon::current_num_threads().max(1) * 2;
        let chunks = tris.chunks(batch).flat_map(|big| big.par_chunks(2048).map(encode).collect::<Vec<_>>());

        let name = next_name(&self.dir);
        let refs: Vec<&Doc> = docs.iter().collect();
        let stats = seg::write_encoded(&self.dir.join(&name), &refs, chunks)?;
        let mut manifest = read_manifest(&self.dir)?;
        manifest.truncate(first);
        manifest.push(name);
        write_manifest(&self.dir, &manifest)?;
        self.reload()?;
        Ok(stats)
    }

    fn gc(&self) {
        let Ok(names) = read_manifest(&self.dir) else { return };
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("seg-") && !names.contains(&n) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    pub fn reconcile(&mut self) -> Result<Delta> {
        #[cfg(windows)]
        {
            if let crate::usn::Since::Paths(paths, pos) = crate::usn::changes_since(&self.dir, &self.cfg.root) {
                let ignore_changed = paths.iter().any(|p| {
                    matches!(p.file_name().and_then(|n| n.to_str()), Some(".gitignore" | ".ignore" | ".rgignore"))
                });
                if !ignore_changed {
                    let d = self.apply_paths(paths)?;
                    crate::usn::save(&self.dir, &pos);
                    return Ok(d);
                }
            }
            let pos = crate::usn::position(&self.cfg.root);
            let d = self.full_reconcile()?;
            if let Some(p) = &pos {
                crate::usn::save(&self.dir, p);
            }
            return Ok(d);
        }
        #[cfg(not(windows))]
        self.full_reconcile()
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn apply_paths(&mut self, paths: Vec<PathBuf>) -> Result<Delta> {
        let start = Instant::now();
        let live = self.live();
        let mut filter = crate::daemon::Filter::new(self.cfg.clone());
        let mut upsert: std::collections::BTreeSet<PathBuf> = std::collections::BTreeSet::new();
        let mut tomb: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let (mut added, mut changed) = (0, 0);
        for p in paths {
            let rel = scan::rel_string(&self.cfg.root, &p);
            if rel.is_empty() || !p.starts_with(&self.cfg.root) {
                continue;
            }
            match std::fs::symlink_metadata(&p) {
                Ok(m) if m.is_file() && exact_case_exists(&p) => {
                    let pre = format!("{rel}/");
                    tomb.extend(live.keys().filter(|k| k.starts_with(&pre)).cloned());
                    if filter.allowed(&p) {
                        match live.get(&rel) {
                            Some(&(sz, mt)) if sz == m.len() && mt == scan::mtime_of(&m) => {}
                            Some(_) => {
                                changed += 1;
                                upsert.insert(p);
                            }
                            None => {
                                added += 1;
                                upsert.insert(p);
                            }
                        }
                    } else if live.contains_key(&rel) {
                        tomb.insert(rel);
                    }
                }
                Ok(m) if m.is_dir() && exact_case_exists(&p) => {
                    if live.contains_key(&rel) {
                        tomb.insert(rel.clone());
                    }
                    let pre = format!("{rel}/");
                    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
                    if filter.allowed(&p) {
                        for (r, sz, mt) in scan::stat_walk(&self.cfg, &p) {
                            seen.insert(r.clone());
                            match live.get(&r) {
                                Some(&v) if v == (sz, mt) => {}
                                Some(_) => {
                                    changed += 1;
                                    upsert.insert(self.cfg.root.join(&r));
                                }
                                None => {
                                    added += 1;
                                    upsert.insert(self.cfg.root.join(&r));
                                }
                            }
                        }
                    }
                    tomb.extend(live.keys().filter(|k| k.starts_with(&pre) && !seen.contains(*k)).cloned());
                }
                _ => {
                    if live.contains_key(&rel) {
                        tomb.insert(rel.clone());
                    }
                    let pre = format!("{rel}/");
                    tomb.extend(live.keys().filter(|k| k.starts_with(&pre)).cloned());
                }
            }
        }
        let removed = tomb.len();
        if !upsert.is_empty() || !tomb.is_empty() {
            let mut b = scan::index_paths(&self.cfg, upsert.into_iter().collect());
            for r in tomb {
                b.add(Doc::tombstone(r), &[]);
            }
            self.commit(&mut b)?;
        }
        Ok(Delta { via: "usn journal", added, changed, removed, secs: start.elapsed().as_secs_f64() })
    }

    fn full_reconcile(&mut self) -> Result<Delta> {
        let start = Instant::now();
        #[cfg(target_os = "linux")]
        if let Some(changes) = crate::checkpoint::resume(self) {
            let added = changes.added;
            let changed = changes.files.len() - added;
            let removed = changes.removed.len();
            let mut b = scan::index_paths(&self.cfg, changes.files);
            let complete = b.docs.len() == added + changed;
            for k in changes.removed {
                b.add(Doc::tombstone(k), &[]);
            }
            if !b.docs.is_empty() { self.commit(&mut b)?; }
            if let Some(snapshot) = changes.snapshot.filter(|_| complete) {
                snapshot.save(&self.dir, &self.cfg);
            }
            return Ok(Delta { via: "directory checkpoint", added, changed, removed, secs: start.elapsed().as_secs_f64() });
        }
        #[cfg(target_os = "linux")]
        let snapshot = crate::checkpoint::Snapshot::new();
        let live = self.live();
        let found = scan::stat_walk_tracked(&self.cfg, &self.cfg.root, #[cfg(target_os = "linux")] Some(&snapshot));
        let mut present: HashSet<String> = HashSet::with_capacity(found.len());
        let mut todo = Vec::new();
        let mut added = 0;
        let mut changed = 0;
        for (rel, size, mtime) in found {
            match live.get(&rel) {
                Some(&(s, m)) if s == size && m == mtime => {}
                Some(_) => {
                    changed += 1;
                    todo.push(self.cfg.root.join(&rel));
                }
                None => {
                    added += 1;
                    todo.push(self.cfg.root.join(&rel));
                }
            }
            present.insert(rel);
        }
        let mut b = scan::index_paths(&self.cfg, todo);
        #[cfg(target_os = "linux")]
        if b.docs.len() != added + changed { snapshot.invalidate(); }
        let mut removed = 0;
        for k in live.keys() {
            if !present.contains(k) {
                b.add(Doc::tombstone(k.clone()), &[]);
                removed += 1;
            }
        }
        if !b.docs.is_empty() {
            self.commit(&mut b)?;
        }
        #[cfg(target_os = "linux")]
        snapshot.save(&self.dir, &self.cfg);
        Ok(Delta { via: "full scan", added, changed, removed, secs: start.elapsed().as_secs_f64() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_merges_keep_the_base_and_hide_removed_files() {
        let dir = std::env::temp_dir().join(format!("gpp-compact-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = Config::new(dir.clone());
        cfg.save(&dir).unwrap();
        let doc = |path: &str, flag| Doc { path: path.into(), flag, size: 5, mtime: 0 };
        let mut base = Builder::default();
        for path in ["keep", "gone", "edited", "binary"] {
            base.add(doc(path, seg::LIVE), &[1]);
        }
        seg::write_builders(&dir.join("seg-0000000001.gpp"), &mut [base], false).unwrap();
        write_manifest(&dir, &["seg-0000000001.gpp".into()]).unwrap();
        let mut store = Store { segs: load_segs(&dir).unwrap(), dir: dir.clone(), cfg };
        for n in 0..15 {
            let mut b = Builder::default();
            if n == 0 {
                b.add(Doc::tombstone("gone".into()), &[]);
                b.add(doc("binary", seg::SKIPPED), &[]);
            }
            b.add(doc("edited", seg::LIVE), &[2 + n]);
            store.commit(&mut b).unwrap();
        }
        assert_eq!(read_manifest(&dir).unwrap()[0], "seg-0000000001.gpp");
        assert_eq!(store.segs.len(), 2);
        for pass in 0..2 {
            assert_eq!(store.live_files(), 2);
            assert!(!store.live().contains_key("gone"));
            let candidates = |tri, binary| crate::search::indexed_candidates(
                &store, &crate::plan::Query::Tri(tri), &dir, binary,
            );
            assert_eq!(candidates(1, false), [dir.join("keep")]);
            assert!(candidates(2, false).is_empty());
            assert_eq!(candidates(16, false), [dir.join("edited")]);
            assert_eq!(candidates(17, true), [dir.join("binary")]);
            if pass == 0 {
                store.merge_locked(0).unwrap();
                assert_eq!(store.segs.len(), 1);
            }
        }
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn apply_paths_matches_a_full_rescan() {
        let base = std::env::temp_dir().join(format!("gpp-apply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("tree");
        std::fs::create_dir_all(root.join("dir/deep")).unwrap();
        std::fs::create_dir_all(root.join("gone")).unwrap();
        std::fs::write(root.join("keep.txt"), "keep_me").unwrap();
        std::fs::write(root.join("edit.txt"), "old_text").unwrap();
        std::fs::write(root.join("del.txt"), "delete_me").unwrap();
        std::fs::write(root.join("gone/a.txt"), "gone_a").unwrap();
        std::fs::write(root.join("gone/b.txt"), "gone_b").unwrap();
        std::env::set_var("GPP_INDEX_DIR", base.join("idx"));
        let root = crate::store::canon(&root).unwrap();
        let claims = (0..8).into_par_iter().filter(|_| claim_build(&root).unwrap()).count();
        assert_eq!(claims, 1);
        let (mut st, _) = Store::build(Config::new(root.clone()), 64 << 20).unwrap();
        assert!(!claim_build(&root).unwrap());

        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(root.join("edit.txt"), "new_text_longer").unwrap();
        std::fs::remove_file(root.join("del.txt")).unwrap();
        std::fs::remove_dir_all(root.join("gone")).unwrap();
        std::fs::write(root.join("dir/deep/new.txt"), "fresh_file").unwrap();
        std::fs::create_dir_all(root.join("moved/x")).unwrap();
        std::fs::write(root.join("moved/x/y.txt"), "moved_in").unwrap();

        let d = st
            .apply_paths(vec![
                root.join("edit.txt"),
                root.join("del.txt"),
                root.join("gone"),
                root.join("dir/deep/new.txt"),
                root.join("moved"),
                root.join("keep.txt"),
            ])
            .unwrap();
        assert_eq!((d.added, d.changed, d.removed), (2, 1, 3));

        let mut got: Vec<(String, (u64, i64))> = st.live().into_iter().collect();
        got.sort();
        let mut want: Vec<(String, (u64, i64))> = scan::stat_walk(&st.cfg, &root).into_iter().map(|(p, s, m)| (p, (s, m))).collect();
        want.sort();
        assert_eq!(got, want);
        let _ = std::fs::remove_dir_all(&base);
    }
}
