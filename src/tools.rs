use crate::names::{self, DIR, LINK, RelPath};
use anyhow::{bail, Context, Result};
use clap::Parser;
use std::collections::HashMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn human(n: u64) -> String {
    const U: [&str; 6] = ["B", "K", "M", "G", "T", "P"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n}B")
    } else if v < 10.0 {
        format!("{v:.1}{}", U[i])
    } else {
        format!("{v:.0}{}", U[i])
    }
}

fn parse_size(s: &str) -> Result<(i8, u64)> {
    let (sign, rest) = match s.as_bytes().first() {
        Some(b'+') => (1, &s[1..]),
        Some(b'-') => (-1, &s[1..]),
        _ => (1, s),
    };
    let rest = rest.trim().to_ascii_lowercase();
    let (num, mul) = match rest.trim_end_matches('b').chars().last() {
        Some('k') => (&rest[..rest.trim_end_matches('b').len() - 1], 1u64 << 10),
        Some('m') => (&rest[..rest.trim_end_matches('b').len() - 1], 1 << 20),
        Some('g') => (&rest[..rest.trim_end_matches('b').len() - 1], 1 << 30),
        Some('t') => (&rest[..rest.trim_end_matches('b').len() - 1], 1 << 40),
        _ => (rest.trim_end_matches('b'), 1),
    };
    let v: f64 = num.parse().with_context(|| format!("bad size {s}, use like +10M or -500k"))?;
    Ok((sign, (v * mul as f64) as u64))
}

fn parse_age(s: &str) -> Result<u64> {
    let s = s.trim().to_ascii_lowercase();
    let (num, mul) = match s.chars().last() {
        Some('s') => (&s[..s.len() - 1], 1),
        Some('m') => (&s[..s.len() - 1], 60),
        Some('h') => (&s[..s.len() - 1], 3600),
        Some('d') => (&s[..s.len() - 1], 86400),
        Some('w') => (&s[..s.len() - 1], 7 * 86400),
        Some('y') => (&s[..s.len() - 1], 365 * 86400),
        _ => (s.as_str(), 86400),
    };
    let v: f64 = num.parse().with_context(|| format!("bad age {s}, use like 2h, 3d, 1w"))?;
    Ok((v * mul as f64) as u64)
}

fn date(secs: i64) -> String {
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", rem / 3600, rem % 3600 / 60)
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn prefix_of(root: &Path, target: &Path) -> Vec<u8> {
    let rel = target.strip_prefix(root).unwrap_or(Path::new("")).to_string_lossy().replace('\\', "/");
    rel.into_bytes()
}

fn under(path: &[u8], prefix: &[u8]) -> bool {
    prefix.is_empty() || (path.len() > prefix.len() && path.starts_with(prefix) && path[prefix.len()] == b'/')
}

#[derive(Parser)]
#[command(
    name = "gpp find",
    about = "find files by name, from a names index the daemon keeps live",
    after_help = "words are ANDed and matched against the file name, lowercase words match any case.\nexamples:\n  gpp find main rs\n  gpp find -E -x mp4 --size +1G\n  gpp find -t d node_modules\n  gpp find --changed 2h -s time"
)]
pub struct FindArgs {
    pub words: Vec<String>,
    #[arg(long = "in", value_name = "DIR", help = "search under DIR instead of the current folder")]
    pub dir: Option<PathBuf>,
    #[arg(short = 'E', long, help = "search the whole names index, not just under the current folder")]
    pub everywhere: bool,
    #[arg(short = 'p', long, help = "match words against the whole path, not just the name")]
    pub full_path: bool,
    #[arg(long, help = "words are regexes")]
    pub regex: bool,
    #[arg(short = 'g', long, value_name = "GLOB")]
    pub glob: Vec<String>,
    #[arg(short = 't', long = "type", value_name = "f|d|l")]
    pub kind: Option<String>,
    #[arg(short = 'x', long = "ext", value_name = "EXT", value_delimiter = ',')]
    pub ext: Vec<String>,
    #[arg(long, value_name = "+10M|-1k", allow_hyphen_values = true)]
    pub size: Option<String>,
    #[arg(long, value_name = "2h|3d")]
    pub changed: Option<String>,
    #[arg(short = 's', long, value_name = "path|name|size|time")]
    pub sort: Option<String>,
    #[arg(short = 'r', long)]
    pub reverse: bool,
    #[arg(short = 'n', long, value_name = "NUM")]
    pub max: Option<usize>,
    #[arg(short = 'l', long, help = "show size and date")]
    pub long: bool,
    #[arg(short = 'c', long)]
    pub count: bool,
    #[arg(short = 'a', long, help = "print absolute paths")]
    pub absolute: bool,
    #[arg(long, help = "rescan before searching")]
    pub fresh: bool,
    #[arg(long)]
    pub stats: bool,
    #[arg(long, default_value = "auto", value_parser = ["auto", "always", "never"])]
    pub color: String,
}

enum Word {
    Lit { finder: memchr::memmem::Finder<'static>, path: bool },
    Folded { needle: Vec<u8>, path: bool },
    Re { re: crate::engine::Regex, path: bool },
}

#[derive(Clone, Copy)]
enum Scope {
    Name,
    Full,
    All,
    Prefix(usize),
    Skip,
}

impl Word {
    fn matches(&self, hay: &[u8]) -> bool {
        match self {
            Word::Lit { finder, .. } => finder.find(hay).is_some(),
            Word::Folded { needle, .. } => crate::engine::folded_find(needle, hay, 0).is_some(),
            Word::Re { re, .. } => re.is_match(hay),
        }
    }

    fn needle(&self) -> &[u8] {
        match self {
            Word::Lit { finder, .. } => finder.needle(),
            Word::Folded { needle, .. } => needle,
            Word::Re { .. } => unreachable!(),
        }
    }

    fn equal(&self, x: &[u8], y: &[u8]) -> bool {
        if matches!(self, Word::Folded { .. }) { x.eq_ignore_ascii_case(y) } else { x == y }
    }

    fn in_dir(&self, dir: &[u8]) -> Scope {
        match self {
            Word::Re { path: true, .. } => return Scope::Full,
            Word::Lit { path: true, .. } | Word::Folded { path: true, .. } => {}
            _ => return Scope::Name,
        }
        if self.matches(dir) { return Scope::All; }
        let needle = self.needle();
        let Some(i) = memchr::memrchr(b'/', needle) else { return Scope::Name };
        let len = i + 1;
        if dir.len() >= len && self.equal(&dir[dir.len() - len..], &needle[..len]) {
            Scope::Prefix(len)
        } else {
            Scope::Skip
        }
    }
}

fn keep_best<T>(v: &mut Vec<T>, max: usize, order: impl Fn(&T, &T) -> std::cmp::Ordering) {
    if max < v.len() {
        v.select_nth_unstable_by(max, order);
        v.truncate(max);
    }
}

pub fn find(a: FindArgs) -> Result<i32> {
    let t0 = Instant::now();
    let target = crate::store::canon(&a.dir.clone().unwrap_or_else(|| PathBuf::from(".")))?;
    let n = names::ensure(&target, a.fresh, a.everywhere)?;
    let prefix = if a.everywhere { Vec::new() } else { prefix_of(n.root(), &target) };
    let t_open = t0.elapsed();

    let mut words = Vec::new();
    for w in &a.words {
        let path = a.full_path || w.contains('/');
        if a.regex {
            let fold = !w.chars().any(|c| c.is_uppercase());
            let re = crate::engine::Regex::new(w, crate::engine::Flags { ci: fold, ..Default::default() }).map_err(|e| anyhow::anyhow!("{e}"))?;
            words.push(Word::Re { re, path });
        } else {
            if w.is_empty() { continue; }
            if !w.chars().any(|c| c.is_uppercase()) && w.bytes().any(|b| b.is_ascii_alphabetic()) {
                words.push(Word::Folded { needle: w.as_bytes().to_vec(), path });
            } else {
                let finder = memchr::memmem::Finder::new(w.as_bytes()).into_owned();
                words.push(Word::Lit { finder, path });
            }
        }
    }
    let globs = if a.glob.is_empty() {
        None
    } else {
        let mut b = globset::GlobSetBuilder::new();
        for g in &a.glob {
            b.add(globset::GlobBuilder::new(g).literal_separator(false).build()?);
        }
        Some(b.build()?)
    };
    let kind = match a.kind.as_deref() {
        None => None,
        Some("f" | "file") => Some(names::FILE),
        Some("d" | "dir") => Some(DIR),
        Some("l" | "link") => Some(LINK),
        Some(k) => bail!("bad --type {k}, use f, d or l"),
    };
    let exts: Vec<Vec<u8>> = a.ext.iter().map(|e| e.trim_start_matches('.').to_ascii_lowercase().into_bytes()).collect();
    let size = a.size.as_deref().map(parse_size).transpose()?;
    let since = a.changed.as_deref().map(parse_age).transpose()?.map(|s| now() - s as i64);

    type Hit<'a> = (u8, u64, i64, RelPath<'a>);
    let compare: fn(&Hit, &Hit) -> std::cmp::Ordering = match a.sort.as_deref().unwrap_or("path") {
        "path" => |x, y| x.3.cmp(&y.3),
        "name" => |x, y| x.3.name.cmp(y.3.name).then_with(|| x.3.cmp(&y.3)),
        "size" => |x, y| y.1.cmp(&x.1).then_with(|| x.3.cmp(&y.3)),
        "time" | "mtime" | "date" => |x, y| y.2.cmp(&x.2).then_with(|| x.3.cmp(&y.3)),
        s => bail!("bad --sort {s}, use path, name, size or time"),
    };
    let order = |x: &Hit, y: &Hit| if a.reverse { compare(y, x) } else { compare(x, y) };
    let limit = a.max.unwrap_or(usize::MAX);
    let trim_at = limit.saturating_mul(2).max(1024);
    let all = a.count && prefix.is_empty() && kind.is_none() && size.is_none() && since.is_none()
        && words.is_empty() && exts.is_empty() && globs.is_none();
    let path_words = words.iter().any(|w| matches!(w, Word::Lit { path: true, .. } | Word::Folded { path: true, .. }));
    let needs_path = globs.is_some() || words.iter().any(|w| matches!(w, Word::Re { path: true, .. }));
    #[derive(Default)]
    struct Batch<'a> {
        count: usize,
        hits: Vec<Hit<'a>>,
        scratch: Vec<u8>,
        dir: Option<&'a [u8]>,
        scopes: Vec<Scope>,
        cutoff: Option<Hit<'a>>,
    }
    let parts = if let Some(count) = n.unfiltered_count().filter(|_| all) {
        vec![Batch { count, ..Batch::default() }]
    } else {
        n.fold::<Batch>(|part, e| {
            if !under(e.path.dir, &prefix) {
                return;
            }
            if let Some(k) = kind {
                if e.kind != k {
                    return;
                }
            }
            if let Some((sign, lim)) = size {
                if (sign > 0 && e.size < lim) || (sign < 0 && e.size > lim) || e.kind == DIR {
                    return;
                }
            }
            if let Some(t) = since {
                if e.mtime < t {
                    return;
                }
            }
            let name = e.path.name;
            if !exts.is_empty() {
                let Some(dot) = memchr::memrchr(b'.', name) else { return };
                let ext = &name[dot + 1..];
                if !exts.iter().any(|x| x.eq_ignore_ascii_case(ext)) {
                    return;
                }
            }
            if needs_path { e.path.copy_to(&mut part.scratch); }
            let full = part.scratch.as_slice();
            if let Some(g) = &globs {
                let s = String::from_utf8_lossy(name);
                if !g.is_match(s.as_ref()) && !g.is_match(String::from_utf8_lossy(full).as_ref()) {
                    return;
                }
            }
            if path_words && part.dir.is_none_or(|dir| !std::ptr::eq(dir, e.path.dir)) {
                part.dir = Some(e.path.dir);
                part.scopes.clear();
                part.scopes.extend(words.iter().map(|w| w.in_dir(e.path.dir)));
            }
            for (i, word) in words.iter().enumerate() {
                let ok = if path_words {
                    match part.scopes[i] {
                        Scope::All => true,
                        Scope::Skip => false,
                        Scope::Name => word.matches(name),
                        Scope::Full => word.matches(full),
                        Scope::Prefix(at) => {
                            let suffix = &word.needle()[at..];
                            name.len() >= suffix.len() && word.equal(&name[..suffix.len()], suffix)
                        }
                    }
                } else if matches!(word, Word::Re { path: true, .. }) {
                    word.matches(full)
                } else {
                    word.matches(name)
                };
                if !ok { return; }
            }
            part.count += 1;
            if !a.count && limit != 0 {
                let hit = (e.kind, e.size, e.mtime, e.path);
                if part.cutoff.is_some_and(|worst| !order(&hit, &worst).is_lt()) { return; }
                part.hits.push(hit);
                if part.hits.len() >= trim_at {
                    keep_best(&mut part.hits, limit, order);
                    part.cutoff = part.hits.iter().copied().max_by(order);
                }
            }
        })?
    };
    let total: usize = parts.iter().map(|p| p.count).sum();
    let mut hits: Vec<Hit> = parts.into_iter().flat_map(|mut p| {
        keep_best(&mut p.hits, limit, order);
        p.hits
    }).collect();
    let t_scan = t0.elapsed();

    keep_best(&mut hits, limit, order);
    hits.sort_unstable_by(order);

    if a.count {
        println!("{total}");
    } else {
        let color = match a.color.as_str() {
            "always" => true,
            "never" => false,
            _ => std::io::stdout().is_terminal(),
        };
        let cwd = std::env::current_dir().ok().and_then(|c| crate::store::canon(&c).ok());
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        let mut path = Vec::new();
        for (k, sz, mt, p) in &hits {
            p.copy_to(&mut path);
            let full = n.root().join(String::from_utf8_lossy(&path).as_ref());
            let shown = if a.absolute {
                full.display().to_string()
            } else {
                cwd.as_ref().and_then(|c| full.strip_prefix(c).ok()).unwrap_or(&full).display().to_string()
            };
            let slash = if *k == DIR { "/" } else { "" };
            let r = if a.long {
                let s = if *k == DIR { "-".to_string() } else { human(*sz) };
                writeln!(out, "{s:>7}  {}  {}{}{shown}{slash}{}", date(*mt), "", if color && *k == DIR { "\x1b[34m" } else { "" }, if color && *k == DIR { "\x1b[0m" } else { "" })
            } else if color && *k == DIR {
                writeln!(out, "\x1b[34m{shown}{slash}\x1b[0m")
            } else {
                writeln!(out, "{shown}{slash}")
            };
            if let Err(e) = r {
                if e.kind() == std::io::ErrorKind::BrokenPipe {
                    return Ok(0);
                }
                return Err(e.into());
            }
        }
        let _ = out.flush();
    }
    if a.stats {
        eprintln!(
            "entries {}\nhits    {}\nopen    {:.1} ms\nscan    {:.1} ms\ntotal   {:.1} ms\ndaemon  {}",
            n.len(),
            total,
            t_open.as_secs_f64() * 1000.0,
            (t_scan - t_open).as_secs_f64() * 1000.0,
            t0.elapsed().as_secs_f64() * 1000.0,
            if names::daemon_watching(n.root()) { "yes" } else { "no" }
        );
    }
    Ok(if total > 0 { 0 } else { 1 })
}

#[derive(Parser)]
#[command(name = "gpp du", about = "folder sizes from the names index, no disk walk")]
pub struct DuArgs {
    pub dir: Option<PathBuf>,
    #[arg(short = 'd', long, default_value_t = 1, help = "how many levels to show")]
    pub depth: usize,
    #[arg(long, help = "sum file sizes instead of disk usage")]
    pub apparent: bool,
    #[arg(short = 'n', long, value_name = "NUM", help = "show only the biggest NUM")]
    pub max: Option<usize>,
    #[arg(short = 'b', long, help = "print bytes")]
    pub bytes: bool,
    #[arg(long, help = "rescan before counting")]
    pub fresh: bool,
    #[arg(long)]
    pub stats: bool,
}

pub fn du(a: DuArgs) -> Result<i32> {
    let t0 = Instant::now();
    let target = crate::store::canon(&a.dir.clone().unwrap_or_else(|| PathBuf::from(".")))?;
    if !target.is_dir() {
        bail!("{} is not a directory", target.display());
    }
    let n = names::ensure(&target, a.fresh, false)?;
    let prefix = prefix_of(n.root(), &target);
    let depth = a.depth.max(1);
    let apparent = a.apparent;
    let skip = if prefix.is_empty() { 0 } else { prefix.len() + 1 };

    let links: Mutex<std::collections::HashSet<u64>> = Mutex::new(std::collections::HashSet::new());
    #[derive(Default)]
    struct Totals<'a> {
        groups: HashMap<RelPath<'a>, (u64, bool)>,
        bytes: u64,
        count: u64,
        last: Option<(RelPath<'a>, u64, bool)>,
    }
    impl<'a> Totals<'a> {
        fn flush(&mut self) {
            if let Some((k, v, d)) = self.last.take() {
                let slot = self.groups.entry(k).or_default();
                slot.0 += v;
                slot.1 |= d;
            }
        }
    }
    let parts = n.fold::<Totals>(|g, e| {
        let in_target = under(e.path.dir, &prefix);
        let is_target = !prefix.is_empty() && e.path.equals(&prefix);
        if !in_target && !is_target {
            return;
        }
        if e.ino != 0 && !links.lock().unwrap().insert(e.ino) {
            return;
        }
        let v = if apparent { if e.kind == DIR { 0 } else { e.size } } else { e.alloc };
        g.bytes += v;
        g.count += 1;
        if is_target {
            return;
        }
        let dir = &e.path.dir[skip..];
        let mut cut = 0;
        for _ in 1..=depth {
            let (key, is_dir) = if cut < dir.len() {
                let end = cut + memchr::memchr(b'/', &dir[cut..]).unwrap();
                let part = RelPath { dir: &dir[..cut], name: &dir[cut..end] };
                cut = end + 1;
                (part, true)
            } else {
                (RelPath { dir, name: e.path.name }, e.kind == DIR)
            };
            if depth == 1 {
                if let Some((last, value, dir)) = &mut g.last {
                    if *last == key {
                        *value += v;
                        *dir |= is_dir;
                        return;
                    }
                    g.flush();
                }
                g.last = Some((key, v, is_dir));
                return;
            }
            let slot = g.groups.entry(key).or_default();
            slot.0 += v;
            slot.1 |= is_dir;
            if key.dir.len() == dir.len() { break; }
        }
    })?;
    let mut sizes: HashMap<RelPath, (u64, bool)> = HashMap::new();
    let mut total = 0u64;
    let mut count = 0u64;
    for mut part in parts {
        part.flush();
        total += part.bytes;
        count += part.count;
        for (k, (v, d)) in part.groups {
            let slot = sizes.entry(k).or_insert((0, d));
            slot.0 += v;
            slot.1 |= d;
        }
    }
    if prefix.is_empty() {
        if let Ok(m) = std::fs::symlink_metadata(&target) {
            total += if apparent { 0 } else { names::entry_from(Vec::new(), &m).alloc };
        }
    }
    let mut rows: Vec<_> = sizes.into_iter().map(|(k, (v, d))| (k, v, d)).collect();
    let order = |x: &(RelPath, u64, bool), y: &(RelPath, u64, bool)| y.1.cmp(&x.1).then_with(|| x.0.cmp(&y.0));
    if let Some(m) = a.max { keep_best(&mut rows, m, order); }
    rows.sort_unstable_by(order);
    let fmt = |v: u64| if a.bytes { v.to_string() } else { human(v) };
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut path = Vec::new();
    for (k, v, d) in &rows {
        k.copy_to(&mut path);
        let _ = writeln!(out, "{:>8}  {}{}", fmt(*v), String::from_utf8_lossy(&path), if *d { "/" } else { "" });
    }
    let _ = writeln!(out, "{:>8}  total ({} entries)", fmt(total), count);
    let _ = out.flush();
    if a.stats {
        eprintln!("du: {:.1} ms, daemon {}", t0.elapsed().as_secs_f64() * 1000.0, if names::daemon_watching(n.root()) { "yes" } else { "no" });
    }
    Ok(0)
}

#[derive(Parser)]
#[command(
    name = "gpp fsmonitor",
    about = "git fsmonitor hook backed by gpp daemon, makes git status skip unchanged files",
    after_help = "set up a repo with `gpp fsmonitor --install` inside it, then keep `gpp daemon` running"
)]
pub struct FsmArgs {
    pub version: Option<String>,
    pub token: Option<String>,
    #[arg(long)]
    pub install: bool,
    #[arg(long)]
    pub uninstall: bool,
    #[arg(long, help = "with --install: use gpp's daemon even if git has its own")]
    pub hook: bool,
}

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let o = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().context("can't run git")?;
    if !o.status.success() {
        bail!("git {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

const COOKIE: &str = "gpp-fsmonitor-cookie";

pub fn fsmonitor(a: FsmArgs) -> Result<i32> {
    let cwd = crate::store::canon(&std::env::current_dir()?)?;
    if a.install || a.uninstall {
        let top = crate::store::canon(&PathBuf::from(git(&cwd, &["rev-parse", "--show-toplevel"])?))?;
        if a.uninstall {
            let _ = git(&top, &["fsmonitor--daemon", "stop"]);
            let _ = git(&top, &["config", "--unset", "core.fsmonitor"]);
            eprintln!("removed gpp fsmonitor from {}", top.display());
            return Ok(0);
        }
        let builtin = std::process::Command::new("git")
            .arg("-C")
            .arg(&top)
            .args(["fsmonitor--daemon", "status"])
            .output()
            .map(|o| {
                let t = String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
                !t.contains("not supported") && !t.contains("is not a git command")
            })
            .unwrap_or(false);
        if builtin && !a.hook {
            git(&top, &["config", "core.fsmonitor", "true"])?;
            git(&top, &["config", "core.untrackedCache", "true"])?;
            let _ = git(&top, &["fsmonitor--daemon", "start"]);
            eprintln!(
                "your git has its own fsmonitor daemon, which is a bit faster than a hook, so {} uses that now\n(`gpp fsmonitor --install --hook` to use gpp's daemon instead)",
                top.display()
            );
            return Ok(0);
        }
        if names::find_root(&top).is_none() {
            let r = names::build(&top)?;
            eprintln!("indexed {} names under {} in {:.2}s", r.entries, top.display(), r.secs);
        }
        let exe = std::env::current_exe()?.to_string_lossy().into_owned();
        let cmd = if exe.contains(' ') || exe.contains('\\') || exe.contains('\'') {
            format!("'{}' fsmonitor", exe.replace('\'', "'\\''"))
        } else {
            format!("{exe} fsmonitor")
        };
        git(&top, &["config", "core.fsmonitor", &cmd])?;
        git(&top, &["config", "core.untrackedCache", "true"])?;
        let root = names::find_root(&top).unwrap_or(top.clone());
        eprintln!("git in {} now asks gpp what changed", top.display());
        if names::daemon_watching(&root) {
            eprintln!("daemon is running, it's live now");
        } else {
            eprintln!("start `gpp daemon` (or the systemd unit), until then git does its normal full scan");
        }
        return Ok(0);
    }

    let mut out = std::io::stdout().lock();
    let full = |out: &mut std::io::StdoutLock, token: &str| -> Result<i32> {
        out.write_all(token.as_bytes())?;
        out.write_all(b"\0/\0")?;
        out.flush()?;
        Ok(0)
    };
    if a.version.as_deref().unwrap_or("2") != "2" {
        return Ok(1);
    }
    let Some(root) = names::find_root(&cwd) else { return full(&mut out, "gpp:none") };
    let Some((gen_now, len_now)) = names::current(&root) else { return full(&mut out, "gpp:none") };
    let fresh_token = format!("gpp:{gen_now}:{len_now}");
    if !names::daemon_watching(&root) {
        return full(&mut out, &fresh_token);
    }

    let git_entry = cwd.join(".git");
    let git_dir = if git_entry.is_dir() {
        Some(git_entry)
    } else if git_entry.is_file() {
        std::fs::read_to_string(&git_entry).ok().and_then(|s| {
            let p = s.trim().strip_prefix("gitdir:")?.trim();
            let path = PathBuf::from(p);
            Some(if path.is_absolute() { path } else { cwd.join(path) })
        })
    } else {
        None
    };
    if let Some(git_dir) = git_dir {
        let cookie = git_dir.join(format!("{COOKIE}-{}", std::process::id()));
        if git_dir.is_dir() && std::fs::write(&cookie, b"").is_ok() {
            let cookie_rel = prefix_of(&root, &cookie);
            let t = Instant::now();
            let mut seen = false;
            while t.elapsed() < Duration::from_millis(1500) {
                if let Some((g, _)) = names::current(&root) {
                    if g != gen_now {
                        break;
                    }
                }
                if let Some((_, _, paths)) = names::changes_since(&root, gen_now, len_now) {
                    if paths.iter().any(|p| *p == cookie_rel) {
                        seen = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            let _ = std::fs::remove_file(&cookie);
            if !seen {
                return full(&mut out, &fresh_token);
            }
        }
    }

    let parsed = a.token.as_deref().and_then(|t| {
        let mut it = t.strip_prefix("gpp:")?.split(':');
        Some((it.next()?.parse::<u64>().ok()?, it.next()?.parse::<u64>().ok()?))
    });
    let Some((g, off)) = parsed else { return full(&mut out, &fresh_token) };
    let Some((cur_gen, end, paths)) = names::changes_since(&root, g, off) else { return full(&mut out, &fresh_token) };
    let new_token = format!("gpp:{cur_gen}:{end}");
    if paths.iter().any(|p| p == b"/") || paths.len() > 100_000 {
        return full(&mut out, &new_token);
    }
    let prefix = prefix_of(&root, &cwd);
    let skip = if prefix.is_empty() { 0 } else { prefix.len() + 1 };
    out.write_all(new_token.as_bytes())?;
    out.write_all(b"\0")?;
    let mut seen = std::collections::HashSet::new();
    for p in &paths {
        if !prefix.is_empty() && !under(p, &prefix) {
            continue;
        }
        let rel = &p[skip..];
        if rel.is_empty() || rel == b".git" || rel == b".git/" || rel.starts_with(b".git/") {
            continue;
        }
        if seen.insert(rel.to_vec()) {
            out.write_all(rel)?;
            out.write_all(b"\0")?;
        }
    }
    out.flush()?;
    Ok(0)
}
