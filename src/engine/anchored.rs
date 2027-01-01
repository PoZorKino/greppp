use super::{class, Look, Node};

#[derive(Clone, Copy)]
pub(super) enum Boundary {
    Start,
    End,
    Empty,
    Either,
}

impl Boundary {
    pub(super) fn compile(node: &Node) -> Option<Self> {
        use super::Look::{EndLine, StartLine};
        use Node::Look;
        match node {
            Look(StartLine) => Some(Self::Start),
            Look(EndLine) => Some(Self::End),
            Node::Concat(v) if matches!(v.as_slice(), [Look(StartLine), Look(EndLine)]) => Some(Self::Empty),
            Node::Alt(v) if matches!(v.as_slice(), [Look(StartLine), Look(EndLine)] | [Look(EndLine), Look(StartLine)]) => Some(Self::Either),
            _ => None,
        }
    }

    pub(super) fn find(self, hay: &[u8], from: usize) -> Option<usize> {
        let rest = hay.get(from..)?;
        let start = from == 0 || hay[from - 1] == b'\n';
        match self {
            Self::Start | Self::Either if start => Some(from),
            Self::Start => memchr::memchr(b'\n', rest).map(|i| from + i + 1),
            Self::End | Self::Either => Some(memchr::memchr(b'\n', rest).map_or(hay.len(), |i| from + i)),
            Self::Empty if start && (rest.is_empty() || rest[0] == b'\n') => Some(from),
            Self::Empty => memchr::memchr_iter(b'\n', rest)
                .find(|&i| i + 1 == rest.len() || rest[i + 1] == b'\n')
                .map(|i| from + i + 1),
        }
    }

    pub(super) fn counts(self, data: &[u8], invert: bool, spans: bool) -> (u64, u64) {
        let tail = u64::from(!data.is_empty() && !data.ends_with(b"\n"));
        let mut empty = 0;
        let newlines = if matches!(self, Self::Empty | Self::Either) {
            let mut start = 0;
            let mut n = 0;
            for i in memchr::memchr_iter(b'\n', data) {
                empty += u64::from(start == i);
                start = i + 1;
                n += 1;
            }
            n
        } else {
            memchr::memchr_iter(b'\n', data).count() as u64
        };
        let total = newlines + tail;
        let lines = if matches!(self, Self::Empty) { empty } else { total };
        if invert {
            return (total - lines, total - lines);
        }
        let matches = match self {
            Self::End if spans => newlines,
            Self::Either if spans => total + newlines - empty,
            _ => lines,
        };
        (lines, matches)
    }
}

enum Piece {
    Literal(Vec<u8>),
    Run(Box<[bool; 256]>, usize),
}

pub(super) struct Anchored {
    prefixes: Box<[Vec<u8>]>,
    pieces: Vec<Piece>,
    line_anchor: bool,
    marker: Option<u8>,
}

impl Anchored {
    pub(super) fn compile(node: &Node) -> Option<Self> {
        let Node::Concat(items) = node else { return None };
        let [Node::Look(anchor @ (Look::StartLine | Look::StartText)), body @ ..] = items.as_slice() else { return None };
        if body.len() > 64 { return None; }
        let (prefixes, body) = match body {
            [group @ Node::Group { .. }, tail @ ..] if super::exact_literal(group) => {
                let words = super::required(group)?;
                (words.into_iter().map(|word| word.bytes).collect(), tail)
            }
            _ => (Box::default(), body),
        };
        let mut pieces = Vec::new();
        let mut runs = 0;
        for (i, item) in body.iter().enumerate() {
            let piece = match item {
                Node::Lit { c, ci: false } if c.is_ascii() => {
                    if let Some(Piece::Literal(bytes)) = pieces.last_mut() {
                        bytes.push(*c as u8);
                        continue;
                    }
                    Piece::Literal(vec![*c as u8])
                }
                Node::Repeat { node, min, max, .. } if max.is_none() || i + 1 == body.len() => {
                    let Node::Class(r) = node.as_ref() else { return None };
                    runs += 1;
                    let set = std::array::from_fn(|i| i < 128 && i != 10 && class::contains(r, i as u32));
                    Piece::Run(Box::new(set), *min as usize)
                }
                _ => return None,
            };
            if let Some(Piece::Run(prev, _)) = pieces.last() {
                match &piece {
                    Piece::Literal(bytes) if prev[bytes[0] as usize] => return None,
                    Piece::Run(set, min) if *min == 0 || prev.iter().zip(set.iter()).any(|(a, b)| *a && *b) => return None,
                    _ => {}
                }
            }
            pieces.push(piece);
        }
        if runs < 2 && prefixes.is_empty() { return None; }
        let marker = match pieces.as_slice() {
            [Piece::Run(_, 0), Piece::Literal(bytes), ..] if bytes[0].is_ascii_punctuation() => Some(bytes[0]),
            _ => None,
        };
        Some(Self { prefixes, pieces, line_anchor: *anchor == Look::StartLine, marker })
    }

    pub(super) fn search(&self, line: &[u8]) -> Option<bool> {
        if let Some(b) = self.marker {
            if memchr::memchr(b, line).is_none() { return Some(false); }
        }
        if self.line_anchor && memchr::memchr(b'\n', line).is_some() { return None; }
        if self.prefixes.is_empty() { return self.matches_tail(line); }
        for prefix in &self.prefixes {
            if let Some(rest) = line.strip_prefix(prefix.as_slice()) {
                if self.matches_tail(rest)? { return Some(true); }
            }
        }
        Some(false)
    }

    fn matches_tail(&self, mut line: &[u8]) -> Option<bool> {
        for (i, piece) in self.pieces.iter().enumerate() {
            match piece {
                Piece::Literal(lit) => {
                    let Some(rest) = line.strip_prefix(lit.as_slice()) else { return Some(false) };
                    line = rest;
                }
                Piece::Run(set, min) => {
                    if line.len() < *min { return Some(false); }
                    let last = i + 1 == self.pieces.len();
                    let bytes = if last { &line[..*min] } else { line };
                    let len = bytes.iter().take_while(|&&b| set[b as usize]).count();
                    if bytes.get(len).is_some_and(|&b| b >= 128 || b == b'\n') { return None; }
                    if last || len < *min { return Some(len >= *min); }
                    line = &line[len..];
                }
            }
        }
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Flags, Regex};

    #[test]
    fn grouped_prefixes_retry_overlapping_alternatives() {
        for pattern in [
            r"^(?:a|abc|ab)\s+", r"\A(a|ab|abc)\s{1,3}", r"^(a|abc|ab)[0-9]{2,4}",
            r"^(?:π|a|ab)!", r"^(?:a|b)\s*=\s+\w+", r"^(?:(ab|b)|a)",
        ] {
            for multiline in [false, true] {
                let re = Regex::new(pattern, Flags { multiline, ..Flags::default() }).unwrap();
                assert!(super::Anchored::compile(&re.ast).is_some());
                for line in [
                    "", "a", "b", "ab", "a ", "ab\t", "abc ", "ac ", "ab12", "abc4", "a12345",
                    "π!", "ab!", "ab\u{2003}x", "a  = xyz", "b= π", "x\nabc ", "a\nab12", "a\n",
                ] {
                    let h = line.as_bytes();
                    assert_eq!(re.is_match(h), re.find_at(h, 0).is_some(), "{pattern} {line:?}");
                }
            }
        }
    }

    #[test]
    fn anchored_checks_only_required_prefix() {
        let re = Regex::new(r"^\s*class\s+\w+", Flags::default()).unwrap();
        let matcher = super::Anchored::compile(&re.ast).unwrap();
        assert_eq!(matcher.search(b"class A\xff"), Some(true));
        assert_eq!(matcher.search(b"class !\xff"), Some(false));
        assert_eq!(matcher.search("class Ž".as_bytes()), None);
        assert_eq!(matcher.search("\u{2003}class Foo".as_bytes()), None);
        assert_eq!(matcher.search(b"\nclass Foo"), None);
        let re = Regex::new(r"(?m)^\s*class\s+\w+", Flags::default()).unwrap();
        let matcher = super::Anchored::compile(&re.ast).unwrap();
        assert_eq!(matcher.search(b"abc\nclass Foo"), None);
    }

    #[test]
    fn anchored_runs_agree_with_vm() {
        for pattern in [
            r"^\s*#define\s+\w+\s+0x[0-9a-f]+", r"^[a-z]+[0-9]+", r"^a*b*c+",
            r"^[ab]*[bc]+", r"^[ab]+[0-9]*[bc]+", r"^\w+\s+\w+", r"^\s*hi\s{2,}z",
            r"^\s*#\s*include", r"^\s*class\s+\w+", r"^\s*class\s+\w{3,}", r"^\s*class\s+\w*",
        ] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            for line in [
                "", "a", "abc", "bc", "abc123", "ab1bc", "  hi   z", " hi z", "a\nb",
                "あ b", "#define ABC 0x1", " #define é 0xaf", " #define ABC 0xg",
                "x\n#include", "# include", "#inc", "class ", "class X", "class 名", "class AβΓ", "class Abc😀", "\u{2003}class Foo",
            ] {
                let h = line.as_bytes();
                assert_eq!(re.is_match(h), re.find_at(h, 0).is_some(), "{pattern} {line:?}");
            }
        }
    }
}
