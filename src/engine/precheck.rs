use super::{folded_find, required, Literal, Look, Node};

pub(super) enum Precheck {
    Skip,
    Single,
    Twice(u8),
    Both(u8, u8),
    Alternatives,
    Pairs([u16; 4], Option<[u16; 4]>, Option<u8>),
}

fn required_count(n: &Node, byte: u8) -> usize {
    match n {
        Node::Lit { c, ci: false } if *c as u32 == byte as u32 => 1,
        Node::Group { node, .. } => required_count(node, byte),
        Node::Concat(nodes) => nodes.iter().map(|n| required_count(n, byte)).fold(0, usize::saturating_add),
        Node::Alt(nodes) => nodes.iter().map(|n| required_count(n, byte)).min().unwrap_or(0),
        Node::Repeat { node, min, .. } => required_count(node, byte).saturating_mul(*min as usize),
        _ => 0,
    }
}

impl Precheck {
    pub(super) fn compile(node: &Node, literals: Option<&[Literal]>, prefix: bool, dfa: bool) -> Self {
        let Some(lits) = literals else { return Self::Skip };
        if prefix && !dfa {
            return Self::Skip;
        }
        if let [lit] = lits {
            if let [b] = lit.bytes.as_slice() {
                if !lit.ci && required_count(node, *b) > 1 {
                    return Self::Twice(*b);
                }
            }
            if let [b] = lit.bytes.as_slice() {
                if !lit.ci {
                    if let Node::Concat(nodes) = node {
                        for n in nodes {
                            if let Node::Lit { c, ci: false } = n {
                                if c.is_ascii() && *c as u8 != *b {
                                    return Self::Both(*c as u8, *b);
                                }
                            }
                        }
                    }
                }
            }
            return Self::Single;
        }
        if dfa && matches!(node, Node::Concat(nodes)
            if matches!(nodes.first(), Some(Node::Look(Look::StartLine | Look::StartText)))) {
            return Self::Skip;
        }
        if let Some(pairs) = pairs_for(lits) {
            let (other, end) = if let Node::Concat(nodes) = node {
                let other = nodes.iter().filter_map(required).filter_map(|ls| pairs_for(&ls)).find(|p| *p != pairs);
                let end = match nodes.last() {
                    Some(Node::Lit { c, ci: false }) if c.is_ascii_punctuation() => Some(*c as u8),
                    _ => None,
                };
                (other, end)
            } else {
                (None, None)
            };
            return Self::Pairs(pairs, other, end);
        }
        if !dfa { Self::Alternatives } else { Self::Skip }
    }

    pub(super) fn allows(&self, hay: &[u8], lits: &[Literal]) -> bool {
        let found = |lit: &Literal| match &lit.finder {
            Some(f) => f.find(hay).is_some(),
            None => folded_find(&lit.bytes, hay, 0).is_some(),
        };
        match self {
            Self::Skip => true,
            Self::Single => found(&lits[0]),
            Self::Both(a, b) => memchr::memchr(*a, hay).is_some() && memchr::memchr(*b, hay).is_some(),
            Self::Twice(b) => memchr::memchr_iter(*b, hay).nth(1).is_some(),
            Self::Alternatives => lits.iter().any(found),
            Self::Pairs(pairs, other, end) => {
                end.is_none_or(|byte| memchr::memchr(byte, hay).is_some())
                    && contains_pair(pairs, hay)
                    && other.as_ref().is_none_or(|extra| contains_pair(extra, hay))
                    && lits.iter().any(found)
            }
        }
    }
}

fn pairs_for(lits: &[Literal]) -> Option<[u16; 4]> {
    if !(2..=4).contains(&lits.len()) || lits.iter().any(|l| l.bytes.len() < 3) {
        return None;
    }
    Some(std::array::from_fn(|i| {
        let b = &lits[i % lits.len()].bytes;
        u16::from_le_bytes([b[1], b[2]]) | 0x2020
    }))
}

fn contains_pair(pairs: &[u16; 4], hay: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if hay.len() >= 17 {
        use std::arch::x86_64::*;
        unsafe {
            let needles = pairs.map(|p| _mm_set1_epi16(p as i16));
            let check = |p: *const u8| {
                let v = _mm_or_si128(_mm_loadu_si128(p.cast()), _mm_set1_epi16(0x2020));
                let hits = needles.map(|n| _mm_cmpeq_epi16(n, v));
                _mm_or_si128(_mm_or_si128(hits[0], hits[1]), _mm_or_si128(hits[2], hits[3]))
            };
            let mut i = 0;
            loop {
                let ptr = hay.as_ptr().add(i);
                if _mm_movemask_epi8(_mm_or_si128(check(ptr), check(ptr.add(1)))) != 0 {
                    return true;
                }
                if i == hay.len() - 17 {
                    return false;
                }
                i = (i + 16).min(hay.len() - 17);
            }
        }
    }
    hay.windows(2).any(|w| pairs.contains(&(u16::from_le_bytes([w[0], w[1]]) | 0x2020)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchored_alternatives_use_dfa_boundaries() {
        use super::super::{Flags, Regex};
        for pattern in [r"^(?:INFO|WARN|DEBUG|ERROR)\s+", r"\A(?:cat|dog)\b", r"^\s*(?:abc|xyz)"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            assert!(re.dfa.is_some() && matches!(re.precheck, Precheck::Skip));
            for input in ["INFO ok", "WARN\u{2003}ok", "xERROR no", "x\nDEBUG yes", "cat", "π\ndog", "abc", "  xyz"] {
                let h = input.as_bytes();
                assert_eq!(re.is_match(h), re.find_at(h, 0).is_some(), "{pattern} {input:?}");
            }
        }
    }

    #[test]
    fn pairs_cover_all_offsets() {
        let pairs = [0x6261, 0x6463, 0x6665, 0x6867];
        for len in 0..=66 {
            let mut hay = vec![0xff; len];
            assert!(!contains_pair(&pairs, &hay));
            for i in 1..len {
                hay[i - 1..=i].copy_from_slice(b"Ab");
                assert!(contains_pair(&pairs, &hay), "len={len}, end={i}");
                hay[i - 1..=i].fill(0xff);
            }
        }
    }
}

pub(super) struct Suffix {
    byte: u8,
    previous: u128,
}

impl Suffix {
    pub(super) fn compile(node: &Node) -> Option<Self> {
        let Node::Concat(ns) = node else { return None };
        let mut parts = ns.as_slice();
        while let [rest @ .., Node::Look(_)] = parts { parts = rest; }
        let (last, rest) = parts.split_last()?;
        if !super::exact_literal(last) { return None; }
        let lits = required(last)?;
        if lits.len() < 2 { return None; }
        let byte = *lits[0].bytes.last()?;
        if !byte.is_ascii() { return None; }
        let mut previous = 0;
        for lit in lits {
            let (&end, prefix) = lit.bytes.split_last()?;
            if end != byte { return None; }
            if let Some(&b) = prefix.last() {
                if b.is_ascii() { previous |= 1u128 << b; }
            } else if !collect_last(rest, &mut previous)? {
                return None;
            }
        }
        Some(Self { byte, previous })
    }

    pub(super) fn allows(&self, hay: &[u8]) -> bool {
        memchr::memchr_iter(self.byte, hay).any(|i| {
            if i == 0 { return false; }
            let b = hay[i-1];
            b >= 128 || self.previous & (1u128 << b) != 0
        })
    }
}

fn collect_last(nodes: &[Node], mask: &mut u128) -> Option<bool> {
    for n in nodes.iter().rev() {
        let mandatory = match n {
            Node::Class(r) => {
                for c in 0..128 {
                    if super::class::contains(r, c) { *mask |= 1u128 << c; }
                }
                true
            }
            Node::Lit { c, ci: false } => {
                if c.is_ascii() { *mask |= 1u128 << (*c as u8); }
                true
            }
            Node::Group { node, .. } => collect_last(std::slice::from_ref(node.as_ref()), mask)?,
            Node::Concat(ns) => collect_last(ns, mask)?,
            Node::Repeat { node, min, .. } => collect_last(std::slice::from_ref(node.as_ref()), mask)? && *min > 0,
            _ => return None,
        };
        if mandatory { return Some(true); }
    }
    Some(false)
}
