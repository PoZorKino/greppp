use super::{class, exec::decode, Node};

pub(super) struct Sequence {
    first: Set,
    next: Option<Set>,
    count: usize,
}

struct Set {
    masks: [[u8;16];2],
    possible: [bool; 256],
    ranges: class::Ranges,
}

impl Set {
    fn new(r: &class::Ranges) -> Option<Self> {
        if class::contains(r, 10) { return None; }
        let mut possible = [false; 256];
        let lead = |c| char::from_u32(c).map(|v| v.encode_utf8(&mut [0;4]).as_bytes()[0]);
        for &(lo, hi) in r {
            possible[lead(lo)? as usize..=lead(hi)? as usize].fill(true);
        }
        let masks = masks(&possible)?;
        Some(Self { masks, possible, ranges: r.clone() })
    }

    #[inline]
    fn len_at(&self, h: &[u8], i: usize) -> usize {
        let b = h[i];
        if !self.possible[b as usize] { return 0; }
        if b < 128 { return 1; }
        match decode(h, i) {
            Some((c,n)) if class::contains(&self.ranges, c) => n,
            _ => 0,
        }
    }
}

fn masks(set: &[bool;256]) -> Option<[[u8;16];2]> {
    let mut low = [0;16];
    let mut high = [0;16];
    let mut used = 0;
    for (i,row) in set.chunks_exact(16).enumerate() {
        if !row.contains(&true) { continue; }
        if used == 8 { return None; }
        high[i] = 1 << used;
        for (j,&yes) in row.iter().enumerate() {
            if yes { low[j] |= high[i]; }
        }
        used += 1;
    }
    Some([low,high])
}

impl Sequence {
    pub(super) fn compile(node: &Node) -> Option<Box<Self>> {
        if !std::arch::is_x86_feature_detected!("avx2") { return None; }
        if let Node::Repeat { node, min: 2, .. } = node {
            let Node::Class(ranges) = node.as_ref() else { return None };
            return Some(Box::new(Self { first: Set::new(ranges)?, next: None, count: 1 }));
        }
        let Node::Concat(nodes) = node else { return None };
        let mut body = nodes.as_slice();
        while let [Node::Repeat { min: 0, .. }, rest @ ..] = body { body = rest; }
        let [a,b] = body else { return None };
        let single = |n: &Node| match n {
            Node::Repeat { node, min: 1, .. } => matches!(node.as_ref(), Node::Class(_)),
            Node::Class(_) => true,
            _ => false,
        };
        fn ranges(n: &Node) -> Option<&class::Ranges> {
            match n {
                Node::Class(r) => Some(r),
                Node::Repeat { node, .. } => ranges(node),
                _ => None,
            }
        }
        if single(a) && single(b) {
            return Some(Box::new(Self { first: Set::new(ranges(a)?)?, next: Some(Set::new(ranges(b)?)?), count: 1 }));
        }
        let Node::Class(first) = a else { return None };
        let Node::Repeat { node, min: min @ 1.., .. } = b else { return None };
        let Node::Group { node, .. } = node.as_ref() else { return None };
        let Node::Concat(pair) = node.as_ref() else { return None };
        let [Node::Repeat { node, min: 0, max: Some(1), .. }, Node::Class(last)] = pair.as_slice() else { return None };
        let Node::Class(gap) = node.as_ref() else { return None };
        if first != last || !class::intersect(first, gap).is_empty() { return None; }
        let gap = class::difference(gap, &vec![(10,10)]);
        Some(Box::new(Self { first: Set::new(first)?, next: Some(Set::new(&gap)?), count: *min as usize + 1 }))
    }

    pub(super) fn search(&self, h: &[u8]) -> Option<bool> {
        if h.len() < 33 { return None; }
        if self.count > 1 && memchr::memchr(b'\n', h).is_some() { return None; }
        unsafe { self.scan(h) }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn scan(&self, h: &[u8]) -> Option<bool> {
        use std::arch::x86_64::*;
        let expand = |v: [u8;16]| _mm256_broadcastsi128_si256(_mm_loadu_si128(v.as_ptr().cast()));
        let [lo,hi] = self.first.masks.map(expand);
        let next = self.next.as_ref().unwrap_or(&self.first);
        let [nl,nh] = next.masks.map(expand);
        let mask = _mm256_set1_epi8(15);
        let test = |v, low, high| {
            let x = _mm256_shuffle_epi8(low, _mm256_and_si256(v,mask));
            let y = _mm256_shuffle_epi8(high, _mm256_and_si256(_mm256_srli_epi16(v,4),mask));
            !_mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_and_si256(x,y), _mm256_setzero_si256())) as u32
        };
        let mut pos = 0;
        let mut fuel = 96usize;
        loop {
            let ptr = h.as_ptr().add(pos);
            let v = _mm256_loadu_si256(ptr.cast());
            let mut hits = test(v,lo,hi);
            if self.count == 1 {
                let w = _mm256_loadu_si256(ptr.add(1).cast());
                hits &= test(w,nl,nh) | _mm256_movemask_epi8(v) as u32;
            }
            while hits != 0 {
                let mut i = pos + hits.trailing_zeros() as usize;
                hits &= hits-1;
                let mut n = 0;
                while i < h.len() {
                    fuel = fuel.checked_sub(1)?;
                    let len = self.first.len_at(h,i);
                    if len == 0 { break; }
                    i += len;
                    if self.count == 1 {
                        if i < h.len() && next.len_at(h,i) != 0 { return Some(true); }
                        break;
                    }
                    n += 1;
                    if n == self.count { return Some(true); }
                    if i < h.len() { i += next.len_at(h,i); }
                }
                if self.count > 1 {
                    hits &= u32::MAX.checked_shl((i-pos+1) as u32).unwrap_or(0);
                }
            }
            if pos == h.len()-33 { return Some(false); }
            pos = (pos+32).min(h.len()-33);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Flags, Regex};

    #[test]
    fn repeated_class_compares_adjacent_scalars() {
        for pattern in [r"\p{N}{2,}", r"\d{2,4}", r"\p{Lu}{2}", r"[a-zα-ω]{2,}"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            for start in 0..=65 {
                for pair in [
                    "١2".as_bytes(), "8٣".as_bytes(), "１𝟜".as_bytes(), "3.4".as_bytes(),
                    "Ⅺ½".as_bytes(), "AΣ".as_bytes(), "πx".as_bytes(), "𝟜".as_bytes(),
                    b"1\xff2", b"1\xd9", b"1\n3", b"\x8024", b"1\xc02",
                ] {
                    let mut h = vec![b'!'; start];
                    h.extend_from_slice(pair);
                    for pad in [0, 35] {
                        h.extend(std::iter::repeat_n(b'!', pad));
                        assert_eq!(re.is_match(&h), re.find_at(&h, 0).is_some(), "{pattern} {h:?}");
                    }
                }
            }
        }
    }
}
