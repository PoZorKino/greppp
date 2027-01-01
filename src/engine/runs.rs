use super::{class, AsciiRun, Look, Node};

enum Op {
    Run { set: Box<[bool; 256]>, min: usize, max: usize, next: usize },
    Split(usize, usize),
    End(u128),
    WordEnd,
    Accept,
}

enum Start {
    Anchor,
    After(u128),
    Anywhere,
    InsideWord,
}

pub(super) struct Program {
    code: Vec<Op>,
    start: Start,
    initial: u128,
    entry: usize,
    first: Box<[bool; 256]>,
    range: Option<AsciiRun>,
    pair: Option<(u8, u8)>,
    required: Option<(u8, u8)>,
    single_word_run: bool,
    token: bool,
    separators: Option<Box<Separators>>,
    whole_chars: bool,
    adjacent: Option<Adjacent>,
}

fn ungroup(mut n: &Node) -> &Node {
    while let Node::Group { node, .. } = n {
        n = node;
    }
    n
}

fn mask(n: &Node) -> Option<u128> {
    match ungroup(n) {
        Node::Class(r) => Some((0..128).fold(0, |m, c| m | ((class::contains(r, c) as u128) << c))),
        Node::Any { .. } => Some(u128::MAX),
        Node::Lit { c, ci } if c.is_ascii() => {
            let b = *c as u8;
            Some(if *ci { (1 << b.to_ascii_uppercase()) | (1 << b.to_ascii_lowercase()) } else { 1 << b })
        }
        _ => None,
    }
}

fn table(set: u128) -> Box<[bool; 256]> {
    Box::new(std::array::from_fn(|i| i < 128 && set & (1 << i) != 0))
}

fn edge(n: &Node, look: Look) -> Option<u128> {
    let matches = |n: &Node| matches!(ungroup(n), Node::Look(l) if *l == look);
    if matches(n) { return Some(0); }
    if let Node::Alt(v) = ungroup(n) {
        if let [a, b] = v.as_slice() {
            if matches(a) { return mask(b).filter(|&m| m != 0); }
            if matches(b) { return mask(a).filter(|&m| m != 0); }
        }
    }
    None
}

#[derive(Clone, Copy)]
struct Tail {
    pc: usize,
    first: u128,
    needs_word: bool,
}

struct Compiler {
    code: Vec<Op>,
    splits: usize,
}

impl Compiler {
    fn split(&mut self, a: Tail, b: Tail) -> Option<Tail> {
        self.splits += 1;
        if self.splits > 4 { return None; }
        self.code.push(Op::Split(a.pc, b.pc));
        Some(Tail { pc: self.code.len() - 1, first: a.first | b.first, needs_word: a.needs_word || b.needs_word })
    }

    fn emit(&mut self, n: &Node, tail: Tail) -> Option<Tail> {
        if self.code.len() > 32 { return None; }
        let (set, min, max) = match ungroup(n) {
            Node::Concat(v) => return v.iter().rev().try_fold(tail, |t, n| self.emit(n, t)),
            Node::Alt(v) => {
                let mut iter = v.iter();
                let mut a = self.emit(iter.next()?, tail)?;
                for n in iter {
                    let b = self.emit(n, tail)?;
                    a = self.split(a, b)?;
                }
                return Some(a);
            }
            Node::Repeat { node, min, max, .. } => {
                if let Some(set) = mask(node) {
                    (set, *min as usize, max.map_or(usize::MAX, |x| x as usize))
                } else if *min == 0 && *max == Some(1) {
                    let a = self.emit(node, tail)?;
                    return self.split(a, tail);
                } else {
                    return None;
                }
            }
            _ => (mask(n)?, 1, 1),
        };
        if min != max && set & tail.first != 0 { return None; }
        if tail.needs_word && (0..128u8).any(|b| set & (1 << b) != 0 && !word(b)) {
            return None;
        }
        self.code.push(Op::Run { set: table(set), min, max, next: tail.pc });
        Some(Tail {
            pc: self.code.len() - 1,
            first: if min == 0 { set | tail.first } else { set },
            needs_word: min == 0 && tail.needs_word,
        })
    }
}

fn word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn ascii_line(h: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if h.len() >= 16 {
        use std::arch::x86_64::*;
        let last = h.len() - 16;
        let mut i = 0;
        loop {
            let invalid = unsafe {
                let v = _mm_loadu_si128(h[i..].as_ptr().cast());
                let lf = _mm_cmpeq_epi8(v, _mm_set1_epi8(b'\n' as i8));
                _mm_movemask_epi8(_mm_or_si128(v, lf))
            };
            if invalid != 0 { return false; }
            if i == last { return true; }
            i = (i + 16).min(last);
        }
    }
    h.iter().all(|&b| b < 128 && b != b'\n')
}

impl Program {
    pub(super) fn compile(node: &Node) -> Option<Self> {
        let Node::Concat(nodes) = ungroup(node) else { return None };
        let mut body = nodes.as_slice();
        let start = if let Some(m) = edge(body.first()?, Look::StartLine) {
            body = &body[1..];
            if m == 0 { Start::Anchor } else { Start::After(m) }
        } else if matches!(ungroup(body.first()?), Node::Look(Look::NotWord)) {
            body = &body[1..];
            Start::InsideWord
        } else {
            Start::Anywhere
        };
        let (op, first, needs_word) = if let Some(m) = edge(body.last()?, Look::EndLine) {
            body = &body[..body.len()-1];
            (Op::End(m), m, false)
        } else if matches!(ungroup(body.last()?), Node::Look(Look::Word)) {
            body = &body[..body.len()-1];
            (Op::WordEnd, 0, true)
        } else {
            (Op::Accept, 0, false)
        };
        if !body.iter().any(|n| super::min_bytes(n) > 0) { return None; }
        let mut c = Compiler { code: vec![op], splits: 0 };
        let tail = body.iter().rev().try_fold(Tail { pc: 0, first, needs_word }, |t, n| c.emit(n, t))?;
        if tail.needs_word || tail.first == 0 { return None; }
        let starts = match start { Start::After(m) => m, _ => tail.first };
        let low = starts.trailing_zeros() as u8;
        let high = 127 - starts.leading_zeros() as u8;
        let pair = (starts.count_ones() == 2).then_some((low, high));
        let range = (starts.count_ones() == u32::from(high - low) + 1)
            .then_some(AsciiRun { low, width: high - low, len: 1 });
        let required = match ungroup(body.last()?) {
            Node::Class(r) if r.iter().all(|&(_, b)| b < 128) => {
                let m = mask(body.last()?)?;
                (1..=2).contains(&m.count_ones()).then(|| (m.trailing_zeros() as u8, 127 - m.leading_zeros() as u8))
            }
            _ => None,
        };
        let whole_chars = matches!(start, Start::Anchor) && matches!(c.code[0], Op::End(0))
            && body.len() == 1 && matches!(ungroup(&body[0]), Node::Repeat { node, .. }
                if matches!(ungroup(node), Node::Any { .. }));
        let single_word_run = c.code.len() == 2 && needs_word && matches!(start, Start::Anywhere);
        let adjacent = match start {
            Start::After(_) if pair.is_none() => Adjacent::new(starts, tail.first),
            Start::InsideWord => {
                if let [a, b, ..] = body {
                    mask(a).and_then(|m| first_mask(b).and_then(|n| Adjacent::new(m, n)))
                } else { None }
            }
            _ => None,
        };
        let token = matches!((&start, c.code.as_slice()),
            (Start::After(left), [Op::End(right), Op::Run { min: 1.., .. }])
                if left == right && !*left == tail.first);
        let separators = if token && matches!(c.code[1], Op::Run { min: 4.., .. }) {
            Separators::compile(nodes)
        } else { None };
        Some(Self {
            separators, token, adjacent, whole_chars,
            code: c.code, start, initial: tail.first, entry: tail.pc, first: table(starts), range, pair,
            required, single_word_run,
        })
    }

    fn attempt(&self, mut pc: usize, h: &[u8], mut i: usize, budget: &mut usize) -> bool {
        loop {
            match &self.code[pc] {
                Op::Run { set, min, max, next } => {
                    let from = i;
                    let end = h.len().min(i.saturating_add(*max));
                    while i < end && set[h[i] as usize] { i += 1; }
                    *budget = budget.saturating_sub(i - from);
                    if i - from < *min { return false; }
                    pc = *next;
                }
                Op::Split(a, b) => {
                    if self.attempt(*a, h, i, budget) { return true; }
                    pc = *b;
                }
                Op::Accept => return true,
                Op::End(set) => return i == h.len() || set & (1 << h[i]) != 0,
                Op::WordEnd => return i == h.len() || !word(h[i]),
            }
        }
    }

    pub(super) fn is_match(&self, h: &[u8]) -> Option<bool> {
        if let Some((a, b)) = self.required {
            let found = if a == b { memchr::memchr(a, h) } else { memchr::memchr2(a, b, h) };
            if found.is_none() { return Some(false); }
        }
        if self.whole_chars {
            let Op::Run { min, max, .. } = self.code[self.entry] else { unreachable!() };
            if ascii_line(h) { return Some((min..=max).contains(&h.len())); }
            if memchr::memchr(b'\n', h).is_some() { return None; }
            return Some(std::str::from_utf8(h).is_ok_and(|s| (min..=max).contains(&s.chars().count())));
        }
        if self.token {
            let Op::Run { set, min, max, .. } = &self.code[self.entry] else { unreachable!() };
            if let Some(sep) = &self.separators { return sep.search(h, *min, *max); }
            let mut count = 0;
            for &b in h {
                if b >= 128 || b == 10 { return None; }
                if set[b as usize] {
                    count += 1;
                } else {
                    if (*min..=*max).contains(&count) { return Some(true); }
                    count = 0;
                }
            }
            return Some((*min..=*max).contains(&count));
        }
        if !ascii_line(h) { return None; }
        if self.single_word_run {
            let Op::Run { set, min, .. } = &self.code[self.entry] else { unreachable!() };
            let mut end = *min;
            'scan: while end <= h.len() {
                for i in (end - min..end).rev() {
                    if !set[h[i] as usize] {
                        end = i + 1 + min;
                        continue 'scan;
                    }
                }
                while end < h.len() && set[h[end] as usize] { end += 1; }
                if end == h.len() || !word(h[end]) { return Some(true); }
                end += 1 + min;
            }
            return Some(false);
        }
        let mut budget = h.len().saturating_mul(4);
        if matches!(self.start, Start::Anchor) {
            return Some(self.attempt(self.entry, h, 0, &mut budget));
        }
        let after = matches!(self.start, Start::After(_));
        if after && !h.is_empty() && self.initial & (1 << h[0]) != 0
            && self.attempt(self.entry, h, 0, &mut budget) {
            return Some(true);
        }
        if let Some(adjacent) = &self.adjacent {
            return adjacent.search(h, |p| {
                if budget == 0 { return None; }
                if !self.first[h[p] as usize] { return Some(false); }
                if !after && (p > 0 && word(h[p-1])) != word(h[p]) { return Some(false); }
                Some(self.attempt(self.entry, h, p + usize::from(after), &mut budget))
            });
        }
        let mut i = 0;
        while i < h.len() {
            if budget == 0 { return None; }
            let found = if let Some((a, b)) = self.pair {
                memchr::memchr2(a, b, &h[i..]).map(|p| p + i)
            } else if let Some(range) = &self.range {
                range.find(h, i)
            } else {
                h[i..].iter().position(|&b| self.first[b as usize]).map(|p| p + i)
            };
            let Some(p) = found else { break };
            if (!matches!(self.start, Start::InsideWord) || (p > 0 && word(h[p-1])) == word(h[p]))
                && self.attempt(self.entry, h, p + usize::from(after), &mut budget) {
                return Some(true);
            }
            i = p + 1;
        }
        Some(false)
    }
}

fn first_mask(n: &Node) -> Option<u128> {
    match ungroup(n) {
        Node::Repeat { node, min: 1.., .. } => mask(node),
        n => mask(n),
    }
}

struct Adjacent {
    left: (u8, u8),
    right: (u8, u8),
}

impl Adjacent {
    fn new(a: u128, b: u128) -> Option<Self> {
        let bounds = |m: u128| {
            let low = m.trailing_zeros() as u8;
            (low, 127 - m.leading_zeros() as u8 - low)
        };
        if a == 0 || b == 0 { return None; }
        Some(Self { left: bounds(a), right: bounds(b) })
    }

    fn search(&self, h: &[u8], mut check: impl FnMut(usize) -> Option<bool>) -> Option<bool> {
        #[cfg(target_arch = "x86_64")]
        if h.len() >= 17 {
            use std::arch::x86_64::*;
            let mut i = 0;
            loop {
                let mut candidates = unsafe {
                    let fits = |p: *const u8, (low, width): (u8, u8)| {
                        let d = _mm_sub_epi8(_mm_loadu_si128(p.cast()), _mm_set1_epi8(low as i8));
                        _mm_cmpeq_epi8(d, _mm_min_epu8(d, _mm_set1_epi8(width as i8)))
                    };
                    let p = h.as_ptr().add(i);
                    _mm_movemask_epi8(_mm_and_si128(fits(p, self.left), fits(p.add(1), self.right))) as u32
                };
                while candidates != 0 {
                    if check(i + candidates.trailing_zeros() as usize)? { return Some(true); }
                    candidates &= candidates - 1;
                }
                if i == h.len() - 17 { return Some(false); }
                i = (i + 16).min(h.len() - 17);
            }
        }
        for (i, pair) in h.windows(2).enumerate() {
            if pair[0].wrapping_sub(self.left.0) <= self.left.1
                && pair[1].wrapping_sub(self.right.0) <= self.right.1 && check(i)? {
                return Some(true);
            }
        }
        Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Flags, Regex};

    #[test]
    fn ascii_line_checks_all_lanes_and_tails() {
        for len in 0..=96 {
            let mut bytes = vec![b' '; len];
            assert!(ascii_line(&bytes));
            for i in 0..len {
                for b in [0, 9, 10, 13, 127, 128, 255] {
                    bytes[i] = b;
                    assert_eq!(ascii_line(&bytes), b < 128 && b != 10, "len={len}, i={i}, b={b}");
                }
                bytes[i] = b' ';
            }
        }
    }

    #[test]
    fn whole_chars_counts_scalars_and_defers_newlines() {
        let re = Regex::new(r"^.{16,32}$", Flags::default()).unwrap();
        let vm = Program::compile(&re.ast).unwrap();
        assert!(vm.whole_chars);
        for len in [15, 16, 17, 31, 32, 33] {
            for c in ["a", "ä", "名", "🚀"] {
                assert_eq!(vm.is_match(c.repeat(len).as_bytes()), Some((16..=32).contains(&len)));
            }
        }
        assert_eq!(vm.is_match(b"0123456789abcdef\n"), None);
        assert_eq!(vm.is_match(b"0123456789abcdef\xff"), Some(false));
    }

    #[test]
    fn overlapping_starts_are_bounded() {
        let re = Regex::new(r"[a-z]+[0-9]\b", Flags::default()).unwrap();
        let vm = Program::compile(&re.ast).unwrap();
        let hay = vec![b'a'; 1 << 20];
        assert_eq!(vm.is_match(&hay), None);
    }

    #[test]
    fn compact_instructions_agree_with_span_search() {
        for pattern in [
            r"[a-z]{3}\b", r"[a-z]{2,4}\b", r"\B[a-z][0-9]+", r"(?:^|,)\w+[=:]",
            r"^\s*(?:[AB]+|[CD]+)\s*[(]", r"^.{1,3}$", r"[0-9]+(?:[.]\d+)?(?:$|[,])",
            r"\B[ab][0-9]+\b", r"[a-z]{2,4}(?:$|[,.])", r"(?:^|[ ,])\d+(?:$|[ ,])",
        ] {
            for ci in [false, true] {
                let re = Regex::new(pattern, Flags { ci, ..Flags::default() }).unwrap();
                let vm = Program::compile(&re.ast).unwrap();
                let check = |hay: &[u8]| {
                    if let Some(hit) = vm.is_match(hay) {
                        assert_eq!(hit, re.find_at(hay, 0).is_some(), "{pattern} ci={ci} {hay:?}");
                    }
                };
                for s in ["abcD", "abcD xyz", "abcdef", "ABC(", "a, bb:", "a1.2,", "πππ", "a\nb"] {
                    check(s.as_bytes());
                }
                let bytes = b"aA1 .,_=";
                for mut i in 0..bytes.len().pow(4) {
                    let mut h = [0; 4];
                    for b in &mut h {
                        *b = bytes[i % bytes.len()];
                        i /= bytes.len();
                    }
                    check(&h);
                }
            }
        }
    }

    #[test]
    fn ambiguous_runs_keep_backtracking() {
        for pattern in [r"[a-z]+[ab]", r"\w+\s*[a-z]", r"\w*\b", r"[a-z]{1,3}(?:[ab]|[0-9])"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            assert!(Program::compile(&re.ast).is_none(), "{pattern}");
        }
    }
}

pub(super) struct Alternating {
    kind: Box<[u8]>,
    min: usize,
}

impl Alternating {
    pub(super) fn compile(node: &Node) -> Option<Box<Self>> {
        fn plus(n: &Node) -> Option<&class::Ranges> {
            let Node::Repeat { node, min: 1, max: None, .. } = ungroup(n) else { return None };
            let Node::Class(r) = ungroup(node) else { return None };
            Some(r)
        }
        let Node::Concat(ns) = node else { return None };
        let [Node::Repeat { node, min: min @ 1.., .. }, last] = ns.as_slice() else { return None };
        let Node::Concat(pair) = ungroup(node) else { return None };
        let [a,b] = pair.as_slice() else { return None };
        let (a,b) = (plus(a)?, plus(b)?);
        if a != plus(last)? || !class::intersect(a,b).is_empty() { return None; }
        let mut kind = vec![0u8; 65536];
        for (id,ranges) in [(1,a),(2,b)] {
            for &(lo,hi) in ranges {
                if lo > 65535 { break; }
                kind[lo as usize..=hi.min(65535) as usize].fill(id);
            }
        }
        kind[10] = 3;
        Some(Box::new(Self { kind: kind.into_boxed_slice(), min: *min as usize }))
    }

    pub(super) fn search(&self, h: &[u8]) -> Option<bool> {
        let mut count = 0;
        let mut prev = 0;
        let mut i = 0;
        while i < h.len() {
            let b = h[i];
            let kind = if b < 128 {
                i += 1;
                self.kind[b as usize]
            } else {
                let (c,len) = super::exec::decode(h,i)?;
                i += len;
                *self.kind.get(c as usize)?
            };
            if kind == prev { continue; }
            match kind {
                1 => {
                    count += 1;
                    if count > self.min { return Some(true); }
                }
                2 => {}
                0 => count = 0,
                _ => return None,
            }
            prev = kind;
        }
        Some(false)
    }
}

struct Separators {
    lead: [bool; 256],
    ranges: class::Ranges,
}

impl Separators {
    fn compile(nodes: &[Node]) -> Option<Box<Self>> {
        fn delimiter(n: &Node) -> Option<&class::Ranges> {
            let Node::Alt(v) = ungroup(n) else { return None };
            let [a,b] = v.as_slice() else { return None };
            match (ungroup(a),ungroup(b)) {
                (Node::Look(_),Node::Class(r)) | (Node::Class(r),Node::Look(_)) => Some(r),
                _ => None,
            }
        }
        let [left, run, right] = nodes else { return None };
        let Node::Repeat { node, .. } = ungroup(run) else { return None };
        let Node::Class(body) = ungroup(node) else { return None };
        let ranges = delimiter(left)?;
        if ranges != delimiter(right)? || class::complement(ranges) != *body { return None; }
        let mut lead = [false;256];
        let first = |c| char::from_u32(c).map(|v| v.encode_utf8(&mut [0;4]).as_bytes()[0]);
        for &(lo,hi) in ranges {
            lead[first(lo)? as usize..=first(hi)? as usize].fill(true);
        }
        lead[10] = true;
        Some(Box::new(Self { lead, ranges: ranges.clone() }))
    }

    fn search(&self, h: &[u8], min: usize, max: usize) -> Option<bool> {
        let mut start = 0;
        let mut i = 0;
        loop {
            while i < h.len() && !self.lead[h[i] as usize] { i += 1; }
            let mut width = 1;
            if i < h.len() {
                if h[i] == 10 { return None; }
                if h[i] >= 128 {
                    let (c,n) = super::exec::decode(h,i)?;
                    if !class::contains(&self.ranges,c) {
                        i += n;
                        continue;
                    }
                    width = n;
                }
            }
            if i-start >= min && i-start <= max.saturating_mul(4) {
                let bytes = &h[start..i];
                let len = if bytes.is_ascii() { bytes.len() } else {
                    std::str::from_utf8(bytes).ok()?.chars().count()
                };
                if (min..=max).contains(&len) { return Some(true); }
            }
            if i == h.len() { return Some(false); }
            i += width;
            start = i;
        }
    }
}
