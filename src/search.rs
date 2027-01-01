use crate::engine::{self, Flags, Regex};
use crate::grep::{self, FileSize, Opts};
use crate::plan::{eval, plan, Query};
use crate::scan;
use crate::seg::LIVE;
use crate::store::{self, Store};
use crate::SearchArgs;
use anyhow::{Context, Result};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::types::{Types, TypesBuilder};
use ignore::WalkState;
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

fn ago(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

fn opts(a: &SearchArgs) -> Result<Opts> {
    let tty = std::io::stdout().is_terminal();
    let color = match a.color.as_str() {
        "always" => true,
        "never" => false,
        _ => tty,
    };
    let ctx = a.context.unwrap_or(0);
    let encoding = match a.encoding.as_deref() {
        None | Some("auto") => None,
        Some(l) => Some(encoding_rs::Encoding::for_label(l.as_bytes()).with_context(|| format!("unknown encoding {l}"))?),
    };
    Ok(Opts {
        text: a.text,
        encoding,
        pre: a.pre.clone(),
        quiet: a.quiet,
        replace: a.replace.as_ref().map(|r| r.as_bytes().to_vec()),
        color: color && !a.json && !a.quiet,
        heading: if a.no_heading { false } else { a.heading || tty },
        line_number: a.line_number || (tty && !a.no_line_number),
        files_only: a.files_with_matches,
        count: a.count,
        json: a.json,
        only_matching: a.only_matching,
        invert: a.invert_match,
        multiline: a.multiline,
        before: a.before_context.unwrap_or(ctx),
        after: a.after_context.unwrap_or(ctx),
        max_count: a.max_count,
    })
}

#[derive(Clone, Copy)]
enum Src<'a> {
    File(&'a Path),
    Explicit(&'a Path),
    Walked(&'a Path, &'a Path),
}

pub(crate) struct Filter {
    root: PathBuf,
    globs: Option<Override>,
    types: Option<Types>,
}

impl Filter {
    pub(crate) fn new(root: &Path, globs: &[String], types: &[String], types_not: &[String]) -> Result<Filter> {
        let globs = if globs.is_empty() {
            None
        } else {
            let mut ob = OverrideBuilder::new(root);
            for g in globs {
                ob.add(g).with_context(|| format!("bad glob {g}"))?;
            }
            Some(ob.build()?)
        };
        let types = if types.is_empty() && types_not.is_empty() {
            None
        } else {
            let mut tb = TypesBuilder::new();
            tb.add_defaults();
            for t in types { tb.select(t); }
            for t in types_not { tb.negate(t); }
            Some(tb.build().context("bad --type")?)
        };
        Ok(Filter { root: root.to_path_buf(), globs, types })
    }

    fn unrestricted(&self) -> bool {
        self.globs.is_none() && self.types.is_none()
    }

    fn walker(&self, cfg: &store::Config, base: &Path) -> ignore::WalkBuilder {
        let mut walker = scan::walk_builder(cfg, base);
        if let Some(globs) = &self.globs { walker.overrides(globs.clone()); }
        if let Some(types) = &self.types { walker.types(types.clone()); }
        walker
    }

    pub(crate) fn allows(&self, p: &Path) -> bool {
        if self.unrestricted() { return true; }
        let rel = p.strip_prefix(&self.root).unwrap_or(p);
        self.globs.as_ref().is_none_or(|g| !g.matched(rel, false).is_ignore())
            && self.types.as_ref().is_none_or(|t| !t.matched(rel, false).is_ignore())
    }
}

fn display_path<'a>(full: &'a Path, target: &Path, given: &'a Path) -> Cow<'a, Path> {
    if given.as_os_str() == target.as_os_str() { return Cow::Borrowed(full); }
    let Ok(rel) = full.strip_prefix(target) else { return Cow::Borrowed(full) };
    if given.as_os_str().is_empty() { return Cow::Borrowed(rel); }
    if rel.as_os_str().is_empty() { return Cow::Borrowed(given); }
    if given.is_absolute() && given == target { return Cow::Borrowed(full); }
    Cow::Owned(given.join(rel))
}

struct Out {
    o: Opts,
    names: bool,
    sort: Option<String>,
    target: PathBuf,
    given: PathBuf,
    hits: AtomicUsize,
    printed: AtomicBool,
}

#[derive(Default)]
struct Pending(Vec<u8>);

impl Pending {
    fn append(&mut self, bytes: &[u8], newline: bool) {
        self.0.extend_from_slice(bytes);
        if newline { self.0.push(b'\n'); }
        if self.0.len() >= 64 * 1024 { self.flush(); }
    }

    fn flush(&mut self) {
        if !self.0.is_empty() {
            if let Err(e) = std::io::stdout().lock().write_all(&self.0) {
                if e.kind() == std::io::ErrorKind::BrokenPipe { std::process::exit(0); }
                eprintln!("gpp: {e}");
                std::process::exit(2);
            }
            self.0.clear();
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) { self.flush(); }
}

impl Out {
    fn emit(&self, buf: &[u8]) {
        let mut out = std::io::stdout().lock();
        let r = (|| {
            if !self.o.files_only && !self.o.count && !self.o.json
                && (self.o.heading || self.o.before != 0 || self.o.after != 0)
                && self.printed.swap(true, Ordering::Relaxed) {
                out.write_all(if self.o.heading { b"\n" } else { b"--\n" })?;
            }
            out.write_all(buf)
        })();
        if let Err(e) = r {
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                std::process::exit(0);
            }
        }
    }

    fn search(&self, re: &Regex, src: Src) {
        self.search_buffered(re, src, FileSize::Unknown, &mut Vec::new(), None);
    }

    fn search_buffered(&self, re: &Regex, src: Src, size: FileSize<'_>, scratch: &mut Vec<u8>, batch: Option<&mut Pending>) {
        #[cfg(unix)]
        if let Src::Explicit(full) = src {
            let o = &self.o;
            if o.count && !o.quiet && !o.files_only && !o.json && o.pre.is_none() && o.encoding.is_none() {
                let fast = Opts { text: true, ..o.clone() };
                if let Some(n) = grep::count_file(&fast, re, full) {
                    let shown = display_path(full, &self.target, &self.given);
                    let name = self.names.then(|| shown.as_os_str().as_encoded_bytes());
                    let (buf, hit) = grep::count_output(&fast, name, n);
                    if hit {
                        self.hits.fetch_add(1, Ordering::Relaxed);
                    }
                    if !buf.is_empty() {
                        self.emit(&buf);
                    }
                    return;
                }
            }
        }
        let (full, base) = match src {
            Src::Walked(path, base) => (path, base),
            Src::File(path) | Src::Explicit(path) => (path, self.target.as_path()),
        };
        let Some(data) = grep::load(&self.o, full, size, scratch) else { return };
        let shown = std::cell::OnceCell::new();
        let name = || (self.o.files_only || self.o.json || self.names).then(|| {
            shown.get_or_init(|| display_path(full, base, &self.given)).as_os_str().as_encoded_bytes()
        });
        let opts;
        let o = &self.o;
        let o = if matches!(src, Src::Explicit(_)) && o.count && !o.quiet && !o.files_only
            && !o.json && o.pre.is_none() && o.encoding.is_none() {
            opts = Opts { text: true, ..o.clone() };
            &opts
        } else {
            o
        };
        let (buf, hit) = grep::search_file(o, re, &data, name);
        if scratch.capacity() > 1 << 20 { *scratch = Vec::new(); }
        let mut first = false;
        if hit {
            if self.o.quiet {
                std::process::exit(0);
            }
            first = self.hits.fetch_add(1, Ordering::Relaxed) == 0 && matches!(src, Src::Walked(..));
        }
        if !buf.is_empty() {
            if let Some(batch) = batch.filter(|_| !first) {
                if buf.len() >= 64 * 1024 {
                    batch.flush();
                    self.emit(&buf);
                } else {
                    batch.append(&buf, false);
                }
            } else {
                self.emit(&buf);
            }
        }
    }

    fn search_chunk(&self, re: &Regex, root: &Path, docs: &[(&str, u64)]) {
        let mut path = PathBuf::new();
        let mut input = Vec::new();
        let mut output = Pending::default();
        let batch = self.o.files_only || self.o.count;
        for &(rel, size) in docs {
            path.clear();
            path.push(root);
            path.push(rel);
            self.search_buffered(re, Src::File(&path), FileSize::Indexed(size), &mut input, batch.then_some(&mut output));
        }
    }
}

pub(crate) fn has_upper(p: &str, fixed: bool) -> bool {
    if fixed {
        return p.chars().any(char::is_uppercase);
    }
    let mut esc = false;
    for c in p.chars() {
        if esc {
            esc = false;
            continue;
        }
        if c == '\\' {
            esc = true;
            continue;
        }
        if c.is_uppercase() {
            return true;
        }
    }
    false
}

fn stdin_readable() -> bool {
    if std::io::stdin().is_terminal() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        match std::fs::metadata("/dev/stdin") {
            Ok(m) => {
                let t = m.file_type();
                t.is_fifo() || t.is_file() || t.is_socket()
            }
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

pub fn run(mut args: SearchArgs) -> Result<i32> {
    if args.files {
        return list_files(&args);
    }
    let mut stdin_used = false;
    let mut parts: Vec<String> = args.regexp.clone();
    for f in &args.pattern_file {
        let text = if f.as_os_str() == "-" {
            stdin_used = true;
            std::io::read_to_string(std::io::stdin())?
        } else {
            std::fs::read_to_string(f).with_context(|| format!("can't read {}", f.display()))?
        };
        parts.extend(text.lines().map(String::from));
    }
    let explicit = !args.regexp.is_empty() || !args.pattern_file.is_empty();
    if !explicit {
        parts.push(args.pattern.clone().unwrap_or_default());
    } else if let Some(p) = args.pattern.take() {
        args.paths.insert(0, PathBuf::from(p));
    }
    if parts.is_empty() {
        return Ok(1);
    }
    let raw = parts.join("\n");
    let ci = args.ignore_case || (args.smart_case && !has_upper(&raw, args.fixed_strings));
    let flags = Flags { ci, word: args.word_regexp, pcre: args.pcre2, multiline: args.multiline };
    let re = match Regex::new(&join(&parts, args.fixed_strings), flags) {
        Ok(r) => r,
        Err(e) if !args.fixed_strings && !args.pcre2 && !e.contains("not allowed") => match Regex::new(&join(&parts, true), flags) {
            Ok(r) => {
                eprintln!("gpp: not a valid regex, searching it as plain text (-F)");
                r
            }
            Err(_) => anyhow::bail!("{e}"),
        },
        Err(e) => anyhow::bail!("{e}"),
    };
    go(&args, re, stdin_used)
}

fn join(parts: &[String], fixed: bool) -> String {
    let esc: Vec<String> = parts.iter().map(|p| if fixed { engine::escape(p) } else { p.clone() }).collect();
    if esc.len() == 1 {
        esc[0].clone()
    } else {
        esc.iter().map(|p| format!("(?:{p})")).collect::<Vec<_>>().join("|")
    }
}

fn go(args: &SearchArgs, m: Regex, stdin_used: bool) -> Result<i32> {
    let t0 = Instant::now();
    let o = opts(args)?;
    if !stdin_used && ((args.paths.is_empty() && stdin_readable())
        || (args.paths.len() == 1 && args.paths[0] == Path::new("-"))) {
        let name = (o.files_only || o.json || (args.with_filename && !args.no_filename)).then_some(&b"<stdin>"[..]);
        let result = grep::stream(&o, &m, name, std::io::stdin().lock(), std::io::stdout().lock());
        return match result {
            Ok(hit) => Ok(if hit { 0 } else { 1 }),
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(0),
            Err(e) => Err(e.into()),
        };
    }
    let query = std::cell::OnceCell::new();
    let single = args.paths.len() == 1 && args.paths[0].is_file();
    let mut out = Out {
        names: if args.no_filename { false } else { args.with_filename || !single },
        o,
        sort: args.sort.clone().filter(|s| s != "none"),
        target: PathBuf::new(),
        given: PathBuf::new(),
        hits: AtomicUsize::new(0),
        printed: AtomicBool::new(false),
    };

    let paths = if args.paths.is_empty() { vec![PathBuf::from(".")] } else { args.paths.clone() };
    for p in &paths {
        let target = crate::store::canon(p).with_context(|| format!("can't open {}", p.display()))?;
        let base = if target.is_dir() { target.as_path() } else { target.parent().unwrap_or(target.as_path()) };
        let filter = Filter::new(base, &args.glob, &args.types, &args.types_not)?;
        out.target.clone_from(&target);
        if !args.paths.is_empty() { out.given.clone_from(p); }
        search_target(args, &query, &m, &filter, &out, &target, t0)?;
    }
    Ok(code(&out))
}

fn search_root(args: &SearchArgs, target: &Path) -> Option<PathBuf> {
    if args.no_index { None } else { store::find(target) }
}

fn list_files(args: &SearchArgs) -> Result<i32> {
    let mut paths: Vec<PathBuf> = args.pattern.iter().map(PathBuf::from).collect();
    paths.extend(args.paths.iter().cloned());
    let implicit = paths.is_empty();
    if implicit {
        paths.push(PathBuf::from("."));
    }
    let mut out = Pending::default();
    let mut found = false;
    let sort = args.sort.as_deref().filter(|s| *s != "none");
    for p in &paths {
        let given = if implicit { Path::new("") } else { p };
        let target = crate::store::canon(&p).with_context(|| format!("can't open {}", p.display()))?;
        let base = if target.is_dir() { target.as_path() } else { target.parent().unwrap_or(target.as_path()) };
        let filter = Filter::new(base, &args.glob, &args.types, &args.types_not)?;
        if target.is_file() {
            if filter.allows(&target) {
                out.append(given.as_os_str().as_encoded_bytes(), true);
                found = true;
            }
        } else if let Some(root) = search_root(args, &target) {
            let st = Store::open_root(&root)?;
            if sort.is_some() {
                let mut files = indexed_candidates(&st, &Query::All, &target, true);
                files.retain(|p| filter.allows(p));
                sort_paths(&mut files, sort);
                for path in files {
                    let shown = display_path(&path, &target, given);
                    out.append(shown.as_os_str().as_encoded_bytes(), true);
                    found = true;
                }
            } else {
                let prefix = given.join("");
                let sub = target.strip_prefix(&st.cfg.root)?;
                visit_indexed_docs(&st, &Query::All, &target, true, |path, _| {
                    let rel = Path::new(path);
                    let rel = if sub.as_os_str().is_empty() { rel } else {
                        let Ok(rel) = rel.strip_prefix(sub) else { return };
                        rel
                    };
                    if !filter.allows(rel) { return; }
                    out.0.extend_from_slice(prefix.as_os_str().as_encoded_bytes());
                    out.append(rel.as_os_str().as_encoded_bytes(), true);
                    found = true;
                });
            }
        } else {
            out.flush();
            found |= list_plain(&target, given, &filter, sort);
        }
    }
    Ok(if found { 0 } else { 1 })
}

fn code(out: &Out) -> i32 {
    if out.hits.load(Ordering::Relaxed) > 0 {
        0
    } else {
        1
    }
}

fn search_target(
    args: &SearchArgs,
    query: &std::cell::OnceCell<Query>,
    m: &Regex,
    filter: &Filter,
    out: &Out,
    target: &Path,
    t0: Instant,
) -> Result<()> {
    if target.is_file() {
        out.search(m, Src::Explicit(target));
        return Ok(());
    }
    let Some(root) = search_root(args, target) else {
        let note = (!args.no_index).then(|| background_index(target));
        plain_scan(target, m, filter, out);
        if args.stats || note.is_some() && std::io::stderr().is_terminal() {
            let note = note.as_deref().unwrap_or("index disabled");
            eprintln!("gpp: {note} (this search: plain scan, {:.0} ms)", t0.elapsed().as_secs_f64() * 1000.0);
        }
        return Ok(());
    };
    let mut st = Store::open_root(&root)?;

    let mut fresh_note = String::new();
    if args.fresh {
        let d = st.reconcile()?;
        fresh_note = format!("fresh  +{} ~{} -{} in {:.1} ms\n", d.added, d.changed, d.removed, d.secs * 1000.0);
    } else if std::io::stderr().is_terminal()
        && std::env::var_os("GPP_NO_DAEMON").is_some()
        && st.age() > Duration::from_secs(60)
        && !st.daemon_running()
    {
        eprintln!("gpp: no daemon running, index is {} old. run `gpp daemon` or pass --fresh", ago(st.age()));
    }

    let odd_encoding = args.encoding.as_deref().map(|e| !matches!(e.to_ascii_lowercase().as_str(), "auto" | "utf-8" | "utf8")).unwrap_or(false);
    let include_binary = args.text || args.pre.is_some() || odd_encoding;
    let query = query.get_or_init(|| {
        if args.invert_match || args.pre.is_some() || odd_encoding { Query::All } else { plan(&m.ast) }
    });
    let mut docs = indexed_docs(&st, query, target, include_binary);
    if !filter.unrestricted() {
        docs.retain(|(rel, _)| filter.allows(&st.cfg.root.join(rel)));
    }
    let t_plan = t0.elapsed();

    if out.sort.is_some() {
        let mut full: Vec<_> = docs.iter().map(|(rel, _)| st.cfg.root.join(rel)).collect();
        sort_paths(&mut full, out.sort.as_deref());
        full.iter().for_each(|p| out.search(m, Src::File(p)));
    } else {
        if out.o.heading || out.o.before + out.o.after > 0 {
            docs.sort_unstable_by_key(|&(rel, _)| rel);
        }
        if docs.len() <= 1 || scan::threads() == 1 {
            out.search_chunk(m, &st.cfg.root, &docs);
        } else {
            let n = (docs.len() / scan::threads().saturating_mul(8)).clamp(1, 64);
            docs.par_chunks(n).for_each(|batch| out.search_chunk(m, &st.cfg.root, batch));
        }
    }

    if args.stats {
        eprintln!(
            "{fresh_note}query  {query}\nsegs   {}\ncands  {} files\nhits   {} files\nplan   {:.2} ms\ntotal  {:.2} ms\ndaemon {}",
            st.segs.len(),
            docs.len(),
            out.hits.load(Ordering::Relaxed),
            t_plan.as_secs_f64() * 1000.0,
            t0.elapsed().as_secs_f64() * 1000.0,
            if st.daemon_running() { "yes" } else { "no" }
        );
    }
    Ok(())
}

fn sort_paths(v: &mut [PathBuf], how: Option<&str>) {
    match how {
        Some("modified") => {
            let mut keyed: Vec<(std::time::SystemTime, PathBuf)> = v
                .iter()
                .map(|p| (std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), p.clone()))
                .collect();
            keyed.sort();
            for (slot, (_, p)) in v.iter_mut().zip(keyed) {
                *slot = p;
            }
        }
        _ => v.sort(),
    }
}

pub(crate) fn indexed_candidates(st: &Store, query: &Query, target: &Path, include_binary: bool) -> Vec<PathBuf> {
    indexed_docs(st, query, target, include_binary).into_iter().map(|(rel, _)| st.cfg.root.join(rel)).collect()
}

fn indexed_docs<'a>(st: &'a Store, query: &Query, target: &Path, include_binary: bool) -> Vec<(&'a str, u64)> {
    let mut docs = Vec::new();
    visit_indexed_docs(st, query, target, include_binary, |path, size| docs.push((path, size)));
    docs
}

fn visit_indexed_docs<'a>(st: &'a Store, query: &Query, target: &Path, include_binary: bool, mut visit: impl FnMut(&'a str, u64)) {
    let sub = target.strip_prefix(&st.cfg.root).unwrap_or(Path::new("")).to_string_lossy().replace('\\', "/");
    let in_sub = |p: &str| sub.is_empty() || p == sub || (p.starts_with(&sub) && p.as_bytes().get(sub.len()) == Some(&b'/'));
    let mut shadow: HashSet<&str> = HashSet::new();
    for si in (0..st.segs.len()).rev() {
        let seg = &st.segs[si];
        let mut consider = |id, live: bool| {
            let d = seg.doc(id);
            let skipped = d.flag == crate::seg::SKIPPED && (include_binary || d.size > st.cfg.max_filesize);
            if ((live && d.flag == LIVE) || skipped) && !shadow.contains(d.path) && in_sub(d.path) {
                visit(d.path, d.size);
            }
        };
        if let Some(ids) = eval(query, seg) {
            for id in ids {
                consider(id, true);
            }
            for id in seg.skipped() {
                consider(id, false);
            }
        } else {
            for id in 0..seg.ndocs as u32 {
                consider(id, true);
            }
        }
        if si > 0 {
            for id in 0..seg.ndocs as u32 {
                shadow.insert(seg.doc(id).path);
            }
        }
    }
}

pub(crate) fn walk_files(target: &Path, filter: &Filter) -> Vec<PathBuf> {
    let cfg = store::Config::new(target.to_path_buf());
    collect_paths(scan::walk_builder(&cfg, target), Some(cfg.max_filesize), Some(filter))
}

fn collect_paths(walker: ignore::WalkBuilder, max: Option<u64>, filter: Option<&Filter>) -> Vec<PathBuf> {
    let found = Mutex::new(Vec::new());
    struct Batch<'a>(&'a Mutex<Vec<PathBuf>>, Vec<PathBuf>);
    impl Drop for Batch<'_> {
        fn drop(&mut self) {
            if !self.1.is_empty() {
                self.0.lock().unwrap().append(&mut self.1);
            }
        }
    }
    walker.build_parallel().run(|| {
        let mut batch = Batch(&found, Vec::with_capacity(256));
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.file_type().map(|t| t.is_file()).unwrap_or(false)
                && filter.is_none_or(|f| f.allows(e.path()))
                && max.is_none_or(|limit| e.metadata().is_ok_and(|md| md.len() <= limit))
            {
                batch.1.push(e.into_path());
            }
            WalkState::Continue
        })
    });
    found.into_inner().unwrap()
}

fn walk_root(target: &Path) -> &Path {
    let cache = store::cache_dir();
    if !cache.is_absolute() || cache.starts_with(target) || target.starts_with(&cache) {
        return target;
    }
    let Ok(cwd) = std::env::current_dir() else { return target };
    let Ok(rel) = target.strip_prefix(cwd) else { return target };
    if rel.as_os_str().is_empty() { Path::new(".") } else { rel }
}

fn list_plain(target: &Path, given: &Path, filter: &Filter, sort: Option<&str>) -> bool {
    let cfg = store::Config::new(target.to_path_buf());
    let base = walk_root(target);
    let walker = filter.walker(&cfg, base);
    if sort.is_some_and(|s| s != "none") {
        let mut files = collect_paths(walker, None, None);
        sort_paths(&mut files, sort);
        let mut pending = Pending::default();
        for path in &files {
            let shown = display_path(path, base, given);
            pending.append(shown.as_os_str().as_encoded_bytes(), true);
        }
        return !files.is_empty();
    }
    let found = AtomicBool::new(false);
    walker.build_parallel().run(|| {
        let mut pending = Pending::default();
        let found = &found;
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.file_type().is_some_and(|t| t.is_file()) {
                let shown = display_path(e.path(), base, given);
                pending.append(shown.as_os_str().as_encoded_bytes(), true);
                if !found.load(Ordering::Relaxed) { found.store(true, Ordering::Relaxed); }
            }
            WalkState::Continue
        })
    });
    found.into_inner()
}

fn plain_scan(target: &Path, m: &Regex, filter: &Filter, out: &Out) {
    if target.is_file() {
        out.search(m, Src::Explicit(target));
        return;
    }
    let cfg = store::Config::new(target.to_path_buf());
    let max = cfg.max_filesize;
    let finder = if out.o.invert || out.o.multiline || out.o.json { None } else { m.file_filter() };
    let base = if out.o.pre.is_none() { walk_root(target) } else { target };
    let walker = filter.walker(&cfg, base);
    if out.sort.is_some() {
        let mut files = collect_paths(walker, Some(max), None);
        sort_paths(&mut files, out.sort.as_deref());
        let mut input = Vec::new();
        for path in &files {
            out.search_buffered(m, Src::Walked(path, base), FileSize::Limit(max, finder), &mut input, None);
        }
        return;
    }
    let batch = !std::io::stdout().is_terminal() && !out.o.json && !out.o.heading
        && out.o.before == 0 && out.o.after == 0;
    walker.build_parallel().run(|| {
        let mut input = Vec::new();
        let mut output = Pending::default();
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.file_type().is_some_and(|t| t.is_file()) {
                let pending = batch.then_some(&mut output);
                out.search_buffered(m, Src::Walked(e.path(), base), FileSize::Limit(max, finder), &mut input, pending);
            }
            WalkState::Continue
        })
    });
}

pub(crate) fn background_index(dir: &Path) -> String {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    if dir.parent().is_none() || home.as_deref() == Some(dir) {
        return format!("not indexing {} automatically, it's too big. run `gpp index {}` if you want it", dir.display(), dir.display());
    }
    let Ok(exe) = std::env::current_exe() else { return "couldn't find own binary to index with".into() };
    match store::claim_build(dir) {
        Ok(true) => {}
        Ok(false) => return format!("already indexing {} in the background", dir.display()),
        Err(e) => return format!("couldn't start indexing: {e}"),
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("index")
        .arg("--background")
        .arg(dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    match cmd.spawn() {
        Ok(_) => format!("indexing {} in the background, next searches will be instant", dir.display()),
        Err(e) => {
            store::clear_building(dir);
            format!("couldn't start indexing: {e}")
        }
    }
}
