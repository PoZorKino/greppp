mod packed;
use crate::store::cache_dir;
use anyhow::{bail, Context, Result};
use ignore::{WalkBuilder, WalkState};
use memmap2::Mmap;
use rayon::prelude::*;
use std::collections::HashMap;
use std::fs::{File, Metadata};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAGIC: &[u8; 8] = b"GPPNAME2";
const HEADER: usize = 32;
const CHUNK: usize = 16384;
const FIXED: usize = 35;
pub const FILE: u8 = 0;
pub const DIR: u8 = 1;
pub const LINK: u8 = 2;
const UPSERT: u8 = 1;
const REMOVE: u8 = 2;

#[derive(Clone, Debug)]
pub struct Entry {
    pub kind: u8,
    pub ino: u64,
    pub size: u64,
    pub alloc: u64,
    pub mtime: i64,
    pub path: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RelPath<'a> {
    pub dir: &'a [u8],
    pub name: &'a [u8],
}

impl<'a> RelPath<'a> {
    pub fn split(full: &'a [u8]) -> Self {
        let cut = memchr::memrchr(b'/', full).map_or(0, |at| at + 1);
        Self { dir: &full[..cut], name: &full[cut..] }
    }

    pub fn copy_to(self, buf: &mut Vec<u8>) {
        buf.clear();
        buf.extend_from_slice(self.dir);
        buf.extend_from_slice(self.name);
    }

    pub fn to_vec(self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(self.dir.len() + self.name.len());
        self.copy_to(&mut buf);
        buf
    }

    pub fn equals(self, other: &[u8]) -> bool {
        self.dir.len() + self.name.len() == other.len() && other.starts_with(self.dir) && other.ends_with(self.name)
    }
}

impl Ord for RelPath<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        if std::ptr::eq(self.dir, other.dir) { return self.name.cmp(other.name); }
        let n = self.dir.len().min(other.dir.len());
        self.dir[..n].cmp(&other.dir[..n]).then_with(|| {
            if self.dir.len() > n {
                self.dir[n..].cmp(other.name)
            } else if other.dir.len() > n {
                self.name.cmp(&other.dir[n..])
            } else {
                self.name.cmp(other.name)
            }
        })
    }
}

impl PartialOrd for RelPath<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> { Some(self.cmp(other)) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntryRef<'a> {
    pub kind: u8,
    pub ino: u64,
    pub size: u64,
    pub alloc: u64,
    pub mtime: i64,
    pub path: RelPath<'a>,
}

impl Entry {
    fn as_ref(&self) -> EntryRef<'_> {
        EntryRef { kind: self.kind, ino: self.ino, size: self.size, alloc: self.alloc, mtime: self.mtime, path: RelPath::split(&self.path) }
    }
}

fn fnv(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn names_home() -> PathBuf {
    cache_dir().join("names")
}

pub fn names_dir(root: &Path) -> PathBuf {
    let s = root.to_string_lossy();
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    names_home().join(format!("{:016x}", fnv(s)))
}

pub fn find_root(target: &Path) -> Option<PathBuf> {
    target.ancestors().find(|p| names_dir(p).join("base").is_file()).map(|p| crate::store::plain(p.to_path_buf()))
}

pub fn all_roots() -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(names_home()) else { return Vec::new() };
    let mut v: Vec<PathBuf> = rd
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path().join("root")).ok())
        .map(|s| PathBuf::from(s.trim_end_matches('\n')))
        .collect();
    v.sort();
    v
}

pub fn mtime_of(m: &Metadata) -> i64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(unix)]
fn alloc_of(m: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    m.blocks() * 512
}

#[cfg(not(unix))]
fn alloc_of(m: &Metadata) -> u64 {
    m.len()
}

#[cfg(unix)]
fn ino_of(m: &Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    if m.nlink() > 1 && !m.is_dir() {
        m.ino()
    } else {
        0
    }
}

#[cfg(not(unix))]
fn ino_of(_: &Metadata) -> u64 {
    0
}

fn kind_of(m: &Metadata) -> u8 {
    let t = m.file_type();
    if t.is_dir() {
        DIR
    } else if t.is_symlink() {
        LINK
    } else {
        FILE
    }
}

pub fn entry_from(rel: Vec<u8>, m: &Metadata) -> Entry {
    Entry { kind: kind_of(m), ino: ino_of(m), size: m.len(), alloc: alloc_of(m), mtime: mtime_of(m), path: rel }
}

fn rel_bytes(root: &Path, p: &Path) -> Vec<u8> {
    let rel = p.strip_prefix(root).unwrap_or(p);
    let s = rel.to_string_lossy();
    if std::path::MAIN_SEPARATOR == '\\' {
        s.replace('\\', "/").into_bytes()
    } else {
        s.into_owned().into_bytes()
    }
}

fn put(out: &mut Vec<u8>, e: &Entry) {
    put_ref(out, e.as_ref());
}

fn put_ref(out: &mut Vec<u8>, e: EntryRef) {
    out.push(e.kind);
    out.extend_from_slice(&e.ino.to_le_bytes());
    out.extend_from_slice(&e.size.to_le_bytes());
    out.extend_from_slice(&e.alloc.to_le_bytes());
    out.extend_from_slice(&e.mtime.to_le_bytes());
    out.extend_from_slice(&((e.path.dir.len() + e.path.name.len()) as u16).to_le_bytes());
    out.extend_from_slice(e.path.dir);
    out.extend_from_slice(e.path.name);
}

#[inline]
fn get(b: &[u8], at: usize) -> Option<(EntryRef<'_>, usize)> {
    if at + FIXED > b.len() {
        return None;
    }
    let len = u16::from_le_bytes([b[at + 33], b[at + 34]]) as usize;
    if at + FIXED + len > b.len() {
        return None;
    }
    let e = EntryRef {
        kind: b[at],
        ino: u64::from_le_bytes(b[at + 1..at + 9].try_into().unwrap()),
        size: u64::from_le_bytes(b[at + 9..at + 17].try_into().unwrap()),
        alloc: u64::from_le_bytes(b[at + 17..at + 25].try_into().unwrap()),
        mtime: i64::from_le_bytes(b[at + 25..at + 33].try_into().unwrap()),
        path: RelPath::split(&b[at + FIXED..at + FIXED + len]),
    };
    Some((e, at + FIXED + len))
}

pub fn walker(root: &Path) -> WalkBuilder {
    let mut wb = WalkBuilder::new(root);
    wb.standard_filters(false).follow_links(false).same_file_system(true).threads(crate::scan::threads());
    let cache = cache_dir();
    wb.filter_entry(move |e| !e.path().starts_with(&cache));
    wb
}

struct Local<'a> {
    items: Vec<Entry>,
    out: &'a Mutex<Vec<Entry>>,
}

impl Drop for Local<'_> {
    fn drop(&mut self) {
        if !self.items.is_empty() {
            self.out.lock().unwrap().append(&mut self.items);
        }
    }
}

pub fn walk_entries(root: &Path, start: &Path) -> Vec<Entry> {
    walk_with_threads(root, start, crate::scan::threads())
}

fn walk_with_threads(root: &Path, start: &Path, threads: usize) -> Vec<Entry> {
    let out = Mutex::new(Vec::new());
    walker(start).threads(threads).build_parallel().run(|| {
        let mut local = Local { items: Vec::with_capacity(4096), out: &out };
        let root = root.to_path_buf();
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.depth() == 0 && e.path() == root {
                return WalkState::Continue;
            }
            if let Ok(m) = e.metadata() {
                local.items.push(entry_from(rel_bytes(&root, e.path()), &m));
            }
            if local.items.len() >= 4096 {
                local.out.lock().unwrap().append(&mut local.items);
            }
            WalkState::Continue
        })
    });
    out.into_inner().unwrap()
}

#[cfg(not(target_os = "linux"))]
fn build_chunks(root: &Path, threads: usize) -> Vec<Vec<u8>> {
    let chunks = Mutex::new(Vec::new());
    struct Sink<'a>(Option<packed::Writer>, &'a Mutex<Vec<Vec<u8>>>);
    impl Drop for Sink<'_> {
        fn drop(&mut self) {
            let parts = self.0.take().unwrap().finish();
            self.1.lock().unwrap().extend(parts);
        }
    }
    walker(root).threads(threads).build_parallel().run(|| {
        let mut sink = Sink(Some(packed::Writer::default()), &chunks);
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.depth() != 0 {
                if let Ok(m) = e.metadata() {
                    let path = rel_bytes(root, e.path());
                    sink.0.as_mut().unwrap().push(entry_from(path, &m).as_ref());
                }
            }
            WalkState::Continue
        })
    });
    chunks.into_inner().unwrap()
}

#[cfg(target_os = "linux")]
fn build_chunks(root: &Path, threads: usize) -> Vec<Vec<u8>> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::Condvar;

    let Ok(meta) = root.metadata() else { return Vec::new() };
    let device = meta.dev();
    let cache = cache_dir();
    if root.starts_with(&cache) { return Vec::new(); }
    let queue = Mutex::new((vec![root.to_owned()], 1usize));
    let ready = Condvar::new();
    let worker = || {
        let mut writer = packed::Writer::default();
        let mut children = Vec::new();
        loop {
            let dir = {
                let mut state = queue.lock().unwrap();
                while state.0.is_empty() && state.1 > 0 {
                    state = ready.wait(state).unwrap();
                }
                let Some(dir) = state.0.pop() else { break };
                dir
            };
            if let Ok(items) = std::fs::read_dir(&dir) {
                let mut prefix = rel_bytes(root, &dir);
                if !prefix.is_empty() { prefix.push(b'/'); }
                let exclude = cache.parent() == Some(&dir);
                for item in items.flatten() {
                    let Ok(m) = item.metadata() else { continue };
                    let leaf = item.file_name();
                    if exclude && Some(leaf.as_os_str()) == cache.file_name() { continue; }
                    if m.is_dir() && m.dev() == device {
                        children.push(dir.join(&leaf));
                    }
                    let name = leaf.to_string_lossy();
                    writer.push(EntryRef {
                        kind: kind_of(&m), ino: ino_of(&m), size: m.len(),
                        alloc: alloc_of(&m), mtime: mtime_of(&m),
                        path: RelPath { dir: &prefix, name: name.as_bytes() },
                    });
                }
            }
            let mut state = queue.lock().unwrap();
            state.1 += children.len();
            state.1 -= 1;
            if !children.is_empty() || state.1 == 0 {
                state.0.append(&mut children);
                ready.notify_all();
            }
        }
        writer.finish()
    };
    if threads == 1 { return worker(); }
    std::thread::scope(|s| {
        let jobs: Vec<_> = (1..threads).map(|_| s.spawn(worker)).collect();
        let mut chunks = worker();
        for job in jobs { chunks.extend(job.join().unwrap()); }
        chunks
    })
}

fn write_legacy<'a>(dir: &Path, gen: u64, count: usize, entries: impl Iterator<Item = EntryRef<'a>>) -> Result<usize> {
    let nchunks = count.div_ceil(CHUNK);
    let mut header = Vec::with_capacity(HEADER + nchunks * 8);
    header.extend_from_slice(MAGIC);
    header.extend_from_slice(&gen.to_le_bytes());
    header.extend_from_slice(&(count as u64).to_le_bytes());
    header.extend_from_slice(&(nchunks as u64).to_le_bytes());
    let mut f = File::create(dir.join("base.tmp"))?;
    let mut offset = (HEADER + nchunks * 8) as u64;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(CHUNK * 64);
    for (i, e) in entries.enumerate() {
        if i % CHUNK == 0 {
            f.write_all(&buf)?;
            offset += buf.len() as u64;
            buf.clear();
            header.extend_from_slice(&offset.to_le_bytes());
        }
        put_ref(&mut buf, e);
    }
    f.write_all(&buf)?;
    f.rewind()?;
    f.write_all(&header)?;
    Ok(count)
}

fn publish_base(dir: &Path, gen: u64) -> Result<()> {
    std::fs::rename(dir.join("base.tmp"), dir.join("base"))?;
    write_log_header(dir, gen)
}

fn write_log_header(dir: &Path, gen: u64) -> Result<()> {
    let tmp = dir.join("log.tmp");
    std::fs::write(&tmp, gen.to_le_bytes())?;
    std::fs::rename(tmp, dir.join("log"))?;
    Ok(())
}

pub struct BuildReport {
    pub entries: usize,
    pub secs: f64,
}

const MAX_AGE: Duration = Duration::from_secs(30);

pub fn build(root: &Path) -> Result<BuildReport> {
    build_names(root, false)
}

fn build_names(root: &Path, automatic: bool) -> Result<BuildReport> {
    let t = Instant::now();
    if !root.is_dir() {
        bail!("{} is not a directory", root.display());
    }
    let dir = names_dir(root);
    std::fs::create_dir_all(&dir)?;
    let lock = File::options().read(true).write(true).create(true).truncate(false).open(dir.join("write.lock"))?;
    lock.lock()?;
    if automatic && age(root) <= MAX_AGE {
        if let Ok(names) = Names::open(root) {
            return Ok(BuildReport { entries: names.len(), secs: t.elapsed().as_secs_f64() });
        }
    }
    let gen = Names::open(root).map(|n| n.gen + 1).unwrap_or(1);
    let threads = if automatic { crate::scan::background_threads() } else { crate::scan::threads() };
    let entries = if crate::store::legacy_cache() {
        let entries = walk_with_threads(root, root, threads);
        write_legacy(&dir, gen, entries.len(), entries.iter().map(Entry::as_ref))?
    } else {
        packed::write(&dir, gen, build_chunks(root, threads))?
    };
    publish_base(&dir, gen)?;
    std::fs::write(dir.join("root"), format!("{}\n", root.to_string_lossy()))?;
    Ok(BuildReport { entries, secs: t.elapsed().as_secs_f64() })
}

pub fn daemon_watching(root: &Path) -> bool {
    match File::options().read(true).write(true).create(true).truncate(false).open(names_dir(root).join("daemon.lock")) {
        Ok(f) => f.try_lock().is_err(),
        Err(_) => false,
    }
}

pub fn age(root: &Path) -> Duration {
    std::fs::metadata(names_dir(root).join("base"))
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .unwrap_or(Duration::MAX)
}

pub struct Names {
    pub root: PathBuf,
    pub gen: u64,
    map: Mmap,
    packed: bool,
    count: usize,
    chunks: Vec<(usize, usize)>,
    latest: HashMap<Vec<u8>, (u64, Option<Entry>)>,
    removed: HashMap<Vec<u8>, u64>,
    pub log_len: u64,
}

impl Names {
    pub fn open(root: &Path) -> Result<Names> {
        let dir = names_dir(root);
        let f = File::open(dir.join("base")).with_context(|| format!("no names index for {}", root.display()))?;
        let map = unsafe { Mmap::map(&f)? };
        if map.len() < HEADER || (&map[..8] != MAGIC && &map[..8] != packed::MAGIC) {
            bail!("broken names index for {}", root.display());
        }
        let h = |i: usize| u64::from_le_bytes(map[8 + i * 8..16 + i * 8].try_into().unwrap());
        let (gen, count, nchunks) = (h(0), usize::try_from(h(1))?, usize::try_from(h(2))?);
        let packed = &map[..8] == packed::MAGIC;
        if nchunks > (map.len() - HEADER) / 8 || (!packed && nchunks != count.div_ceil(CHUNK)) {
            bail!("invalid filename index header");
        }
        let mut chunks = Vec::with_capacity(nchunks);
        let mut total = 0usize;
        let mut minimum = HEADER + nchunks * 8;
        for i in 0..nchunks {
            let field = h(i + 3);
            let (at, n) = if packed {
                (usize::try_from(field & packed::OFFSET_MASK)?, (field >> 48) as usize)
            } else {
                (usize::try_from(field)?, CHUNK.min(count - i * CHUNK))
            };
            if at < minimum || n == 0 || n > CHUNK || map.len().saturating_sub(at) < n * 8 {
                bail!("invalid filename index offsets");
            }
            minimum = at + n * 8;
            total += n;
            chunks.push((at, n));
        }
        if total != count { bail!("invalid filename count"); }
        let mut n = Names {
            root: root.to_path_buf(),
            gen,
            map,
            packed,
            count,
            chunks,
            latest: HashMap::new(),
            removed: HashMap::new(),
            log_len: 8,
        };
        n.load_log(&dir)?;
        Ok(n)
    }

    fn load_log(&mut self, dir: &Path) -> Result<()> {
        let mut buf = Vec::new();
        match File::open(dir.join("log")) {
            Ok(mut f) => {
                f.read_to_end(&mut buf)?;
            }
            Err(_) => return Ok(()),
        }
        if buf.len() < 8 || u64::from_le_bytes(buf[..8].try_into().unwrap()) != self.gen {
            return Ok(());
        }
        let mut at = 8;
        let mut seq = 1u64;
        while at < buf.len() {
            let op = buf[at];
            let Some((e, next)) = get(&buf, at + 1) else { break };
            let owned = Entry { kind: e.kind, ino: e.ino, size: e.size, alloc: e.alloc, mtime: e.mtime, path: e.path.to_vec() };
            if op == REMOVE {
                self.removed.insert(owned.path.clone(), seq);
                self.latest.insert(owned.path, (seq, None));
            } else {
                self.latest.insert(owned.path.clone(), (seq, Some(owned)));
            }
            seq += 1;
            at = next;
        }
        self.log_len = at as u64;
        Ok(())
    }

    fn hidden_by_removal(&self, path: &[u8], seq: u64) -> bool {
        if self.removed.is_empty() {
            return false;
        }
        for i in memchr::memchr_iter(b'/', path) {
            if let Some(&s) = self.removed.get(&path[..i]) {
                if s > seq {
                    return true;
                }
            }
        }
        false
    }

    pub fn len(&self) -> usize {
        self.count + self.latest.len()
    }

    fn fold<'a, T: Default + Send>(&'a self, f: impl Fn(&mut T, EntryRef<'a>) + Sync) -> Result<Vec<T>> {
        let has_log = !self.latest.is_empty();
        let chunk = |ci: usize| -> Result<T> {
            let mut local = T::default();
            let (mut at, count) = self.chunks[ci];
            let end = self.chunks.get(ci + 1).map_or(self.map.len(), |chunk| chunk.0);
            let data = &self.map[..end];
            let mut scratch = Vec::new();
            let mut visit = |e: EntryRef<'a>| {
                if has_log {
                    e.path.copy_to(&mut scratch);
                    if self.latest.contains_key(&scratch) || self.hidden_by_removal(&scratch, 0) { return; }
                }
                f(&mut local, e);
            };
            if self.packed {
                let mut dir = &[][..];
                for _ in 0..count {
                    let e = packed::next(data, &mut at, &mut dir).context("broken packed filename entry")?;
                    visit(e);
                }
            } else {
                for _ in 0..count {
                    let (e, next) = get(data, at).context("broken filename entry")?;
                    at = next;
                    visit(e);
                }
            }
            if at != end { bail!("invalid filename chunk length"); }
            Ok(local)
        };
        let mut parts: Vec<T> = match self.chunks.len() {
            0 => vec![T::default()],
            1 => vec![chunk(0)?],
            n => (0..n).into_par_iter().map(chunk).collect::<Result<_>>()?,
        };
        for (seq, e) in self.latest.values() {
            if let Some(e) = e {
                if !self.hidden_by_removal(&e.path, *seq) {
                    f(&mut parts[0], e.as_ref());
                }
            }
        }
        Ok(parts)
    }

    pub fn repack(self, compact: bool) -> Result<usize> {
        let dir = names_dir(&self.root);
        let lock = File::options().read(true).write(true).create(true).truncate(false).open(dir.join("write.lock"))?;
        lock.lock()?;
        if current(&self.root) != Some((self.gen, self.log_len)) {
            bail!("filename cache changed during compaction");
        }
        let modified = std::fs::metadata(dir.join("base"))?.modified()?;
        let next_gen = self.gen + 1;
        let count = if !compact {
            let parts = self.fold::<Vec<EntryRef>>(|out, e| out.push(e))?;
            let count = parts.iter().map(Vec::len).sum();
            write_legacy(&dir, next_gen, count, parts.into_iter().flatten())?
        } else {
            let writers = self.fold::<packed::Writer>(|out, e| out.push(e))?;
            let chunks = writers.into_iter().flat_map(packed::Writer::finish).collect();
            packed::write(&dir, next_gen, chunks)?
        };
        drop(self);
        File::options().write(true).open(dir.join("base.tmp"))?.set_modified(modified)?;
        publish_base(&dir, next_gen)?;
        Ok(count)
    }
}

pub struct Logger {
    pub root: PathBuf,
    dir: PathBuf,
    file: Option<File>,
    base_count: usize,
    _lock: File,
}

impl Logger {
    pub fn lock(root: &Path) -> Result<Option<File>> {
        let dir = names_dir(root);
        let lock = File::options().read(true).write(true).create(true).truncate(false).open(dir.join("daemon.lock"))?;
        if lock.try_lock().is_err() {
            return Ok(None);
        }
        Ok(Some(lock))
    }

    pub fn start_locked(root: &Path, lock: File) -> Result<Logger> {
        let dir = names_dir(root);
        let r = build(root)?;
        let file = File::options().append(true).open(dir.join("log"))?;
        Ok(Logger { root: root.to_path_buf(), dir, file: Some(file), base_count: r.entries, _lock: lock })
    }

    pub fn rebuild(&mut self) -> Result<()> {
        self.file = None;
        let r = build(&self.root)?;
        self.base_count = r.entries;
        self.file = Some(File::options().append(true).open(self.dir.join("log"))?);
        Ok(())
    }

    pub fn record(&mut self, paths: &[(PathBuf, bool)]) -> Result<usize> {
        let mut buf = Vec::new();
        let mut n = 0;
        for (p, created) in paths {
            if !p.starts_with(&self.root) || p == &self.root || p.starts_with(cache_dir()) {
                continue;
            }
            let rel = rel_bytes(&self.root, p);
            match std::fs::symlink_metadata(p) {
                Ok(m) if crate::store::exact_case_exists(p) => {
                    if *created {
                        buf.push(REMOVE);
                        put(&mut buf, &Entry { kind: FILE, ino: 0, size: 0, alloc: 0, mtime: 0, path: rel.clone() });
                        n += 1;
                    }
                    buf.push(UPSERT);
                    put(&mut buf, &entry_from(rel.clone(), &m));
                    n += 1;
                    if *created && m.is_dir() {
                        let me = rel_bytes(&self.root, p);
                        for e in walk_entries(&self.root, p) {
                            if !e.path.is_empty() && e.path != me {
                                buf.push(UPSERT);
                                put(&mut buf, &e);
                                n += 1;
                            }
                        }
                    }
                }
                _ => {
                    buf.push(REMOVE);
                    put(&mut buf, &Entry { kind: FILE, ino: 0, size: 0, alloc: 0, mtime: 0, path: rel });
                    n += 1;
                }
            }
        }
        let file = match self.file.as_mut() {
            Some(f) => f,
            None => self.file.insert(File::options().append(true).open(self.dir.join("log"))?),
        };
        if !buf.is_empty() {
            file.write_all(&buf)?;
            file.flush()?;
        }
        let len = file.seek(SeekFrom::End(0))?;
        if len > 64 << 20 || len as usize > (self.base_count.max(10_000) * 40) {
            self.file = None;
            let names = Names::open(&self.root)?;
            self.base_count = names.repack(!crate::store::legacy_cache())?;
            self.file = Some(File::options().append(true).open(self.dir.join("log"))?);
        }
        Ok(n)
    }
}

pub fn changes_since(root: &Path, gen: u64, offset: u64) -> Option<(u64, u64, Vec<Vec<u8>>)> {
    let dir = names_dir(root);
    let mut f = File::open(dir.join("log")).ok()?;
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    let cur_gen = u64::from_le_bytes(head);
    let len = f.seek(SeekFrom::End(0)).ok()?;
    if cur_gen != gen || offset < 8 || offset > len {
        return Some((cur_gen, len, vec![b"/".to_vec()]));
    }
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = Vec::with_capacity((len - offset) as usize);
    f.take(len - offset).read_to_end(&mut buf).ok()?;
    let mut paths = Vec::new();
    let mut at = 0;
    let mut end = offset;
    while at < buf.len() {
        let Some((e, next)) = get(&buf, at + 1) else { break };
        let mut p = e.path.to_vec();
        if e.kind == DIR && buf[at] == UPSERT {
            p.push(b'/');
        }
        paths.push(p);
        at = next;
        end = offset + at as u64;
    }
    Some((cur_gen, end, paths))
}

pub fn current(root: &Path) -> Option<(u64, u64)> {
    let mut f = File::open(names_dir(root).join("log")).ok()?;
    let mut head = [0u8; 8];
    f.read_exact(&mut head).ok()?;
    let len = f.seek(SeekFrom::End(0)).ok()?;
    Some((u64::from_le_bytes(head), len))
}

pub enum Query {
    Indexed(Names),
    Scoped { root: PathBuf, entries: Vec<Entry> },
}

impl Query {
    pub fn root(&self) -> &Path {
        match self {
            Self::Indexed(n) => &n.root,
            Self::Scoped { root, .. } => root,
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Self::Indexed(n) => n.len(),
            Self::Scoped { entries, .. } => entries.len(),
        }
    }

    pub fn unfiltered_count(&self) -> Option<usize> {
        match self {
            Self::Indexed(n) if n.latest.is_empty() && n.removed.is_empty() => Some(n.count),
            _ => None,
        }
    }

    pub fn fold<'a, T: Default + Send>(&'a self, f: impl Fn(&mut T, EntryRef<'a>) + Sync) -> Result<Vec<T>> {
        match self {
            Self::Indexed(n) => n.fold(f),
            Self::Scoped { entries, .. } => {
                let mut result = T::default();
                for e in entries {
                    f(&mut result, e.as_ref());
                }
                Ok(vec![result])
            }
        }
    }
}

pub fn ensure(target: &Path, fresh: bool, everywhere: bool) -> Result<Query> {
    let Some(root) = find_root(target) else {
        let dir = if target.is_dir() { target } else { target.parent().unwrap_or(target) };
        eprint!("gpp: indexing names under {}... ", dir.display());
        let r = build_names(dir, !fresh)?;
        eprintln!("{} entries in {:.2}s", r.entries, r.secs);
        return Names::open(dir).map(Query::Indexed);
    };
    if fresh {
        build(&root)?;
    } else if !daemon_watching(&root) && age(&root) > MAX_AGE {
        if !everywhere && target != root && target.is_dir() {
            let entries = walk_with_threads(&root, target, crate::scan::background_threads());
            return Ok(Query::Scoped { root, entries });
        }
        build_names(&root, true)?;
    }
    Names::open(&root).map(Query::Indexed)
}
