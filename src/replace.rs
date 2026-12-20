use crate::plan::{plan, Query};
use crate::scan;
use crate::search::{background_index, has_upper, indexed_candidates, walk_files, Filter};
use crate::store::{self, Store};
use anyhow::{Context, Result};
use clap::Parser;
use crate::engine::{Flags, Regex};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const BINARY_PROBE: usize = 8192;

#[derive(Parser)]
#[command(
    name = "gpp replace",
    about = "replace a pattern in every file under a folder, the index skips files that can't match",
    after_help = "the replacement can use $1, ${name} and $$ like rg -r, and \\n \\t \\\\ for newline, tab, backslash.\nmatches stay inside one line unless -U.\nfiles are rewritten in place, check `git diff` after or use --dry-run first."
)]
pub struct ReplaceArgs {
    pub pattern: String,
    pub replacement: String,
    pub paths: Vec<PathBuf>,
    #[arg(short = 'i', long)]
    pub ignore_case: bool,
    #[arg(short = 'S', long)]
    pub smart_case: bool,
    #[arg(short = 'F', long, help = "pattern and replacement are plain text")]
    pub fixed_strings: bool,
    #[arg(short = 'w', long)]
    pub word_regexp: bool,
    #[arg(short = 'P', long)]
    pub pcre2: bool,
    #[arg(short = 'U', long)]
    pub multiline: bool,
    #[arg(short = 'g', long, value_name = "GLOB")]
    pub glob: Vec<String>,
    #[arg(short = 't', long = "type", value_name = "TYPE")]
    pub types: Vec<String>,
    #[arg(short = 'T', long = "type-not", value_name = "TYPE")]
    pub types_not: Vec<String>,
    #[arg(long, help = "show what would change, write nothing")]
    pub dry_run: bool,
    #[arg(long, default_value = "auto", value_parser = ["auto", "always", "never"])]
    pub color: String,
}

pub fn run(a: ReplaceArgs) -> Result<i32> {
    let ci = a.ignore_case || (a.smart_case && !has_upper(&a.pattern, a.fixed_strings));
    let pattern = if a.fixed_strings { crate::engine::escape(&a.pattern) } else { a.pattern.clone() };
    let re = Regex::new(&pattern, Flags { ci, word: a.word_regexp, pcre: a.pcre2, multiline: a.multiline })
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let query = plan(&re.ast);
    go(&a, &query, re)
}

struct Change {
    path: PathBuf,
    count: usize,
    lines: Vec<(usize, Vec<u8>, Vec<u8>)>,
}

fn replace_in(m: &Regex, hay: &[u8], rep: &[u8], literal: bool, dst: &mut Vec<u8>) -> usize {
    let mut caps = vec![None; m.slots()];
    let mut n = 0;
    let mut pos = 0;
    let mut last = 0;
    let mut last_end: Option<usize> = None;
    while pos <= hay.len() {
        for c in caps.iter_mut() {
            *c = None;
        }
        if !m.captures_at(hay, pos, &mut caps) {
            break;
        }
        let (s, e) = (caps[0].unwrap(), caps[1].unwrap());
        if s == e && last_end == Some(s) {
            pos = next_char(hay, s);
            continue;
        }
        dst.extend_from_slice(&hay[last..s]);
        if literal {
            dst.extend_from_slice(rep);
        } else {
            m.interpolate(&caps, hay, rep, dst);
        }
        n += 1;
        last = e;
        last_end = Some(e);
        pos = if e > s { e } else { next_char(hay, e) };
    }
    dst.extend_from_slice(&hay[last.min(hay.len())..]);
    n
}

fn next_char(h: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < h.len() && h[j] & 0xC0 == 0x80 {
        j += 1;
    }
    j
}

fn rewrite(m: &Regex, data: &[u8], rep: &[u8], literal: bool, multiline: bool) -> Option<(Vec<u8>, Change)> {
    if data[..data.len().min(BINARY_PROBE)].contains(&0) || (multiline && !m.is_match(data)) {
        return None;
    }
    if multiline {
        let mut out = Vec::with_capacity(data.len() + data.len() / 8);
        let mut change = Change { path: PathBuf::new(), count: 0, lines: Vec::new() };
        change.count = replace_in(m, data, rep, literal, &mut out);
        if out == data {
            return None;
        }
        return Some((out, change));
    }
    let mut out: Option<Vec<u8>> = None;
    let mut change = Change { path: PathBuf::new(), count: 0, lines: Vec::new() };
    let mut line_buf = Vec::new();
    let mut off = 0usize;
    for (i, line) in data.split_inclusive(|&b| b == b'\n').enumerate() {
        let (body, nl) = match line.last() {
            Some(b'\n') => (&line[..line.len() - 1], &b"\n"[..]),
            _ => (line, &b""[..]),
        };
        if !m.is_match(body) {
            if let Some(buf) = out.as_mut() {
                buf.extend_from_slice(line);
            }
            off += line.len();
            continue;
        }
        line_buf.clear();
        let n = replace_in(m, body, rep, literal, &mut line_buf);
        if n > 0 && line_buf != body {
            let buf = out.get_or_insert_with(|| {
                let mut v = Vec::with_capacity(data.len() + data.len() / 8);
                v.extend_from_slice(&data[..off]);
                v
            });
            change.count += n;
            change.lines.push((i + 1, body.to_vec(), line_buf.clone()));
            buf.extend_from_slice(&line_buf);
            buf.extend_from_slice(nl);
        } else if let Some(buf) = out.as_mut() {
            buf.extend_from_slice(line);
        }
        off += line.len();
    }
    out.map(|o| (o, change))
}

fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let r = match b[i + 1] {
                b'n' => Some(b'\n'),
                b't' => Some(b'\t'),
                b'r' => Some(b'\r'),
                b'\\' => Some(b'\\'),
                _ => None,
            };
            if let Some(c) = r {
                out.push(c);
                i += 2;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

fn write_in_place(path: &Path, data: &[u8]) -> Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let perms = std::fs::metadata(path)?.permissions();
    let mut k = 0u32;
    let (tmp, mut f) = loop {
        let tmp = path.with_file_name(format!(".{name}.gpp-tmp-{}-{k}", std::process::id()));
        match std::fs::File::options().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (tmp, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && k < 1000 => k += 1,
            Err(e) => return Err(e.into()),
        }
    };
    let r = f.write_all(data).and_then(|_| f.sync_all());
    drop(f);
    if let Err(e) = r {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    if let Err(e) = std::fs::set_permissions(&tmp, perms) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

fn go(a: &ReplaceArgs, query: &Query, m: Regex) -> Result<i32> {
    let t0 = Instant::now();
    let paths = if a.paths.is_empty() { vec![PathBuf::from(".")] } else { a.paths.clone() };
    let mut files = Vec::new();
    for p in &paths {
        let target = crate::store::canon(&p).with_context(|| format!("can't open {}", p.display()))?;
        let base = if target.is_dir() { target.as_path() } else { target.parent().unwrap_or(target.as_path()) };
        let filter = Filter::new(base, &a.glob, &a.types, &a.types_not)?;
        if target.is_file() {
            files.push(target);
            continue;
        }
        match store::find(&target) {
            Some(root) => {
                let st = Store::open_root(&root)?;
                files.extend(indexed_candidates(&st, query, &target, false).into_iter().filter(|p| filter.allows(p)));
            }
            None => {
                eprintln!("gpp: {}", background_index(&target));
                files.extend(walk_files(&target, &filter));
            }
        }
    }
    files.sort();
    files.dedup();
    let ncands = files.len();

    let literal = a.fixed_strings;
    let rep_owned = if literal { a.replacement.as_bytes().to_vec() } else { unescape(&a.replacement) };
    let rep = rep_owned.as_slice();
    let results: Vec<Result<Change>> = files
        .par_iter()
        .filter_map(|p| {
            let data = std::fs::read(p).ok()?;
            let (out, mut change) = rewrite(&m, &data, rep, literal, a.multiline)?;
            change.path = p.clone();
            if !a.dry_run {
                if let Err(e) = write_in_place(p, &out) {
                    return Some(Err(e.context(format!("can't write {}", p.display()))));
                }
            }
            Some(Ok(change))
        })
        .collect();

    let color = match a.color.as_str() {
        "always" => true,
        "never" => false,
        _ => std::io::stdout().is_terminal(),
    };
    let (red, green, dim, reset) = if color { ("\x1b[31m", "\x1b[32m", "\x1b[2m", "\x1b[0m") } else { ("", "", "", "") };
    let cwd = std::env::current_dir().ok().and_then(|c| crate::store::canon(&c).ok());
    let shown = |p: &Path| -> String {
        cwd.as_ref().and_then(|c| p.strip_prefix(c).ok()).unwrap_or(p).display().to_string()
    };

    let mut changes: Vec<Change> = Vec::new();
    let mut failed = 0;
    for r in results {
        match r {
            Ok(c) => changes.push(c),
            Err(e) => {
                eprintln!("gpp: {e:#}");
                failed += 1;
            }
        }
    }
    changes.sort_by(|x, y| x.path.cmp(&y.path));

    let mut out = std::io::stdout().lock();
    let mut total = 0;
    for c in &changes {
        total += c.count;
        if a.dry_run && !a.multiline {
            writeln!(out, "{}", shown(&c.path))?;
            for (n, old, new) in &c.lines {
                writeln!(out, "{dim}{n}{reset}: {red}- {}{reset}", String::from_utf8_lossy(old))?;
                writeln!(out, "{dim}{n}{reset}: {green}+ {}{reset}", String::from_utf8_lossy(new))?;
            }
            writeln!(out)?;
        } else {
            writeln!(out, "{}: {}", shown(&c.path), c.count)?;
        }
    }
    drop(out);

    if !a.dry_run && !changes.is_empty() {
        let mut by_root: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
        for c in &changes {
            if let Some(root) = store::find(&c.path) {
                by_root.entry(root).or_default().push(c.path.clone());
            }
        }
        for (root, paths) in by_root {
            if let Ok(mut st) = Store::open_root(&root) {
                let mut filter = crate::daemon::Filter::new(st.cfg.clone());
                let paths: Vec<PathBuf> = paths.into_iter().filter(|p| filter.allowed(p)).collect();
                if paths.is_empty() {
                    continue;
                }
                let mut b = scan::index_paths(&st.cfg, paths);
                st.commit(&mut b)?;
            }
        }
    }

    eprintln!(
        "gpp: {} {} {} in {} {} ({} candidates, {:.0} ms){}",
        if a.dry_run { "would replace" } else { "replaced" },
        total,
        if total == 1 { "match" } else { "matches" },
        changes.len(),
        if changes.len() == 1 { "file" } else { "files" },
        ncands,
        t0.elapsed().as_secs_f64() * 1000.0,
        if failed > 0 { format!(", {failed} files failed") } else { String::new() }
    );
    Ok(if failed > 0 { 2 } else if total > 0 { 0 } else { 1 })
}
