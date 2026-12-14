use crate::plan::{eval, plan, Query};
use crate::scan;
use crate::seg::LIVE;
use crate::store::{self, Store};
use crate::SearchArgs;
use anyhow::{Context, Result};
use grep_matcher::Matcher;
use grep_printer::{ColorSpecs, JSONBuilder, StandardBuilder, SummaryBuilder, SummaryKind};
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::types::{Types, TypesBuilder};
use ignore::WalkState;
use rayon::prelude::*;
use regex_syntax::ParserBuilder;
use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use termcolor::{Ansi, NoColor, WriteColor};

fn ago(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

struct Opts {
    text: bool,
    encoding: Option<grep_searcher::Encoding>,
    pre: Option<String>,
    sort: Option<String>,
    quiet: bool,
    replace: Option<Vec<u8>>,
    color: bool,
    heading: bool,
    line_number: bool,
    files_only: bool,
    count: bool,
    json: bool,
    only_matching: bool,
    invert: bool,
    multiline: bool,
    before: usize,
    after: usize,
    max_count: Option<u64>,
}

impl Opts {
    fn new(a: &SearchArgs) -> Opts {
        let tty = std::io::stdout().is_terminal();
        let color = match a.color.as_str() {
            "always" => true,
            "never" => false,
            _ => tty,
        };
        let ctx = a.context.unwrap_or(0);
        Opts {
            text: a.text,
            encoding: a.encoding.as_deref().filter(|e| *e != "auto").and_then(|e| grep_searcher::Encoding::new(e).ok()),
            pre: a.pre.clone(),
            sort: a.sort.clone().filter(|s| s != "none"),
            quiet: a.quiet,
            replace: a.replace.as_ref().map(|r| r.as_bytes().to_vec()),
            color: color && !a.json && !a.quiet,
            heading: if a.no_heading { false } else { a.heading || tty },
            line_number: !a.no_line_number,
            files_only: a.files_with_matches,
            count: a.count,
            json: a.json,
            only_matching: a.only_matching,
            invert: a.invert_match,
            multiline: a.multiline,
            before: a.before_context.unwrap_or(ctx),
            after: a.after_context.unwrap_or(ctx),
            max_count: a.max_count,
        }
    }

    fn searcher(&self) -> Searcher {
        SearcherBuilder::new()
            .line_number(self.line_number && !self.files_only && !self.count)
            .binary_detection(if self.text { BinaryDetection::none() } else { BinaryDetection::quit(0) })
            .encoding(self.encoding.clone())
            .invert_match(self.invert)
            .multi_line(self.multiline)
            .before_context(self.before)
            .after_context(self.after)
            .max_matches(self.max_count)
            .build()
    }

    fn grouped(&self) -> bool {
        !self.files_only && !self.count && !self.json
    }
}

#[derive(Clone, Copy)]
enum Src<'a> {
    File(&'a Path),
    Stdin,
}

fn feed<M: Matcher, S: Sink>(s: &mut Searcher, m: &M, src: Src, pre: Option<&str>, sink: &mut S) {
    let _ = match (src, pre) {
        (Src::File(p), Some(cmd)) => {
            let out = std::process::Command::new(cmd).arg(p).stdin(std::process::Stdio::null()).output();
            match out {
                Ok(o) => s.search_slice(m, &o.stdout, sink),
                Err(_) => return,
            }
        }
        (Src::File(p), None) => s.search_path(m, p, sink),
        (Src::Stdin, _) => s.search_reader(m, std::io::stdin().lock(), sink),
    };
}

fn search_one<M: Matcher, W: WriteColor>(o: &Opts, w: W, m: &M, src: Src, shown: &Path) -> (W, bool) {
    let mut s = o.searcher();
    let stdin = matches!(src, Src::Stdin);
    if o.quiet {
        let mut p = SummaryBuilder::new().kind(SummaryKind::Quiet).build(w);
        let hit = {
            let mut sink = p.sink(m);
            feed(&mut s, m, src, o.pre.as_deref(), &mut sink);
            sink.has_match()
        };
        return (p.into_inner(), hit);
    }
    if o.json {
        let mut p = JSONBuilder::new().build(w);
        let hit = if stdin {
            let mut sink = p.sink(m);
            feed(&mut s, m, src, o.pre.as_deref(), &mut sink);
            sink.has_match()
        } else {
            let mut sink = p.sink_with_path(m, shown);
            feed(&mut s, m, src, o.pre.as_deref(), &mut sink);
            sink.has_match()
        };
        return (p.into_inner(), hit);
    }
    if o.files_only || o.count {
        let kind = if o.files_only { SummaryKind::PathWithMatch } else { SummaryKind::Count };
        let mut p = SummaryBuilder::new().kind(kind).color_specs(ColorSpecs::default_with_color()).build(w);
        let hit = if stdin && o.count {
            let mut sink = p.sink(m);
            feed(&mut s, m, src, o.pre.as_deref(), &mut sink);
            sink.has_match()
        } else {
            let mut sink = p.sink_with_path(m, shown);
            feed(&mut s, m, src, o.pre.as_deref(), &mut sink);
            sink.has_match()
        };
        return (p.into_inner(), hit);
    }
    let mut p = StandardBuilder::new()
        .color_specs(ColorSpecs::default_with_color())
        .heading(o.heading && !stdin)
        .path(!stdin)
        .only_matching(o.only_matching)
        .replacement(o.replace.clone())
        .build(w);
    let hit = if stdin {
        let mut sink = p.sink(m);
        feed(&mut s, m, src, o.pre.as_deref(), &mut sink);
        sink.has_match()
    } else {
        let mut sink = p.sink_with_path(m, shown);
        feed(&mut s, m, src, o.pre.as_deref(), &mut sink);
        sink.has_match()
    };
    (p.into_inner(), hit)
}

pub(crate) struct Filter {
    globs: Override,
    types: Types,
}

impl Filter {
    pub(crate) fn new(globs: &[String], types: &[String], types_not: &[String]) -> Result<Filter> {
        let cwd = std::env::current_dir()?;
        let mut ob = OverrideBuilder::new(&cwd);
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
        Ok(Filter { globs: ob.build()?, types: tb.build().context("bad --type")? })
    }

    pub(crate) fn allows(&self, p: &Path) -> bool {
        !self.globs.matched(p, false).is_ignore() && !self.types.matched(p, false).is_ignore()
    }
}

struct Out {
    o: Opts,
    cwd: Option<PathBuf>,
    hits: AtomicUsize,
    printed: AtomicBool,
    lock: Mutex<()>,
}

impl Out {
    fn emit(&self, buf: &[u8]) {
        let _g = self.lock.lock().unwrap();
        let mut out = std::io::stdout().lock();
        let again = self.printed.swap(true, Ordering::Relaxed);
        let r = (|| {
            if again && self.o.grouped() {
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

    fn search<M: Matcher>(&self, m: &M, src: Src) {
        let shown = match src {
            Src::Stdin => PathBuf::from("<stdin>"),
            Src::File(full) => match &self.cwd {
                Some(c) => full.strip_prefix(c).map(Path::to_path_buf).unwrap_or_else(|_| full.to_path_buf()),
                None => full.to_path_buf(),
            },
        };
        let (buf, hit) = if self.o.color {
            let (w, h) = search_one(&self.o, Ansi::new(Vec::new()), m, src, &shown);
            (w.into_inner(), h)
        } else {
            let (w, h) = search_one(&self.o, NoColor::new(Vec::new()), m, src, &shown);
            (w.into_inner(), h)
        };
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

pub(crate) fn has_upper(p: &str) -> bool {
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

fn join(parts: &[String], fixed: bool) -> String {
    let esc: Vec<String> = parts.iter().map(|p| if fixed { regex_syntax::escape(p) } else { p.clone() }).collect();
    if esc.len() == 1 {
        esc[0].clone()
    } else {
        esc.iter().map(|p| format!("(?:{p})")).collect::<Vec<_>>().join("|")
    }
}

pub fn run(mut args: SearchArgs) -> Result<i32> {
    if args.files {
        return list_files(&args);
    }
    let mut parts: Vec<String> = args.regexp.clone();
    for f in &args.pattern_file {
        let text = if f.as_os_str() == "-" {
            std::io::read_to_string(std::io::stdin())?
        } else {
            std::fs::read_to_string(f).with_context(|| format!("can't read {}", f.display()))?
        };
        parts.extend(text.lines().filter(|l| !l.is_empty()).map(String::from));
    }
    if parts.is_empty() {
        parts.push(args.pattern.clone().unwrap_or_default());
    } else if let Some(p) = args.pattern.take() {
        args.paths.insert(0, PathBuf::from(p));
    }
    if parts.is_empty() {
        return Ok(1);
    }
    let raw = parts.join("\n");
    let ci = args.ignore_case || (args.smart_case && !has_upper(&raw));
    let mut pattern = join(&parts, args.fixed_strings);
    let parse = |p: &str| ParserBuilder::new().case_insensitive(ci).build().parse(p);

    let query = if args.pcre2 {
        match parse(&pattern) {
            Ok(h) => plan(&h),
            Err(_) => Query::All,
        }
    } else {
        match parse(&pattern) {
            Ok(h) => plan(&h),
            Err(e) => {
                let literal = join(&parts, true);
                let Ok(h) = parse(&literal) else { return Err(e.into()) };
                eprintln!("gpp: not a valid regex, searching it as plain text (-F)");
                pattern = literal;
                plan(&h)
            }
        }
    };
    let odd_encoding = args.encoding.as_deref().map(|e| !matches!(e.to_ascii_lowercase().as_str(), "auto" | "utf-8" | "utf8")).unwrap_or(false);
    let query = if args.invert_match || args.pre.is_some() || odd_encoding { Query::All } else { query };

    if args.pcre2 {
        #[cfg(feature = "pcre2")]
        {
            let m = grep_pcre2::RegexMatcherBuilder::new()
                .caseless(ci)
                .word(args.word_regexp)
                .multi_line(true)
                .utf(true)
                .ucp(true)
                .jit_if_available(true)
                .build(&pattern)?;
            return go(&args, query, m);
        }
        #[cfg(not(feature = "pcre2"))]
        anyhow::bail!("this build has no PCRE2 support (built without the pcre2 feature)");
    }
    {
        let m = grep_regex::RegexMatcherBuilder::new()
            .case_insensitive(ci)
            .word(args.word_regexp)
            .multi_line(true)
            .build(&pattern)?;
        go(&args, query, m)
    }
}

fn go<M: Matcher + Sync>(args: &SearchArgs, query: Query, m: M) -> Result<i32> {
    let t0 = Instant::now();
    let out = Out {
        o: Opts::new(args),
        cwd: std::env::current_dir().ok().and_then(|c| crate::store::canon(&c).ok()),
        hits: AtomicUsize::new(0),
        printed: AtomicBool::new(false),
        lock: Mutex::new(()),
    };

    if args.paths.is_empty() && stdin_readable() {
        out.search(&m, Src::Stdin);
        return Ok(code(&out));
    }

    let filter = Filter::new(&args.glob, &args.types, &args.types_not)?;
    let paths = if args.paths.is_empty() { vec![PathBuf::from(".")] } else { args.paths.clone() };
    for p in &paths {
        let target = crate::store::canon(&p).with_context(|| format!("can't open {}", p.display()))?;
        search_target(args, &query, &m, &filter, &out, &target, t0)?;
    }
    Ok(code(&out))
}

fn list_files(args: &SearchArgs) -> Result<i32> {
    let filter = Filter::new(&args.glob, &args.types, &args.types_not)?;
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

fn search_target<M: Matcher + Sync>(
    args: &SearchArgs,
    query: &Query,
    m: &M,
    filter: &Filter,
    out: &Out,
    target: &Path,
    t0: Instant,
) -> Result<()> {
    if target.is_file() && store::find(target).is_none() {
        out.search(m, Src::File(target));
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

    let with_skipped = out.o.text || out.o.pre.is_some() || (matches!(query, Query::All) && args.encoding.is_some());
    let mut full: Vec<PathBuf> =
        indexed_candidates(&st, query, target, with_skipped).into_iter().filter(|p| filter.allows(p)).collect();
    let t_plan = t0.elapsed();

    if out.o.sort.is_some() {
        sort_paths(&mut full, out.o.sort.as_deref());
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

pub(crate) fn indexed_candidates(st: &Store, query: &Query, target: &Path, with_skipped: bool) -> Vec<PathBuf> {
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
        if with_skipped {
            for id in 0..seg.ndocs as u32 {
                let d = seg.doc(id);
                if d.flag == crate::seg::SKIPPED && !shadow.contains(d.path) && in_sub(d.path) {
                    cands.push(st.cfg.root.join(d.path));
                }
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
    scan::walk_builder(&cfg, target).build_parallel().run(|| {
        let found = &found;
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.file_type().map(|t| t.is_file()).unwrap_or(false)
                && e.metadata().map(|md| md.len() <= max).unwrap_or(false)
                && filter.allows(e.path())
            {
                found.lock().unwrap().push(e.path().to_path_buf());
            }
            WalkState::Continue
        })
    });
    found.into_inner().unwrap()
}

fn plain_scan<M: Matcher + Sync>(target: &Path, m: &M, filter: &Filter, out: &Out) {
    if target.is_file() {
        out.search(m, Src::File(target));
        return;
    }
    if out.o.sort.is_some() {
        let mut files = walk_files(target, filter);
        sort_paths(&mut files, out.o.sort.as_deref());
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
