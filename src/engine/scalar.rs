use super::{class, exec::{decode, Inst, Prog}, AsciiRun, Node};

pub(super) struct Run {
    min: usize,
    lead: Option<AsciiRun>,
    ascii_only: bool,
}

impl Run {
    pub(super) fn compile(n: &Node, prog: &Prog) -> Option<Self> {
        let min = match n {
            Node::Repeat { node, min: n @ 1.., .. } if matches!(node.as_ref(), Node::Class(_)) => *n as usize,
            Node::Class(_) => 1,
            _ => return None,
        };
        let Inst::Class { ascii, ranges } = &prog.insts[1] else { return None };
        let lead = if *ascii == [0,0] {
            let first = |c| char::from_u32(c).map(|x| x.encode_utf8(&mut [0;4]).as_bytes()[0]);
            let low = first(ranges.first()?.0)?;
            let high = first(ranges.last()?.1)?;
            Some(AsciiRun { low, width: high.checked_sub(low)?, len: 1 })
        } else { None };
        if lead.is_none() && !ranges.is_empty() { return None; }
        Some(Self { min, lead, ascii_only: ranges.is_empty() })
    }

    pub(super) fn search(&self, prog: &Prog, h: &[u8]) -> bool {
        let Inst::Class { ascii, ranges } = &prog.insts[1] else { unreachable!() };
        if self.ascii_only {
            let mut end = self.min;
            'scan: while end <= h.len() {
                for i in (end-self.min..end).rev() {
                    let b = h[i];
                    if b >= 128 || ascii[(b >> 6) as usize] & (1 << (b & 63)) == 0 {
                        end = i + 1 + self.min;
                        continue 'scan;
                    }
                }
                return true;
            }
            return false;
        }
        let lead = self.lead.as_ref().unwrap();
        let mut i = 0;
        let mut count = 0;
        let next_lead = |from: usize| match lead.width {
            0 => memchr::memchr(lead.low, &h[from..]).map(|n| n + from),
            1 => memchr::memchr2(lead.low, lead.low + 1, &h[from..]).map(|n| n + from),
            _ => lead.find(h, from),
        };
        while let Some(at) = next_lead(i) {
            if at != i { count = 0; }
            match decode(h, at) {
                Some((c, len)) if class::contains(ranges, c) => {
                    count += 1;
                    if count == self.min { return true; }
                    i = at + len;
                }
                _ => {
                    count = 0;
                    i = at + 1;
                }
            }
        }
        false
    }
}
