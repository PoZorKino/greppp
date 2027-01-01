use super::{class, exec::{self, Inst, Prog}};
#[cfg(target_arch = "x86_64")]
use super::Look;

#[cfg(not(target_arch = "x86_64"))]
pub(super) enum Packed {}

#[cfg(target_arch = "x86_64")]
pub(super) struct Packed {
    masks: [[u8; 16]; 4],
    pairs: usize,
    offset: usize,
    entry: usize,
    literals: Vec<Vec<u8>>,
    word: bool,
    single_byte: bool,
    ci: bool,
}

impl Packed {
    #[cfg(target_arch = "x86_64")]
    fn add(&mut self, first: &[u8], second: &[u8]) -> Option<()> {
        if self.pairs == 8 || first.len() * second.len() > 128 { return None; }
        for (i, bytes) in [first, second].iter().enumerate() {
            for &b in *bytes {
                self.masks[2*i][(b & 15) as usize] |= 1 << self.pairs;
                self.masks[2*i+1][(b >> 4) as usize] |= 1 << self.pairs;
            }
        }
        self.pairs += 1;
        Some(())
    }

    #[cfg(target_arch = "x86_64")]
    fn words(mut node: &super::Node) -> Option<Vec<Vec<u8>>> {
        use super::Node;
        while let Node::Group { node: inner, .. } = node { node = inner; }
        let Node::Alt(branches) = node else { return None };
        let mut words = Vec::new();
        for b in branches {
            if super::exact_literal(b) {
                words.extend(super::required(b)?.into_iter().map(|l| l.bytes));
            } else {
                let Node::Concat(nodes) = b else { return None };
                let (last, prefix) = nodes.split_last()?;
                let Node::Repeat { node, min: 0, max: Some(1), .. } = last else { return None };
                let Node::Lit { c, ci: false } = node.as_ref() else { return None };
                let mut base = Vec::new();
                for n in prefix {
                    let Node::Lit { c, ci: false } = n else { return None };
                    base.extend_from_slice(c.encode_utf8(&mut [0;4]).as_bytes());
                }
                words.push(base.clone());
                base.extend_from_slice(c.encode_utf8(&mut [0;4]).as_bytes());
                words.push(base);
            }
            if words.len() > 8 { return None; }
        }
        words.iter().all(|w| !w.is_empty()).then_some(words)
    }

    #[cfg(target_arch = "x86_64")]
    fn folded(node: &super::Node) -> Option<Vec<Vec<u8>>> {
        use super::Node;
        let branches = match node {
            Node::Alt(v) => v.as_slice(),
            _ => std::slice::from_ref(node),
        };
        let mut all = Vec::new();
        let mut unicode = false;
        for branch in branches {
            let Node::Concat(parts) = branch else { return None };
            if parts.len() > 64 { return None; }
            let mut words = vec![Vec::new()];
            for part in parts {
                let mut chars = Vec::new();
                match part {
                    Node::Lit { c, ci } if *ci || !c.is_ascii_alphabetic() => {
                        chars.push(c.to_ascii_lowercase());
                        if *ci && !c.is_ascii() {
                            for &v in class::fold_variants(*c as u32) {
                                let ch = char::from_u32(v)?;
                                if ch.is_ascii() { return None; }
                                chars.push(ch);
                            }
                        }
                    }
                    Node::Class(r) if r.len() <= 4 => {
                        for &(a,b) in r {
                            if a != b || a == 10 { return None; }
                            let ch = char::from_u32(a)?;
                            if ch.is_ascii_alphabetic() {
                                if !class::contains(r,ch.to_ascii_lowercase() as u32) ||
                                    !class::contains(r,ch.to_ascii_uppercase() as u32) { return None; }
                                if ch.is_ascii_uppercase() { continue; }
                            }
                            chars.push(ch);
                        }
                    }
                    _ => return None,
                }
                chars.sort_unstable();
                chars.dedup();
                if chars.is_empty() || all.len()+words.len()*chars.len() > 8 { return None; }
                let n = words.len();
                for _ in 1..chars.len() {
                    for j in 0..n { words.push(words[j].clone()); }
                }
                for (&ch, group) in chars.iter().zip(words.chunks_mut(n)) {
                    unicode |= !ch.is_ascii();
                    for bytes in group { bytes.extend_from_slice(ch.encode_utf8(&mut [0;4]).as_bytes()); }
                }
            }
            all.extend(words);
        }
        (unicode && all.len() >= 2 && all.iter().all(|s| s.len() >= 3)).then_some(all)
    }

    pub(super) fn compile(prog: &Prog, literals: Option<&[super::Literal]>, node: &super::Node) -> Option<Box<Self>> {
        #[cfg(not(target_arch = "x86_64"))]
        { let _ = (prog, literals, node); None }
        #[cfg(target_arch = "x86_64")]
        {
            if !std::arch::is_x86_feature_detected!("avx2") || !prog.memo { return None; }
            if let Some(ls) = literals {
                if (2..=8).contains(&ls.len()) && ls.iter().all(|l| l.bytes.len() >= 3 && l.bytes.is_ascii()) {
                    let mut masks = [[0;16];4];
                    for (i, l) in ls.iter().enumerate() {
                        masks[3][(l.bytes[0] >> 4) as usize] |= 1 << i;
                        for (j, &b) in l.bytes[..3].iter().enumerate() {
                            masks[j][(b & 15) as usize] |= 1 << i;
                        }
                    }
                    return Some(Box::new(Self { masks, ci: false, word: false, single_byte: false, entry: 1, pairs: ls.len(), literals: ls.iter().map(|l| l.bytes.clone()).collect(), offset: 2 }));
                }
            }
            use super::Node;
            if let Node::Concat(v) = node {
                if let [Node::Look(Look::Word), inner, Node::Look(Look::Word)] = v.as_slice() {
                    if let Some(words) = Self::words(inner) {
                        let mut p = Self { entry: 1, ci: false, word: true, single_byte: false, literals: Vec::new(),
                            masks: [[0;16];4], pairs: 0, offset: 1 };
                        for word in words {
                            if word.len() == 1 {
                                p.single_byte = true;
                                p.add(&word, &[])?;
                                for row in &mut p.masks[2..] {
                                    for mask in row { *mask |= 1 << (p.pairs-1); }
                                }
                            } else {
                                p.add(&word[..1], &word[1..2])?;
                            }
                            p.literals.push(word);
                        }
                        return Some(Box::new(p));
                    }
                }
            }
            if let Some(words) = Self::folded(node) {
                let mut masks = [[0;16];4];
                for (i, w) in words.iter().enumerate() {
                    for j in 0..3 { masks[j][(w[j] & 15) as usize] |= 1 << i; }
                }
                return Some(Box::new(Self { masks, ci: true, word: false, single_byte: false, entry: 1, pairs: words.len(),
                    literals: words, offset: 2 }));
            }
            let entry = match prog.insts.get(1..6) {
                Some([Inst::Byte(b), Inst::Split(a, z), Inst::Class { ascii, .. }, Inst::Jmp(2), Inst::Split(..)])
                    if b.is_ascii() && matches!((a,z), (3,5) | (5,3))
                        && ascii[(*b >> 6) as usize] & (1 << (*b & 63)) == 0 => 5,
                _ => 1,
            };
            let mut filter = Self { entry, ci: false, word: false, single_byte: false, literals: Vec::new(), masks: [[0;16];4], pairs: 0, offset: 1 };
            let mut farther = Self { entry, ci: false, word: false, single_byte: false, literals: Vec::new(), masks: [[0;16];4], pairs: 0, offset: 2 };
            let mut fourth = Self { entry, ci: false, word: false, single_byte: false, literals: Vec::new(), masks: [[0;16];4], pairs: 0, offset: 3 };
            let mut pending = vec![(entry, Vec::new())];
            let mut budget = 96usize;
            while let Some((mut pc, mut first)) = pending.pop() {
                loop {
                    budget = budget.checked_sub(1)?;
                    let bytes = match &prog.insts[pc] {
                        Inst::Byte(b) => vec![*b],
                        Inst::ByteCi(b) => vec![*b, b.to_ascii_uppercase()],
                        Inst::Class { ascii, ranges } => {
                            let mut bytes: Vec<u8> = (0..128u8).filter(|&b|
                                ascii[(b / 64) as usize] & (1 << (b % 64)) != 0).collect();
                            if bytes.len() > 64 || ranges.len() > 8 { return None; }
                            for &(lo, hi) in ranges.iter() {
                                if hi - lo > 7 { return None; }
                                for n in lo..=hi {
                                    let mut buf = [0; 4];
                                    let s = char::from_u32(n)?.encode_utf8(&mut buf).as_bytes();
                                    if first.is_empty() {
                                        filter.add(&s[..1], &s[1..2])?;
                                    } else {
                                        bytes.push(s[0]);
                                    }
                                }
                            }
                            if bytes.is_empty() { break; }
                            bytes
                        }
                        Inst::Split(a,b) => {
                            pending.push((*b, first.clone()));
                            pc = *a;
                            continue;
                        }
                        Inst::Jmp(a) => { pc = *a; continue; }
                        Inst::Save(_) | Inst::Look(Look::Word | Look::NotWord) => {
                            pc += 1;
                            continue;
                        }
                        _ => return None,
                    };
                    if !first.is_empty() {
                        filter.add(&first, &bytes)?;
                        if bytes.iter().all(u8::is_ascii) {
                            if matches!(prog.insts.get(pc+1), Some(Inst::Byte(_) | Inst::ByteCi(_))) {
                                if let Some(Inst::Byte(b)) = prog.insts.get(pc+2) {
                                    fourth.add(&first, &[*b])?;
                                }
                            }
                            match prog.insts.get(pc+1) {
                                Some(Inst::Byte(b)) => farther.add(&first, &[*b])?,
                                Some(Inst::ByteCi(b)) => farther.add(&first, &[*b, b.to_ascii_uppercase()])?,
                                _ => {}
                            }
                        }
                        break;
                    }
                    first = bytes;
                    pc += 1;
                }
            }
            if filter.pairs > 1 && filter.pairs == farther.pairs { filter = farther; }
            if filter.pairs == fourth.pairs { filter = fourth; }
            (filter.pairs > 0).then(|| Box::new(filter))
        }
    }

    pub(super) fn search(&self, prog: &Prog, h: &[u8]) -> Option<bool> {
        #[cfg(target_arch = "x86_64")]
        if h.len() >= 32 + self.offset {
            return unsafe {
                if self.word { self.scan::<false,true>(prog,h) }
                else if !self.literals.is_empty() { self.scan::<true,true>(prog,h) }
                else { self.scan::<false,false>(prog,h) }
            };
        }
        let _ = (prog, h);
        None
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn scan<const TRIPLE: bool, const DIRECT: bool>(&self, prog: &Prog, h: &[u8]) -> Option<bool> {
        use std::arch::x86_64::*;
        let [a,b,c,d] = self.masks.map(|m| _mm256_broadcastsi128_si256(_mm_loadu_si128(m.as_ptr().cast())));
        let mask = _mm256_set1_epi8(15);
        let test = |v, low, high| {
            let lo = _mm256_and_si256(v, mask);
            let hi = _mm256_and_si256(_mm256_srli_epi16(v, 4), mask);
            _mm256_and_si256(_mm256_shuffle_epi8(low, lo), _mm256_shuffle_epi8(high, hi))
        };
        let mut pos = 0;
        let mut fuel = 96usize;
        loop {
            let ptr = h.as_ptr().add(pos);
            let x = _mm256_loadu_si256(ptr.cast());
            let y = _mm256_loadu_si256(ptr.add(self.offset).cast());
            let hits = if TRIPLE {
                let mid = _mm256_loadu_si256(ptr.add(1).cast());
                let (x,mid,y) = if self.ci {
                    (_mm256_and_si256(x,mask),_mm256_and_si256(mid,mask),_mm256_and_si256(y,mask))
                } else { (x,mid,y) };
                let mut ends = _mm256_and_si256(_mm256_shuffle_epi8(a,x), _mm256_shuffle_epi8(c,y));
                if !self.ci {
                    let high = _mm256_and_si256(_mm256_srli_epi16(x, 4), mask);
                    ends = _mm256_and_si256(ends, _mm256_shuffle_epi8(d, high));
                }
                _mm256_and_si256(ends, _mm256_shuffle_epi8(b,mid))
            } else {
                _mm256_and_si256(test(x,a,b), test(y,c,d))
            };
            let mut lanes = !_mm256_movemask_epi8(_mm256_cmpeq_epi8(hits, _mm256_setzero_si256())) as u32;
            while lanes != 0 {
                let i = pos + lanes.trailing_zeros() as usize;
                if DIRECT {
                    let ids: [u8;32] = std::mem::transmute(hits);
                    let mut candidates = ids[i-pos];
                    while candidates != 0 {
                        fuel = fuel.checked_sub(1)?;
                        let lit = &self.literals[candidates.trailing_zeros() as usize];
                        candidates &= candidates - 1;
                        if !TRIPLE {
                            if lit.len() > 2 && !h[i+2..].starts_with(&lit[2..]) { continue; }
                            if exec::look(Look::Word, h, i) && exec::look(Look::Word, h, i + lit.len()) {
                                return Some(true);
                            }
                        } else if self.ci {
                            if h[i..].get(..lit.len()).is_some_and(|s| s.eq_ignore_ascii_case(lit)) {
                                return Some(true);
                            }
                        } else if h[i..].starts_with(lit) {
                            return Some(true);
                        }
                    }
                    lanes &= lanes - 1;
                    continue;
                }
                if self.entry != 1 && !prefix_matches(&prog.insts, h, i, &mut fuel)? {
                    lanes &= lanes - 1;
                    continue;
                }
                if confirm(&prog.insts, h, self.entry, i, &mut fuel)? { return Some(true); }
                lanes &= lanes - 1;
            }
            if pos == h.len() - 32 - self.offset {
                if DIRECT && !TRIPLE && self.single_byte && self.literals.iter().any(|l| l == &h[h.len()-1..]) {
                    return Some(exec::look(Look::Word,h,h.len()-1) && exec::look(Look::Word,h,h.len()));
                }
                return Some(false);
            }
            pos = (pos + 32).min(h.len() - 32 - self.offset);
        }
    }
}

#[cfg(target_arch = "x86_64")]
fn prefix_matches(code: &[Inst], h: &[u8], mut i: usize, fuel: &mut usize) -> Option<bool> {
    let Inst::Byte(b) = code[1] else { unreachable!() };
    let Inst::Class { ascii, ranges } = &code[3] else { unreachable!() };
    while i > 0 {
        *fuel = fuel.checked_sub(1)?;
        let v = h[i-1];
        if v == b { return Some(true); }
        if v < 128 {
            if ascii[(v >> 6) as usize] & (1 << (v & 63)) == 0 { break; }
            i -= 1;
        } else {
            let c = exec::prev_char(h, i)?;
            if !class::contains(ranges, c) { break; }
            i -= char::from_u32(c)?.len_utf8();
        }
    }
    Some(false)
}

pub(super) fn confirm(code: &[Inst], h: &[u8], mut pc: usize, mut i: usize, fuel: &mut usize) -> Option<bool> {
    loop {
        *fuel = fuel.checked_sub(1)?;
        match &code[pc] {
            Inst::Byte(b) if h.get(i) == Some(b) => i += 1,
            Inst::ByteCi(b) if h.get(i).is_some_and(|v| v.to_ascii_lowercase() == *b) => i += 1,
            Inst::Class { ascii, ranges } => match exec::decode(h, i) {
                Some((c, 1)) if ascii[(c / 64) as usize] & (1 << (c % 64)) != 0 => i += 1,
                Some((c, n)) if n > 1 && class::contains(ranges, c) => i += n,
                _ => return Some(false),
            },
            Inst::Any { nl } => match exec::decode(h, i) {
                Some((c,n)) if *nl || c != 10 => i += n,
                _ => return Some(false),
            },
            Inst::Look(l) if exec::look(*l, h, i) => {}
            Inst::Save(_) => {}
            Inst::Jmp(a) => { pc = *a; continue; }
            Inst::Split(a,b) => {
                if *a == code.len()-2 || *b == code.len()-2 { return Some(true); }
                if confirm(code, h, *a, i, fuel)? { return Some(true); }
                pc = *b;
                continue;
            }
            Inst::Match => return Some(true),
            _ => return Some(false),
        }
        pc += 1;
    }
}
