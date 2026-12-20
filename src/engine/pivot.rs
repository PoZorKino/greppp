use super::{class, exec::{self, Inst, Prog}, packed, Node};

pub(super) struct Pivot {
    bytes: Vec<u8>,
    before: usize,
    pc: usize,
    gap: Option<class::Ranges>,
    union: Option<Inst>,
}

impl Pivot {
    pub(super) fn compile(n: &Node, prog: &Prog) -> Option<Self> {
        if !prog.memo { return None; }
        let Node::Concat(nodes) = n else { return None };
        let Node::Repeat { node, min: before @ 1.., max, .. } = nodes.first()? else { return None };
        let before = *before as usize;
        let mut union = None;
        let mut inner = node.as_ref();
        while let Node::Group { node, .. } = inner { inner = node; }
        let mut pc;
        if let Node::Alt(branches) = inner {
            if !matches!(nodes.as_slice(), [_, Node::Class(_)]) { return None; }
            let mut combined = Vec::new();
            for branch in branches {
                let Node::Repeat { node, min: 1, .. } = branch else { return None };
                let Node::Class(r) = node.as_ref() else { return None };
                combined.extend_from_slice(r);
            }
            union = Some(exec::class_inst(&class::norm(combined)));
            pc = prog.insts.len().checked_sub(3)?;
        } else {
            if !matches!(node.as_ref(), Node::Class(_)) { return None; }
            pc = before + 1 + max.map_or(3, |m| 2 * (m as usize - before));
        }
        let mut gap = None;
        if let Some(Node::Repeat { node, min: 0, max: None, .. }) = nodes.get(1) {
            let Node::Class(first) = inner else { return None };
            let Node::Class(skip) = node.as_ref() else { return None };
            if !class::intersect(first, skip).is_empty() { return None; }
            gap = Some(skip.clone());
            pc += 3;
        }
        while matches!(prog.insts.get(pc), Some(Inst::Save(_))) { pc += 1; }
        let mut bytes = Vec::new();
        match &prog.insts[pc] {
            Inst::Byte(b) => bytes.push(*b),
            Inst::Class { ascii, ranges } => {
                for b in 0..128u8 {
                    if ascii[(b / 64) as usize] & (1 << (b % 64)) != 0 {
                        bytes.push(b);
                        if bytes.len() > 3 { return None; }
                    }
                }
                for &(lo, hi) in ranges.iter() {
                    let lead = |c| char::from_u32(c).map(|ch| ch.encode_utf8(&mut [0;4]).as_bytes()[0]);
                    for b in lead(lo)?..=lead(hi)? {
                        if !bytes.contains(&b) { bytes.push(b); }
                        if bytes.len() > 3 { return None; }
                    }
                }
            }
            _ => return None,
        }
        if bytes.is_empty() { return None; }
        Some(Self { bytes, before, pc, gap, union })
    }

    pub(super) fn search(&self, prog: &Prog, h: &[u8]) -> Option<bool> {
        if (self.union.is_some() || self.gap.is_some()) && memchr::memchr(b'\n', h).is_some() {
            return None;
        }
        let Inst::Class { ascii, ranges } = self.union.as_ref().unwrap_or(&prog.insts[1]) else { unreachable!() };
        let mut cursor = self.before;
        let mut fuel: usize = 96;
        while cursor < h.len() {
            let rest = &h[cursor..];
            let at = match self.bytes.as_slice() {
                [a] => memchr::memchr(*a, rest),
                [a,b] => memchr::memchr2(*a, *b, rest),
                [a,b,c] => memchr::memchr3(*a, *b, *c, rest),
                _ => unreachable!(),
            };
            let Some(delta) = at else { break };
            let at = cursor + delta;
            let mut pos = at;
            if let Some(skip) = &self.gap {
                while pos > 0 {
                    let c = exec::prev_char(h, pos)?;
                    if !class::contains(skip, c) { break; }
                    pos -= char::from_u32(c)?.len_utf8();
                    fuel = fuel.checked_sub(1)?;
                }
            }
            let mut count = 0;
            while count < self.before && pos > 0 {
                let b = h[pos-1];
                if b < 128 {
                    if ascii[(b / 64) as usize] & (1 << (b % 64)) == 0 { break; }
                    pos -= 1;
                } else {
                    let Some(c) = exec::prev_char(h, pos) else { break };
                    if !class::contains(ranges, c) { break; }
                    pos -= char::from_u32(c)?.len_utf8();
                }
                fuel = fuel.checked_sub(1usize)?;
                count += 1;
            }
            if count == self.before && packed::confirm(&prog.insts, h, self.pc, at, &mut fuel)? {
                return Some(true);
            }
            cursor = at + 1;
        }
        Some(false)
    }
}
