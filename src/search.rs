use crate::engine::{self, Flags, Regex};
use crate::grep::{self, Opts};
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
    Stdin,
}

pub(crate) struct Filter {
    root: PathBuf,
    globs: Override,
    types: Types,
}

impl Filter {
    pub(crate) fn new(root: &Path, globs: &[String], types: &[String], types_not: &[String]) -> Result<Filter> {
        let mut ob = OverrideBuilder::new(root);
        for g in globs {
            ob.add(g).with_context(|| format!("bad glob {g}"))?;
        }
        let mut tb = TypesBuilder::new();
        tb.add_defaults();
        for t in types {
            tb.select(t);
        }
        for t in types_not {
            tb.negate(t);
        }
        Ok(Filter { root: root.to_path_buf(), globs: ob.build()?, types: tb.build().context("bad --type")? })
    }

    pub(crate) fn allows(&self, p: &Path) -> bool {
        let rel = p.strip_prefix(&self.root).unwrap_or(p);
        !self.globs.matched(rel, false).is_ignore() && !self.types.matched(rel, false).is_ignore()
    }
}

struct Out {
    o: Opts,
    names: bool,
    sort: Option<String>,
    cwd: Option<PathBuf>,
    hits: AtomicUsize,
    printed: AtomicBool,
    lock: Mutex<()>,
}

impl Out {
    fn grouped(&self) -> bool {
        !self.o.files_only && !self.o.count && !self.o.json
    }

    fn emit(&self, buf: &[u8]) {
        let _g = self.lock.lock().unwrap();
        let mut out = std::io::stdout().lock();
        let again = self.printed.swap(true, Ordering::Relaxed);
        let r = (|| {
            if again && self.grouped() {
                if self.o.heading {
                    out.write_all(b"\n")?;
                } else if self.o.before + self.o.after > 0 {
                    out.write_all(b"--\n")?;
                }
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
        #[cfg(unix)]
        if let Src::Explicit(full) = src {
            let o = &self.o;
            if o.count && !o.quiet && !o.files_only && !o.json && o.pre.is_none() && o.encoding.is_none() {
                let fast = Opts { text: true, ..o.clone() };
                if let Some(n) = grep::count_file(&fast, re, full) {
                    let shown = match &self.cwd {
                        Some(c) => full.strip_prefix(c).unwrap_or(full),
                        None => full,
                    };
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
        let (data, shown) = match src {
            Src::Stdin => (grep::load(&self.o, None), None),
            Src::File(full) | Src::Explicit(full) => {
                let shown = match &self.cwd {
                    Some(c) => full.strip_prefix(c).unwrap_or(full),
                    None => full,
                };
                (grep::load(&self.o, Some(full)), Some(shown))
            }
        };
        let Some(data) = data else { return };
        let name: Option<&[u8]> = match shown.map(|p| p.as_os_str().as_encoded_bytes()) {
            None if self.o.files_only => Some(b"<stdin>"),
            n if self.o.files_only || self.o.json || self.names => n,
            _ => None,
        };
        let opts;
        let o = &self.o;
        let o = if matches!(src, Src::Explicit(_)) && o.count && !o.quiet && !o.files_only
            && !o.json && o.pre.is_none() && o.encoding.is_none() {
            opts = Opts { text: true, ..o.clone() };
            &opts
        } else {
            o
        };
        let (buf, hit) = grep::search(o, re, &data, name);
        if hit {
            if self.o.quiet {
                std::process::exit(0);
            }
            self.hits.fetch_add(1, Ordering::Relaxed);
        }
        if !buf.is_empty() {
            self.emit(&buf);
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
    let query = plan(&re.ast);
    let odd_encoding = args.encoding.as_deref().map(|e| !matches!(e.to_ascii_lowercase().as_str(), "auto" | "utf-8" | "utf8")).unwrap_or(false);
    let query = if args.invert_match || args.pre.is_some() || odd_encoding { Query::All } else { query };
    go(&args, query, re, stdin_used)
}

fn join(parts: &[String], fixed: bool) -> String {
    let esc: Vec<String> = parts.iter().map(|p| if fixed { engine::escape(p) } else { p.clone() }).collect();
    if esc.len() == 1 {
        esc[0].clone()
    } else {
        esc.iter().map(|p| format!("(?:{p})")).collect::<Vec<_>>().join("|")
    }
}

fn go(args: &SearchArgs, query: Query, m: Regex, stdin_used: bool) -> Result<i32> {
    let t0 = Instant::now();
    let use_stdin = args.paths.is_empty() && !stdin_used && stdin_readable();
    let single = use_stdin || args.paths.len() == 1 && args.paths[0].is_file();
    let out = Out {
        names: if args.no_filename { false } else { args.with_filename || !single },
        o: opts(args)?,
        sort: args.sort.clone().filter(|s| s != "none"),
        cwd: std::env::current_dir().ok().and_then(|c| crate::store::canon(&c).ok()),
        hits: AtomicUsize::new(0),
        printed: AtomicBool::new(false),
        lock: Mutex::new(()),
    };

    if use_stdin {
        out.search(&m, Src::Stdin);
        return Ok(code(&out));
    }

    let paths = if args.paths.is_empty() { vec![PathBuf::from(".")] } else { args.paths.clone() };
    for p in &paths {
        let target = crate::store::canon(p).with_context(|| format!("can't open {}", p.display()))?;
        let base = if target.is_dir() { target.as_path() } else { target.parent().unwrap_or(target.as_path()) };
        let filter = Filter::new(base, &args.glob, &args.types, &args.types_not)?;
        search_target(args, &query, &m, &filter, &out, &target, t0)?;
    }
    Ok(code(&out))
}

fn list_files(args: &SearchArgs) -> Result<i32> {
    let mut paths: Vec<PathBuf> = args.pattern.iter().map(PathBuf::from).collect();
    paths.extend(args.paths.iter().cloned());
    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }
    let cwd = std::env::current_dir().ok().and_then(|c| crate::store::canon(&c).ok());
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut n = 0usize;
    for p in &paths {
        let target = crate::store::canon(&p).with_context(|| format!("can't open {}", p.display()))?;
        let base = if target.is_dir() { target.as_path() } else { target.parent().unwrap_or(target.as_path()) };
        let filter = Filter::new(base, &args.glob, &args.types, &args.types_not)?;
        let files = if target.is_file() {
            vec![target.clone()]
        } else if let Some(root) = store::find(&target) {
            let st = Store::open_root(&root)?;
            all_indexed(&st, &target)
        } else {
            walk_files(&target, &filter)
        };
        for f in files.iter().filter(|f| filter.allows(f)) {
            let shown = cwd.as_ref().and_then(|c| f.strip_prefix(c).ok()).unwrap_or(f);
            let r = out.write_all(shown.as_os_str().as_encoded_bytes()).and_then(|_| out.write_all(b"\n"));
            if let Err(e) = r {
                if e.kind() == std::io::ErrorKind::BrokenPipe {
                    std::process::exit(0);
                }
                return Err(e.into());
            }
            n += 1;
        }
    }
    let _ = out.flush();
    Ok(if n > 0 { 0 } else { 1 })
}

fn all_indexed(st: &Store, target: &Path) -> Vec<PathBuf> {
    let sub = target.strip_prefix(&st.cfg.root).unwrap_or(Path::new("")).to_string_lossy().replace('\\', "/");
    let in_sub = |p: &str| sub.is_empty() || p == sub || (p.starts_with(&sub) && p.as_bytes().get(sub.len()) == Some(&b'/'));
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out = Vec::new();
    for seg in st.segs.iter().rev() {
        for id in 0..seg.ndocs as u32 {
            let d = seg.doc(id);
            if seen.insert(d.path) && d.flag != crate::seg::DELETED && in_sub(d.path) {
                out.push(st.cfg.root.join(d.path));
            }
        }
    }
    out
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
    query: &Query,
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
    let Some(root) = store::find(target) else {
        let dir = if target.is_dir() { target.to_path_buf() } else { target.parent().unwrap_or(target).to_path_buf() };
        let note = background_index(&dir);
        plain_scan(target, m, filter, out);
        if args.stats || std::io::stderr().is_terminal() {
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
    let mut full: Vec<PathBuf> = indexed_candidates(&st, query, target, include_binary).into_iter().filter(|p| filter.allows(p)).collect();
    let t_plan = t0.elapsed();

    if out.sort.is_some() {
        sort_paths(&mut full, out.sort.as_deref());
        full.iter().for_each(|p| out.search(m, Src::File(p)));
    } else {
        if out.o.heading || out.o.before + out.o.after > 0 {
            full.sort();
        }
        full.par_iter().for_each(|p| out.search(m, Src::File(p)));
    }

    if args.stats {
        eprintln!(
            "{fresh_note}query  {query}\nsegs   {}\ncands  {} files\nhits   {} files\nplan   {:.2} ms\ntotal  {:.2} ms\ndaemon {}",
            st.segs.len(),
            full.len(),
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
    let sub = target.strip_prefix(&st.cfg.root).unwrap_or(Path::new("")).to_string_lossy().replace('\\', "/");
    let in_sub = |p: &str| sub.is_empty() || p == sub || (p.starts_with(&sub) && p.as_bytes().get(sub.len()) == Some(&b'/'));
    let mut cands: Vec<PathBuf> = Vec::new();
    let mut shadow: HashSet<&str> = HashSet::new();
    for si in (0..st.segs.len()).rev() {
        let seg = &st.segs[si];
        let ids = match eval(query, seg) {
            Some(v) => v,
            None => (0..seg.ndocs as u32).collect(),
        };
        for id in ids {
            let d = seg.doc(id);
            if d.flag == LIVE && !shadow.contains(d.path) && in_sub(d.path) {
                cands.push(st.cfg.root.join(d.path));
            }
        }
        let listed = seg.postings(crate::seg::SKIP_KEY);
        let ids: Box<dyn Iterator<Item = u32>> =
            if listed.is_empty() { Box::new(0..seg.ndocs as u32) } else { Box::new(listed.into_iter()) };
        for id in ids {
            let d = seg.doc(id);
            if d.flag == crate::seg::SKIPPED
                && (include_binary || d.size > st.cfg.max_filesize)
                && !shadow.contains(d.path)
                && in_sub(d.path)
            {
                cands.push(st.cfg.root.join(d.path));
            }
        }
        if si > 0 {
            for id in 0..seg.ndocs as u32 {
                shadow.insert(seg.doc(id).path);
            }
        }
    }
    cands
}

pub(crate) fn walk_files(target: &Path, filter: &Filter) -> Vec<PathBuf> {
    let cfg = store::Config::new(target.to_path_buf());
    let max = cfg.max_filesize;
    let found = Mutex::new(Vec::new());
    struct Batch<'a>(&'a Mutex<Vec<PathBuf>>, Vec<PathBuf>);
    impl Drop for Batch<'_> {
        fn drop(&mut self) {
            if !self.1.is_empty() {
                self.0.lock().unwrap().append(&mut self.1);
            }
        }
    }
    scan::walk_builder(&cfg, target).build_parallel().run(|| {
        let mut batch = Batch(&found, Vec::with_capacity(256));
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.file_type().map(|t| t.is_file()).unwrap_or(false)
                && e.metadata().map(|md| md.len() <= max).unwrap_or(false)
                && filter.allows(e.path())
            {
                batch.1.push(e.path().to_path_buf());
            }
            WalkState::Continue
        })
    });
    found.into_inner().unwrap()
}

fn plain_scan(target: &Path, m: &Regex, filter: &Filter, out: &Out) {
    if target.is_file() {
        out.search(m, Src::Explicit(target));
        return;
    }
    if out.sort.is_some() {
        let mut files = walk_files(target, filter);
        sort_paths(&mut files, out.sort.as_deref());
        files.iter().for_each(|p| out.search(m, Src::File(p)));
        return;
    }
    let cfg = store::Config::new(target.to_path_buf());
    let max = cfg.max_filesize;
    scan::walk_builder(&cfg, target).build_parallel().run(|| {
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.file_type().map(|t| t.is_file()).unwrap_or(false)
                && e.metadata().map(|md| md.len() <= max).unwrap_or(false)
                && filter.allows(e.path())
            {
                out.search(m, Src::File(e.path()));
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
    if store::building(dir) {
        return format!("still indexing {} in the background", dir.display());
    }
    if let Err(e) = store::mark_building(dir) {
        return format!("couldn't start indexing: {e}");
    }
    let Ok(exe) = std::env::current_exe() else { return "couldn't find own binary to index with".into() };
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("index")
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
