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
        // ASCII characters have identical byte and character boundaries.
        // TRE's byte executor avoids a locale conversion per character.
        let groups = if input.is_ascii() {
            self.text.captures_bytes(input, count, flags)
        } else {
            match std::str::from_utf8(input) {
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
    class_run: Option<Box<ClassRun>>,
    exact_literal: bool,
}

// A required repetition of a character class can be much cheaper to rule
// out than to match. TRE still decides whether the candidate line matches.
struct ClassRun {
    members: [bool; 256],
    min: usize,
}

impl ClassRun {
    fn required(hir: &Hir) -> Option<Self> {
        match hir.kind() {
            HirKind::Capture(group) => Self::required(&group.sub),
            HirKind::Concat(parts) => parts.iter().filter_map(Self::required).max_by_key(|run| run.min),
            HirKind::Repetition(rep) if rep.min > 0 => {
                let HirKind::Class(Class::Unicode(class)) = rep.sub.kind() else {
                    return Self::required(&rep.sub);
                };
                let mut members = [false; 256];
                for range in class.ranges() {
                    if range.start().is_ascii() {
                        let end = (range.end() as usize).min(127);
                        members[range.start() as usize..=end].fill(true);
                    }
                    if !range.end().is_ascii() {
                        // A multibyte character contributes at least one
                        // byte. Leave its actual membership to TRE.
                        members[128..].fill(true);
                        break;
                    }
                }
                // This filter is used only for single-line searches.
                members[b'\n' as usize] = false;
                Some(Self {
                    members,
                    min: rep.min as usize,
                })
            }
            _ => None,
        }
    }

    fn find(&self, hay: &[u8], mut start: usize) -> Option<usize> {
        // Check backwards. A non-member rules out every window containing
        // it, so the next possible start is immediately after it.
        'window: while start + self.min <= hay.len() {
            for i in (start..start + self.min).rev() {
                let b = hay[i];
                if !self.members[b as usize] {
                    start = i + 1;
                    continue 'window;
                }
            }
            return Some(start);
        }
        None
    }
}

struct Literal {
    bytes: Vec<u8>,
    ci: bool,
}

struct LitScan<'r> {
    finders: Vec<(Option<memchr::memmem::Finder<'r>>, &'r [u8], bool)>,
    next: Vec<Option<usize>>,
}

impl LitScan<'_> {
    fn next_at(&mut self, hay: &[u8], from: usize) -> Option<usize> {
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

// TRE has no public syntax tree. Only derive index and line filters for
// common syntax. In particular, fuzzy matching can change every literal.
fn hints(pattern: &str, ci: bool) -> Option<Hir> {
    if (ci && !pattern.is_ascii())
        || pattern.split('{').skip(1).any(|tail| {
            !tail
                .split_once('}')
                .is_some_and(|(bound, _)| bound.bytes().all(|b| b.is_ascii_digit() || b == b','))
        })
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
    pub fn from_patterns(parts: &[String], fixed: bool, flags: Flags) -> Result<Self, String> {
        if fixed {
            // Use the original bytes for planning. Escaping metacharacters for
            // TRE must not turn fixed text into an unplannable expression.
            let pattern = parts
                .iter()
                .map(|p| regex_syntax::escape(p))
                .collect::<Vec<_>>()
                .join("|");
            let hints = (!flags.ci || pattern.is_ascii())
                .then(|| Hir::alternation(parts.iter().map(|p| Hir::literal(p.as_bytes())).collect()));
            return Self::compile(&pattern, flags, hints);
        }
        if let [only] = parts {
            return Self::new(only, flags);
        }
        let pattern = parts.iter().map(|p| format!("(?:{p})")).collect::<Vec<_>>().join("|");
        Self::new(&pattern, flags)
    }

    pub fn new(pattern: &str, mut f: Flags) -> Result<Self, String> {
        let pattern = if let Some(rest) = pattern.strip_prefix("(?i)") {
            f.ci = true;
            rest
        } else {
            pattern
        };
        Self::compile(pattern, f, hints(pattern, f.ci))
    }

    fn compile(pattern: &str, f: Flags, hints: Option<Hir>) -> Result<Self, String> {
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
        let literal = hints.as_ref().and_then(|hir| required(hir, f.ci));
        let class_run = if literal.is_none() && !f.ci {
            hints.as_ref().and_then(ClassRun::required).map(Box::new)
        } else {
            None
        };
        let exact_literal =
            !f.ci && !f.word && literal.is_some() && matches!(hints.as_ref().map(Hir::kind), Some(HirKind::Literal(_)));
        let multiline = f.multiline && hints.as_ref().is_none_or(can_match_newline);
        Ok(Self {
            compiled,
            with_context,
            slots,
            word: f.word,
            multiline,
            hints,
            literal,
            class_run,
            exact_literal,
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
        if !self.word && hay.is_ascii() {
            return self
                .compiled
                .text
                .is_match_bytes(hay, RegexecFlags::NONE)
                .unwrap_or(false);
        }
        self.find_at(hay, 0).is_some()
    }

    pub fn candidate_lines<'a>(&'a self, hay: &'a [u8]) -> impl Iterator<Item = (usize, usize)> + 'a {
        let mut literals = self.lit_scan();
        let mut pos = 0;
        std::iter::from_fn(move || {
            if pos >= hay.len() {
                return None;
            }
            let at = if let Some(scan) = &mut literals {
                scan.next_at(hay, pos)?
            } else if let Some(run) = &self.class_run {
                run.find(hay, pos)?
            } else {
                pos
            };
            let start = memchr::memrchr(b'\n', &hay[pos..at]).map_or(pos, |i| pos + i + 1);
            let end = memchr::memchr(b'\n', &hay[at..]).map_or(hay.len(), |i| at + i);
            pos = end + 1;
            Some((start, end))
        })
    }

    pub fn matches_candidate(&self, line: &[u8]) -> bool {
        self.exact_literal || self.is_match(line)
    }

    fn lit_scan(&self) -> Option<LitScan<'_>> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_class_run_skips_lines_but_tre_checks_the_anchors() {
        let re = Regex::new("^[0-9]{3,5}$", Flags::default()).unwrap();
        let data = b"ab12\n3\nx123\n98765\n99";
        let candidates: Vec<_> = re.candidate_lines(data).map(|(s, e)| &data[s..e]).collect();
        assert_eq!(candidates, [b"x123".as_slice(), b"98765".as_slice()]);
        assert!(!re.matches_candidate(candidates[0]));
        assert!(re.matches_candidate(candidates[1]));
    }

    #[test]
    fn optional_and_alternative_runs_do_not_exclude_lines() {
        for pattern in ["([0-9]{3})?", "[0-9]{3}|[a-z]{2}"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            assert_eq!(re.candidate_lines(b"ab\n123").count(), 2);
        }
    }
}
