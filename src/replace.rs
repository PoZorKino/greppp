use crate::plan::{plan, Query};
use crate::scan;
use crate::search::{background_index, has_upper, indexed_candidates, walk_files, Filter};
use crate::store::{self, Store};
use anyhow::{Context, Result};
use clap::Parser;
use grep_matcher::{Captures, Matcher};
use rayon::prelude::*;
use regex_syntax::ParserBuilder;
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
    let ci = a.ignore_case || (a.smart_case && !has_upper(&a.pattern));
    let pattern = if a.fixed_strings { regex_syntax::escape(&a.pattern) } else { a.pattern.clone() };
    let query = match ParserBuilder::new().case_insensitive(ci).build().parse(&pattern) {
        Ok(h) => plan(&h),
        Err(_) if a.pcre2 => Query::All,
        Err(e) => return Err(e.into()),
    };
    if a.pcre2 {
        #[cfg(feature = "pcre2")]
        {
            let m = grep_pcre2::RegexMatcherBuilder::new()
                .caseless(ci)
                .word(a.word_regexp)
                .multi_line(true)
                .utf(true)
                .ucp(true)
                .jit_if_available(true)
                .build(&pattern)?;
            return go(&a, &query, m);
        }
        #[cfg(not(feature = "pcre2"))]
        anyhow::bail!("this build has no PCRE2 support (built without the pcre2 feature)");
    }
    {
        let m = grep_regex::RegexMatcherBuilder::new()
            .case_insensitive(ci)
            .word(a.word_regexp)
            .multi_line(true)
            .build(&pattern)?;
        go(&a, &query, m)
    }
}

struct Change {
    path: PathBuf,
    count: usize,
    lines: Vec<(usize, Vec<u8>, Vec<u8>)>,
}

fn replace_in<M: Matcher>(m: &M, hay: &[u8], rep: &[u8], literal: bool, dst: &mut Vec<u8>) -> usize {
    let Ok(mut caps) = m.new_captures() else { return 0 };
    let mut n = 0;
    let _ = m.replace_with_captures(hay, &mut caps, dst, |caps, dst| {
        n += 1;
        if literal {
            dst.extend_from_slice(rep);
        } else {
            caps.interpolate(|name| m.capture_index(name), hay, rep, dst);
        }
        true
    });
    n
}

fn rewrite<M: Matcher>(m: &M, data: &[u8], rep: &[u8], literal: bool, multiline: bool) -> Option<(Vec<u8>, Change)> {
    if data[..data.len().min(BINARY_PROBE)].contains(&0) || !m.is_match(data).unwrap_or(false) {
        return None;
    }
    let mut out = Vec::with_capacity(data.len() + data.len() / 8);
    let mut change = Change { path: PathBuf::new(), count: 0, lines: Vec::new() };
    if multiline {
        change.count = replace_in(m, data, rep, literal, &mut out);
    } else {
        let mut line_buf = Vec::new();
        for (i, line) in data.split_inclusive(|&b| b == b'\n').enumerate() {
            let (body, nl) = match line.last() {
                Some(b'\n') => (&line[..line.len() - 1], &b"\n"[..]),
                _ => (line, &b""[..]),
            };
            line_buf.clear();
            let n = replace_in(m, body, rep, literal, &mut line_buf);
            if n > 0 && line_buf != body {
                change.count += n;
                change.lines.push((i + 1, body.to_vec(), line_buf.clone()));
                out.extend_from_slice(&line_buf);
            } else {
                out.extend_from_slice(body);
            }
            out.extend_from_slice(nl);
        }
    }
    if out == data {
        return None;
    }
    Some((out, change))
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
    let tmp = path.with_file_name(format!(".{name}.gpp-tmp"));
    let perms = std::fs::metadata(path)?.permissions();
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::set_permissions(&tmp, perms)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })?;
    Ok(())
}

fn go<M: Matcher + Sync>(a: &ReplaceArgs, query: &Query, m: M) -> Result<i32> {
    let t0 = Instant::now();
    let filter = Filter::new(&a.glob, &a.types, &a.types_not)?;
    let paths = if a.paths.is_empty() { vec![PathBuf::from(".")] } else { a.paths.clone() };
    let mut files = Vec::new();
    for p in &paths {
        let target = crate::store::canon(&p).with_context(|| format!("can't open {}", p.display()))?;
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
