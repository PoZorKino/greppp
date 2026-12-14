use regex_syntax::hir::{Class, Hir, HirKind};
use std::sync::OnceLock;
use tre_regex::{RegcompFlags, Regex as Tre, RegexecFlags};

#[derive(Clone, Copy, Default)]
pub struct Flags {
    pub ci: bool,
    pub word: bool,
    pub multiline: bool,
}

struct Compiled {
    text: Tre,
    bytes: OnceLock<Option<Tre>>,
    pattern: String,
    flags: RegcompFlags,
}

impl Compiled {
    fn new(pattern: String, flags: RegcompFlags) -> Result<Self, String> {
        let text = Tre::new(&pattern, flags).map_err(|err| err.to_string())?;
        Ok(Self {
            text,
            bytes: OnceLock::new(),
            pattern,
            flags,
        })
    }

    fn captures(&self, hay: &[u8], start: usize, caps: &mut [Option<usize>]) -> bool {
        let flags = if start == 0 || hay[start - 1] == b'\n' {
            RegexecFlags::NONE
        } else {
            RegexecFlags::NOTBOL
        };
        let input = &hay[start..];
        let count = caps.len() / 2;
        let groups = match std::str::from_utf8(input) {
            Ok(text) => self
                .text
                .captures(text, count, flags)
                .map(|groups| groups.into_iter().map(|s| s.map(str::as_bytes)).collect()),
            Err(_) => {
                let Some(re) = self
                    .bytes
                    .get_or_init(|| Tre::new_bytes(self.pattern.as_bytes(), self.flags).ok())
                else {
                    return false;
                };
                re.captures_bytes(input, count, flags)
            }
        };
        let Ok(groups) = groups else { return false };
        for (pair, group) in caps.as_chunks_mut::<2>().0.iter_mut().zip(groups) {
            if let Some(bytes) = group {
                // tre-regex returns subslices of the original haystack.
                let offset = bytes.as_ptr() as usize - hay.as_ptr() as usize;
                pair[0] = Some(offset);
                pair[1] = Some(offset + bytes.len());
            } else {
                pair.fill(None);
            }
        }
        true
    }
}

pub struct Regex {
    compiled: Compiled,
    with_context: Option<Compiled>,
    slots: usize,
    word: bool,
    pub multiline: bool,
    pub hints: Option<Hir>,
    literal: Option<Vec<Literal>>,
}

struct Literal {
    bytes: Vec<u8>,
    ci: bool,
}

pub struct LitScan<'r> {
    finders: Vec<(Option<memchr::memmem::Finder<'r>>, &'r [u8], bool)>,
    next: Vec<Option<usize>>,
}

impl LitScan<'_> {
    pub fn next_at(&mut self, hay: &[u8], from: usize) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (k, (f, bytes, ci)) in self.finders.iter().enumerate() {
            let stale = match self.next[k] {
                Some(p) => p != usize::MAX && p < from,
                None => true,
            };
            if stale {
                let found = if from > hay.len() {
                    None
                } else if let Some(f) = f {
                    f.find(&hay[from..]).map(|i| i + from)
                } else {
                    find_lit(bytes, *ci, hay, from)
                };
                self.next[k] = Some(found.unwrap_or(usize::MAX));
            }
            let p = self.next[k].unwrap();
            if p != usize::MAX {
                best = Some(best.map_or(p, |b| b.min(p)));
            }
        }
        best
    }
}

pub use regex_syntax::escape;

// TRE has no public syntax tree. Only derive index and line filters for
// common syntax. In particular, fuzzy matching can change every literal.
fn hints(pattern: &str, ci: bool) -> Option<Hir> {
    if (ci && !pattern.is_ascii())
        || pattern.contains('{')
        || pattern.split("(?").skip(1).any(|tail| !tail.starts_with(':'))
        || pattern.contains("[:")
        || pattern.contains("&&")
        || pattern.contains("--")
        || pattern.contains("~~")
        || (pattern.contains('[') && pattern.contains('\\'))
        || pattern.split('[').skip(1).any(|tail| !tail.contains(']'))
    {
        return None;
    }
    for escape in pattern.split('\\').skip(1) {
        let c = escape.chars().next()?;
        if c.is_alphanumeric() && !"bBdDsSwWnrtfa".contains(c) {
            return None;
        }
    }
    regex_syntax::parse(pattern).ok()
}

fn can_match_newline(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Literal(lit) => lit.0.contains(&b'\n'),
        HirKind::Class(Class::Unicode(class)) => class.ranges().iter().any(|r| r.start() <= '\n' && '\n' <= r.end()),
        HirKind::Class(_) => true,
        _ => hir.kind().subs().iter().any(can_match_newline),
    }
}

fn required(hir: &Hir, ci: bool) -> Option<Vec<Literal>> {
    match hir.kind() {
        HirKind::Literal(lit) if !lit.0.is_empty() => Some(vec![Literal {
            bytes: lit.0.to_vec(),
            ci,
        }]),
        HirKind::Capture(group) => required(&group.sub, ci),
        HirKind::Repetition(rep) if rep.min > 0 => required(&rep.sub, ci),
        HirKind::Alternation(branches) => {
            let mut all = Vec::new();
            for branch in branches {
                all.extend(required(branch, ci)?);
                if all.len() > 8 {
                    return None;
                }
            }
            Some(all)
        }
        HirKind::Concat(parts) => parts
            .iter()
            .filter_map(|part| required(part, ci))
            .max_by_key(|lits| lits.iter().map(|l| l.bytes.len()).min().unwrap_or(0)),
        _ => None,
    }
}

impl Regex {
    pub fn new(pattern: &str, f: Flags) -> Result<Self, String> {
        let escaped_newline = pattern.split("\\\\").any(|part| part.contains("\\n"));
        if !f.multiline && (pattern.contains('\n') || escaped_newline) {
            return Err("the literal \"\\n\" is not allowed in a regex, use -U to match across lines".into());
        }
        let mut flags = RegcompFlags::EXTENDED | RegcompFlags::NEWLINE;
        if f.ci {
            flags |= RegcompFlags::ICASE;
        }
        let compiled = Compiled::new(pattern.to_owned(), flags)?;
        // TRE searches a suffix. For word assertions, include one character
        // of left context so the suffix doesn't create a new word boundary.
        let with_context = if [r"\b", r"\B", r"\<", r"\>"].iter().any(|s| pattern.contains(s)) {
            Some(Compiled::new(format!(r"(?:.|\n)(?:{pattern})"), flags)?)
        } else {
            None
        };
        // tre-regex takes a capture capacity. Counting opening parentheses
        // gives a safe upper bound even for escaped or non-capturing groups.
        let slots = 2 * (1 + pattern.matches('(').count());
        let hints = hints(pattern, f.ci);
        let literal = hints.as_ref().and_then(|hir| required(hir, f.ci));
        let multiline = f.multiline && hints.as_ref().is_none_or(can_match_newline);
        Ok(Self {
            compiled,
            with_context,
            slots,
            word: f.word,
            multiline,
            hints,
            literal,
        })
    }

    pub fn slots(&self) -> usize {
        self.slots
    }

    pub fn captures_at(&self, hay: &[u8], mut start: usize, caps: &mut [Option<usize>]) -> bool {
        while start <= hay.len() {
            if let Some(re) = self.with_context.as_ref().filter(|_| start > 0) {
                if !re.captures(hay, prev_char(hay, start), caps) {
                    return false;
                }
                caps[0] = Some(next_char(hay, caps[0].unwrap()).min(caps[1].unwrap()));
            } else if !self.compiled.captures(hay, start, caps) {
                return false;
            }
            let (s, e) = (caps[0].unwrap(), caps[1].unwrap());
            if !self.word || word_boundaries(hay, s, e) {
                return true;
            }
            start = next_char(hay, s);
        }
        false
    }

    pub fn find_at(&self, hay: &[u8], start: usize) -> Option<(usize, usize)> {
        let mut caps = [None, None];
        self.captures_at(hay, start, &mut caps)
            .then(|| (caps[0].unwrap(), caps[1].unwrap()))
    }

    pub fn is_match(&self, hay: &[u8]) -> bool {
        self.find_at(hay, 0).is_some()
    }

    pub fn find_literal(&self, hay: &[u8], from: usize) -> Option<usize> {
        let lits = self.literal.as_ref()?;
        Some(
            lits.iter()
                .filter_map(|l| find_lit(&l.bytes, l.ci, hay, from))
                .min()
                .unwrap_or(usize::MAX),
        )
    }

    pub fn lit_scan(&self) -> Option<LitScan<'_>> {
        let lits = self.literal.as_ref()?;
        let finders: Vec<_> = lits
            .iter()
            .map(|l| {
                (
                    if l.ci {
                        None
                    } else {
                        Some(memchr::memmem::Finder::new(&l.bytes))
                    },
                    l.bytes.as_slice(),
                    l.ci,
                )
            })
            .collect();
        let n = finders.len();
        Some(LitScan {
            finders,
            next: vec![None; n],
        })
    }

    pub fn has_literal(&self) -> bool {
        self.literal.is_some()
    }

    pub fn interpolate(&self, caps: &[Option<usize>], hay: &[u8], rep: &[u8], dst: &mut Vec<u8>) {
        let mut i = 0;
        while i < rep.len() {
            if rep[i] != b'$' {
                dst.push(rep[i]);
                i += 1;
                continue;
            }
            if rep.get(i + 1) == Some(&b'$') {
                dst.push(b'$');
                i += 2;
                continue;
            }
            let (name, next) = if rep.get(i + 1) == Some(&b'{') {
                match rep[i + 2..].iter().position(|&b| b == b'}') {
                    Some(end) => (&rep[i + 2..i + 2 + end], i + 3 + end),
                    None => {
                        dst.push(b'$');
                        i += 1;
                        continue;
                    }
                }
            } else {
                let s = i + 1;
                let mut e = s;
                while e < rep.len() && rep[e].is_ascii_digit() {
                    e += 1;
                }
                (&rep[s..e], e)
            };
            if name.is_empty() || !name.iter().all(u8::is_ascii_digit) {
                dst.push(b'$');
                i += 1;
                continue;
            }
            if let Ok(g) = String::from_utf8_lossy(name).parse::<usize>() {
                if let Some([Some(s), Some(e)]) = caps.as_chunks::<2>().0.get(g) {
                    dst.extend_from_slice(&hay[*s..*e]);
                }
            }
            i = next;
        }
    }
}

pub fn next_char(hay: &[u8], at: usize) -> usize {
    let mut next = at + 1;
    while next < hay.len() && hay[next] & 0xc0 == 0x80 {
        next += 1;
    }
    next
}

fn prev_char(hay: &[u8], start: usize) -> usize {
    let mut prev = start.saturating_sub(1);
    while prev > 0 && hay[prev] & 0xc0 == 0x80 {
        prev -= 1;
    }
    prev
}

fn word_boundaries(hay: &[u8], start: usize, end: usize) -> bool {
    let word = |c: char| c == '_' || c.is_alphanumeric();
    let prev = prev_char(hay, start);
    let next = next_char(hay, end).min(hay.len());
    !std::str::from_utf8(&hay[prev..start])
        .ok()
        .and_then(|s| s.chars().next())
        .is_some_and(word)
        && !std::str::from_utf8(&hay[end..next])
            .ok()
            .and_then(|s| s.chars().next())
            .is_some_and(word)
}

fn find_lit(lit: &[u8], ci: bool, hay: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    if !ci {
        return memchr::memmem::find(&hay[from..], lit).map(|i| i + from);
    }
    let first = lit[0];
    let (a, b) = (first.to_ascii_lowercase(), first.to_ascii_uppercase());
    let mut at = from;
    while at + lit.len() <= hay.len() {
        let i = if a == b {
            memchr::memchr(a, &hay[at..])?
        } else {
            memchr::memchr2(a, b, &hay[at..])?
        } + at;
        if i + lit.len() > hay.len() {
            return None;
        }
        if hay[i..i + lit.len()].eq_ignore_ascii_case(lit) {
            return Some(i);
        }
        at = i + 1;
    }
    None
}
