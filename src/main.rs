mod daemon;
mod plan;
mod replace;
mod scan;
mod search;
mod seg;
mod store;

use clap::Parser;
use std::ffi::OsString;
use std::path::PathBuf;
use store::{Config, Store};

#[derive(Parser)]
#[command(
    name = "gpp",
    version,
    about = "grep++: grep with an index",
    after_help = "commands:\n  gpp index <dir>      build or refresh the index for a folder\n  gpp daemon [dir...]  keep indexes live while files change\n  gpp list             show indexed folders\n  gpp replace <pattern> <replacement> [path...]  rewrite matches in place"
)]
pub struct SearchArgs {
    #[arg(required_unless_present = "files")]
    pub pattern: Option<String>,
    pub paths: Vec<PathBuf>,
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
    #[arg(long, help = "list the files that would be searched, from the index when there is one")]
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
    #[arg(long)]
    pub stats: bool,
    #[arg(long, default_value = "auto", value_parser = ["auto", "always", "never"])]
    pub color: String,
}

#[derive(Parser)]
#[command(name = "gpp index", about = "build or refresh the index for a folder")]
struct IndexArgs {
    #[arg(default_value = ".")]
    dir: PathBuf,
    #[arg(long)]
    hidden: bool,
    #[arg(long)]
    no_ignore: bool,
    #[arg(long, default_value_t = 16)]
    max_filesize_mb: u64,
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
    let root = a.dir.canonicalize()?;
    let cfg = Config { root: root.clone(), hidden: a.hidden, no_ignore: a.no_ignore, max_filesize: a.max_filesize_mb << 20 };
    if !a.full {
        if let Ok(mut st) = Store::open_root(&root) {
            if st.cfg == cfg {
                let d = st.reconcile()?;
                eprintln!(
                    "refreshed {}: +{} ~{} -{} in {:.2}s ({} segs)",
                    root.display(),
                    d.added,
                    d.changed,
                    d.removed,
                    d.secs,
                    st.segs.len()
                );
                return Ok(0);
            }
        }
    }
    let (_, r) = Store::build(cfg, a.mem_mb << 20)?;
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
    Ok(0)
}

fn list_cmd() -> anyhow::Result<i32> {
    for dir in store::all() {
        match Store::open(&dir) {
            Ok(st) => println!(
                "{}\t{} files\t{} segs\tdaemon {}",
                st.cfg.root.display(),
                st.live_files(),
                st.segs.len(),
                if st.daemon_running() { "yes" } else { "no" }
            ),
            Err(e) => println!("{}\tbroken: {e:#}", dir.display()),
        }
    }
    Ok(0)
}

fn sub<T: Parser>(name: &str, args: &[OsString]) -> T {
    T::parse_from(std::iter::once(OsString::from(name)).chain(args[2..].iter().cloned()))
}

fn main() {
    let args: Vec<OsString> = std::env::args_os().collect();
    let first = args.get(1).and_then(|a| a.to_str()).unwrap_or("");
    let result = match first {
        "index" => index_cmd(sub("gpp index", &args)),
        "daemon" => daemon::run(sub::<DaemonArgs>("gpp daemon", &args).dirs),
        "list" => list_cmd(),
        "replace" => replace::run(sub("gpp replace", &args)),
        _ => search::run(SearchArgs::parse_from(args)),
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("gpp: {e:#}");
            std::process::exit(2);
        }
    }
}
