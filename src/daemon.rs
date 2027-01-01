use crate::names;
use crate::scan::{self, mtime_of, rel_string, walk_builder};
use crate::seg::{Builder, Doc, DELETED};
use crate::store::{self, cache_dir, Config, Store};
use anyhow::{bail, Result};
use notify::event::{AccessKind, AccessMode, ModifyKind};
use notify::{Event, EventKind, RecursiveMode, Watcher};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

const SETTLE: Duration = Duration::from_millis(100);
const MAX_BATCH: Duration = Duration::from_secs(1);
const RESCAN_ROOTS: Duration = Duration::from_secs(5);
const POLL_EVERY: Duration = Duration::from_secs(30);
const CONTENT_RESCAN_MIN: Duration = Duration::from_secs(5);
const NAMES_RESCAN_MIN: Duration = Duration::from_secs(10);
const MAX_COOLDOWN: Duration = Duration::from_secs(600);
const FAIL_BACKOFF_MIN: Duration = Duration::from_secs(60);
const FAIL_BACKOFF_MAX: Duration = Duration::from_secs(600);

fn adaptive_cooldown(min: Duration, elapsed: Duration) -> Duration {
    min.max(elapsed.saturating_mul(20)).min(MAX_COOLDOWN)
}

#[derive(Default)]
struct RetryMap {
    entries: HashMap<PathBuf, (Instant, Duration)>,
}

impl RetryMap {
    fn ready(&self, path: &Path) -> bool {
        self.entries.get(path).map(|(next, _)| Instant::now() >= *next).unwrap_or(true)
    }

    fn fail(&mut self, path: PathBuf) -> bool {
        let first = !self.entries.contains_key(&path);
        let backoff = self
            .entries
            .get(&path)
            .map(|(_, b)| b.saturating_mul(2).min(FAIL_BACKOFF_MAX))
            .unwrap_or(FAIL_BACKOFF_MIN);
        self.entries.insert(path, (Instant::now() + backoff, backoff));
        first
    }

    fn clear(&mut self, path: &Path) {
        self.entries.remove(path);
    }
}

pub(crate) struct Filter {
    cfg: Config,
    cache: PathBuf,
    children: HashMap<PathBuf, (HashSet<OsString>, HashSet<OsString>)>,
}

impl Filter {
    pub(crate) fn new(cfg: Config) -> Filter {
        Filter { cfg, cache: cache_dir(), children: HashMap::new() }
    }

    fn list(&self, dir: &Path) -> (HashSet<OsString>, HashSet<OsString>) {
        let mut ok = HashSet::new();
        for e in walk_builder(&self.cfg, dir).max_depth(Some(1)).build().flatten() {
            if e.depth() == 1 {
                ok.insert(e.file_name().to_os_string());
            }
        }
        let mut no = HashSet::new();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for e in rd.flatten() {
                let n = e.file_name();
                if !ok.contains(&n) {
                    no.insert(n);
                }
            }
        }
        (ok, no)
    }

    fn child_ok(&mut self, dir: &Path, name: &OsStr) -> bool {
        if let Some((ok, no)) = self.children.get(dir) {
            if ok.contains(name) {
                return true;
            }
            if no.contains(name) {
                return false;
            }
        }
        let l = self.list(dir);
        let r = l.0.contains(name);
        self.children.insert(dir.to_path_buf(), l);
        r
    }

    pub(crate) fn allowed(&mut self, p: &Path) -> bool {
        if p.starts_with(&self.cache) {
            return false;
        }
        let Ok(rel) = p.strip_prefix(&self.cfg.root) else { return false };
        let mut cur = self.cfg.root.clone();
        for c in rel.components() {
            let name = c.as_os_str();
            if !self.child_ok(&cur, name) {
                return false;
            }
            cur.push(name);
        }
        true
    }
}

struct Root {
    store: Store,
    live: BTreeMap<String, (u64, i64)>,
    filter: Filter,
    polled: bool,
    dirty: bool,
    last_rescan: Instant,
    rescan_cooldown: Duration,
    _lock: File,
}

impl Root {
    fn stale(&self, rel: &str, m: &Metadata) -> bool {
        self.live.get(rel) != Some(&(m.len(), mtime_of(m)))
    }

    fn prefix_keys<'a>(&'a self, pre: &'a str) -> impl Iterator<Item = &'a String> {
        self.live.range(pre.to_string()..).take_while(move |(k, _)| k.starts_with(pre)).map(|(k, _)| k)
    }

    fn log(&self, what: &str, t: Instant) {
        eprintln!(
            "[{}] {} in {:.0} ms ({} segs)",
            self.store.cfg.root.display(),
            what,
            t.elapsed().as_secs_f64() * 1000.0,
            self.store.segs.len()
        );
    }

    fn reconcile(&mut self) -> Result<()> {
        let t = Instant::now();
        self.filter.children.clear();
        let d = self.store.reconcile()?;
        self.live = self.store.live().into_iter().collect();
        let elapsed = t.elapsed();
        self.last_rescan = Instant::now();
        self.rescan_cooldown = adaptive_cooldown(if self.polled { POLL_EVERY } else { CONTENT_RESCAN_MIN }, elapsed);
        self.dirty = false;
        self.log(&format!("rescan +{} ~{} -{} via {}", d.added, d.changed, d.removed, d.via), t);
        Ok(())
    }

    fn request_rescan(&mut self) -> Result<()> {
        if self.last_rescan.elapsed() >= self.rescan_cooldown {
            self.reconcile()
        } else {
            self.dirty = true;
            Ok(())
        }
    }

    fn handle(&mut self, paths: &BTreeMap<PathBuf, bool>, rescan: bool) -> Result<()> {
        let root = self.store.cfg.root.clone();
        let cache = cache_dir();
        let mine: Vec<(&PathBuf, bool)> = paths
            .iter()
            .filter(|(p, _)| p.starts_with(&root) && !p.starts_with(&cache))
            .map(|(p, c)| (p, *c))
            .collect();
        let ignore_changed = !self.store.cfg.no_ignore && mine.iter().any(|(p, _)| {
            matches!(p.file_name().and_then(|n| n.to_str()), Some(".gitignore" | ".ignore" | ".rgignore"))
        });
        if ignore_changed {
            return self.reconcile();
        }
        if rescan {
            return self.request_rescan();
        }
        if mine.is_empty() {
            return Ok(());
        }

        let t = Instant::now();
        for (p, _) in &mine {
            if let Some(parent) = p.parent() {
                self.filter.children.remove(parent);
            }
        }
        let mut upsert: BTreeSet<PathBuf> = BTreeSet::new();
        let mut tomb: BTreeSet<String> = BTreeSet::new();
        for (p, created) in mine {
            let rel = rel_string(&root, p);
            if rel.is_empty() {
                continue;
            }
            match std::fs::symlink_metadata(p) {
                Ok(m) if m.is_file() && crate::store::exact_case_exists(p) => {
                    let pre = format!("{rel}/");
                    tomb.extend(self.prefix_keys(&pre).cloned());
                    if self.filter.allowed(p) {
                        if self.stale(&rel, &m) {
                            upsert.insert(p.clone());
                        }
                    } else if self.live.contains_key(&rel) {
                        tomb.insert(rel);
                    }
                }
                Ok(m) if m.is_dir() && crate::store::exact_case_exists(p) => {
                    if self.live.contains_key(&rel) {
                        tomb.insert(rel.clone());
                    }
                    if created {
                        let pre = format!("{rel}/");
                        let mut seen: HashSet<String> = HashSet::new();
                        if self.filter.allowed(p) {
                            for (r, size, mtime) in scan::stat_walk(&self.store.cfg, p) {
                                seen.insert(r.clone());
                                if self.live.get(&r) != Some(&(size, mtime)) {
                                    upsert.insert(root.join(&r));
                                }
                            }
                        }
                        tomb.extend(self.prefix_keys(&pre).filter(|k| !seen.contains(*k)).cloned());
                    }
                }
                _ => {
                    if self.live.contains_key(&rel) {
                        tomb.insert(rel.clone());
                    }
                    let pre = format!("{rel}/");
                    tomb.extend(self.prefix_keys(&pre).cloned());
                }
            }
        }
        if upsert.is_empty() && tomb.is_empty() {
            return Ok(());
        }
        let nu = upsert.len();
        let nt = tomb.len();
        let mut b: Builder = scan::index_paths(&self.store.cfg, upsert.into_iter().collect());
        for r in tomb {
            b.add(Doc::tombstone(r), &[]);
        }
        self.store.commit(&mut b)?;
        for d in &b.docs {
            if d.flag == DELETED {
                self.live.remove(&d.path);
            } else {
                self.live.insert(d.path.clone(), (d.size, d.mtime));
            }
        }
        self.log(&format!("~{nu} -{nt}"), t);
        Ok(())
    }
}

struct NamesWatch {
    logger: names::Logger,
    polled: bool,
    dirty: bool,
    last_rescan: Instant,
    rescan_cooldown: Duration,
}

impl NamesWatch {
    fn rebuild(&mut self) -> Result<()> {
        let t = Instant::now();
        self.logger.rebuild()?;
        let elapsed = t.elapsed();
        self.last_rescan = Instant::now();
        self.rescan_cooldown = adaptive_cooldown(if self.polled { POLL_EVERY } else { NAMES_RESCAN_MIN }, elapsed);
        self.dirty = false;
        Ok(())
    }

    fn request_rebuild(&mut self) -> Result<()> {
        if self.last_rescan.elapsed() >= self.rescan_cooldown {
            self.rebuild()
        } else {
            self.dirty = true;
            Ok(())
        }
    }
}

fn relevant(e: &notify::Result<Event>, cache: &Path) -> bool {
    match e {
        Err(_) => true,
        Ok(ev) => {
            if ev.need_rescan() {
                return true;
            }
            if matches!(ev.kind, EventKind::Access(a) if a != AccessKind::Close(AccessMode::Write)) {
                return false;
            }
            if !ev.paths.is_empty() && ev.paths.iter().all(|p| p.starts_with(cache)) {
                return false;
            }
            true
        }
    }
}

fn is_created(kind: &EventKind) -> bool {
    matches!(kind, EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_)) | EventKind::Any | EventKind::Other)
}

fn watch_limit(e: &notify::Error) -> bool {
    match &e.kind {
        notify::ErrorKind::MaxFilesWatch => true,
        notify::ErrorKind::Io(io) => io.raw_os_error() == Some(28),
        _ => false,
    }
}

fn limit_note(root: &Path) {
    eprintln!(
        "gpp: ran out of inotify watches on {}, rescanning it every {}s instead.\n     raise the limit to get live updates: sudo sysctl fs.inotify.max_user_watches=1048576\n     (add fs.inotify.max_user_watches=1048576 to /etc/sysctl.d/90-gpp.conf to keep it)",
        root.display(),
        POLL_EVERY.as_secs()
    );
}

fn add_content(
    sd: &Path,
    watcher: &mut notify::RecommendedWatcher,
    roots: &mut Vec<Root>,
    failed: &mut RetryMap,
) {
    if roots.iter().any(|r| r.store.dir == sd) {
        return;
    }
    let Ok(store) = Store::open(sd) else { return };
    let root = store.cfg.root.clone();
    if roots.iter().any(|r| r.store.cfg.root == root) || !failed.ready(&root) {
        return;
    }
    if !root.is_dir() {
        if failed.fail(root.clone()) {
            eprintln!("skip {}: No path was found.", root.display());
        }
        return;
    }
    let Some(lock) = store.daemon_lock() else {
        if failed.fail(root.clone()) {
            eprintln!("skip {}: another daemon is watching it", root.display());
        }
        return;
    };
    let mut polled = false;
    if let Err(e) = watcher.watch(&root, RecursiveMode::Recursive) {
        if watch_limit(&e) {
            limit_note(&root);
            polled = true;
        } else {
            if failed.fail(root.clone()) {
                eprintln!("skip {}: {e}", root.display());
            }
            return;
        }
    }
    failed.clear(&root);
    let filter = Filter::new(store.cfg.clone());
    let mut r = Root {
        store,
        live: BTreeMap::new(),
        filter,
        polled,
        dirty: false,
        last_rescan: Instant::now(),
        rescan_cooldown: if polled { POLL_EVERY } else { CONTENT_RESCAN_MIN },
        _lock: lock,
    };
    if let Err(e) = r.reconcile() {
        eprintln!("gpp: {e:#}");
        r.live = r.store.live().into_iter().collect();
    }
    roots.push(r);
}

fn add_names(
    root: &Path,
    watcher: &mut notify::RecommendedWatcher,
    loggers: &mut Vec<NamesWatch>,
    failed: &mut RetryMap,
) {
    if loggers.iter().any(|l| l.logger.root == root) || !failed.ready(root) {
        return;
    }
    if !root.is_dir() {
        if failed.fail(root.to_path_buf()) {
            eprintln!("skip names {}: {} is not a directory", root.display(), root.display());
        }
        return;
    }
    let lock = match names::Logger::lock(root) {
        Ok(Some(l)) => l,
        Ok(None) => {
            if failed.fail(root.to_path_buf()) {
                eprintln!("skip names {}: another daemon is watching it", root.display());
            }
            return;
        }
        Err(e) => {
            if failed.fail(root.to_path_buf()) {
                eprintln!("skip names {}: {e:#}", root.display());
            }
            return;
        }
    };
    let mut polled = false;
    if let Err(e) = watcher.watch(root, RecursiveMode::Recursive) {
        if watch_limit(&e) {
            limit_note(root);
            polled = true;
        } else {
            if failed.fail(root.to_path_buf()) {
                eprintln!("skip names {}: {e}", root.display());
            }
            return;
        }
    }
    let t = Instant::now();
    match names::Logger::start_locked(root, lock) {
        Ok(logger) => {
            failed.clear(root);
            let elapsed = t.elapsed();
            eprintln!("[{}] names live ({:.0} ms)", root.display(), elapsed.as_secs_f64() * 1000.0);
            loggers.push(NamesWatch {
                logger,
                polled,
                dirty: false,
                last_rescan: Instant::now(),
                rescan_cooldown: adaptive_cooldown(if polled { POLL_EVERY } else { NAMES_RESCAN_MIN }, elapsed),
            });
        }
        Err(e) => {
            let _ = watcher.unwatch(root);
            if failed.fail(root.to_path_buf()) {
                eprintln!("skip names {}: {e:#}", root.display());
            }
        }
    }
}

fn is_cookie(e: &notify::Result<Event>) -> bool {
    match e {
        Ok(ev) => ev.paths.iter().any(|p| {
            p.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with("gpp-fsmonitor-cookie")).unwrap_or(false)
        }),
        Err(_) => false,
    }
}

pub fn run(dirs: Vec<PathBuf>) -> Result<i32> {
    scan::background_priority();
    let mut store_dirs = Vec::new();
    let pinned = !dirs.is_empty();
    if dirs.is_empty() {
        store_dirs = store::all();
        if store_dirs.is_empty() && names::all_roots().is_empty() {
            bail!("nothing indexed yet. run: gpp index <dir>, or gpp find in a folder");
        }
    } else {
        for d in dirs {
            let root = crate::store::canon(&d)?;
            let sd = store::store_dir(&root);
            if !sd.join("MANIFEST").is_file() {
                eprintln!("indexing {}", root.display());
                Store::build(Config::new(root), store::DEFAULT_MEM_MB << 20)?;
            }
            store_dirs.push(sd);
        }
    }

    let _global = if pinned {
        None
    } else {
        let Some(f) = store::global_lock() else { bail!("can't open the daemon lock") };
        if f.try_lock().is_err() {
            eprintln!("gpp daemon is already running");
            return Ok(0);
        }
        Some(f)
    };

    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;

    let cache = cache_dir();
    let mut roots: Vec<Root> = Vec::new();
    let mut loggers: Vec<NamesWatch> = Vec::new();
    let mut failed_content = RetryMap::default();
    let mut failed_names = RetryMap::default();
    for sd in &store_dirs {
        add_content(sd, &mut watcher, &mut roots, &mut failed_content);
    }
    if !pinned {
        for r in names::all_roots() {
            add_names(&r, &mut watcher, &mut loggers, &mut failed_names);
        }
    }
    if roots.is_empty() && loggers.is_empty() {
        bail!("nothing to watch");
    }
    eprintln!("gpp daemon: watching {} content root(s), {} names root(s)", roots.len(), loggers.len());

    let mut last_scan = Instant::now();
    loop {
        if last_scan.elapsed() >= RESCAN_ROOTS {
            last_scan = Instant::now();
            scan::refresh_background_limit();
            if !pinned {
                for sd in store::all() {
                    add_content(&sd, &mut watcher, &mut roots, &mut failed_content);
                }
                for r in names::all_roots() {
                    add_names(&r, &mut watcher, &mut loggers, &mut failed_names);
                }
            }
        }
        for r in &mut roots {
            if (r.polled || r.dirty) && r.last_rescan.elapsed() >= r.rescan_cooldown {
                if let Err(e) = r.reconcile() {
                    eprintln!("gpp: {e:#}");
                }
            }
        }
        for l in &mut loggers {
            if (l.polled || l.dirty) && l.last_rescan.elapsed() >= l.rescan_cooldown {
                if let Err(e) = l.rebuild() {
                    eprintln!("gpp: names {}: {e:#}", l.logger.root.display());
                }
            }
        }
        let first = match rx.recv_timeout(RESCAN_ROOTS) {
            Ok(e) => e,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        if !relevant(&first, &cache) {
            continue;
        }
        let started = Instant::now();
        let mut last = started;
        let mut urgent = is_cookie(&first);
        let mut events = vec![first];
        while !urgent {
            let wait = SETTLE.saturating_sub(last.elapsed());
            if wait.is_zero() || started.elapsed() > MAX_BATCH {
                break;
            }
            match rx.recv_timeout(wait) {
                Ok(e) => {
                    if relevant(&e, &cache) {
                        last = Instant::now();
                        urgent = is_cookie(&e);
                        events.push(e);
                    }
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        while let Ok(e) = rx.try_recv() {
            if relevant(&e, &cache) {
                events.push(e);
            }
        }
        let mut paths: BTreeMap<PathBuf, bool> = BTreeMap::new();
        let mut rescan = false;
        for ev in events {
            match ev {
                Err(e) => {
                    eprintln!("gpp: watcher: {e}");
                    rescan = true;
                }
                Ok(ev) => {
                    if ev.need_rescan() {
                        rescan = true;
                    }
                    let c = is_created(&ev.kind);
                    for p in ev.paths {
                        *paths.entry(p).or_insert(false) |= c;
                    }
                }
            }
        }
        let list: Vec<(PathBuf, bool)> = paths.iter().map(|(p, c)| (p.clone(), *c)).collect();
        for l in loggers.iter_mut() {
            let r = if rescan { l.request_rebuild() } else { l.logger.record(&list).map(|_| ()) };
            if let Err(e) = r {
                eprintln!("gpp: names {}: {e:#}", l.logger.root.display());
            }
        }
        for r in roots.iter_mut() {
            if let Err(e) = r.handle(&paths, rescan) {
                eprintln!("gpp: {e:#}");
            }
        }
    }
    Ok(0)
}
