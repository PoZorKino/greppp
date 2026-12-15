use super::{class, exec, Look, Node};

pub(super) enum Delimited {
    Ordered(Vec<memchr::memmem::Finder<'static>>),
    Trailing { last: u128, skip: class::Ranges },
    Fields { open: Option<u8>, fields: Vec<Field> },
}

pub(super) struct Field {
    stop: Vec<u8>,
    delim: u8,
    min: usize,
    max: usize,
}

impl Delimited {
    pub(super) fn compile(node: &Node) -> Option<Box<Self>> {
        let Node::Concat(nodes) = node else { return None };
        if let [Node::Class(last), Node::Repeat { node, min: 0, max: None, .. },
            Node::Look(Look::EndLine | Look::EndText)] = nodes.as_slice() {
            let Node::Class(skip) = node.as_ref() else { return None };
            if last.iter().any(|&(_,hi)| hi >= 128) { return None; }
            let last = (0..128).fold(0, |m, c| m | ((class::contains(last,c) as u128) << c));
            return Some(Box::new(Self::Trailing { last, skip: skip.clone() }));
        }
        if nodes.iter().any(|n| matches!(n, Node::Repeat { node, min: 0, max: None, .. }
            if matches!(node.as_ref(), Node::Any { .. }))) {
            let mut pieces = Vec::new();
            let mut literal = Vec::new();
            for item in nodes {
                match item {
                    Node::Lit { c, ci: false } if c.is_ascii() => literal.push(*c as u8),
                    Node::Repeat { node, min: 0, max: None, .. } if matches!(node.as_ref(), Node::Any { .. }) => {
                        if !literal.is_empty() {
                            pieces.push(memchr::memmem::Finder::new(&literal).into_owned());
                            literal.clear();
                        }
                    }
                    _ => return None,
                }
            }
            if !literal.is_empty() {
                pieces.push(memchr::memmem::Finder::new(&literal).into_owned());
            }
            return (pieces.len() >= 2).then(|| Box::new(Self::Ordered(pieces)));
        }
        let open = match nodes.first()? {
            Node::Look(Look::StartText | Look::StartLine) => None,
            Node::Lit { c, ci: false } if c.is_ascii() => Some(*c as u8),
            _ => return None,
        };
        let mut fields = Vec::new();
        let mut tail = &nodes[1..];
        while let [Node::Repeat { node, min, max, .. }, Node::Lit { c, ci: false }, rest @ ..] = tail {
            let Node::Class(r) = node.as_ref() else { return None };
            if !c.is_ascii() || class::contains(r, *c as u32) { return None; }
            let mut stop = Vec::new();
            for (lo, hi) in class::complement(r) {
                if hi >= 128 || hi-lo > 2 { return None; }
                stop.extend(lo as u8..=hi as u8);
            }
            if stop.len() > 3 { return None; }
            fields.push(Field { stop, delim: *c as u8, min: *min as usize, max: max.map_or(usize::MAX, |x| x as usize) });
            tail = rest;
        }
        if !tail.is_empty() || fields.is_empty() { return None; }
        Some(Box::new(Self::Fields { open, fields }))
    }

    pub(super) fn search(&self, h: &[u8]) -> Option<bool> {
        if !matches!(self, Self::Fields { open: Some(_), .. }) && memchr::memchr(b'\n', h).is_some() {
            return None;
        }
        if let Self::Ordered(pieces) = self {
            if !h.is_ascii() { return None; }
            let mut rest = h;
            for piece in pieces {
                let Some(pos) = piece.find(rest) else { return Some(false) };
                rest = &rest[pos + piece.needle().len()..];
            }
            return Some(true);
        }
        let Self::Fields { open, fields } = self else {
            let Self::Trailing { last, skip } = self else { unreachable!() };
            let mut end = h.len();
            while end != 0 {
                let c = exec::prev_char(h, end)?;
                if c < 128 && last & (1 << c) != 0 { return Some(true); }
                if !class::contains(skip, c) { break; }
                end -= char::from_u32(c)?.len_utf8();
            }
            return Some(false);
        };
        let mut from = 0;
        let mut budget = h.len().saturating_mul(3);
        'start: loop {
            let mut i = if let Some(b) = open {
                let Some(d) = memchr::memchr(*b, &h[from..]) else { return Some(false) };
                if from == 0 && memchr::memchr(b'\n', &h[d..]).is_some() { return None; }
                from += d + 1;
                from
            } else { 0 };
            for field in fields {
                let bytes = &h[i..];
                let n = match field.stop.as_slice() {
                    [a] => memchr::memchr(*a, bytes),
                    [a,b] => memchr::memchr2(*a,*b,bytes),
                    [a,b,c] => memchr::memchr3(*a,*b,*c,bytes),
                    _ => unreachable!(),
                };
                let Some(n) = n else {
                    if open.is_none() || fields.len() == 1 { return Some(false); }
                    budget = budget.checked_sub(bytes.len())?;
                    continue 'start;
                };
                budget = budget.checked_sub(n + 1)?;
                if bytes[n] != field.delim || n < field.min ||
                    !std::str::from_utf8(&bytes[..n]).is_ok_and(|s|
                        n <= field.max && n / 4 >= field.min || (field.min..=field.max).contains(&s.chars().count())) {
                    if open.is_none() { return Some(false); }
                    continue 'start;
                }
                i += n + 1;
            }
            return Some(true);
        }
    }
}
