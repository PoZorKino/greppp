use crate::plan::{eval, plan};
use crate::seg::LIVE;
use crate::scan;
use crate::store::{self, Store};
use crate::SearchArgs;
use anyhow::{Context, Result};
use grep_printer::{ColorSpecs, StandardBuilder, SummaryBuilder, SummaryKind};
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{BinaryDetection, SearcherBuilder};
use ignore::WalkState;
use rayon::prelude::*;
use regex_syntax::ParserBuilder;
use std::collections::HashSet;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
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

struct Out {
    color: bool,
    files_only: bool,
    cwd: Option<PathBuf>,
    hits: AtomicUsize,
}

impl Out {
    fn new(args: &SearchArgs) -> Out {
        let color = match args.color.as_str() {
            "always" => true,
            "never" => false,
            _ => std::io::stdout().is_terminal(),
        };
        let cwd = std::env::current_dir().ok().and_then(|c| c.canonicalize().ok());
        Out { color, files_only: args.files_with_matches, cwd, hits: AtomicUsize::new(0) }
    }

    fn file(&self, m: &RegexMatcher, full: &Path) {
        let shown = match &self.cwd {
            Some(c) => full.strip_prefix(c).unwrap_or(full),
            None => full,
        };
        let (buf, hit) = if self.color {
            let (w, h) = search_one(Ansi::new(Vec::new()), m, full, shown, self.files_only);
            (w.into_inner(), h)
        } else {
            let (w, h) = search_one(NoColor::new(Vec::new()), m, full, shown, self.files_only);
            (w.into_inner(), h)
        };
        if hit {
            self.hits.fetch_add(1, Ordering::Relaxed);
            if let Err(e) = std::io::stdout().lock().write_all(&buf) {
                if e.kind() == std::io::ErrorKind::BrokenPipe {
                    std::process::exit(0);
                }
            }
        }
    }

    fn code(&self) -> i32 {
        if self.hits.load(Ordering::Relaxed) > 0 { 0 } else { 1 }
    }
}

pub fn run(args: SearchArgs) -> Result<i32> {
    let t0 = Instant::now();
    let target = args.path.clone().unwrap_or_else(|| PathBuf::from("."));
    let target = target.canonicalize().with_context(|| format!("can't open {}", target.display()))?;

    let parse = |p: &str| ParserBuilder::new().case_insensitive(args.ignore_case).build().parse(p);
    let mut pattern = if args.fixed_strings { regex_syntax::escape(&args.pattern) } else { args.pattern.clone() };
    let hir = match parse(&pattern) {
        Ok(h) => h,
        Err(e) => {
            let literal = regex_syntax::escape(&args.pattern);
            let Ok(h) = parse(&literal) else { return Err(e.into()) };
            eprintln!("gpp: not a valid regex, searching it as plain text (-F)");
            pattern = literal;
            h
        }
    };
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(args.ignore_case)
        .word(args.word_regexp)
        .build(&pattern)?;
    let out = Out::new(&args);

    let Some(root) = store::find(&target) else {
        let dir = if target.is_dir() { target.clone() } else { target.parent().unwrap_or(&target).to_path_buf() };
        let note = background_index(&dir);
        plain_scan(&target, &matcher, &out);
        if args.stats || std::io::stderr().is_terminal() {
            eprintln!("gpp: {note} (this search: plain scan, {:.0} ms)", t0.elapsed().as_secs_f64() * 1000.0);
        }
        return Ok(out.code());
    };
    let mut st = Store::open_root(&root)?;

    let mut fresh_note = String::new();
    if args.fresh {
        let d = st.reconcile()?;
        fresh_note = format!("fresh  +{} ~{} -{} in {:.1} ms\n", d.added, d.changed, d.removed, d.secs * 1000.0);
    } else if std::io::stderr().is_terminal() && st.age() > Duration::from_secs(60) && !st.daemon_running() {
        eprintln!(
            "gpp: no daemon running, index is {} old. run `gpp daemon` or pass --fresh",
            ago(st.age())
        );
    }

    let query = plan(&hir);
    let sub = target.strip_prefix(&st.cfg.root).unwrap_or(Path::new("")).to_string_lossy().replace('\\', "/");
    let in_sub = |p: &str| sub.is_empty() || p == sub || (p.starts_with(&sub) && p.as_bytes().get(sub.len()) == Some(&b'/'));

    let mut cands: Vec<&str> = Vec::new();
    let mut shadow: HashSet<&str> = HashSet::new();
    for si in (0..st.segs.len()).rev() {
        let seg = &st.segs[si];
        let ids = match eval(&query, seg) {
            Some(v) => v,
            None => (0..seg.ndocs as u32).collect(),
        };
        for id in ids {
            let d = seg.doc(id);
            if d.flag == LIVE && !shadow.contains(d.path) && in_sub(d.path) {
                cands.push(d.path);
            }
        }
        if si > 0 {
            for id in 0..seg.ndocs as u32 {
                shadow.insert(seg.doc(id).path);
            }
        }
    }
    let t_plan = t0.elapsed();

    let root = &st.cfg.root;
    cands.par_iter().for_each(|rel| out.file(&matcher, &root.join(rel)));

    if args.stats {
        eprintln!(
            "{fresh_note}query  {query}\nsegs   {}\ncands  {} files\nhits   {} files\nplan   {:.2} ms\ntotal  {:.2} ms\ndaemon {}",
            st.segs.len(),
            cands.len(),
            out.hits.load(Ordering::Relaxed),
            t_plan.as_secs_f64() * 1000.0,
            t0.elapsed().as_secs_f64() * 1000.0,
            if st.daemon_running() { "yes" } else { "no" }
        );
    }
    Ok(out.code())
}

fn plain_scan(target: &Path, m: &RegexMatcher, out: &Out) {
    let cfg = store::Config::new(target.to_path_buf());
    if target.is_file() {
        out.file(m, target);
        return;
    }
    let max = cfg.max_filesize;
    scan::walk_builder(&cfg, target).build_parallel().run(|| {
        Box::new(move |e| {
            let Ok(e) = e else { return WalkState::Continue };
            if e.file_type().map(|t| t.is_file()).unwrap_or(false)
                && e.metadata().map(|md| md.len() <= max).unwrap_or(false)
            {
                out.file(m, e.path());
            }
            WalkState::Continue
        })
    });
}

fn background_index(dir: &Path) -> String {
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

fn search_one<W: WriteColor>(w: W, m: &RegexMatcher, full: &Path, shown: &Path, files_only: bool) -> (W, bool) {
    let mut searcher = SearcherBuilder::new()
        .line_number(!files_only)
        .binary_detection(BinaryDetection::quit(0))
        .build();
    if files_only {
        let mut p = SummaryBuilder::new().kind(SummaryKind::PathWithMatch).build(w);
        let hit = {
            let mut sink = p.sink_with_path(m, shown);
            let _ = searcher.search_path(m, full, &mut sink);
            sink.has_match()
        };
        (p.into_inner(), hit)
    } else {
        let mut p = StandardBuilder::new()
            .color_specs(ColorSpecs::default_with_color())
            .heading(false)
            .path(true)
            .build(w);
        let hit = {
            let mut sink = p.sink_with_path(m, shown);
            let _ = searcher.search_path(m, full, &mut sink);
            sink.has_match()
        };
        (p.into_inner(), hit)
    }
}
