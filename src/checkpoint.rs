use crate::{scan, store::{cache_dir, Config, Store}};
use ignore::DirEntry;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashMap, hash_map::DefaultHasher};
use std::fs;
use std::hash::{Hash, Hasher};
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

type Dirs = BTreeMap<String, (u64, u64)>;

fn hash(value: impl Hash) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

fn stamp(m: &fs::Metadata) -> u64 {
    hash((m.dev(), m.ino(), m.ctime(), m.ctime_nsec(), m.mode()))
}

fn rule(path: &Path) -> Option<u64> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => Some(stamp(&m) | 1),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(0),
        _ => None,
    }
}

fn rules(path: &Path, cfg: &Config) -> Option<u64> {
    if cfg.no_ignore { return Some(0); }
    let git = path.join(".git");
    let exclude = match fs::symlink_metadata(&git) {
        Ok(m) if m.is_dir() => Some(rule(&git.join("info/exclude"))?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        _ => return None,
    };
    let local = [rule(&path.join(".ignore"))?, rule(&path.join(".rgignore"))?, rule(&path.join(".gitignore"))?];
    if exclude.is_none() && local == [0; 3] {
        return Some(0);
    }
    Some(hash((exclude, local)) | 1)
}

fn settings(cfg: &Config) -> Option<u64> {
    let mut state = hash((&cfg.root, cfg.hidden, cfg.no_ignore, cfg.max_filesize, cache_dir()));
    if !cfg.no_ignore {
        for p in cfg.root.ancestors().skip(1) {
            state = hash((state, rules(p, cfg)?));
        }
        if let Some(p) = ignore::gitignore::gitconfig_excludes_path() {
            state = hash((state, &p, rule(&p)?));
        }
    }
    Some(state)
}

fn inspect(path: &Path, cfg: &Config) -> Option<(u64, u64)> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.is_dir() { return None; }
    Some((stamp(&m), rules(path, cfg)?))
}

pub struct Snapshot(Mutex<Option<Dirs>>);

impl Snapshot {
    pub fn new() -> Self { Self(Mutex::new(Some(Dirs::new()))) }

    pub fn invalidate(&self) {
        *self.0.lock().unwrap() = None;
    }

    pub fn observe(&self, cfg: &Config, entry: &Result<DirEntry, ignore::Error>) {
        let value = match entry {
            Ok(e) if !e.file_type().is_some_and(|t| t.is_dir()) => return,
            Ok(e) => inspect(e.path(), cfg).and_then(|v| {
                let key = e.path().strip_prefix(&cfg.root).ok()?.to_str()?;
                Some((key.to_owned(), v))
            }),
            Err(_) => None,
        };
        let mut dirs = self.0.lock().unwrap();
        if let Some((key, v)) = value {
            if let Some(dirs) = dirs.as_mut() { dirs.insert(key, v); }
        } else {
            *dirs = None;
        }
    }

    pub fn save(self, dir: &Path, cfg: &Config) {
        let path = dir.join("directories");
        let saved = self.0.into_inner().unwrap().and_then(|dirs| write(&path, cfg, &dirs));
        if saved.is_none() { let _ = fs::remove_file(path); }
    }
}

fn write(path: &Path, cfg: &Config, dirs: &Dirs) -> Option<()> {
    use std::fmt::Write;
    let mut data = format!("GPPDIR1 {}\n", settings(cfg)?);
    for (name, (meta, rules)) in dirs {
        if name.contains(['\n', '\r']) { return None; }
        writeln!(data, "{meta} {rules} {name}").ok()?;
    }
    let check = hash(&data);
    write!(data, "{check}").ok()?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, data).ok()?;
    fs::rename(tmp, path).ok()
}

fn read(dir: &Path, cfg: &Config) -> Option<Dirs> {
    let data = fs::read_to_string(dir.join("directories")).ok()?;
    let (rows, digest) = data.rsplit_once('\n')?;
    if hash(&data[..=rows.len()]) != digest.parse::<u64>().ok()? { return None; }
    let mut lines = rows.lines();
    if lines.next()? != format!("GPPDIR1 {}", settings(cfg)?) { return None; }
    let mut dirs = Dirs::new();
    for row in lines {
        let mut fields = row.splitn(3, ' ');
        let meta = fields.next()?.parse().ok()?;
        let rules = fields.next()?.parse().ok()?;
        let key = fields.next()?;
        if !Path::new(key).components().all(|c| matches!(c, Component::Normal(_))) { return None; }
        dirs.insert(key.to_owned(), (meta, rules));
    }
    dirs.contains_key("").then_some(dirs)
}

pub struct Changes {
    pub files: Vec<PathBuf>,
    pub removed: Vec<String>,
    pub added: usize,
    pub snapshot: Option<Snapshot>,
}

pub fn resume(store: &Store) -> Option<Changes> {
    let cfg = &store.cfg;
    let mut dirs = read(&store.dir, cfg)?;
    let checked: Vec<_> = dirs.par_iter().map(|(name, &(old, policy))| {
        let path = cfg.root.join(name);
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => m,
            Err(e) if !name.is_empty() && e.kind() == std::io::ErrorKind::NotFound => {
                return Some(Some((name.clone(), None)));
            }
            _ => return None,
        };
        let current = stamp(&meta);
        if (old != current || policy != 0) && policy != rules(&path, cfg)? { return None; }
        Some((old != current).then(|| (name.clone(), Some((current, policy)))))
    }).collect::<Option<_>>()?;
    let mut files = Vec::new();
    let mut extra = Dirs::new();
    let cache = cache_dir();
    let dirty = checked.iter().any(Option::is_some);
    let mut discovered = HashMap::new();
    for (name, current) in checked.into_iter().flatten() {
        let Some(current) = current else {
            dirs.remove(&name);
            continue;
        };
        dirs.insert(name.clone(), current);
        let start = cfg.root.join(&name);
        let mut walker = scan::walk_builder(cfg, &start);
        walker.max_depth(Some(1));
        for e in walker.build() {
            let e = e.ok()?;
            if e.depth() == 0 || e.path().starts_with(&cache) { continue; }
            let key = e.path().strip_prefix(&cfg.root).ok()?.to_str()?;
            if e.file_type()?.is_dir() && !dirs.contains_key(key) {
                for child in scan::walk_builder(cfg, e.path()).build() {
                    let child = child.ok()?;
                    let rel = child.path().strip_prefix(&cfg.root).ok()?.to_str()?;
                    if child.file_type()?.is_dir() {
                        extra.insert(rel.to_string(), inspect(child.path(), cfg)?);
                    } else if child.file_type()?.is_file() {
                        discovered.insert(rel.to_owned(), AtomicBool::new(true));
                    }
                }
            } else if e.file_type()?.is_file() {
                discovered.insert(key.to_owned(), AtomicBool::new(true));
            }
        }
    }
    let mut removed = Vec::new();
    let mut shadow = std::collections::HashSet::new();
    for (si, seg) in store.segs.iter().enumerate().rev() {
        let edits: Vec<_> = (0..seg.ndocs as u32).into_par_iter().map_init(PathBuf::new, |path, id| {
            let doc = seg.doc(id);
            if doc.flag == crate::seg::DELETED || shadow.contains(doc.path) { return None; }
            if let Some(new) = discovered.get(doc.path) {
                new.store(false, Ordering::Relaxed);
            }
            path.clear();
            path.push(&cfg.root);
            path.push(doc.path);
            match fs::symlink_metadata(&*path) {
                Ok(m) if m.is_file() && doc.size == m.len() && doc.mtime == scan::mtime_of(&m) => None,
                Ok(m) if m.is_file() => Some(Some(Ok(path.clone()))),
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Some(None),
                _ => Some(Some(Err(doc.path.to_owned()))),
            }
        }).flatten_iter().collect::<Option<_>>()?;
        for edit in edits {
            match edit {
                Ok(p) => files.push(p),
                Err(name) => removed.push(name),
            }
        }
        if si > 0 {
            shadow.extend((0..seg.ndocs as u32).map(|id| seg.doc(id).path));
        }
    }
    let changed = files.len();
    for (name, new) in discovered {
        if new.into_inner() { files.push(cfg.root.join(name)); }
    }
    let added = files.len() - changed;
    dirs.append(&mut extra);
    let snapshot = dirty.then(|| Snapshot(Mutex::new(Some(dirs))));
    Some(Changes { files, removed, added, snapshot })
}
