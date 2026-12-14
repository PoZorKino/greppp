use super::class::{self, Ranges};
use super::{Look, Node};
use std::cell::RefCell;

const MAX_INSTS: usize = 200_000;
const MEMO_BITS: usize = 1 << 29;
const STEP_LIMIT: u64 = 200_000_000;

pub enum Inst {
    Byte(u8),
    ByteCi(u8),
    Class { ascii: [u64; 2], ranges: Box<[(u32, u32)]> },
    Any { nl: bool },
    Split(usize, usize),
    Jmp(usize),
    Save(usize),
    Look(Look),
    Backref { group: usize, ci: bool },
    Around { sub: usize, ahead: bool, negate: bool, back: Option<usize> },
    Match,
}

pub struct Prog {
    pub insts: Vec<Inst>,
    pub subs: Vec<Prog>,
    pub memo: bool,
    pub slots: usize,
    pub first: Option<Box<[bool; 256]>>,
}

struct C {
    insts: Vec<Inst>,
    subs: Vec<Prog>,
    line: bool,
}

fn class_inst(r: &Ranges) -> Inst {
    let mut ascii = [0u64; 2];
    let mut rest = Vec::new();
    for &(a, b) in r {
        let mut lo = a;
        while lo <= b && lo < 128 {
            ascii[(lo >> 6) as usize] |= 1 << (lo & 63);
            lo += 1;
        }
        if lo <= b {
            rest.push((lo, b));
        }
    }
    Inst::Class { ascii, ranges: rest.into_boxed_slice() }
}

fn max_len(n: &Node) -> Option<usize> {
    Some(match n {
        Node::Empty | Node::Look(_) | Node::Around { .. } => 0,
        Node::Lit { .. } | Node::Class(_) | Node::Any { .. } => 4,
        Node::Group { node, .. } => max_len(node)?,
        Node::Concat(v) => v.iter().map(max_len).sum::<Option<usize>>()?,
        Node::Alt(v) => v.iter().map(max_len).collect::<Option<Vec<_>>>()?.into_iter().max().unwrap_or(0),
        Node::Repeat { node, max, .. } => max_len(node)? * (*max)? as usize,
        Node::Backref { .. } => return None,
    })
}

impl C {
    fn push(&mut self, i: Inst) -> Result<usize, String> {
        if self.insts.len() >= MAX_INSTS {
            return Err("regex is too big".into());
        }
        self.insts.push(i);
        Ok(self.insts.len() - 1)
    }

    fn emit(&mut self, n: &Node) -> Result<(), String> {
        match n {
            Node::Empty => {}
            Node::Lit { c, ci } => {
                if *ci && c.is_ascii_alphabetic() {
                    self.push(Inst::ByteCi(c.to_ascii_lowercase() as u8))?;
                } else if *ci {
                    let mut r: Ranges = vec![(*c as u32, *c as u32)];
                    for &v in class::fold_variants(*c as u32) {
                        r.push((v, v));
                    }
                    self.push(class_inst(&class::norm(r)))?;
                } else {
                    let mut b = [0u8; 4];
                    for &x in c.encode_utf8(&mut b).as_bytes() {
                        self.push(Inst::Byte(x))?;
                    }
                }
            }
            Node::Class(r) => {
                let r = if self.line { class::difference(r, &vec![(10, 10)]) } else { r.clone() };
                self.push(class_inst(&r))?;
            }
            Node::Any { nl } => {
                self.push(Inst::Any { nl: *nl && !self.line })?;
            }
            Node::Look(l) => {
                self.push(Inst::Look(*l))?;
            }
            Node::Group { node, cap } => {
                if let Some(i) = cap {
                    self.push(Inst::Save(2 * i))?;
                    self.emit(node)?;
                    self.push(Inst::Save(2 * i + 1))?;
                } else {
                    self.emit(node)?;
                }
            }
            Node::Concat(v) => {
                for x in v {
                    self.emit(x)?;
                }
            }
            Node::Alt(v) => {
                let mut jumps = Vec::new();
                for (k, x) in v.iter().enumerate() {
                    if k + 1 < v.len() {
                        let split = self.push(Inst::Split(0, 0))?;
                        self.emit(x)?;
                        jumps.push(self.push(Inst::Jmp(0))?);
                        let next = self.insts.len();
                        self.insts[split] = Inst::Split(split + 1, next);
                    } else {
                        self.emit(x)?;
                    }
                }
                let end = self.insts.len();
                for j in jumps {
                    self.insts[j] = Inst::Jmp(end);
                }
            }
            Node::Repeat { node, min, max, greedy } => {
                for _ in 0..*min {
                    self.emit(node)?;
                }
                match max {
                    None => {
                        if *min == 0 {
                            let split = self.push(Inst::Split(0, 0))?;
                            self.emit(node)?;
                            self.push(Inst::Jmp(split))?;
                            let end = self.insts.len();
                            self.insts[split] = if *greedy { Inst::Split(split + 1, end) } else { Inst::Split(end, split + 1) };
                        } else {
                            let body = self.insts.len();
                            self.emit(node)?;
                            let split = self.push(Inst::Split(0, 0))?;
                            let end = self.insts.len();
                            self.insts[split] = if *greedy { Inst::Split(body, end) } else { Inst::Split(end, body) };
                        }
                    }
                    Some(m) => {
                        let mut splits = Vec::new();
                        for _ in *min..*m {
                            splits.push(self.push(Inst::Split(0, 0))?);
                            self.emit(node)?;
                        }
                        let end = self.insts.len();
                        for s in splits {
                            self.insts[s] = if *greedy { Inst::Split(s + 1, end) } else { Inst::Split(end, s + 1) };
                        }
                    }
                }
            }
            Node::Backref { group, ci } => {
                self.push(Inst::Backref { group: *group, ci: *ci })?;
            }
            Node::Around { node, ahead, negate } => {
                let mut c = C { insts: Vec::new(), subs: Vec::new(), line: self.line };
                c.emit(node)?;
                c.insts.push(Inst::Match);
                let memo = !uses_caps(&c.insts, &c.subs);
                let sub = Prog { insts: c.insts, subs: c.subs, memo, slots: 2, first: None };
                self.subs.push(sub);
                let back = if *ahead { None } else { max_len(node) };
                self.push(Inst::Around { sub: self.subs.len() - 1, ahead: *ahead, negate: *negate, back })?;
            }
        }
        Ok(())
    }
}

fn uses_caps(insts: &[Inst], subs: &[Prog]) -> bool {
    insts.iter().any(|i| matches!(i, Inst::Backref { .. } | Inst::Around { .. })) || subs.iter().any(|p| uses_caps(&p.insts, &p.subs))
}

fn first_bytes(insts: &[Inst]) -> Option<Box<[bool; 256]>> {
    let mut set = Box::new([false; 256]);
    let mut seen = vec![false; insts.len()];
    let mut stack = vec![0usize];
    while let Some(pc) = stack.pop() {
        if seen[pc] {
            continue;
        }
        seen[pc] = true;
        match &insts[pc] {
            Inst::Byte(b) => set[*b as usize] = true,
            Inst::ByteCi(b) => {
                set[b.to_ascii_lowercase() as usize] = true;
                set[b.to_ascii_uppercase() as usize] = true;
            }
            Inst::Class { ascii, ranges } => {
                for b in 0..128usize {
                    if ascii[b >> 6] & (1 << (b & 63)) != 0 {
                        set[b] = true;
                    }
                }
                for &(a, b) in ranges.iter() {
                    let lo = lead(a);
                    let hi = lead(b);
                    for x in lo..=hi {
                        set[x as usize] = true;
                    }
                }
            }
            Inst::Any { .. } => return None,
            Inst::Split(a, b) => {
                stack.push(*a);
                stack.push(*b);
            }
            Inst::Jmp(a) => stack.push(*a),
            Inst::Save(_) | Inst::Look(_) | Inst::Around { .. } => stack.push(pc + 1),
            Inst::Backref { .. } | Inst::Match => return None,
        }
    }
    Some(set)
}

fn lead(c: u32) -> u8 {
    let mut b = [0u8; 4];
    match char::from_u32(c) {
        Some(ch) => ch.encode_utf8(&mut b).as_bytes()[0],
        None => 0xED,
    }
}

pub fn compile(n: &Node, groups: usize, line: bool) -> Result<Prog, String> {
    let mut c = C { insts: Vec::new(), subs: Vec::new(), line };
    c.push(Inst::Save(0))?;
    c.emit(n)?;
    c.push(Inst::Save(1))?;
    c.push(Inst::Match)?;
    let first = first_bytes(&c.insts);
    let memo = !uses_caps(&c.insts, &c.subs);
    Ok(Prog { insts: c.insts, subs: c.subs, memo, slots: (groups + 1) * 2, first })
}

#[inline]
pub fn decode(h: &[u8], i: usize) -> Option<(u32, usize)> {
    let b0 = *h.get(i)?;
    if b0 < 0x80 {
        return Some((b0 as u32, 1));
    }
    let (len, init) = match b0 {
        0xC2..=0xDF => (2, (b0 & 0x1F) as u32),
        0xE0..=0xEF => (3, (b0 & 0x0F) as u32),
        0xF0..=0xF4 => (4, (b0 & 0x07) as u32),
        _ => return None,
    };
    if i + len > h.len() {
        return None;
    }
    let mut c = init;
    for k in 1..len {
        let b = h[i + k];
        if b & 0xC0 != 0x80 {
            return None;
        }
        c = (c << 6) | (b & 0x3F) as u32;
    }
    let ok = match len {
        3 => c >= 0x800 && !(0xD800..=0xDFFF).contains(&c),
        4 => (0x10000..=0x10FFFF).contains(&c),
        _ => true,
    };
    ok.then_some((c, len))
}

fn prev_char(h: &[u8], i: usize) -> Option<u32> {
    if i == 0 {
        return None;
    }
    let mut s = i - 1;
    let lo = i.saturating_sub(4);
    while s > lo && h[s] & 0xC0 == 0x80 {
        s -= 1;
    }
    match decode(h, s) {
        Some((c, l)) if s + l == i => Some(c),
        _ => None,
    }
}

fn is_word_at(h: &[u8], i: usize) -> bool {
    match decode(h, i) {
        Some((c, _)) => class::is_word_char(c),
        None => false,
    }
}

fn is_word_before(h: &[u8], i: usize) -> bool {
    if i > 0 && h[i - 1] < 0x80 {
        let b = h[i - 1];
        return b.is_ascii_alphanumeric() || b == b'_';
    }
    prev_char(h, i).map(class::is_word_char).unwrap_or(false)
}

fn look(l: Look, h: &[u8], i: usize) -> bool {
    match l {
        Look::StartLine => i == 0 || h[i - 1] == b'\n',
        Look::EndLine => i == h.len() || h[i] == b'\n',
        Look::StartText => i == 0,
        Look::EndText => i == h.len(),
        Look::Word => is_word_before(h, i) != is_word_at(h, i),
        Look::NotWord => is_word_before(h, i) == is_word_at(h, i),
        Look::WordStart => !is_word_before(h, i) && is_word_at(h, i),
        Look::WordEnd => is_word_before(h, i) && !is_word_at(h, i),
        Look::NotPrevWord => !is_word_before(h, i),
        Look::NotNextWord => !is_word_at(h, i),
    }
}

enum Job {
    Go(usize, usize),
    Restore(usize, Option<usize>),
}

#[derive(Default)]
struct Scratch {
    visited: Vec<u64>,
    stack: Vec<Job>,
    caps: Vec<Option<usize>>,
}

thread_local! {
    static SCRATCH: RefCell<Vec<Scratch>> = const { RefCell::new(Vec::new()) };
}

fn with_scratch<T>(f: impl FnOnce(&mut Scratch) -> T) -> T {
    let mut s = SCRATCH.with(|p| p.borrow_mut().pop()).unwrap_or_default();
    let r = f(&mut s);
    SCRATCH.with(|p| p.borrow_mut().push(s));
    r
}

struct Run<'a> {
    prog: &'a Prog,
    hay: &'a [u8],
    base: usize,
    width: usize,
    memo: bool,
    must_end: Option<usize>,
    steps: u64,
}

impl Run<'_> {
    fn attempt(&mut self, s: usize, sc: &mut Scratch) -> bool {
        let insts = &self.prog.insts;
        let h = self.hay;
        sc.stack.clear();
        sc.stack.push(Job::Go(0, s));
        while let Some(job) = sc.stack.pop() {
            let (mut pc, mut pos) = match job {
                Job::Restore(slot, old) => {
                    sc.caps[slot] = old;
                    continue;
                }
                Job::Go(pc, pos) => (pc, pos),
            };
            loop {
                if self.memo {
                    let k = pc * self.width + (pos - self.base);
                    let (w, bit) = (k >> 6, 1u64 << (k & 63));
                    if sc.visited[w] & bit != 0 {
                        break;
                    }
                    sc.visited[w] |= bit;
                } else {
                    self.steps += 1;
                    if self.steps > STEP_LIMIT {
                        return false;
                    }
                }
                match &insts[pc] {
                    Inst::Byte(b) => {
                        if pos < h.len() && h[pos] == *b {
                            pc += 1;
                            pos += 1;
                            continue;
                        }
                        break;
                    }
                    Inst::ByteCi(b) => {
                        if pos < h.len() && h[pos].to_ascii_lowercase() == *b {
                            pc += 1;
                            pos += 1;
                            continue;
                        }
                        break;
                    }
                    Inst::Class { ascii, ranges } => {
                        if pos < h.len() && h[pos] < 0x80 {
                            let b = h[pos] as usize;
                            if ascii[b >> 6] & (1 << (b & 63)) != 0 {
                                pc += 1;
                                pos += 1;
                                continue;
                            }
                            break;
                        }
                        match decode(h, pos) {
                            Some((c, l)) if class::contains(ranges, c) => {
                                pc += 1;
                                pos += l;
                                continue;
                            }
                            _ => break,
                        }
                    }
                    Inst::Any { nl } => match decode(h, pos) {
                        Some((c, l)) if *nl || c != 10 => {
                            pc += 1;
                            pos += l;
                            continue;
                        }
                        _ => break,
                    },
                    Inst::Split(a, b) => {
                        sc.stack.push(Job::Go(*b, pos));
                        pc = *a;
                    }
                    Inst::Jmp(a) => pc = *a,
                    Inst::Save(slot) => {
                        if *slot < sc.caps.len() {
                            sc.stack.push(Job::Restore(*slot, sc.caps[*slot]));
                            sc.caps[*slot] = Some(pos);
                        }
                        pc += 1;
                    }
                    Inst::Look(l) => {
                        if look(*l, h, pos) {
                            pc += 1;
                            continue;
                        }
                        break;
                    }
                    Inst::Backref { group, ci } => {
                        let (Some(Some(a)), Some(Some(b))) = (sc.caps.get(2 * group), sc.caps.get(2 * group + 1)) else { break };
                        let (a, b) = (*a, *b);
                        let n = b - a;
                        if pos + n <= h.len() && (if *ci { h[a..b].eq_ignore_ascii_case(&h[pos..pos + n]) } else { h[a..b] == h[pos..pos + n] }) {
                            pc += 1;
                            pos += n;
                            continue;
                        }
                        break;
                    }
                    Inst::Around { sub, ahead, negate, back } => {
                        let sub = &self.prog.subs[*sub];
                        let found = if *ahead {
                            sub_match(sub, h, pos, None, &sc.caps)
                        } else {
                            let lo = match back {
                                Some(m) => pos.saturating_sub(*m),
                                None => 0,
                            };
                            (lo..=pos).rev().find_map(|s| sub_match(sub, h, s, Some(pos), &sc.caps))
                        };
                        if found.is_some() != *negate {
                            if let Some(newcaps) = found.filter(|_| !*negate) {
                                for (slot, v) in newcaps.into_iter().enumerate().skip(2) {
                                    if slot < sc.caps.len() && sc.caps[slot] != v {
                                        sc.stack.push(Job::Restore(slot, sc.caps[slot]));
                                        sc.caps[slot] = v;
                                    }
                                }
                            }
                            pc += 1;
                            continue;
                        }
                        break;
                    }
                    Inst::Match => {
                        if self.must_end.map(|e| e == pos).unwrap_or(true) {
                            return true;
                        }
                        break;
                    }
                }
            }
        }
        false
    }
}

fn sub_match(prog: &Prog, h: &[u8], s: usize, must_end: Option<usize>, caps: &[Option<usize>]) -> Option<Vec<Option<usize>>> {
    let mut sc = Scratch::default();
    sc.caps = caps.to_vec();
    let width = h.len() - s + 1;
    let bits = width * prog.insts.len();
    let memo = prog.memo && bits <= MEMO_BITS;
    if memo {
        sc.visited = vec![0; bits.div_ceil(64)];
    }
    let mut run = Run { prog, hay: h, base: s, width, memo, must_end, steps: 0 };
    run.attempt(s, &mut sc).then_some(sc.caps)
}

pub fn search(prog: &Prog, hay: &[u8], start: usize, out: &mut [Option<usize>]) -> bool {
    search_mode(prog, hay, start, out, true)
}

pub fn search_mode(prog: &Prog, hay: &[u8], start: usize, out: &mut [Option<usize>], boundary: bool) -> bool {
    if start > hay.len() {
        return false;
    }
    with_scratch(|sc| {
        let n = out.len().max(prog.slots);
        sc.caps.clear();
        sc.caps.resize(n, None);
        let width = hay.len() - start + 1;
        let bits = width * prog.insts.len();
        let memo = prog.memo && bits <= MEMO_BITS;
        if memo {
            let words = bits.div_ceil(64);
            sc.visited.clear();
            sc.visited.resize(words, 0);
        }
        let mut run = Run { prog, hay, base: start, width, memo, must_end: None, steps: 0 };
        let mut s = start;
        loop {
            while boundary && s < hay.len() && s > 0 && hay[s] & 0xC0 == 0x80 && hay[s - 1] >= 0x80 {
                s += 1;
            }
            if let Some(fb) = &prog.first {
                while s < hay.len() && !fb[hay[s] as usize] {
                    s += 1;
                }
                if s >= hay.len() {
                    return false;
                }
            }
            for c in sc.caps.iter_mut() {
                *c = None;
            }
            if run.attempt(s, sc) {
                let k = out.len().min(sc.caps.len());
                out[..k].copy_from_slice(&sc.caps[..k]);
                return true;
            }
            if s >= hay.len() {
                return false;
            }
            s += 1;
        }
    })
}
