#[cfg(target_os = "linux")]
mod checkpoint;
mod daemon;
mod engine;
mod grep;
mod names;
mod plan;
mod replace;
mod scan;
mod search;
mod seg;
mod store;
mod tools;
#[cfg(windows)]
mod usn;

use clap::Parser;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::PathBuf;
use store::{Config, Store};

#[derive(Parser)]
#[command(
    name = "gpp",
    version,
    about = "grep++: grep with an index",
    after_help = "commands:\n  gpp index <dir>      build or refresh the index for a folder\n  gpp daemon [dir...]  keep indexes live while files change\n  gpp list             show indexed folders\n  gpp forget [dir]     delete the index covering a folder (--all for every one)\n  gpp replace <pattern> <replacement> [path...]  rewrite matches in place\n  gpp find <words...>  find files by name (Everything-style)\n  gpp du [dir]         folder sizes without walking the disk\n  gpp fsmonitor --install  make git status use the daemon"
)]
pub struct SearchArgs {
    #[arg(required_unless_present_any = ["files", "regexp", "pattern_file"])]
    pub pattern: Option<String>,
    pub paths: Vec<PathBuf>,
    #[arg(short = 'e', long = "regexp", value_name = "PATTERN", allow_hyphen_values = true, help = "a pattern, can be given several times")]
    pub regexp: Vec<String>,
    #[arg(short = 'f', long = "file", value_name = "FILE", help = "read patterns from FILE, one per line")]
    pub pattern_file: Vec<PathBuf>,
    #[arg(short = 'a', long, help = "search binary files as if they were text")]
    pub text: bool,
    #[arg(short = 'E', long, value_name = "ENCODING", help = "e.g. utf-16le, latin1, shift_jis, auto")]
    pub encoding: Option<String>,
    #[arg(long, value_name = "COMMAND", help = "run COMMAND <file> and search its output, e.g. --pre pdftotext-wrapper")]
    pub pre: Option<String>,
    #[arg(long, value_name = "path|modified|none", help = "sort output (searches one file at a time)")]
    pub sort: Option<String>,
    #[arg(long, help = "ignore the config file")]
    pub no_config: bool,
    #[arg(short = 'i', long)]
    pub ignore_case: bool,
    #[arg(short = 'S', long, help = "case insensitive unless the pattern has an uppercase letter")]
    pub smart_case: bool,
    #[arg(short = 'F', long)]
    pub fixed_strings: bool,
    #[arg(short = 'w', long)]
    pub word_regexp: bool,
    #[arg(short = 'P', long, help = "use PCRE2 (lookarounds, backreferences)")]
    pub pcre2: bool,
    #[arg(short = 'U', long, help = "let matches span lines")]
    pub multiline: bool,
    #[arg(short = 'v', long)]
    pub invert_match: bool,
    #[arg(short = 'l', long)]
    pub files_with_matches: bool,
    #[arg(short = 'c', long)]
    pub count: bool,
    #[arg(short = 'o', long)]
    pub only_matching: bool,
    #[arg(short = 'q', long, help = "print nothing, exit 0 on the first match")]
    pub quiet: bool,
    #[arg(short = 'r', long, value_name = "TEXT", help = "show matches replaced with TEXT ($1, ${name} work), files are not changed")]
    pub replace: Option<String>,
    #[arg(long, help = "list matching paths, including binary and large files, using the index when available")]
    pub files: bool,
    #[arg(short = 'm', long, value_name = "NUM")]
    pub max_count: Option<u64>,
    #[arg(short = 'A', long, value_name = "NUM")]
    pub after_context: Option<usize>,
    #[arg(short = 'B', long, value_name = "NUM")]
    pub before_context: Option<usize>,
    #[arg(short = 'C', long, value_name = "NUM")]
    pub context: Option<usize>,
    #[arg(short = 'g', long, value_name = "GLOB", help = "only search files matching GLOB, !GLOB to exclude")]
    pub glob: Vec<String>,
    #[arg(short = 't', long = "type", value_name = "TYPE")]
    pub types: Vec<String>,
    #[arg(short = 'T', long = "type-not", value_name = "TYPE")]
    pub types_not: Vec<String>,
    #[arg(short = 'n', long, overrides_with = "no_line_number")]
    pub line_number: bool,
    #[arg(short = 'H', long, overrides_with = "no_filename", help = "always print the file name")]
    pub with_filename: bool,
    #[arg(short = 'I', long, overrides_with = "with_filename", help = "never print the file name")]
    pub no_filename: bool,
    #[arg(short = 'N', long, overrides_with = "line_number")]
    pub no_line_number: bool,
    #[arg(long, overrides_with = "no_heading")]
    pub heading: bool,
    #[arg(long, overrides_with = "heading")]
    pub no_heading: bool,
    #[arg(long)]
    pub json: bool,
    #[arg(long, help = "rescan changed files before searching")]
    pub fresh: bool,
    #[arg(long, conflicts_with = "fresh", help = "scan files directly without reading or building an index")]
    pub no_index: bool,
    #[arg(long)]
    pub stats: bool,
    #[arg(long, default_value = "auto", value_parser = ["auto", "always", "never"])]
    pub color: String,
}

#[derive(Parser)]
#[command(name = "gpp index", about = "build or refresh the index for a folder")]
struct IndexArgs {
    #[arg(long, hide = true)]
    background: bool,
    #[arg(default_value = ".")]
    dir: PathBuf,
    #[arg(long)]
    hidden: bool,
    #[arg(long)]
    no_ignore: bool,
    #[arg(long, default_value_t = 256)]
    max_filesize_mb: u64,
    #[arg(long, conflicts_with = "legacy", help = "use the compact index format (default)")]
    compact: bool,
    #[arg(long, help = "write an index readable by 1.1.0")]
    legacy: bool,
    #[arg(long, conflicts_with_all = ["full", "hidden", "no_ignore", "background"], help = "rewrite existing content and filename caches without scanning files")]
    repack: bool,
    #[arg(long, help = "rebuild from scratch")]
    full: bool,
    #[arg(long, default_value_t = store::DEFAULT_MEM_MB, help = "RAM budget while indexing, in MB")]
    mem_mb: usize,
}

#[derive(Parser)]
#[command(name = "gpp daemon", about = "watch indexed folders and keep their indexes live")]
struct DaemonArgs {
    dirs: Vec<PathBuf>,
}

fn index_cmd(a: IndexArgs) -> anyhow::Result<i32> {
    if a.background {
        scan::background_priority();
    } else {
        scan::configure_pool();
    }
    let mut root = if a.repack && a.dir.is_absolute()
        && (store::store_dir(&a.dir).join("MANIFEST").is_file() || names::names_dir(&a.dir).join("base").is_file())
    {
        a.dir.clone()
    } else {
        crate::store::canon(&a.dir)?
    };
    let compact = a.compact || (!a.legacy && !store::legacy_cache());
    if a.repack {
        let content = store::store_dir(&root).join("MANIFEST").is_file();
        let filenames = names::names_dir(&root).join("base").is_file();
        if !content && !filenames { anyhow::bail!("no cache rooted at {}", root.display()); }
        let _names_lock = if filenames {
            Some(names::Logger::lock(&root)?.ok_or_else(|| anyhow::anyhow!("filename cache in use by the daemon"))?)
        } else { None };
        if content {
            let mut st = Store::open_root(&root)?;
            let _lock = st.daemon_lock().ok_or_else(|| anyhow::anyhow!("content cache in use by the daemon"))?;
            st.repack(compact)?;
        }
        if filenames { names::Names::open(&root)?.repack(compact)?; }
        eprintln!("repacked {}", root.display());
        return Ok(0);
    }
    if let Some(anc) = store::ancestor(&root) {
        eprintln!(
            "{} is inside the index for {}, refreshing that one\n(`gpp forget {}` first if you want {} indexed on its own)",
            root.display(),
            anc.display(),
            anc.display(),
            root.display()
        );
        root = anc;
        let st = Store::open_root(&root)?;
        let mut st = st;
        let d = st.reconcile()?;
        eprintln!("refreshed {}: +{} ~{} -{} in {:.2}s via {}", root.display(), d.added, d.changed, d.removed, d.secs, d.via);
        return Ok(0);
    }
    let cfg = Config { root: root.clone(), compact, hidden: a.hidden, no_ignore: a.no_ignore, max_filesize: a.max_filesize_mb << 20 };
    if !a.full {
        if let Ok(mut st) = Store::open_root(&root) {
            let mut stored = st.cfg.clone();
            stored.compact = cfg.compact;
            if stored == cfg {
                let started = std::time::Instant::now();
                let d = st.reconcile()?;
                if st.cfg.compact != compact && (a.compact || a.legacy || store::legacy_cache()) {
                    st.repack(compact)?;
                }
                eprintln!(
                    "refreshed {}: +{} ~{} -{} in {:.2}s via {} ({} segs)",
                    root.display(),
                    d.added,
                    d.changed,
                    d.removed,
                    started.elapsed().as_secs_f64(),
                    d.via,
                    st.segs.len()
                );
                return Ok(0);
            }
        }
    }
    let (_, r) = Store::build(cfg, a.mem_mb << 20)?;
    let nested = store::drop_nested(&root);
    eprintln!(
        "indexed {} files ({:.1} MB) in {:.2}s ({} parts), skipped {} binary/large\nindex {:.1} MB ({:.0}% of text), {} trigrams, {} postings\nrun `gpp daemon` to keep it live",
        r.files,
        r.bytes as f64 / 1048576.0,
        r.secs,
        r.parts,
        r.skipped,
        r.write.bytes as f64 / 1048576.0,
        r.write.bytes as f64 * 100.0 / r.bytes.max(1) as f64,
        r.write.trigrams,
        r.write.postings
    );
    for n in nested {
        eprintln!("removed nested index {}, it's covered by this one now", n.display());
    }
    Ok(0)
}

fn list_cmd() -> anyhow::Result<i32> {
    for r in names::all_roots() {
        if let Ok(n) = names::Names::open(&r) {
            println!(
                "{}\t{} names\t{:.0} MB\tnames index\tdaemon {}",
                r.display(),
                n.len(),
                store::dir_size(&names::names_dir(&r)) as f64 / 1048576.0,
                if names::daemon_watching(&r) { "yes" } else { "no" }
            );
        }
    }
    let roots = store::roots();
    for dir in store::all() {
        match Store::open(&dir) {
            Ok(st) => {
                let outer = roots.iter().find(|(r, _)| r != &st.cfg.root && st.cfg.root.starts_with(r)).map(|(r, _)| r.clone());
                println!(
                    "{}\t{} files\t{:.0} MB\t{} segs\tdaemon {}{}",
                    st.cfg.root.display(),
                    st.live_files(),
                    store::dir_size(&dir) as f64 / 1048576.0,
                    st.segs.len(),
                    if st.daemon_running() { "yes" } else { "no" },
                    match &outer {
                        Some(o) => format!("\tduplicate, already inside {} (gpp forget it)", o.display()),
                        None => String::new(),
                    }
                )
            }
            Err(e) => println!("{}\tbroken: {e:#}", dir.display()),
        }
    }
    Ok(0)
}

#[derive(Parser)]
#[command(name = "gpp forget", about = "delete the index that covers a folder")]
struct ForgetArgs {
    #[arg(default_value = ".")]
    dir: PathBuf,
    #[arg(long, help = "delete every index")]
    all: bool,
}

fn forget_cmd(a: ForgetArgs) -> anyhow::Result<i32> {
    let targets: Vec<PathBuf> = if a.all {
        store::roots().into_iter().map(|(r, _)| r).collect()
    } else {
        let dir = crate::store::canon(&a.dir)?;
        match store::find(&dir) {
            Some(r) => vec![r],
            None => {
                eprintln!("no index covers {}", dir.display());
                return Ok(1);
            }
        }
    };
    let mut code = 0;
    for r in targets {
        match store::forget(&r) {
            Ok(size) => eprintln!("forgot {} ({:.0} MB freed)", r.display(), size as f64 / 1048576.0),
            Err(e) => {
                eprintln!("gpp: {e:#}");
                code = 2;
            }
        }
    }
    Ok(code)
}

fn with_config(args: Vec<OsString>) -> Vec<OsString> {
    if args.iter().any(|a| a == "--no-config") {
        return args;
    }
    let path = std::env::var_os("GPP_CONFIG_PATH").map(PathBuf::from).or_else(|| {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("gpp").join("config"))
    });
    let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else { return args };
    let extra = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(OsString::from);
    let mut out = vec![args[0].clone()];
    out.extend(extra);
    out.extend(args.into_iter().skip(1));
    out
}

fn sub<T: Parser>(name: &str, args: &[OsString]) -> T {
    T::parse_from(std::iter::once(OsString::from(name)).chain(args[2..].iter().cloned()))
}

fn start_daemon() {
    if store::ensure_daemon() && std::io::stderr().is_terminal() {
        eprintln!("gpp: started the background daemon so indexes stay live (GPP_NO_DAEMON=1 to stop that)");
    }
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    let first = args.get(1).and_then(|a| a.to_str()).unwrap_or("");
    let repacking = first == "index" && args.iter().any(|arg| arg == "--repack");
    if !repacking && matches!(first, "index" | "replace" | "find" | "du") {
        start_daemon();
    }
    if !matches!(first, "daemon" | "index" | "--help" | "-h" | "--version" | "-V" | "") {
        scan::configure_pool();
    }
    let result = match first {
        "index" => index_cmd(sub("gpp index", &args)),
        "daemon" => daemon::run(sub::<DaemonArgs>("gpp daemon", &args).dirs),
        "list" => list_cmd(),
        "forget" => forget_cmd(sub("gpp forget", &args)),
        "replace" => replace::run(sub("gpp replace", &args)),
        "find" => tools::find(sub("gpp find", &args)),
        "du" => tools::du(sub("gpp du", &args)),
        "fsmonitor" => tools::fsmonitor(sub("gpp fsmonitor", &args)),
        _ => {
            let args = SearchArgs::parse_from(with_config(args));
            if !args.no_index { start_daemon(); }
            search::run(args)
        }
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("gpp: {e:#}");
            std::process::exit(2);
        }
    }
}
