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
        TriSet { bits: vec![0; 1 << 18], list: Vec::new() }
    }

    pub fn feed(&mut self, data: &[u8], b: &mut Builder) {
        if data.len() < 3 {
            return;
        }
        let id = b.next_id();
        self.list.clear();
        let mut t = ((fold(data[0]) as u32) << 8) | fold(data[1]) as u32;
        for &c in &data[2..] {
            t = ((t << 8) | fold(c) as u32) & 0xFF_FFFF;
            let word = (t >> 6) as usize;
            let mask = 1u64 << (t & 63);
            let bits = unsafe { self.bits.get_unchecked_mut(word) };
            if *bits & mask == 0 {
                *bits |= mask;
                self.list.push(t);
            }
        }
        for &t in &self.list {
            self.bits[(t >> 6) as usize] = 0;
            b.push_tri(t, id);
        }
    }
}

static MAX_THREADS: AtomicUsize = AtomicUsize::new(0);

fn configured_threads() -> Option<usize> {
    std::env::var("GPP_THREADS").ok()?.parse().ok().filter(|&n| n > 0)
}

pub fn background_threads() -> usize {
    configured_threads().unwrap_or(2)
}

pub fn configure_pool() {
    if let Some(n) = configured_threads() {
        let _ = rayon::ThreadPoolBuilder::new().num_threads(n).build_global();
    }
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
    configured_threads().unwrap_or_else(|| {
        std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(4, 32)
    })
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
    wb.filter_entry(move |e| !e.path().starts_with(&cache));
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
    if (&mut f).take(BINARY_PROBE as u64).read_to_end(buf).is_err() {
        return false;
    }
    let utf16 = buf.starts_with(&[0xFF, 0xFE]) || buf.starts_with(&[0xFE, 0xFF]);
    if buf.contains(&0) && !utf16 {
        b.add(Doc { path, size, mtime, flag: SKIPPED }, &[]);
        return true;
    }
    if f.read_to_end(buf).is_err() {
        return false;
    }
    if utf16 {
        let enc = if buf[0] == 0xFF { encoding_rs::UTF_16LE } else { encoding_rs::UTF_16BE };
        let (text, _) = enc.decode_with_bom_removal(buf);
        set.feed(text.as_bytes(), b);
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

pub fn full<F>(cfg: &Config, budget: usize, flush: &F) -> Vec<Builder>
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
                let Ok(e) = e else { return WalkState::Continue };
                if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                    return WalkState::Continue;
                }
                read_into(&mut col.item, &root, e.path(), max, &mut set, &mut buf);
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
    let out = Arc::new(Mutex::new(Vec::new()));
    walk_builder(cfg, start).build_parallel().run(|| {
        let mut col: Collector<Vec<(String, u64, i64)>> = Collector { item: Vec::new(), out: out.clone() };
        let root = cfg.root.clone();
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if !e.file_type().map(|t| t.is_file()).unwrap_or(false) {
                return WalkState::Continue;
            }
            if let Ok(m) = e.metadata() {
                col.item.push((rel_string(&root, e.path()), m.len(), mtime_of(&m)));
            }
            WalkState::Continue
        })
    });
    let mut v = out.lock().unwrap();
    std::mem::take(&mut *v).into_iter().flatten().collect()
}

pub fn index_paths(cfg: &Config, paths: Vec<PathBuf>) -> Builder {
    paths
        .par_iter()
        .fold(
            || (Builder::default(), TriSet::new(), Vec::new()),
            |(mut b, mut set, mut buf), p| {
                read_into(&mut b, &cfg.root, p, cfg.max_filesize, &mut set, &mut buf);
                (b, set, buf)
            },
        )
        .map(|(b, _, _)| b)
        .reduce(Builder::default, |mut a, b| {
            a.absorb(b);
            a
        })
}
