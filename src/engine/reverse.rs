use super::{class, exec::{self, Inst, Prog}, packed, Look, Node};

enum Part {
    Byte(u8),
    StartOr(Inst),
    Run(Inst, usize),
}

pub(super) struct Reverse {
    needle: u8,
    parts: Vec<Part>,
    tail: Vec<Inst>,
}

fn inner(mut node: &Node) -> &Node {
    while let Node::Group { node: n, .. } = node { node = n; }
    node
}

fn member(set: &Inst, c: u32) -> bool {
    let Inst::Class { ascii, ranges } = set else { unreachable!() };
    if c < 128 { ascii[c as usize >> 6] & (1 << (c & 63)) != 0 }
    else { class::contains(ranges, c) }
}

impl Reverse {
    pub(super) fn compile(n: &Node, prog: &Prog, line: bool) -> Option<Box<Self>> {
        let Node::Concat(ns) = n else { return None };
        if !prog.memo || prog.has_prefix() || ns.len() > 24 { return None; }
        let i = ns.iter().rposition(|n| matches!(n, Node::Lit { c, ci: false } if c.is_ascii()))?;
        let Node::Lit { c, .. } = ns[i] else { return None };
        if matches!(ns[0], Node::Lit { c: open, .. } if open == c) { return None; }
        let mut parts = Vec::new();
        let mut has_run = false;
        for n in &ns[..i] {
            let part = match inner(n) {
                Node::Lit { c, ci: false } if c.is_ascii() => Part::Byte(*c as u8),
                Node::Alt(v) if parts.is_empty() => {
                    let [Node::Look(Look::StartLine | Look::StartText), Node::Class(r)] = v.as_slice() else { return None };
                    Part::StartOr(exec::class_inst(r))
                }
                Node::Repeat { node, min, max: None, .. } => {
                    let Node::Class(r) = inner(node) else { return None };
                    match parts.last()? {
                        Part::Byte(b) if !class::contains(r, *b as u32) => {}
                        Part::StartOr(_) => {
                            let Node::Alt(v) = inner(&ns[0]) else { return None };
                            let Node::Class(left) = &v[1] else { return None };
                            if !class::intersect(r, left).is_empty() { return None; }
                        }
                        _ => return None,
                    }
                    has_run = true;
                    Part::Run(exec::class_inst(r), *min as usize)
                }
                _ => return None,
            };
            parts.push(part);
        }
        if !has_run || (i+1 != ns.len() && !matches!(parts.first(), Some(Part::StartOr(_)))) {
            return None;
        }
        let tail = if i+1 == ns.len() { Vec::new() } else {
            exec::compile(&Node::Concat(ns[i+1..].to_vec()), 0, line).ok()?.insts
        };
        parts.reverse();
        Some(Box::new(Self { needle: c as u8, parts, tail }))
    }

    pub(super) fn search(&self, h: &[u8]) -> Option<bool> {
        let mut fuel = 128usize;
        'next: for at in memchr::memchr_iter(self.needle, h) {
            let mut i = at;
            for part in &self.parts {
                fuel = fuel.checked_sub(1)?;
                match part {
                    Part::Byte(b) => {
                        if i == 0 || h[i-1] != *b { continue 'next; }
                        i -= 1;
                    }
                    Part::StartOr(set) if i > 0 => {
                        let c = exec::prev_char(h, i)?;
                        if c == 10 { return None; }
                        if !member(set, c) { continue 'next; }
                    }
                    Part::StartOr(_) => {}
                    Part::Run(set, min) => {
                        let mut count = 0;
                        while i > 0 {
                            let c = if h[i-1] < 128 { h[i-1] as u32 } else { exec::prev_char(h, i)? };
                            if c == 10 { return None; }
                            if !member(set, c) { break; }
                            fuel = fuel.checked_sub(1)?;
                            i -= char::from_u32(c)?.len_utf8();
                            count += 1;
                        }
                        if count < *min { continue 'next; }
                    }
                }
            }
            if self.tail.is_empty() || packed::confirm(&self.tail, h, 1, at+1, &mut fuel)? {
                return Some(true);
            }
        }
        Some(false)
    }
}
