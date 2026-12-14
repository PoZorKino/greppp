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

pub const DEFAULT_MEM_MB: usize = 768;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub root: PathBuf,
    pub hidden: bool,
    pub no_ignore: bool,
    pub max_filesize: u64,
}

impl Config {
    pub fn new(root: PathBuf) -> Config {
        Config { root, hidden: false, no_ignore: false, max_filesize: 16 << 20 }
    }

    fn save(&self, dir: &Path) -> Result<()> {
        let s = format!(
            "root={}\nhidden={}\nno_ignore={}\nmax_filesize={}\n",
            self.root.to_string_lossy(),
            self.hidden as u8,
            self.no_ignore as u8,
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
        for line in s.lines() {
            match line.split_once('=') {
                Some(("root", v)) => c.root = PathBuf::from(v),
                Some(("hidden", v)) => c.hidden = v == "1",
                Some(("no_ignore", v)) => c.no_ignore = v == "1",
                Some(("max_filesize", v)) => c.max_filesize = v.parse().unwrap_or(c.max_filesize),
                _ => {}
            }
        }
        Ok(c)
    }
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

pub fn store_dir(root: &Path) -> PathBuf {
    cache_dir().join(format!("{:016x}", fnv(&root.to_string_lossy())))
}

pub fn find(target: &Path) -> Option<PathBuf> {
    target.ancestors().find(|p| store_dir(p).join("MANIFEST").is_file()).map(Path::to_path_buf)
}

const BUILDING: &str = "building";

pub fn building(root: &Path) -> bool {
    let dir = store_dir(root);
    if let Ok(f) = File::options().read(true).write(true).open(dir.join("write.lock")) {
        if f.try_lock().is_err() {
            return true;
        }
    }
    std::fs::metadata(dir.join(BUILDING))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map(|age| age < Duration::from_secs(30))
        .unwrap_or(false)
}

pub fn mark_building(root: &Path) -> Result<()> {
    let dir = store_dir(root);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(BUILDING), b"")?;
    Ok(())
}

pub fn clear_building(root: &Path) {
    let _ = std::fs::remove_file(store_dir(root).join(BUILDING));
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
        let write_part = |mut b: Builder| {
            counts.add(&b);
            let name = format!("seg-{:010}.gpp", seq.fetch_add(1, Ordering::Relaxed));
            match seg::write_builders(&dir.join(&name), std::slice::from_mut(&mut b)) {
                Ok(_) => names.lock().unwrap().push(name),
                Err(e) => *failed.lock().unwrap() = Some(e),
            }
        };
        let rest = scan::full(&cfg, mem_budget, &write_part);
        let mut tail = Builder::default();
        for b in rest {
            tail.absorb(b);
        }
        if !tail.docs.is_empty() || names.lock().unwrap().is_empty() {
            write_part(tail);
        }
        if let Some(e) = failed.lock().unwrap().take() {
            return Err(e);
        }
        let mut names = names.into_inner().unwrap();
        names.sort();
        let parts = names.len();

        cfg.save(&dir)?;
        write_manifest(&dir, &names)?;
        let mut store = Store { dir, cfg, segs: Vec::new() };
        store.reload()?;
        let write = if parts > 1 {
            store.merge_locked()?
        } else {
            let s = &store.segs[0];
            seg::WriteStats { bytes: s.len() as u64, trigrams: s.ntri, postings: 0 }
        };
        store.gc();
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
        let mut seen: HashMap<String, Option<(u64, i64)>> = HashMap::new();
        for s in self.segs.iter().rev() {
            for id in 0..s.ndocs as u32 {
                let d = s.doc(id);
                if !seen.contains_key(d.path) {
                    let v = if d.flag == DELETED { None } else { Some((d.size, d.mtime)) };
                    seen.insert(d.path.to_string(), v);
                }
            }
        }
        seen.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect()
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

    pub fn commit(&mut self, b: &mut Builder) -> Result<()> {
        let lock = lock_file(&self.dir.join("write.lock"))?;
        lock.lock()?;
        self.reload()?;
        let name = next_name(&self.dir);
        seg::write_builders(&self.dir.join(&name), std::slice::from_mut(b))?;
        let mut names = read_manifest(&self.dir)?;
        names.push(name);
        write_manifest(&self.dir, &names)?;
        self.reload()?;
        if self.should_merge() {
            self.merge_locked()?;
        }
        self.gc();
        Ok(())
    }

    fn should_merge(&self) -> bool {
        if self.segs.len() < 2 {
            return false;
        }
        let base = self.segs[0].ndocs;
        let delta: usize = self.segs[1..].iter().map(|s| s.ndocs).sum();
        self.segs.len() > 8 || delta > (base / 10).max(2000)
    }

    fn merge_locked(&mut self) -> Result<seg::WriteStats> {
        let n = self.segs.len();
        let mut keep: Vec<Vec<bool>> = vec![Vec::new(); n];
        let mut shadow: HashSet<String> = HashSet::new();
        for si in (0..n).rev() {
            let s = &self.segs[si];
            let mut k = vec![false; s.ndocs];
            for id in 0..s.ndocs as u32 {
                let d = s.doc(id);
                k[id as usize] = d.flag != DELETED && !shadow.contains(d.path);
            }
            if si > 0 {
                for id in 0..s.ndocs as u32 {
                    shadow.insert(s.doc(id).path.to_string());
                }
            }
            keep[si] = k;
        }

        let mut docs: Vec<Doc> = Vec::new();
        let mut maps: Vec<Vec<u32>> = Vec::with_capacity(n);
        for (si, s) in self.segs.iter().enumerate() {
            let mut m = vec![u32::MAX; s.ndocs];
            for id in 0..s.ndocs as u32 {
                if keep[si][id as usize] {
                    m[id as usize] = docs.len() as u32;
                    let d = s.doc(id);
                    docs.push(Doc { path: d.path.to_string(), size: d.size, mtime: d.mtime, flag: d.flag });
                }
            }
            maps.push(m);
        }

        let mut tris: Vec<u32> = self.segs.iter().flat_map(|s| (0..s.ntri).map(move |i| s.trigram_at(i))).collect();
        tris.sort_unstable();
        tris.dedup();
        let segs = &self.segs;
        let maps = &maps;
        let encode = |ts: &[u32]| {
            let mut cur: Vec<usize> = segs.iter().map(|s| s.lower_bound(ts[0])).collect();
            let mut raw = Vec::new();
            seg::encode_lists(ts.iter().map(|&t| {
                let mut v = Vec::new();
                for (si, s) in segs.iter().enumerate() {
                    let c = &mut cur[si];
                    while *c < s.ntri && s.trigram_at(*c) < t {
                        *c += 1;
                    }
                    if *c < s.ntri && s.trigram_at(*c) == t {
                        raw.clear();
                        s.postings_at(*c, &mut raw);
                        for &id in &raw {
                            let m = maps[si][id as usize];
                            if m != u32::MAX {
                                v.push(m);
                            }
                        }
                    }
                }
                (t, v)
            }))
        };
        let batch = 2048 * rayon::current_num_threads().max(1) * 2;
        let chunks = tris.chunks(batch).flat_map(|big| big.par_chunks(2048).map(encode).collect::<Vec<_>>());

        let name = next_name(&self.dir);
        let refs: Vec<&Doc> = docs.iter().collect();
        let stats = seg::write_encoded(&self.dir.join(&name), &refs, chunks)?;
        write_manifest(&self.dir, &[name])?;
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
        let start = Instant::now();
        let live = self.live();
        let found = scan::stat_walk(&self.cfg, &self.cfg.root);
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
        Ok(Delta { added, changed, removed, secs: start.elapsed().as_secs_f64() })
    }
}
