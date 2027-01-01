pub mod class;
mod anchored;
mod dfa;
mod exec;
mod precheck;
mod pike;
pub(crate) mod stream;
mod lazy;
mod packed;
mod scalar;
#[cfg(target_arch = "x86_64")]
mod range;
#[cfg(target_arch = "x86_64")]
mod sequence;
mod pivot;
mod reverse;
mod delimited;
mod runs;
pub mod parse;
mod tables;

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    StartLine,
    EndLine,
    StartText,
    EndText,
    Word,
    NotWord,
    WordStart,
    WordEnd,
    NotPrevWord,
    NotNextWord,
}

#[derive(Clone, Debug)]
pub enum Node {
    Empty,
    Lit { c: char, ci: bool },
    Class(class::Ranges),
    Any { nl: bool },
    Look(Look),
    Group { node: Box<Node>, cap: Option<usize> },
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
    Backref { group: usize, ci: bool },
    Around { node: Box<Node>, ahead: bool, negate: bool },
    Atomic(Box<Node>),
}

#[derive(Clone, Copy, Default)]
pub struct Flags {
    pub ci: bool,
    pub word: bool,
    pub pcre: bool,
    pub multiline: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SearchMode {
    Line,
    Anchored,
    Multiline,
}

pub struct Regex {
    pub mode: SearchMode,
    min_bytes: usize,
    pub(crate) prog: exec::Prog,
    pub groups: usize,
    names: HashMap<String, usize>,
    pub ast: Node,
    literal: Option<Vec<Literal>>,
    exact_literal: bool,
    line_filter: Option<LineFilter>,
    shared_prefix: Option<memchr::memmem::Finder<'static>>,
    folded: Option<Folded>,
    ascii_run: Option<AsciiRun>,
    ascii_subset: Option<AsciiRun>,
    dfa: Option<dfa::Dfa>,
    edges: Option<LineEdges>,
    special: Option<Special>,
    precheck: precheck::Precheck,
}

enum Special {
    Boundary(anchored::Boundary),
    Anchored(anchored::Anchored),
    Alternating(Box<runs::Alternating>),
    WordPrefix(memchr::memmem::Finder<'static>),
    #[cfg(target_arch = "x86_64")]
    LiteralPair(memchr::arch::x86_64::sse2::packedpair::Finder),
    #[cfg(target_arch = "x86_64")]
    Sequence(Box<sequence::Sequence>),
    Reverse(Box<reverse::Reverse>),
    Packed(Box<packed::Packed>),
    Scalar(scalar::Run),
    Pivot(Box<pivot::Pivot>),
    Delimited(Box<delimited::Delimited>),
    Required(u8, u8),
    Suffix(precheck::Suffix),
}

fn sequence(node: &Node) -> Option<Special> {
    #[cfg(target_arch = "x86_64")]
    { sequence::Sequence::compile(node).map(Special::Sequence) }
    #[cfg(not(target_arch = "x86_64"))]
    { let _ = node; None }
}

fn word_prefix(prog: &exec::Prog) -> Option<Special> {
    use exec::Inst;
    if !prog.memo || !matches!(prog.insts.get(1), Some(Inst::Look(Look::Word))) { return None; }
    let bytes: Vec<u8> = prog.insts[2..].iter().map_while(|inst| match inst {
        Inst::Byte(b) => Some(*b),
        _ => None,
    }).collect();
    (bytes.len() >= 3).then(|| Special::WordPrefix(memchr::memmem::Finder::new(&bytes).into_owned()))
}

fn required_pair(n: &Node) -> Option<Special> {
    match n {
        Node::Concat(ns) => ns.iter().rev().find_map(required_pair),
        Node::Group { node, .. } | Node::Repeat { node, min: 1.., .. } => required_pair(node),
        Node::Class(r) => match r.as_slice() {
            &[(a,b)] if b < 128 && b == a+1 => Some(Special::Required(a as u8,b as u8)),
            &[(a,b),(c,d)] if d < 128 && a == b && c == d => Some(Special::Required(a as u8,c as u8)),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Clone)]
struct Literal {
    finder: Option<memchr::memmem::Finder<'static>>,
    bytes: Vec<u8>,
    ci: bool,
}

struct AsciiRun {
    low: u8,
    width: u8,
    len: usize,
}

fn min_bytes(node: &Node) -> usize {
    match node {
        Node::Lit { c, ci: false } => c.len_utf8(),
        Node::Lit { .. } | Node::Class(_) | Node::Any { .. } => 1,
        Node::Group { node, .. } => min_bytes(node),
        Node::Concat(v) => v.iter().map(min_bytes).fold(0, usize::saturating_add),
        Node::Alt(v) => v.iter().map(min_bytes).min().unwrap_or(0),
        Node::Repeat { node, min, .. } => min_bytes(node).saturating_mul(*min as usize),
        _ => 0,
    }
}

impl AsciiRun {
    fn compile(n: &Node) -> Option<Self> {
        let Node::Repeat { node, min, .. } = n else { return None };
        Self::from_class(node, *min as usize)
    }

    fn ascii_subset(n: &Node) -> Option<Self> {
        let (node, len) = match n {
            Node::Repeat { node, min: min @ 1.., .. } => (node.as_ref(), *min as usize),
            Node::Class(_) => (n, 1),
            _ => return None,
        };
        let Node::Class(r) = node else { return None };
        let &(lo, hi) = r.first()?;
        if hi >= 128 || (lo..=hi).contains(&10) || r.get(1)?.0 < 128 {
            return None;
        }
        Some(Self { low: lo as u8, width: (hi - lo) as u8, len })
    }

    fn from_class(node: &Node, len: usize) -> Option<Self> {
        let Node::Class(ranges) = node else { return None };
        let &[(lo, hi)] = ranges.as_slice() else { return None };
        if len == 0 || hi >= 128 || (lo..=hi).contains(&10) {
            return None;
        }
        Some(Self { low: lo as u8, width: (hi - lo) as u8, len })
    }

    fn find(&self, hay: &[u8], mut start: usize) -> Option<usize> {
        #[cfg(target_arch = "x86_64")]
        if self.len <= 16 && hay.len().saturating_sub(start) >= 64 {
            if is_x86_feature_detected!("avx512bw") && is_x86_feature_detected!("avx512f") {
                if let Some(at) = unsafe { self.avx512(hay, &mut start) } { return Some(at); }
            } else if self.len <= 8 && is_x86_feature_detected!("avx2") {
                if let Some(at) = unsafe { self.avx2(hay, &mut start) } { return Some(at); }
            }
        }
        if self.len == 1 {
            let bytes = hay.get(start..)?;
            #[cfg(target_arch = "x86_64")]
            let bytes = {
                use std::arch::x86_64::*;
                let mut chunks = bytes.chunks_exact(16);
                for chunk in &mut chunks {
                    let mask = unsafe {
                        let v = _mm_loadu_si128(chunk.as_ptr().cast());
                        let offset = _mm_sub_epi8(v, _mm_set1_epi8(self.low as i8));
                        let capped = _mm_min_epu8(offset, _mm_set1_epi8(self.width as i8));
                        _mm_movemask_epi8(_mm_cmpeq_epi8(offset, capped))
                    };
                    if mask != 0 {
                        return Some(start + mask.trailing_zeros() as usize);
                    }
                    start += 16;
                }
                chunks.remainder()
            };
            return bytes.iter().position(|b| b.wrapping_sub(self.low) <= self.width).map(|i| start + i);
        }
        let last = hay.len().checked_sub(self.len)?;
        'window: while start <= last {
            for i in (start..start + self.len).rev() {
                if hay[i].wrapping_sub(self.low) > self.width {
                    start = i + 1;
                    continue 'window;
                }
            }
            return Some(start);
        }
        None
    }
}

fn exact_literal(n: &Node) -> bool {
    match n {
        Node::Lit { ci: false, .. } => true,
        Node::Concat(v) => !v.is_empty() && v.iter().all(|n| matches!(n, Node::Lit { ci: false, .. })),
        Node::Alt(v) => v.iter().all(exact_literal),
        Node::Group { node, .. } => exact_literal(node),
        _ => false,
    }
}

fn literal_pair(lits: &[Literal]) -> Option<Special> {
    #[cfg(not(target_arch = "x86_64"))]
    { let _ = lits; None }
    #[cfg(target_arch = "x86_64")]
    {
        use memchr::arch::{all::packedpair::Pair, x86_64::sse2::packedpair::Finder};

        let [lit] = lits else { return None };
        let needle = &lit.bytes;
        let prefix = needle.len().saturating_sub(15);
        let pair = Pair::new(&needle[..prefix])?;
        Finder::with_pair(needle, pair).map(Special::LiteralPair)
    }
}

fn shared_prefix(lits: &[Literal]) -> Option<memchr::memmem::Finder<'static>> {
    if lits.len() < 2 || lits.iter().any(|l| l.ci || l.bytes.len() > 128) {
        return None;
    }
    let mut prefix = lits[0].bytes.as_slice();
    for lit in &lits[1..] {
        let n = prefix.iter().zip(&lit.bytes).take_while(|(a, b)| a == b).count();
        if n < 3 {
            return None;
        }
        prefix = &prefix[..n];
    }
    Some(memchr::memmem::Finder::new(prefix).into_owned())
}

pub struct RangePair {
    pub first: [u8; 2],
    pub second: [u8; 2],
    pub ascii: bool,
    runs: Option<AdjacentRuns>,
}

struct AdjacentRuns {
    before: AsciiRun,
    after: AsciiRun,
    offset: usize,
}

impl AdjacentRuns {
    fn compile(items: &[Node], pair_index: usize) -> Option<Self> {
        let [left, Node::Lit { c, ci: false }, right] = items else { return None };
        if !c.is_ascii_punctuation() { return None; }
        let run = |node: &Node| match node {
            Node::Class(_) => AsciiRun::from_class(node, 1),
            _ => AsciiRun::compile(node).filter(|r| r.len <= 16),
        };
        Some(Self { before: run(left)?, after: run(right)?, offset: usize::from(pair_index == 0) })
    }

    #[inline]
    fn accepts(&self, data: &[u8], at: usize) -> bool {
        let center = at + self.offset;
        let (left, right) = (&self.before, &self.after);
        if center < left.len || center + 1 + right.len > data.len() { return false; }
        data[center-left.len..center].iter().all(|x| x.wrapping_sub(left.low) <= left.width)
            && data[center+1..center+1+right.len].iter().all(|x| x.wrapping_sub(right.low) <= right.width)
    }
}

impl RangePair {
    #[inline]
    pub fn accepts(&self, data: &[u8], at: usize) -> bool {
        self.runs.as_ref().is_none_or(|runs| runs.accepts(data, at))
    }

    pub fn exact(&self) -> bool {
        self.runs.is_some()
    }
}

struct AdjacentClass {
    before: bool,
    min: usize,
    allowed: u128,
}

impl AdjacentClass {
    fn compile(node: &Node, lit: &Literal) -> Option<Self> {
        let Node::Concat(items) = node else { return None };
        if lit.ci || lit.bytes.len() > 32 || lit.bytes.contains(&b'\n') { return None; }
        let (before, edge, body) = match items.as_slice() {
            [edge, body @ ..] if matches!(edge, Node::Class(_) | Node::Repeat { .. }) => (true, edge, body),
            [body @ .., edge] => (false, edge, body),
            _ => return None,
        };
        if body.is_empty() || !body.iter().all(|n| matches!(n, Node::Lit { ci: false, .. })) { return None; }
        let (edge, min) = match edge {
            Node::Repeat { node, min: min @ 1..=64, .. } => (node.as_ref(), *min as usize),
            _ => (edge, 1),
        };
        let Node::Class(ranges) = edge else { return None };
        if ranges.iter().any(|&(_, hi)| hi > 127) || class::contains(ranges, 10) { return None; }
        let allowed = (0..128).fold(0, |bits, c| bits | ((class::contains(ranges, c) as u128) << c));
        Some(Self { before, min, allowed })
    }

    fn find(&self, lit: &Literal, h: &[u8], from: usize) -> Option<usize> {
        let finder = lit.finder.as_ref()?;
        let mut at = if self.before { from.checked_add(self.min)? } else { from };
        let end = if self.before { h.len() } else { h.len().checked_sub(self.min)? };
        while let Some(i) = finder.find(h.get(at..end)?) {
            at += i;
            let start = if self.before { at - self.min } else { at + lit.bytes.len() };
            if h[start..start + self.min].iter().all(|&b| b < 128 && self.allowed & (1 << b) != 0) {
                return Some(at);
            }
            at += 1;
        }
        None
    }
}

enum LineFilter {
    Adjacent(AdjacentClass),
    Suffix(memchr::memmem::Finder<'static>),
    EndByte(u8),
    Pair(RangePair),
}

impl LineFilter {
    fn compile(node: &Node, lits: &[Literal]) -> Option<Self> {
        if lits.len() == 1 {
            if let Some(test) = AdjacentClass::compile(node, &lits[0]) {
                return Some(Self::Adjacent(test));
            }
            if lits[0].bytes.len() != 1 { return None; }
            let Node::Concat(items) = node else { return None };
            return items.windows(2).enumerate().filter_map(|(index, pair)| {
                let (a, aa) = Self::range(&pair[0])?;
                let (b, ba) = Self::range(&pair[1])?;
                Some((a, b, aa && ba, index))
            }).min_by_key(|&(a, b, _, _)| Self::weight(a) * Self::weight(b))
                .map(|(first, second, ascii, index)| Self::Pair(RangePair {
                    first, second, ascii, runs: AdjacentRuns::compile(items, index),
                }));
        }
        if let Node::Concat(items) = node {
            if let Some(Node::Lit { c, ci: false }) = items.last() {
                if c.is_ascii_punctuation() { return Some(Self::EndByte(*c as u8)); }
            }
        }
        if lits.len() < 2 || lits.iter().any(|l| l.ci || l.bytes.len() > 128) { return None; }
        let mut suffix = lits[0].bytes.as_slice();
        for lit in &lits[1..] {
            let n = suffix.iter().rev().zip(lit.bytes.iter().rev()).take_while(|(a, b)| a == b).count();
            if n < 3 { return None; }
            suffix = &suffix[suffix.len() - n..];
        }
        Some(Self::Suffix(memchr::memmem::Finder::new(suffix).into_owned()))
    }

    fn weight([lo, w]: [u8; 2]) -> u32 {
        if w > 0 {
            return (w as u32 + 1) * 8;
        }
        match lo {
            b'_' | b'.' | b'-' | b'/' | b',' | b'(' | b')' | b';' | b':' | b'*' | b'=' => 8,
            b'[' | b']' | b'{' | b'}' | b'<' | b'>' | b'"' | b'\'' | b'&' | b'|' | b'+' => 4,
            _ => 1,
        }
    }

    fn range(n: &Node) -> Option<([u8; 2], bool)> {
        let n = match n {
            Node::Repeat { node, min: 1.., .. } => node.as_ref(),
            other => other,
        };
        match n {
            Node::Lit { c, ci: false } if c.is_ascii_punctuation() => Some(([*c as u8, 0], true)),
            Node::Class(r) => {
                let &(lo, hi) = r.first()?;
                if hi >= 128 || (lo..=hi).contains(&10) || r.get(1).is_some_and(|x| x.0 < 128) { return None; }
                Some(([lo as u8, (hi - lo) as u8], r.len() == 1))
            }
            _ => None,
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn pair_avx2(hay: &[u8], [a, aw]: [u8; 2], [b, bw]: [u8; 2], ascii: bool) -> Option<usize> {
        use std::arch::x86_64::*;
        let va = _mm256_set1_epi8(a as i8);
        let vaw = _mm256_set1_epi8(aw as i8);
        let vb = _mm256_set1_epi8(b as i8);
        let vbw = _mm256_set1_epi8(bw as i8);
        let mut at = 0;
        while hay.len().saturating_sub(at) >= 33 {
            let x = _mm256_loadu_si256(hay[at..].as_ptr().cast());
            let y = _mm256_loadu_si256(hay[at + 1..].as_ptr().cast());
            let ox = _mm256_sub_epi8(x, va);
            let oy = _mm256_sub_epi8(y, vb);
            let mx = _mm256_cmpeq_epi8(ox, _mm256_min_epu8(ox, vaw));
            let my = _mm256_cmpeq_epi8(oy, _mm256_min_epu8(oy, vbw));
            let both = _mm256_and_si256(mx, my);
            let mask = _mm256_movemask_epi8(if ascii { both } else { _mm256_or_si256(x, both) });
            if mask != 0 {
                return Some(at + mask.trailing_zeros() as usize);
            }
            at += 32;
        }
        hay[at..].windows(2).position(|w| (!ascii && w[0] >= 128) ||
            w[0].wrapping_sub(a) <= aw && w[1].wrapping_sub(b) <= bw).map(|i| at + i)
    }

    fn pair(hay: &[u8], [a, aw]: [u8; 2], [b, bw]: [u8; 2], ascii: bool) -> Option<usize> {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") && hay.len() >= 33 {
            return unsafe { Self::pair_avx2(hay, [a, aw], [b, bw], ascii) };
        }
        #[cfg(not(target_arch = "x86_64"))]
        let at = 0;
        #[cfg(target_arch = "x86_64")]
        let mut at = 0;
        #[cfg(target_arch = "x86_64")]
        while hay.len().saturating_sub(at) >= 17 {
            use std::arch::x86_64::*;
            let mask = unsafe {
                let x = _mm_loadu_si128(hay[at..].as_ptr().cast());
                let y = _mm_loadu_si128(hay[at+1..].as_ptr().cast());
                let within = |v, low: u8, width: u8| {
                    let off = _mm_sub_epi8(v, _mm_set1_epi8(low as i8));
                    _mm_cmpeq_epi8(off, _mm_min_epu8(off, _mm_set1_epi8(width as i8)))
                };
                let both = _mm_and_si128(within(x, a, aw), within(y, b, bw));
                _mm_movemask_epi8(if ascii { both } else { _mm_or_si128(x, both) })
            };
            if mask != 0 { return Some(at + mask.trailing_zeros() as usize); }
            at += 16;
        }
        hay[at..].windows(2).position(|w| (!ascii && w[0] >= 128) ||
            w[0].wrapping_sub(a) <= aw && w[1].wrapping_sub(b) <= bw).map(|i| at + i)
    }
}

fn find_shared(prefix: &memchr::memmem::Finder<'_>, lits: &[Literal], hay: &[u8], from: usize) -> Option<usize> {
    let mut at = from;
    while let Some(i) = prefix.find(hay.get(at..)?) {
        at += i;
        if lits.iter().any(|l| hay[at..].starts_with(&l.bytes)) {
            return Some(at);
        }
        at += 1;
    }
    None
}

struct Folded {
    bytes: Vec<u8>,
    extra_at: Option<usize>,
    extras: Vec<memchr::memmem::Finder<'static>>,
}

impl Folded {
    fn compile(node: &Node) -> Option<Self> {
        let nodes = match node {
            Node::Concat(nodes) => nodes.as_slice(),
            _ => std::slice::from_ref(node),
        };
        let mut bytes = Vec::new();
        let mut extras = Vec::new();
        let mut extra_at = None;
        let mut ci = false;
        for n in nodes {
            match n {
                Node::Lit { c, ci: fold } if c.is_ascii() && (*fold || !c.is_ascii_alphabetic()) => {
                    bytes.push(c.to_ascii_lowercase() as u8);
                    ci |= *fold;
                }
                Node::Class(ranges) => {
                    let &[(upper, _), (lower, _), (extra, _)] = ranges.as_slice() else { return None };
                    if lower >= 128 || extra < 128 || upper != (lower as u8).to_ascii_uppercase() as u32
                        || ranges.iter().any(|(a, b)| a != b) {
                        return None;
                    }
                    extra_at = if extras.is_empty() { Some(bytes.len()) } else { None };
                    if !extras.contains(&extra) {
                        if extras.len() >= 2 {
                            return None;
                        }
                        extras.push(extra);
                    }
                    bytes.push(lower as u8);
                    ci = true;
                }
                _ => return None,
            }
        }
        if !ci {
            return None;
        }
        let extras = extras.into_iter().map(|c| {
            let mut buf = [0; 4];
            let ch = char::from_u32(c).unwrap().encode_utf8(&mut buf);
            memchr::memmem::Finder::new(ch.as_bytes()).into_owned()
        }).collect();
        Some(Self { bytes, extras, extra_at })
    }

    fn for_data(&self, data: &[u8]) -> Option<&[u8]> {
        (self.extras.is_empty() || (data.len() <= 128 && data.is_ascii())
            || !self.extras.iter().any(|f| f.find(data).is_some())).then_some(&self.bytes)
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn folded_avx2(needle: &[u8], hay: &[u8], mut at: usize) -> Option<usize> {
    use std::arch::x86_64::*;
    let last = hay.len() - needle.len() - 31;
    let fold = _mm256_set1_epi8(32);
    let first = _mm256_set1_epi8((needle[0] | 32) as i8);
    let end = _mm256_set1_epi8((needle[needle.len() - 1] | 32) as i8);
    loop {
        let p = hay.as_ptr().add(at);
        let a = _mm256_loadu_si256(p.cast());
        let b = _mm256_loadu_si256(p.add(needle.len() - 1).cast());
        let l = _mm256_cmpeq_epi8(_mm256_or_si256(a, fold), first);
        let r = _mm256_cmpeq_epi8(_mm256_or_si256(b, fold), end);
        let mut hits = _mm256_movemask_epi8(_mm256_and_si256(l, r)) as u32;
        while hits != 0 {
            let i = at + hits.trailing_zeros() as usize;
            if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                return Some(i);
            }
            hits &= hits - 1;
        }
        if at == last { return None; }
        at = (at + 32).min(last);
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn folded_find(needle: &[u8], hay: &[u8], mut at: usize) -> Option<usize> {
    use std::arch::x86_64::*;
    let last = hay.len().checked_sub(needle.len())?;
    if at > last || needle.is_empty() { return None; }
    if last - at < 15 { return find_lit(needle, true, hay, at); }
    if last - at >= 63 && std::arch::is_x86_feature_detected!("avx2") {
        return unsafe { folded_avx2(needle, hay, at) };
    }
    unsafe {
        let lower = _mm_set1_epi8(32);
        let first = _mm_set1_epi8((needle[0] | 32) as i8);
        let end = _mm_set1_epi8((needle[needle.len() - 1] | 32) as i8);
        loop {
            let p = hay.as_ptr().add(at);
            let a = _mm_loadu_si128(p.cast());
            let b = _mm_loadu_si128(p.add(needle.len() - 1).cast());
            let left = _mm_cmpeq_epi8(_mm_or_si128(a, lower), first);
            let right = _mm_cmpeq_epi8(_mm_or_si128(b, lower), end);
            let mut possible = _mm_movemask_epi8(_mm_and_si128(left, right)) as u32;
            while possible != 0 {
                let i = at + possible.trailing_zeros() as usize;
                if hay[i..i + needle.len()].eq_ignore_ascii_case(needle) {
                    return Some(i);
                }
                possible &= possible - 1;
            }
            if at == last - 15 {
                return None;
            }
            at = (at + 16).min(last - 15);
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn folded_find(needle: &[u8], hay: &[u8], from: usize) -> Option<usize> {
    find_lit(needle, true, hay, from)
}

pub struct LineScan<'r> {
    re: &'r Regex,
    run: Option<&'r AsciiRun>,
    folded: Option<&'r [u8]>,
    next: [Option<usize>; MAX_LITERALS],
}

const MAX_LITERALS: usize = 8;

impl LineScan<'_> {
    pub fn next_at(&mut self, hay: &[u8], from: usize) -> Option<usize> {
        if let Some(run) = self.run {
            return run.find(hay, from);
        }
        if let Some(bytes) = self.folded {
            return folded_find(bytes, hay, from);
        }
        let lits = self.re.literal.as_ref()?;
        if let Some(prefix) = &self.re.shared_prefix {
            return find_shared(prefix, lits, hay, from);
        }
        if let Some(filter) = &self.re.line_filter {
            let suffix = match filter {
                LineFilter::Adjacent(test) => return test.find(&lits[0], hay, from),
                LineFilter::Pair(pair) => {
                    let mut at = from;
                    loop {
                        at += LineFilter::pair(hay.get(at..)?, pair.first, pair.second, pair.ascii)?;
                        if pair.accepts(hay, at) { return Some(at); }
                        at += 1;
                    }
                }
                LineFilter::EndByte(b) => return memchr::memchr(*b, hay.get(from..)?).map(|i| from + i),
                LineFilter::Suffix(f) => f,
            };
            let mut at = from;
            while let Some(i) = suffix.find(hay.get(at..)?) {
                at += i;
                let end = at + suffix.needle().len();
                if lits.iter().any(|l| hay[from..end].ends_with(&l.bytes)) {
                    return Some(at);
                }
                at += 1;
            }
            return None;
        }
        let mut best: Option<usize> = None;
        for (k, lit) in lits.iter().enumerate() {
            if self.next[k].is_none_or(|p| p < from) {
                let found = if let Some(f) = &lit.finder {
                    f.find(hay.get(from..)?).map(|i| i + from)
                } else {
                    find_lit(&lit.bytes, lit.ci, hay, from)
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

    pub fn matches_candidate(&self, line: &[u8]) -> bool {
        self.folded.is_some() || self.re.exact_literal || self.run.is_some()
            || matches!(self.re.line_filter, Some(LineFilter::Adjacent(_)))
            || matches!(&self.re.line_filter, Some(LineFilter::Pair(p)) if p.exact())
            || self.re.is_match(line)
    }
}

fn search_mode(n: &Node) -> SearchMode {
    match n {
        Node::Lit { c: '\n', .. } | Node::Any { nl: true }
        | Node::Look(Look::StartText | Look::EndText) => SearchMode::Multiline,
        Node::Class(r) if class::contains(r, 10) => SearchMode::Multiline,
        Node::Look(Look::StartLine | Look::EndLine) | Node::Backref { .. } => SearchMode::Anchored,
        Node::Repeat { max: Some(0), .. } => SearchMode::Line,
        Node::Group { node, .. } | Node::Repeat { node, .. } | Node::Around { node, .. }
        | Node::Atomic(node) => search_mode(node),
        Node::Concat(v) | Node::Alt(v) => v.iter().map(search_mode).max().unwrap_or(SearchMode::Line),
        _ => SearchMode::Line,
    }
}

fn has_newline_lit(n: &Node) -> bool {
    match n {
        Node::Lit { c, .. } => *c == '\n',
        Node::Group { node, .. } | Node::Repeat { node, .. } | Node::Around { node, .. } | Node::Atomic(node) => has_newline_lit(node),
        Node::Concat(v) | Node::Alt(v) => v.iter().any(has_newline_lit),
        _ => false,
    }
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn lit_bytes(c: char) -> Vec<u8> {
    let mut b = [0u8; 4];
    c.encode_utf8(&mut b).as_bytes().to_vec()
}

fn finish(mut l: Literal) -> Literal {
    if l.ci {
        l.bytes.make_ascii_lowercase();
    }
    l
}

type Lits = Vec<Literal>;

fn score(l: &Lits) -> usize {
    l.iter().map(|x| x.bytes.len()).min().unwrap_or(0) * 16 / l.len().max(1)
}

fn better(a: Option<Lits>, b: Option<Lits>) -> Option<Lits> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if score(&y) >= score(&x) { y } else { x }),
        (x, None) => x,
        (None, y) => y,
    }
}

fn required(n: &Node) -> Option<Lits> {
    match n {
        Node::Lit { c, ci } if !(*ci && !c.is_ascii()) => Some(vec![finish(Literal { finder: None, bytes: lit_bytes(*c), ci: *ci })]),
        Node::Group { node, .. } | Node::Atomic(node) => required(node),
        Node::Repeat { node, min, .. } if *min >= 1 => required(node),
        Node::Alt(branches) => {
            let mut all = Vec::new();
            for b in branches {
                all.extend(required(b)?);
                if all.len() > MAX_LITERALS {
                    return None;
                }
            }
            Some(all)
        }
        Node::Concat(items) => {
            let mut best: Option<Lits> = None;
            let mut run: Option<Literal> = None;
            for it in items {
                match it {
                    Node::Lit { c, ci } if !(*ci && !c.is_ascii()) => {
                        let r = run.get_or_insert(Literal { finder: None, bytes: Vec::new(), ci: false });
                        r.ci |= *ci;
                        r.bytes.extend_from_slice(&lit_bytes(*c));
                    }
                    Node::Look(_) | Node::Around { .. } => {}
                    other => {
                        best = better(best, run.take().map(|r| vec![finish(r)]));
                        best = better(best, required(other));
                    }
                }
            }
            better(best, run.map(|r| vec![finish(r)]))
        }
        _ => None,
    }
}

struct LineEdges {
    last: u128,
    frame: Option<(Vec<u8>, Vec<u8>)>,
}

impl LineEdges {
    fn compile(node: &Node) -> Option<Self> {
        let Node::Concat(nodes) = node else { return None };
        let [body @ .., Node::Look(Look::EndLine | Look::EndText)] = nodes.as_slice() else { return None };
        let mut last = body.last()?;
        while let Node::Repeat { node, min: 1.., .. } = last { last = node; }
        let last = match last {
            Node::Lit { c, ci: false } if c.is_ascii() => 1u128 << (*c as u8),
            Node::Class(r) if r.iter().all(|&(_, hi)| hi < 128) =>
                (0..128).fold(0, |m, c| m | ((class::contains(r, c) as u128) << c)),
            _ => return None,
        };
        let frame = (|| {
            let [Node::Look(Look::StartLine | Look::StartText), inner @ ..] = body else { return None };
            let dot = inner.iter().position(|n| matches!(n,
                Node::Repeat { node, min: 0, max: None, .. } if matches!(node.as_ref(), Node::Any { .. })))?;
            let bytes = |nodes: &[Node]| nodes.iter().map(|n| match n {
                Node::Lit { c, ci: false } if c.is_ascii() => Some(*c as u8),
                _ => None,
            }).collect::<Option<Vec<_>>>();
            Some((bytes(&inner[..dot])?, bytes(&inner[dot+1..])?))
        })();
        Some(Self { last, frame })
    }

    fn check(&self, h: &[u8]) -> Option<bool> {
        if memchr::memchr(b'\n', h).is_some() { return None; }
        if !h.last().is_some_and(|&b| b < 128 && self.last & (1 << b) != 0) { return Some(false); }
        let (prefix, suffix) = self.frame.as_ref()?;
        Some(h.len() >= prefix.len() + suffix.len() && h.starts_with(prefix) && h.ends_with(suffix) && std::str::from_utf8(h).is_ok())
    }
}

impl Regex {
    pub fn new(pattern: &str, f: Flags) -> Result<Regex, String> {
        let parsed = parse::parse(pattern, f.ci, f.pcre).map_err(|e| e.to_string())?;
        if parsed.has_backref {
            check_backrefs(&parsed.node, parsed.groups)?;
        }
        let user = parsed.node;
        if !f.multiline && has_newline_lit(&user) {
            return Err("the literal \"\\n\" is not allowed in a regex, use -U to match across lines".into());
        }
        let node = if f.word {
            Node::Concat(vec![
                Node::Look(Look::NotPrevWord),
                Node::Group { node: Box::new(user.clone()), cap: None },
                Node::Look(Look::NotNextWord),
            ])
        } else {
            user.clone()
        };
        let mut literal = required(&node).filter(|l| l.iter().all(|x| !x.bytes.is_empty()));
        for lit in literal.iter_mut().flatten().filter(|l| !l.ci) {
            lit.finder = Some(memchr::memmem::Finder::new(&lit.bytes).into_owned());
        }
        let shared_prefix = literal.as_deref().and_then(shared_prefix);
        let line_filter = literal.as_deref().filter(|_| shared_prefix.is_none())
            .and_then(|l| LineFilter::compile(&node, l));
        let folded = Folded::compile(&node);
        let exact_literal = exact_literal(&node);
        let ascii_run = AsciiRun::compile(&node);
        let mode = if f.multiline { search_mode(&user) } else { SearchMode::Line };
        let multiline = mode == SearchMode::Multiline;
        let mut prog = exec::compile(&node, parsed.groups, !multiline)?;
        let dfa = if !exact_literal && folded.is_none() && ascii_run.is_none() &&
            (!prog.has_prefix() || prog.insts.iter().any(|i| matches!(i, exec::Inst::Look(_)))) {
            dfa::Dfa::compile(&prog.insts, prog.first.as_deref())
        } else {
            None
        };
        if dfa.is_none() && !exact_literal && folded.is_none() && ascii_run.is_none() && prog.memo && !prog.has_prefix() {
            prog.runs = runs::Program::compile(&node).map(Box::new);
        }
        if prog.memo && !prog.has_prefix() && lazy::eligible(&prog.insts)
            && (dfa.is_none() || prog.first.as_ref().is_none_or(|set| set.iter().filter(|&&b| b).take(4).count() == 4)) {
            prog.cache_id = lazy::id();
        }
        let precheck = precheck::Precheck::compile(&node, literal.as_deref(), prog.has_prefix(), dfa.is_some());
        let cheap_pairs = matches!(precheck, precheck::Precheck::Pairs(..))
            && (dfa.is_none() && !exact_literal || pattern.is_ascii()
                && literal.as_ref().is_some_and(|ls| ls.iter().all(|l| l.ci)));
        let special = if exact_literal && literal.as_ref().is_some_and(|l| l.len() == 1) {
            literal.as_deref().and_then(literal_pair)
        } else if prog.runs.is_some() && literal.is_none() {
            None
        } else if let Some(b) = anchored::Boundary::compile(&node) {
            Some(Special::Boundary(b))
        } else if let Some(a) = anchored::Anchored::compile(&node) {
            Some(Special::Anchored(a))
        } else if let Some(prefix) = word_prefix(&prog) {
            Some(prefix)
        } else if let Some(d) = delimited::Delimited::compile(&node) {
            Some(Special::Delimited(d))
        } else if let Some(r) = reverse::Reverse::compile(&node, &prog, !multiline) {
            Some(Special::Reverse(r))
        } else if folded.as_ref().is_some_and(|f| f.extra_at == Some(0)) {
            packed::Packed::compile(&prog, None, &node).map(Special::Packed)
        } else if prog.runs.is_some() || ascii_run.is_some() || folded.is_some() {
            None
        } else if let Some(p) = pivot::Pivot::compile(&node, &prog) {
            Some(Special::Pivot(Box::new(p)))
        } else if let Some(run) = scalar::Run::compile(&node, &prog) {
            Some(Special::Scalar(run))
        } else if let Some(r) = runs::Alternating::compile(&node) {
            Some(Special::Alternating(r))
        } else if let Some(seq) = sequence(&node) {
            Some(seq)
        } else if let Some(s) = precheck::Suffix::compile(&node) {
            Some(Special::Suffix(s))
        } else if !cheap_pairs && !prog.has_prefix() && shared_prefix.is_none()
            && (!exact_literal || literal.as_ref().is_some_and(|l| l.len() > 1)) {
            packed::Packed::compile(&prog, if exact_literal { literal.as_deref() } else { None }, &node).map(Special::Packed)
                .or_else(|| if literal.is_none() { required_pair(&node) } else { None })
        } else { None };
        Ok(Regex { special, edges: LineEdges::compile(&node), precheck, min_bytes: min_bytes(&node), dfa, mode, prog, groups: parsed.groups, names: parsed.names, ast: user, literal, exact_literal, shared_prefix, line_filter, folded, ascii_run, ascii_subset: AsciiRun::ascii_subset(&node) })
    }

    pub fn group_index(&self, name: &str) -> Option<usize> {
        self.names.get(name).copied()
    }

    pub fn slots(&self) -> usize {
        (self.groups + 1) * 2
    }

    pub fn captures_at(&self, hay: &[u8], start: usize, caps: &mut [Option<usize>]) -> bool {
        if let Some(Special::Delimited(d)) = &self.special {
            if let Some(result) = d.span(hay, start, self.mode == SearchMode::Multiline) {
                let Some((s, e)) = result else { return false };
                if caps.len() >= 2 {
                    caps[0] = Some(s);
                    caps[1] = Some(e);
                }
                return true;
            }
        }
        if let Some(Special::Boundary(b)) = self.special {
            let Some(i) = b.find(hay, start) else { return false };
            caps.fill(None);
            for slot in caps.iter_mut().take(2) {
                *slot = Some(i);
            }
            return true;
        }
        if self.exact_literal && caps.len() <= 2 && start <= hay.len() {
            if let Some([lit]) = self.literal.as_deref() {
                if !lit.ci {
                    if let Some(i) = lit.finder.as_ref().unwrap().find(&hay[start..]) {
                        if caps.len() >= 2 {
                            caps[0] = Some(start + i);
                            caps[1] = Some(start + i + lit.bytes.len());
                        }
                        return true;
                    }
                    return false;
                }
            }
        }
        exec::search(&self.prog, hay, start, caps)
    }

    pub fn captures_at_any(&self, hay: &[u8], start: usize, caps: &mut [Option<usize>]) -> bool {
        exec::search_mode(&self.prog, hay, start, caps, false)
    }

    pub fn find_at(&self, hay: &[u8], start: usize) -> Option<(usize, usize)> {
        let mut caps = [None, None];
        if self.captures_at(hay, start, &mut caps) {
            Some((caps[0].unwrap(), caps[1].unwrap()))
        } else {
            None
        }
    }

    #[inline]
    pub fn is_match(&self, hay: &[u8]) -> bool {
        if hay.len() < self.min_bytes {
            return false;
        }
        #[cfg(target_arch = "x86_64")]
        if let Some(Special::LiteralPair(f)) = &self.special {
            if hay.len() <= 128 && hay.len() >= f.min_haystack_len() && f.find_prefilter(hay).is_none() {
                return false;
            }
        }
        self.is_match_inner(hay)
    }

    fn is_match_inner(&self, hay: &[u8]) -> bool {
        if let Some(LineFilter::Adjacent(test)) = &self.line_filter {
            return test.find(&self.literal.as_ref().unwrap()[0], hay, 0).is_some();
        }
        if let Some(edges) = &self.edges {
            if let Some(hit) = edges.check(hay) { return hit; }
        }
        if let Some(run) = &self.ascii_run {
            return run.find(hay, 0).is_some();
        }
        if let Some(special) = &self.special {
            let hit = match special {
                #[cfg(target_arch = "x86_64")]
                Special::LiteralPair(_) => None,
                Special::Boundary(b) => return b.find(hay, 0).is_some(),
                Special::Anchored(a) => a.search(hay),
                Special::WordPrefix(f) => {
                    let mut from = 0;
                    let mut fuel = 96usize;
                    let n = f.needle().len();
                    loop {
                        let Some(delta) = f.find(&hay[from..]) else { return false };
                        let i = from+delta;
                        if fuel == 0 { break None; }
                        fuel -= 1;
                        if exec::look(Look::Word, hay, i) {
                            match packed::confirm(&self.prog.insts, hay, 2+n, i+n, &mut fuel) {
                                Some(false) => {}
                                other => break other,
                            }
                        }
                        from = i+1;
                    }
                }
                Special::Delimited(d) => d.search(hay),
                Special::Alternating(r) => r.search(hay),
                #[cfg(target_arch = "x86_64")]
                Special::Sequence(seq) => seq.search(hay),
                Special::Reverse(r) => r.search(hay),
                Special::Pivot(p) => p.search(&self.prog, hay),
                Special::Scalar(run) => return run.search(&self.prog, hay),
                Special::Packed(p) => p.search(&self.prog, hay),
                Special::Suffix(s) => (!s.allows(hay)).then_some(false),
                Special::Required(a,b) => memchr::memchr2(*a,*b,hay).is_none().then_some(false),
            };
            if let Some(hit) = hit { return hit; }
        }
        if let Some(folded) = &self.folded {
            if folded_find(&folded.bytes, hay, 0).is_some() { return true; }
            if let Some(k) = folded.extra_at {
                if hay.len() <= 128 && hay.is_ascii() { return false; }
                let f = &folded.extras[0];
                let tail = &folded.bytes[k+1..];
                return f.find_iter(hay).any(|at| {
                    let end = at + f.needle().len();
                    at >= k && hay[at-k..at].eq_ignore_ascii_case(&folded.bytes[..k])
                        && hay[end..].get(..tail.len()).is_some_and(|s| s.eq_ignore_ascii_case(tail))
                });
            }
            if folded.for_data(hay).is_some() { return false; }
        }
        if self.exact_literal {
            if let Some(lits) = &self.literal {
                if let Some(prefix) = &self.shared_prefix {
                    return find_shared(prefix, lits, hay, 0).is_some();
                }
                return lits.iter().any(|lit| lit.finder.as_ref().unwrap().find(hay).is_some());
            }
        }
        if let Some(lits) = &self.literal {
            if !self.precheck.allows(hay, lits) {
                return false;
            }
        }
        if let Some(dfa) = &self.dfa {
            if let Some(hit) = dfa.is_match(hay) {
                return hit;
            }
        }
        exec::is_match(&self.prog, hay)
    }

    pub fn find_literal(&self, hay: &[u8], from: usize) -> Option<usize> {
        let lits = self.literal.as_ref()?;
        if from > hay.len() {
            return Some(usize::MAX);
        }
        let mut best = usize::MAX;
        for l in lits {
            let p = if !l.ci {
                l.finder.as_ref().unwrap().find(&hay[from..]).map(|i| from + i)
            } else {
                find_lit(&l.bytes, true, hay, from)
            };
            if let Some(i) = p {
                if i < best {
                    best = i;
                    if best == from {
                        break;
                    }
                }
            }
        }
        Some(best)
    }

    #[cfg(target_arch = "x86_64")]
    pub fn required_bytes(&self) -> Option<&[u8]> {
        let [lit] = self.literal.as_deref()? else { return None };
        (!lit.ci && (4..=32).contains(&lit.bytes.len()) && self.folded.is_none()
            && !lit.bytes.contains(&b'\n')).then_some(&lit.bytes)
    }

    #[cfg(target_arch = "x86_64")]
    pub fn required_pair(&self) -> Option<&RangePair> {
        if self.folded.is_some() { return None; }
        match &self.line_filter {
            Some(LineFilter::Pair(pair)) => Some(pair),
            _ => None,
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub fn matches_literal_line(&self, line: &[u8]) -> bool {
        self.exact_literal || self.is_match(line)
    }

    pub fn count_spans(&self) -> bool {
        if self.mode != SearchMode::Anchored {
            return false;
        }
        if let Node::Concat(nodes) = &self.ast {
            if matches!(nodes.first(), Some(Node::Look(Look::StartLine)))
                || self.min_bytes > 0 && matches!(nodes.last(), Some(Node::Look(Look::EndLine)))
            {
                return false;
            }
        }
        true
    }

    fn single_class(&self) -> Option<(&exec::Inst, bool)> {
        let runs = match &self.ast {
            Node::Class(_) | Node::Any { .. } => false,
            Node::Repeat { node, min: 1, max, greedy } if matches!(node.as_ref(), Node::Class(_) | Node::Any { .. }) => {
                if *greedy && max.is_some_and(|n| n > 1) { return None; }
                *greedy && max.is_none()
            }
            _ => return None,
        };
        match self.prog.insts.get(1)? {
            inst @ (exec::Inst::Class { .. } | exec::Inst::Any { .. }) => Some((inst, runs)),
            _ => None,
        }
    }

    #[cfg(target_arch = "x86_64")]
    fn ascii_class_count<const LINES: bool>(&self, data: &[u8], previous: &mut bool) -> Option<u64> {
        let (inst, runs) = self.single_class()?;
        let ascii = match inst {
            exec::Inst::Class { ascii, .. } => *ascii,
            exec::Inst::Any { nl } => [if *nl { u64::MAX } else { !(1 << 10) }, u64::MAX],
            _ => return None,
        };
        if data.len() < 256 || !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("popcnt")
            || !data.is_ascii() { return None; }
        Some(unsafe { range::count_class::<LINES>(ascii, data, runs, previous) })
    }

    pub fn multiline_count(&self, data: &[u8], previous: &mut bool) -> Option<u64> {
        #[cfg(target_arch = "x86_64")]
        if let Some(n) = self.ascii_class_count::<false>(data, previous) { return Some(n); }
        let (inst, runs) = self.single_class()?;
        let mut n = 0;
        let mut at = 0;
        while at < data.len() {
            if let Some(width) = inst.consume(data, at) {
                if !runs || !*previous { n += 1; }
                *previous = true;
                at += width;
            } else {
                *previous = false;
                at += 1;
            }
        }
        Some(n)
    }

    #[cfg(target_arch = "x86_64")]
    fn count_lines(&self, data: &[u8]) -> Option<u64> {
        if data.len() < 256 || !is_x86_feature_detected!("avx2") || !is_x86_feature_detected!("popcnt") {
            return None;
        }
        if self.exact_literal {
            let [lit] = self.literal.as_deref()? else { return None };
            if !(1..=12).contains(&lit.bytes.len()) || lit.ci || lit.bytes.contains(&b'\n') { return None; }
            if lit.bytes.len() > 2 { lit.finder.as_ref()?.find(&data[..data.len().min(512)])?; }
            return Some(unsafe { range::count_literal(data, &lit.bytes) });
        }
        if let Some(run) = self.ascii_run.as_ref().or_else(|| self.ascii_subset.as_ref().filter(|_| data.is_ascii())) {
            if run.len <= 16 {
                return Some(unsafe { run.count_avx2(data) });
            }
        }
        if self.mode == SearchMode::Line {
            return self.ascii_class_count::<true>(data, &mut false);
        }
        None
    }

    pub fn fast_counts(&self, data: &[u8], invert: bool) -> Option<(u64, u64)> {
        #[cfg(target_arch = "x86_64")]
        if let Some(n) = self.count_lines(data) {
            let n = if invert {
                let lines = memchr::memchr_iter(b'\n', data).count() as u64 + u64::from(!data.ends_with(b"\n"));
                lines - n
            } else { n };
            return Some((n, n));
        }
        self.boundary_counts(data, invert)
    }

    pub fn boundary_counts(&self, data: &[u8], invert: bool) -> Option<(u64, u64)> {
        let Some(Special::Boundary(b)) = self.special else { return None };
        Some(b.counts(data, invert, self.mode == SearchMode::Anchored))
    }

    pub fn line_scan(&self, data: &[u8]) -> Option<LineScan<'_>> {
        let folded = self.folded.as_ref().and_then(|f| f.for_data(data));
        let run = self.ascii_run.as_ref().or_else(|| self.ascii_subset.as_ref().filter(|_| data.is_ascii()));
        (self.literal.is_some() || run.is_some() || folded.is_some()).then_some(LineScan {
            re: self,
            run,
            folded,
            next: [None; MAX_LITERALS],
        })
    }

    pub fn has_literal(&self) -> bool {
        self.literal.is_some()
    }

    pub fn file_filter(&self) -> Option<&memchr::memmem::Finder<'static>> {
        let finder = self.shared_prefix.as_ref().or_else(|| {
            let [lit] = self.literal.as_deref()? else { return None };
            lit.finder.as_ref()
        })?;
        (3..=128).contains(&finder.needle().len()).then_some(finder)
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
                while e < rep.len() && (rep[e].is_ascii_alphanumeric() || rep[e] == b'_') {
                    e += 1;
                }
                (&rep[s..e], e)
            };
            if name.is_empty() {
                dst.push(b'$');
                i += 1;
                continue;
            }
            let name = String::from_utf8_lossy(name);
            let idx = match name.parse::<usize>() {
                Ok(n) => Some(n),
                Err(_) => self.group_index(&name),
            };
            if let Some(g) = idx {
                if let Some(a) = g.checked_mul(2) {
                    if let (Some(Some(s)), Some(Some(e))) = (caps.get(a), caps.get(a + 1)) {
                        dst.extend_from_slice(&hay[*s..*e]);
                    }
                }
            }
            i = next;
        }
    }
}

fn check_backrefs(n: &Node, groups: usize) -> Result<(), String> {
    match n {
        Node::Backref { group, .. } if *group > groups || *group == 0 => Err(format!("backreference \\{group} has no group")),
        Node::Group { node, .. } | Node::Repeat { node, .. } | Node::Around { node, .. } | Node::Atomic(node) => check_backrefs(node, groups),
        Node::Concat(v) | Node::Alt(v) => v.iter().try_for_each(|x| check_backrefs(x, groups)),
        _ => Ok(()),
    }
}

pub fn find_lit(lit: &[u8], ci: bool, hay: &[u8], from: usize) -> Option<usize> {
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
        let i = if a == b { memchr::memchr(a, &hay[at..])? } else { memchr::memchr2(a, b, &hay[at..])? } + at;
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
    fn adjacent_classes_match_the_vm() {
        for pattern in [r"abc[0-9]{2}", r"[0-9]{2}abc", r"[a-z]+foo", r"0x[0-9a-fA-F]{8}",
                        r"foo[xyz]", r"测试[0-9]", r"[A-Z]{2,4}é", r"aa[ab]{1,3}"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            assert!(matches!(re.line_filter, Some(LineFilter::Adjacent(_))));
            for hay in [
                "abc12", "abc1", "abababc88", "12abc", "afoo", "foox", "0xF0A0bC23", "0xF0A0",
                "测试5", "ABé", "Aé", "aaa", "aaaaa", "aabaa", "ab\nabc", "0x___0xabcdef12",
            ] {
                for from in 0..=hay.len() {
                    let expected = re.find_at(hay.as_bytes(), from).is_some();
                    let mut scan = re.line_scan(hay.as_bytes()).unwrap();
                    assert_eq!(scan.next_at(hay.as_bytes(), from).is_some(), expected, "{pattern} {hay} {from}");
                }
            }
        }
    }

    #[test]
    fn multiline_scope_follows_nested_patterns() {
        let flags = Flags { multiline: true, pcre: true, ..Flags::default() };
        for (pattern, mode) in [
            (r"abc[0-9]+", SearchMode::Line),
            (r"^$", SearchMode::Anchored),
            (r"^(?:abc)?", SearchMode::Anchored),
            (r"(?:foo|a*$)", SearchMode::Anchored),
            (r"^\n{0}$", SearchMode::Anchored),
            (r"^([a-z]+)\1$", SearchMode::Anchored),
            (r"^(foo\n)\1", SearchMode::Multiline),
            (r"^\s*$", SearchMode::Multiline),
            (r"^(?:a|b\nc)?$", SearchMode::Multiline),
            (r"(?s:^.*$)", SearchMode::Multiline),
            (r"\Afoo", SearchMode::Multiline),
            (r"foo\z", SearchMode::Multiline),
        ] {
            let re = Regex::new(pattern, flags).unwrap();
            assert_eq!(re.mode, mode, "{pattern}");
        }
    }

    #[test]
    fn line_boundaries_agree_with_vm() {
        for pattern in ["^", "$", "^$", "^|$", "$|^"] {
            let re = Regex::new(pattern, Flags { multiline: true, ..Flags::default() }).unwrap();
            for n in 1..256usize {
                let hay: Vec<_> = (0..n.ilog2()).map(|i| if n & (1 << i) == 0 { b'a' } else { b'\n' }).collect();
                for start in 0..=hay.len() + 1 {
                    let mut caps = [None; 2];
                    let want = exec::search(&re.prog, &hay, start, &mut caps)
                        .then(|| (caps[0].unwrap(), caps[1].unwrap()));
                    assert_eq!(re.find_at(&hay, start), want, "{pattern} {hay:?} {start}");
                }
                let mut lines = 0;
                let mut matches = 0;
                let mut inverted = 0;
                for raw in hay.split_inclusive(|&b| b == b'\n') {
                    let line = raw.strip_suffix(b"\n").unwrap_or(raw);
                    let mut at = 0;
                    let mut found = false;
                    let mut caps = [None; 2];
                    while exec::search(&re.prog, line, at, &mut caps) {
                        found = true;
                        at = caps[1].unwrap() + 1;
                        matches += u64::from(at <= raw.len());
                    }
                    lines += u64::from(found);
                    inverted += u64::from(!found);
                }
                assert_eq!(re.boundary_counts(&hay, false), Some((lines, matches)), "{pattern} {hay:?}");
                assert_eq!(re.boundary_counts(&hay, true), Some((inverted, inverted)));
            }
        }
    }

    #[test]
    fn filtered_matches_preserve_boundaries_and_unicode() {
        for pattern in [
            r"\b(?:return|throw)\s+[^;]{1,80};", r"(?:alpha|beta)\w+\?",
            r"\b(?:left|right|a)\b", r"\b(?:left|right)\b",
            "[٠-٩]+", "[😀-🙏]", "[А-Яа-я]{2,}", "[α-ω]+",
        ] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            for len in [0, 1, 15, 16, 31, 32, 63, 64, 127, 128, 255] {
                let mut hay = vec![b' '; len];
                for tail in [
                    "return x;", "return x", "throw 名;", "areturn x;", "alphaβ?", "betaβ",
                    "left", "πright", " a", "ع٠", "٩", "😀", "🚀", "λ", "ЖЦ",
                ] {
                    hay.truncate(len);
                    hay.extend_from_slice(tail.as_bytes());
                    assert_eq!(re.is_match(&hay), re.find_at(&hay, 0).is_some(), "{pattern} {tail} at {len}");
                }
            }
        }
    }

    #[test]
    fn single_literals_agree_with_vm_on_short_lines_and_tails() {
        for len in [1usize, 2, 8, 15, 16, 17, 18, 21, 31, 32, 33, 48, 65, 127, 128, 129, 256] {
            let needle = "abacabadabacaba_".repeat(len.div_ceil(16));
            let needle = &needle[..len];
            let re = Regex::new(needle, Flags::default()).unwrap();
            let check = |line: &[u8]| {
                assert_eq!(re.is_match(line), re.find_at(line, 0).is_some(), "{needle} {line:?}");
            };
            check(&needle.as_bytes()[..len - 1]);
            for start in 0..=130 {
                let mut line = vec![0xff; start];
                line.extend_from_slice(needle.as_bytes());
                check(&line);
                line.extend_from_slice(b" xyz");
                check(&line);
                line[start + len - 1] ^= 1;
                check(&line);
            }
        }
        for needle in ["aaaaaaaaaaaaaaaaaaaaab", "κείμενο_текст_🚀", "ééééééééé"] {
            let re = Regex::new(needle, Flags::default()).unwrap();
            for n in [0, 1, 15, 16, 31, 32, 47, 64, 97, 128, 512, 4096] {
                let mut line = vec![b'a'; n];
                assert_eq!(re.is_match(&line), re.find_at(&line, 0).is_some());
                line.extend_from_slice(needle.as_bytes());
                assert_eq!(re.is_match(&line), re.find_at(&line, 0).is_some());
            }
        }
    }

    #[test]
    fn boolean_matches_full_vm() {
        let patterns = [
            r"^$", r"^a", r"a$", r"\Aab", r"ab\z", r"^\s*$", r"^\s*#\s*include",
            r"(a|b)*c", r"(?:a?|b)*c", r"a+", r"a+$", r"ab+c", r"ab{2,3}",
            r"(?:a|bc)$", r"ab|bc", r"[ab]+", r"[a-z]{2,5}", r"[a-z]{0,3}x",
            r"\w+\(", r"[A-Z]{2,}_[A-Z]+", r"(?i)ks", r"(?i)k", r"\babc\b",
            r"\s+.", r"a.*c", r"a.*?c", r"(?s)a.*c", r"(?m)^a.*$",
            r"ab(?<=b)c", r"(a)b\1", r"(?=(ab))\1", r"ab(?!x)b",
            r"(?:[ab]|c)*a[ab]{8}", r"[a-z_][a-z0-9_]*", r"^(a|b)+$",
        ];
        for p in patterns {
            let re = Regex::new(p, Flags { pcre: true, ..Default::default() }).unwrap();
            let check = |hay: &[u8]| {
                assert_eq!(re.is_match(hay), re.find_at(hay, 0).is_some(), "{p} {hay:?}");
            };
            for hay in ["", " # include", "abc\nabc", "ABC_K", "Kſ", "é(", "ª", "aba", "ababc"] {
                check(hay.as_bytes());
            }
            let alphabet = b"abc (\n\xff";
            for mut n in 0..alphabet.len().pow(4) {
                let mut hay = [0; 4];
                for b in &mut hay {
                    *b = alphabet[n % alphabet.len()];
                    n /= alphabet.len();
                }
                check(&hay);
            }
        }
    }

    #[test]
    fn ascii_run_lanes_and_tail() {
        for pattern in ["[0-9]+", "[a-z]{1,3}", "[A-Z]{2,}", "[0-9]{10}"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            let run = re.ascii_run.as_ref().unwrap();
            for insert in 0..48 {
                let mut hay = vec![0xff; 48];
                hay[insert..].fill(run.low + run.width);
                for start in 0..=hay.len() + 1 {
                    assert_eq!(run.find(&hay, start), re.find_at(&hay, start).map(|m| m.0));
                }
            }
        }
    }

    #[test]
    fn prefix_retry_preserves_capture_slots() {
        let re = Regex::new(r"ab(x)?(abc)", Flags::default()).unwrap();
        let mut caps = vec![None; re.slots()];
        assert!(re.captures_at(b"abxababc", 0, &mut caps));
        assert_eq!(caps, [Some(3), Some(8), None, None, Some(5), Some(8)]);
    }

    #[test]
    fn range_and_folded_tails_agree_with_vm() {
        for (pattern, ci, suffixes) in [
            (r"[A-Z][a-z]+[A-Z]\w*", false, ["CamelCase", "AéB", "ZaZ", "Aa", "éCamelCase"]),
            (r"[A-Z]+$", false, ["Z", "AZ", "éZ", "a", "K"]),
            (r"\b[A-Z]+$", false, ["éA", " A", "aA", "KA", "A"]),
            ("struct", true, ["STRUCT", "ſtruct", "strucT", "struçt", "s_____t"]),
            ("kmem_cache", true, ["KMEM_CACHE", "kmem_CACHE", "KMEM", "kmem@cache", "X"]),
        ] {
            let re = Regex::new(pattern, Flags { ci, ..Flags::default() }).unwrap();
            for pad in 0..=65 {
                for suffix in suffixes {
                    let hay = format!("{}{suffix}", "x".repeat(pad));
                    let bytes = hay.as_bytes();
                    assert_eq!(re.is_match(bytes), re.find_at(bytes, 0).is_some(), "{pattern} {hay}");
                }
            }
        }
    }

    #[test]
    fn anchored_edges_and_vector_tails() {
        for p in [r"^abc.*abc$", r"^.*x$", r".{1,99}[0-9]{3}$", r"(?:[ab]{2})\z"] {
            let re = Regex::new(p, Flags::default()).unwrap();
            for h in ["abc", "abcabc", "abcπabc", "abcabc\\nno", "123", "é123", "aa", "bb", "ax"] {
                let h = h.replace("\\n", "\n");
                assert_eq!(re.is_match(h.as_bytes()), re.find_at(h.as_bytes(), 0).is_some(), "{p} {h}");
            }
            assert!(!re.is_match(b"abc\xffabc"));
        }
        for n in 0..160 {
            let mut h = vec![b'x'; 180];
            h[n..n+4].copy_from_slice(b"TeST");
            for i in [0, n, n+1] {
                assert_eq!(folded_find(b"test", &h, i), find_lit(b"test", true, &h, i));
            }
        }
    }

    #[test]
    fn folded_find_matches_scalar_at_every_offset() {
        for needle in ["k", "ss", "kmem_cache", "@word[", "long_literal_with_underscores"] {
            let mut hay = b"unrelated text with false candidates K123e and \xff ".to_vec();
            hay.extend_from_slice(needle.to_ascii_uppercase().as_bytes());
            hay.extend_from_slice(b" extra padding here ");
            hay.extend_from_slice(needle.as_bytes());
            for from in 0..=hay.len() + 1 {
                let expected = hay.get(from..).and_then(|bytes| {
                    bytes.windows(needle.len()).position(|s| s.eq_ignore_ascii_case(needle.as_bytes()))
                }).map(|i| i + from);
                assert_eq!(folded_find(needle.as_bytes(), &hay, from), expected, "{needle} at {from}");
            }
        }
    }
}
