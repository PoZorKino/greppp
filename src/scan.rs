use crate::seg::{Builder, Doc, LIVE, SKIPPED};
use crate::store::{cache_dir, Config};
use ignore::{WalkBuilder, WalkState};
use rayon::prelude::*;
use std::fs::{File, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

const BINARY_PROBE: usize = 8192;

#[inline]
pub fn fold(b: u8) -> u8 {
    b.to_ascii_lowercase()
}

pub fn trigram(w: &[u8]) -> u32 {
    ((w[0] as u32) << 16) | ((w[1] as u32) << 8) | w[2] as u32
}

pub struct TriSet {
    bits: Vec<u64>,
    list: Vec<u32>,
}

impl TriSet {
    pub fn new() -> Self {
        TriSet { bits: vec![0; 1 << 18], list: vec![0; (1 << 18) + 1] }
    }

    pub fn feed(&mut self, data: &mut [u8], b: &mut Builder) {
        if data.len() < 3 { return; }
        data.make_ascii_lowercase();
        let mut push = b.trigram_writer();
        let mut count = 0;
        let mut mark = |t: u32| {
            let word = (t >> 6) as usize;
            let bits = &mut self.bits[word];
            if *bits == 0 {
                self.list[count] = word as u32;
                count += 1;
            }
            *bits |= 1 << (t & 63);
        };
        mark(u32::from_be_bytes([0, data[0], data[1], data[2]]));
        for w in data.windows(4) {
            mark(u32::from_be_bytes(w.try_into().unwrap()) & 0x00ff_ffff);
        }
        for &word in &self.list[..count] {
            let mut bits = std::mem::take(&mut self.bits[word as usize]);
            while bits != 0 {
                push((word << 6) | bits.trailing_zeros());
                bits &= bits - 1;
            }
        }
    }
}

static MAX_THREADS: AtomicUsize = AtomicUsize::new(0);

fn setting(name: &str) -> Option<usize> {
    std::env::var(name).ok()?.parse().ok().filter(|&n| n > 0)
}

fn cpu_pressure() -> f32 {
    #[cfg(target_os = "linux")]
    if let Ok(s) = std::fs::read_to_string("/proc/pressure/cpu") {
        if let Some(value) = s.split_whitespace().find_map(|v| v.strip_prefix("avg10=")) {
            return value.parse().unwrap_or(0.0);
        }
    }
    0.0
}

fn budget(workers: usize, pressure: f32) -> usize {
    if pressure >= 50.0 {
        workers.div_ceil(4)
    } else if pressure >= 20.0 {
        workers.div_ceil(2)
    } else {
        workers
    }
}

fn cores() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).min(32)
}

pub fn background_threads() -> usize {
    setting("GPP_BACKGROUND_THREADS").or_else(|| setting("GPP_THREADS"))
        .unwrap_or_else(|| budget(cores().min(2), cpu_pressure()))
}

pub fn configure_pool() {
    let explicit = setting("GPP_THREADS");
    let available = cores();
    let n = explicit.unwrap_or_else(|| budget(available, cpu_pressure()));
    MAX_THREADS.store(n, Ordering::Relaxed);
    if explicit.is_some() || n < available && setting("RAYON_NUM_THREADS").is_none() {
        let _ = rayon::ThreadPoolBuilder::new().num_threads(n).build_global();
    }
}

pub fn refresh_background_limit() {
    MAX_THREADS.store(background_threads(), Ordering::Relaxed);
}

pub fn background_priority() {
    #[cfg(unix)]
    unsafe {
        extern "C" {
            fn nice(inc: i32) -> i32;
        }
        nice(10);
    }
    let n = background_threads();
    MAX_THREADS.store(n, Ordering::Relaxed);
    let _ = rayon::ThreadPoolBuilder::new().num_threads(n).build_global();
}

pub fn threads() -> usize {
    let cap = MAX_THREADS.load(Ordering::Relaxed);
    if cap > 0 { return cap; }
    setting("GPP_THREADS").unwrap_or_else(cores)
}

pub fn rel_string(root: &Path, p: &Path) -> String {
    let rel = p.strip_prefix(root).unwrap_or(p);
    let s = rel.to_string_lossy();
    if std::path::MAIN_SEPARATOR == '\\' {
        s.replace('\\', "/")
    } else {
        s.into_owned()
    }
}

pub fn mtime_of(m: &Metadata) -> i64 {
    m.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

pub fn walk_builder(cfg: &Config, start: &Path) -> WalkBuilder {
    let ni = cfg.no_ignore;
    let mut wb = WalkBuilder::new(start);
    if !ni {
        wb.add_custom_ignore_filename(".rgignore");
    }
    wb.hidden(!cfg.hidden)
        .ignore(!ni)
        .git_ignore(!ni)
        .git_global(!ni)
        .git_exclude(!ni)
        .parents(!ni)
        .require_git(false)
        .threads(threads());
    let cache = cache_dir();
    if cache.starts_with(start) || start.starts_with(&cache) {
        wb.filter_entry(move |e| !e.path().starts_with(&cache));
    }
    wb
}

pub fn read_into(b: &mut Builder, root: &Path, abs: &Path, max: u64, set: &mut TriSet, buf: &mut Vec<u8>) -> bool {
    let Ok(meta) = std::fs::metadata(abs) else { return false };
    if !meta.is_file() {
        return false;
    }
    let path = rel_string(root, abs);
    let mtime = mtime_of(&meta);
    let size = meta.len();
    if size > max {
        b.add(Doc { path, size, mtime, flag: SKIPPED }, &[]);
        return true;
    }
    let Ok(mut f) = File::open(abs) else { return false };
    buf.clear();
    let small = size <= BINARY_PROBE as u64;
    let probe = if small { u64::MAX } else { BINARY_PROBE as u64 };
    buf.reserve(size.min(BINARY_PROBE as u64) as usize + 1);
    if (&mut f).take(probe).read_to_end(buf).is_err() {
        return false;
    }
    let utf16 = buf.starts_with(&[0xFF, 0xFE]) || buf.starts_with(&[0xFE, 0xFF]);
    if !utf16 && memchr::memchr(0, &buf[..buf.len().min(BINARY_PROBE)]).is_some() {
        b.add(Doc { path, size, mtime, flag: SKIPPED }, &[]);
        return true;
    }
    if !small {
        buf.reserve((size as usize).saturating_sub(buf.len()).min(4 << 20) + 1);
        if f.take(u64::MAX).read_to_end(buf).is_err() { return false; }
    }
    if utf16 {
        let enc = if buf[0] == 0xFF { encoding_rs::UTF_16LE } else { encoding_rs::UTF_16BE };
        let (text, _) = enc.decode_with_bom_removal(buf);
        set.feed(&mut text.into_owned().into_bytes(), b);
    } else {
        set.feed(buf, b);
    }
    b.add(Doc { path, size, mtime, flag: LIVE }, &[]);
    if buf.capacity() > 4 << 20 {
        *buf = Vec::new();
    }
    true
}

struct Collector<T: Default> {
    item: T,
    out: Arc<Mutex<Vec<T>>>,
}

impl<T: Default> Drop for Collector<T> {
    fn drop(&mut self) {
        let item = std::mem::take(&mut self.item);
        self.out.lock().unwrap().push(item);
    }
}

pub fn full<F>(
    cfg: &Config, budget: usize, flush: &F,
    #[cfg(target_os = "linux")] snapshot: &crate::checkpoint::Snapshot,
) -> Vec<Builder>
where
    F: Fn(Builder) + Sync,
{
    let out = Arc::new(Mutex::new(Vec::new()));
    let max = cfg.max_filesize;
    let used = AtomicUsize::new(0);
    let nthreads = threads().max(1);
    let budget = budget.saturating_sub(nthreads * (6 << 20)).max(budget / 4);
    walk_builder(cfg, &cfg.root).build_parallel().run(|| {
            let mut col = Collector { item: Builder::default(), out: out.clone() };
            let mut set = TriSet::new();
            let mut buf = Vec::new();
            let mut mine = 0usize;
            let root = cfg.root.clone();
            let used = &used;
            Box::new(move |e| {
                #[cfg(target_os = "linux")]
                snapshot.observe(cfg, &e);
                let Ok(e) = e else { return WalkState::Continue };
                if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    return WalkState::Continue;
                }
                if !read_into(&mut col.item, &root, e.path(), max, &mut set, &mut buf) {
                    #[cfg(target_os = "linux")]
                    snapshot.invalidate();
                }
                let now = col.item.mem_bytes();
                let total = used.fetch_add(now - mine, Ordering::Relaxed) + now - mine;
                mine = now;
                if total > budget && mine >= budget / nthreads {
                    flush(std::mem::take(&mut col.item));
                    used.fetch_sub(mine, Ordering::Relaxed);
                    mine = 0;
                }
                WalkState::Continue
            })
        });
    let mut v = out.lock().unwrap();
    std::mem::take(&mut *v).into_iter().filter(|b| !b.docs.is_empty()).collect()
}

pub fn stat_walk(cfg: &Config, start: &Path) -> Vec<(String, u64, i64)> {
    stat_walk_tracked(cfg, start, #[cfg(target_os = "linux")] None)
}

pub fn stat_walk_tracked(
    cfg: &Config, start: &Path,
    #[cfg(target_os = "linux")] snapshot: Option<&crate::checkpoint::Snapshot>,
) -> Vec<(String, u64, i64)> {
    let out = Arc::new(Mutex::new(Vec::new()));
    walk_builder(cfg, start).build_parallel().run(|| {
        let mut col: Collector<Vec<(String, u64, i64)>> = Collector { item: Vec::new(), out: out.clone() };
        let root = cfg.root.clone();
        Box::new(move |e| {
            #[cfg(target_os = "linux")]
            if let Some(snapshot) = snapshot { snapshot.observe(cfg, &e); }
            let Ok(e) = e else { return WalkState::Continue };
            if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                return WalkState::Continue;
            }
            if let Ok(m) = e.metadata() {
                col.item.push((rel_string(&root, e.path()), m.len(), mtime_of(&m)));
            } else {
                #[cfg(target_os = "linux")]
                if let Some(snapshot) = snapshot { snapshot.invalidate(); }
            }
            WalkState::Continue
        })
    });
    let mut v = out.lock().unwrap();
    std::mem::take(&mut *v).into_iter().flatten().collect()
}

pub fn index_paths(cfg: &Config, paths: Vec<PathBuf>) -> Builder {
    if paths.is_empty() { return Builder::default(); }
    let build = |chunk: &[PathBuf]| {
        let mut builder = Builder::default();
        let mut set = TriSet::new();
        let mut buf = Vec::new();
        for path in chunk {
            read_into(&mut builder, &cfg.root, path, cfg.max_filesize, &mut set, &mut buf);
        }
        builder
    };
    let workers = threads().min(paths.len());
    if workers == 1 || paths.len() < 4 {
        return build(&paths);
    }
    paths.par_chunks(paths.len().div_ceil(workers)).map(build)
        .reduce_with(|mut a, b| { a.absorb(b); a }).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    #[test]
    fn worker_budget_responds_to_contention() {
        for (pressure, n) in [(0.0, 16), (19.9, 16), (20.0, 8), (49.0, 8), (50.0, 4)] {
            assert_eq!(super::budget(16, pressure), n);
            assert_eq!(super::budget(1, pressure), 1);
        }
        assert_eq!(super::budget(2, 25.0), 1);
    }
}
