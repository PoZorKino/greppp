use super::class::{self, Ranges};
use super::{Look, Node};
use std::cell::RefCell;
use std::sync::Arc;

const MAX_INSTS: usize = 200_000;
const MEMO_BITS: usize = 1 << 29;
const STEP_LIMIT: u64 = 200_000_000;

pub enum Inst {
    Byte(u8),
    ByteCi(u8),
    Class { ascii: [u64; 2], ranges: Arc<[(u32, u32)]> },
    Any { nl: bool },
    Split(usize, usize),
    Jmp(usize),
    Save(usize),
    Look(Look),
    Backref { group: usize, ci: bool },
    Around { sub: usize, ahead: bool, negate: bool, back: Option<usize> },
    LoopEnter(usize),
    LoopCheck(usize, usize),
    CutEnter(usize),
    Cut(usize),
    Match,
}

impl Inst {
    #[inline]
    pub(super) fn consume(&self, hay: &[u8], pos: usize) -> Option<usize> {
        match self {
            Inst::Byte(b) if hay.get(pos) == Some(b) => Some(1),
            Inst::ByteCi(b) if hay.get(pos).is_some_and(|x| x.to_ascii_lowercase() == *b) => Some(1),
            Inst::Class { ascii, ranges } => match decode(hay, pos)? {
                (b, 1) => (ascii[(b >> 6) as usize] & (1 << (b & 63)) != 0).then_some(1),
                (c, width) => class::contains(ranges, c).then_some(width),
            },
            Inst::Any { nl } => {
                let (c, width) = decode(hay, pos)?;
                (*nl || c != 10).then_some(width)
            }
            _ => None,
        }
    }
}

pub struct Prog {
    pub(super) cache_id: u64,
    pub(super) runs: Option<Box<super::runs::Program>>,
    pub insts: Vec<Inst>,
    join: Vec<bool>,
    pub subs: Vec<Prog>,
    pub memo: bool,
    pub slots: usize,
    loops: usize,
    cuts: usize,
    pub(super) first: Option<Box<[bool; 256]>>,
    retry: Option<Box<[bool; 256]>>,
    delimiter: Option<u8>,
    prefix: Option<memchr::memmem::Finder<'static>>,
}

fn join_points(insts: &[Inst]) -> Vec<bool> {
    let mut join = vec![false; insts.len()];
    for i in insts {
        match i {
            Inst::Split(a, b) => {
                if *a < join.len() { join[*a] = true; }
                if *b < join.len() { join[*b] = true; }
            }
            Inst::Jmp(a) => {
                if *a < join.len() { join[*a] = true; }
            }
            _ => {}
        }
    }
    join
}

impl Prog {
    pub(crate) fn history(&self) -> usize {
        self.insts.iter().filter_map(|inst| match inst {
            Inst::Around { sub, ahead, back, .. } => {
                let n = if *ahead { 0 } else { back.unwrap_or(usize::MAX) };
                Some(n.saturating_add(self.subs[*sub].history()))
            }
            _ => None,
        }).max().unwrap_or(0)
    }

    pub(crate) fn has_text_start(&self) -> bool {
        self.insts.iter().any(|i| matches!(i, Inst::Look(Look::StartText)))
    }

    pub(crate) fn starts_at_text(&self) -> bool {
        matches!(self.insts.get(1), Some(Inst::Look(Look::StartText)))
    }

    pub(super) fn prefix(&self) -> Option<&memchr::memmem::Finder<'static>> {
        self.prefix.as_ref()
    }

    pub(super) fn has_prefix(&self) -> bool {
        self.prefix.is_some()
    }
}

struct C<'a> {
    classes: Vec<(&'a Ranges, usize)>,
    insts: Vec<Inst>,
    subs: Vec<Prog>,
    line: bool,
    need_guards: bool,
    loops: usize,
    cuts: usize,
}

fn node_uses_caps(n: &Node) -> bool {
    match n {
        Node::Backref { .. } | Node::Around { .. } | Node::Atomic(_) => true,
        Node::Group { node, .. } | Node::Repeat { node, .. } => node_uses_caps(node),
        Node::Concat(v) | Node::Alt(v) => v.iter().any(node_uses_caps),
        _ => false,
    }
}

pub(super) fn class_inst(r: &Ranges) -> Inst {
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
    Inst::Class { ascii, ranges: rest.into() }
}

fn max_len(n: &Node) -> Option<usize> {
    Some(match n {
        Node::Empty | Node::Look(_) | Node::Around { .. } => 0,
        Node::Lit { .. } | Node::Class(_) | Node::Any { .. } => 4,
        Node::Group { node, .. } | Node::Atomic(node) => max_len(node)?,
        Node::Concat(v) => v.iter().try_fold(0usize, |n, x| n.checked_add(max_len(x)?))?,
        Node::Alt(v) => v.iter().map(max_len).collect::<Option<Vec<_>>>()?.into_iter().max().unwrap_or(0),
        Node::Repeat { node, max, .. } => max_len(node)?.checked_mul((*max)? as usize)?,
        Node::Backref { .. } => return None,
    })
}

impl<'a> C<'a> {
    fn push(&mut self, i: Inst) -> Result<usize, String> {
        if self.insts.len() >= MAX_INSTS {
            return Err("regex is too big".into());
        }
        self.insts.push(i);
        Ok(self.insts.len() - 1)
    }

    fn emit(&mut self, n: &'a Node) -> Result<(), String> {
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
                if let Some(&(_, pc)) = self.classes.iter().rev().find(|(old, _)| std::ptr::eq(*old, r)) {
                    let Inst::Class { ascii, ranges } = &self.insts[pc] else { unreachable!() };
                    self.push(Inst::Class { ascii: *ascii, ranges: ranges.clone() })?;
                } else {
                    let inst = if self.line && class::contains(r, 10) {
                        class_inst(&class::difference(r, &vec![(10, 10)]))
                    } else {
                        class_inst(r)
                    };
                    let pc = self.push(inst)?;
                    if self.classes.len() == 16 { self.classes.remove(0); }
                    self.classes.push((r, pc));
                }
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
                    let before = self.insts.len();
                    self.emit(node)?;
                    if before == self.insts.len() { return Ok(()); }
                }
                match max {
                    None => {
                        let guard = self.need_guards && super::min_bytes(node) == 0;
                        let split = self.push(Inst::Split(0, 0))?;
                        let loop_id = if guard {
                            let id = self.loops;
                            self.loops += 1;
                            self.push(Inst::LoopEnter(id))?;
                            Some(id)
                        } else {
                            None
                        };
                        self.emit(node)?;
                        let check_pc = if let Some(id) = loop_id {
                            Some(self.push(Inst::LoopCheck(id, 0))?)
                        } else {
                            None
                        };
                        self.push(Inst::Jmp(split))?;
                        let end = self.insts.len();
                        if let (Some(id), Some(pc)) = (loop_id, check_pc) {
                            self.insts[pc] = Inst::LoopCheck(id, end);
                        }
                        self.insts[split] = if *greedy { Inst::Split(split + 1, end) } else { Inst::Split(end, split + 1) };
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
                let need_guards = node_uses_caps(node);
                let mut c = C { classes: Vec::new(), insts: Vec::new(), subs: Vec::new(), line: self.line, need_guards, loops: 0, cuts: 0 };
                c.emit(node)?;
                c.insts.push(Inst::Match);
                let join = join_points(&c.insts);
                let memo = !uses_caps(&c.insts, &c.subs);
                let sub = Prog { cache_id: 0, runs: None, insts: c.insts, join, subs: c.subs, memo, slots: 2, loops: c.loops, cuts: c.cuts, first: None, retry: None, delimiter: None, prefix: None };
                self.subs.push(sub);
                let back = if *ahead { None } else { max_len(node) };
                self.push(Inst::Around { sub: self.subs.len() - 1, ahead: *ahead, negate: *negate, back })?;
            }
            Node::Atomic(node) => {
                let id = self.cuts;
                self.cuts += 1;
                self.push(Inst::CutEnter(id))?;
                self.emit(node)?;
                self.push(Inst::Cut(id))?;
            }
        }
        Ok(())
    }
}

fn uses_caps(insts: &[Inst], subs: &[Prog]) -> bool {
    insts.iter().any(|i| matches!(i, Inst::Backref { .. } | Inst::Around { .. } | Inst::CutEnter(_) | Inst::Cut(_))) || subs.iter().any(|p| uses_caps(&p.insts, &p.subs))
}

fn run_delimiter(node: &Node) -> Option<u8> {
    let Node::Concat(nodes) = node else { return None };
    let [mut_first, second, ..] = nodes.as_slice() else { return None };
    let mut first = mut_first;
    while let Node::Group { node, .. } = first { first = node; }
    let Node::Repeat { node, min: 1, max: None, .. } = first else { return None };
    let Node::Class(ranges) = node.as_ref() else { return None };
    if ranges.iter().any(|&(_, hi)| hi >= 128) { return None; }
    let delimiter = match second {
        Node::Lit { c, ci: false } if c.is_ascii() => *c as u8,
        Node::Class(r) => {
            let &[(a, b)] = r.as_slice() else { return None };
            if a != b || b >= 128 { return None; }
            a as u8
        }
        _ => return None,
    };
    (!class::contains(ranges, delimiter as u32)).then_some(delimiter)
}

fn run_start(h: &[u8], cursor: &mut usize, delim: u8, first: &[bool; 256]) -> Option<usize> {
    loop {
        let end = *cursor + memchr::memchr(delim, &h[*cursor..])?;
        let mut i = end;
        while i > *cursor && first[h[i-1] as usize] { i -= 1; }
        *cursor = end + 1;
        if i != end { return Some(i); }
    }
}

fn first_bytes(insts: &[Inst], interior: bool) -> Option<Box<[bool; 256]>> {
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
            Inst::Look(Look::StartLine | Look::StartText) if interior => {}
            Inst::Save(_) | Inst::Look(_) | Inst::Around { .. } | Inst::LoopEnter(_) | Inst::CutEnter(_) | Inst::Cut(_) => stack.push(pc + 1),
            Inst::LoopCheck(_, end) => {
                stack.push(pc + 1);
                stack.push(*end);
            }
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
    let need_guards = node_uses_caps(n);
    let mut c = C { classes: Vec::new(), insts: Vec::new(), subs: Vec::new(), line, need_guards, loops: 0, cuts: 0 };
    c.push(Inst::Save(0))?;
    c.emit(n)?;
    c.push(Inst::Save(1))?;
    c.push(Inst::Match)?;
    let first = first_bytes(&c.insts, false);
    let retry = if c.insts.iter().any(|i| matches!(i, Inst::Look(Look::StartLine | Look::StartText))) {
        first_bytes(&c.insts, true)
    } else {
        None
    };
    let memo = !uses_caps(&c.insts, &c.subs);
    let bytes: Vec<u8> = c.insts[1..].iter().map_while(|i| match i {
        Inst::Byte(b) => Some(*b),
        _ => None,
    }).collect();
    let prefix = (bytes.len() >= 2).then(|| memchr::memmem::Finder::new(&bytes).into_owned());
    let join = join_points(&c.insts);
    Ok(Prog { cache_id: 0, runs: None, insts: c.insts, join, subs: c.subs, memo, slots: (groups + 1) * 2, loops: c.loops, cuts: c.cuts, first, retry, delimiter: memo.then(|| run_delimiter(n)).flatten(), prefix })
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

pub(super) fn prev_char(h: &[u8], i: usize) -> Option<u32> {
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

pub(super) fn look(l: Look, h: &[u8], i: usize) -> bool {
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
    RestoreLoop(usize, Option<usize>),
    RestoreCut(usize, usize),
}

#[derive(Default)]
struct Scratch {
    visited: Vec<u64>,
    stack: Vec<Job>,
    caps: Vec<Option<usize>>,
    loops: Vec<Option<usize>>,
    cuts: Vec<usize>,
}

fn eq_fold(pat: &[u8], hay: &[u8]) -> Option<usize> {
    let mut i = 0;
    let mut j = 0;
    while i < pat.len() {
        let Some((c1, l1)) = decode(pat, i) else {
            if j < hay.len() && pat[i].eq_ignore_ascii_case(&hay[j]) {
                i += 1;
                j += 1;
                continue;
            }
            return None;
        };
        let (c2, l2) = decode(hay, j)?;
        if c1 != c2 && !class::fold_variants(c1).contains(&c2) {
            return None;
        }
        i += l1;
        j += l2;
    }
    Some(j)
}

thread_local! {
    static SCRATCH: RefCell<Vec<Scratch>> = const { RefCell::new(Vec::new()) };
}

fn with_scratch<T>(f: impl FnOnce(&mut Scratch) -> T) -> T {
    let mut s = SCRATCH.with(|p| p.borrow_mut().pop()).unwrap_or_default();
    let r = f(&mut s);
    if s.stack.capacity() > 32768 { s.stack = Vec::new(); }
    if s.visited.capacity() > 131072 { s.visited = Vec::new(); }
    SCRATCH.with(|p| p.borrow_mut().push(s));
    r
}

struct Run<'a> {
    prog: &'a Prog,
    hay: &'a [u8],
    base: usize,
    restart: bool,
    bounded: bool,
    memo: bool,
    must_end: Option<usize>,
    steps: u64,
    pending: bool,
}

impl Run<'_> {
    fn attempt<const BOOLEAN: bool, const PARTIAL: bool>(&mut self, pc: usize, s: usize, sc: &mut Scratch) -> bool {
        let insts = &self.prog.insts;
        let h = self.hay;
        sc.stack.clear();
        let mut next = Some(Job::Go(pc, s));
        while let Some(job) = next.take().or_else(|| sc.stack.pop()) {
            let (mut pc, mut pos) = match job {
                Job::Restore(slot, old) => {
                    sc.caps[slot] = old;
                    continue;
                }
                Job::RestoreLoop(id, old) => {
                    sc.loops[id] = old;
                    continue;
                }
                Job::RestoreCut(id, old) => {
                    sc.cuts[id] = old;
                    continue;
                }
                Job::Go(pc, pos) => (pc, pos),
            };
            loop {
                if self.memo {
                    if self.prog.join[pc] {
                        let k = (pos - self.base).saturating_mul(insts.len()).saturating_add(pc);
                        if self.bounded && (k >= 1 << 25 || sc.stack.len() >= 65536) {
                            self.restart = true;
                            return false;
                        }
                        let (w, bit) = (k >> 6, 1u64 << (k & 63));
                        if w >= sc.visited.len() {
                            sc.visited.resize((w + 1).next_multiple_of(16), 0);
                        }
                        if sc.visited[w] & bit != 0 {
                            break;
                        }
                        sc.visited[w] |= bit;
                    }
                } else {
                    self.steps += 1;
                    if self.steps > STEP_LIMIT {
                        return false;
                    }
                }
                if PARTIAL && pos == h.len() && matches!(insts[pc],
                    Inst::Byte(_) | Inst::ByteCi(_) | Inst::Class { .. } | Inst::Any { .. }
                    | Inst::Look(Look::EndText | Look::EndLine | Look::Word | Look::NotWord
                        | Look::WordStart | Look::WordEnd | Look::NotNextWord))
                {
                    self.pending = true;
                    return false;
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
                        if BOOLEAN && (*a == insts.len() - 2 || *b == insts.len() - 2) {
                            return true;
                        }
                        sc.stack.push(Job::Go(*b, pos));
                        pc = *a;
                    }
                    Inst::Jmp(a) => pc = *a,
                    Inst::Save(slot) => {
                        if !BOOLEAN && *slot < sc.caps.len() {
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
                        let Some(n) = b.checked_sub(a) else { break };
                        if PARTIAL && n > h.len() - pos && (*ci || h[a..b].starts_with(&h[pos..])) {
                            self.pending = true;
                            return false;
                        }
                        if *ci {
                            if let Some(m) = eq_fold(&h[a..b], &h[pos..]) {
                                pc += 1;
                                pos += m;
                                continue;
                            }
                        } else if pos + n <= h.len() && h[a..b] == h[pos..pos + n] {
                            pc += 1;
                            pos += n;
                            continue;
                        }
                        break;
                    }
                    Inst::LoopEnter(id) => {
                        sc.stack.push(Job::RestoreLoop(*id, sc.loops[*id]));
                        sc.loops[*id] = Some(pos);
                        pc += 1;
                    }
                    Inst::LoopCheck(id, end) => {
                        if sc.loops[*id] == Some(pos) {
                            pc = *end;
                        } else {
                            pc += 1;
                        }
                    }
                    Inst::CutEnter(id) => {
                        sc.stack.push(Job::RestoreCut(*id, sc.cuts[*id]));
                        sc.cuts[*id] = sc.stack.len();
                        pc += 1;
                    }
                    Inst::Cut(id) => {
                        let mark = sc.cuts[*id];
                        let mut w = mark;
                        for r in mark..sc.stack.len() {
                            if !matches!(sc.stack[r], Job::Go(..)) {
                                if w != r {
                                    sc.stack.swap(w, r);
                                }
                                w += 1;
                            }
                        }
                        sc.stack.truncate(w);
                        pc += 1;
                    }
                    Inst::Around { sub, ahead, negate, back } => {
                        let sub = &self.prog.subs[*sub];
                        let found = if *ahead {
                            sub_match::<PARTIAL>(sub, h, pos, None, &sc.caps, &mut self.pending)
                        } else {
                            let lo = match back {
                                Some(m) => pos.saturating_sub(*m),
                                None => 0,
                            };
                            (lo..=pos).rev().find_map(|s| sub_match::<PARTIAL>(sub, h, s, Some(pos), &sc.caps, &mut self.pending))
                        };
                        if PARTIAL && self.pending { return false; }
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

fn sub_match<const PARTIAL: bool>(
    prog: &Prog, h: &[u8], s: usize, must_end: Option<usize>, caps: &[Option<usize>], pending: &mut bool,
) -> Option<Vec<Option<usize>>> {
    let mut sc = Scratch::default();
    sc.caps = caps.to_vec();
    sc.loops.resize(prog.loops, None);
    sc.cuts.resize(prog.cuts, 0);
    let width = h.len() - s + 1;
    let bits = width.saturating_mul(prog.insts.len());
    let memo = prog.memo && bits <= MEMO_BITS;
    if memo {
        sc.visited = vec![0; bits.div_ceil(64)];
    }
    let mut run = Run { prog, hay: h, base: s, restart: false, bounded: false, memo, must_end, steps: 0, pending: false };
    let found = run.attempt::<false, PARTIAL>(0, s, &mut sc);
    *pending |= run.pending;
    found.then_some(sc.caps)
}

pub(super) fn probe(prog: &Prog, hay: &[u8], start: usize, eof: bool) -> super::stream::Step {
    use super::stream::Step;
    with_scratch(|sc| {
        sc.caps.clear();
        sc.caps.resize(prog.slots, None);
        sc.loops.clear();
        sc.loops.resize(prog.loops, None);
        sc.cuts.clear();
        sc.cuts.resize(prog.cuts, 0);
        let mut run = Run {
            prog, hay, base: start, restart: false, bounded: false, memo: false,
            must_end: None, steps: 0, pending: false,
        };
        let found = if eof {
            run.attempt::<false, false>(0, start, sc)
        } else {
            run.attempt::<false, true>(0, start, sc)
        };
        if run.pending {
            Step::Pending(start)
        } else if found {
            Step::Match(start, sc.caps[1].unwrap())
        } else {
            Step::Done
        }
    })
}

pub fn search(prog: &Prog, hay: &[u8], start: usize, out: &mut [Option<usize>]) -> bool {
    search_mode(prog, hay, start, out, true)
}

pub fn search_mode(prog: &Prog, hay: &[u8], start: usize, out: &mut [Option<usize>], boundary: bool) -> bool {
    execute::<false>(prog, hay, start, out, boundary)
}

pub fn is_match(prog: &Prog, hay: &[u8]) -> bool {
    if let Some(runs) = &prog.runs {
        if let Some(hit) = runs.is_match(hay) { return hit; }
    }
    if let Some(hit) = super::lazy::is_match(prog, hay) { return hit; }
    if prog.memo {
        execute::<true>(prog, hay, 0, &mut [], true)
    } else {
        search(prog, hay, 0, &mut [])
    }
}

fn execute<const BOOLEAN: bool>(prog: &Prog, hay: &[u8], start: usize, out: &mut [Option<usize>], boundary: bool) -> bool {
    if start > hay.len() {
        return false;
    }
    let skip = prog.prefix.as_ref().map_or(0, |p| p.needle().len());
    let mut start = start;
    while boundary && start > 0 && start < hay.len() && hay[start] & 0xC0 == 0x80 && hay[start - 1] >= 0x80 {
        start += 1;
    }
    let mut cursor = start;
    let locator = prog.delimiter.zip(prog.first.as_deref());
    let absolute = prog.starts_at_text();
    let first = if absolute {
        if start != 0 { return false; }
        0
    } else if let Some((d, set)) = locator {
        let Some(i) = run_start(hay, &mut cursor, d, set) else { return false };
        i
    } else if let Some(prefix) = &prog.prefix {
        let Some(i) = prefix.find(&hay[start..]) else { return false };
        start + i
    } else if let Some(fb) = &prog.first {
        let Some(i) = hay[start..].iter().position(|&b| fb[b as usize]) else { return false };
        start + i
    } else {
        start
    };
    if BOOLEAN && skip + 3 == prog.insts.len() {
        return true;
    }
    if BOOLEAN && prog.memo && skip != 0 && matches!(prog.insts[1 + skip], Inst::Class { .. } | Inst::Split(..)) {
        let mut fuel = 48;
        let mut pos = first;
        loop {
            match super::packed::confirm(&prog.insts, hay, 1 + skip, pos + skip, &mut fuel) {
                Some(true) => return true,
                None => break,
                Some(false) => {}
            }
            let Some(delta) = prog.prefix.as_ref().unwrap().find(&hay[pos+1..]) else { return false };
            pos += delta + 1;
        }
    }
    with_scratch(|sc| {
        if !BOOLEAN {
            sc.caps.clear();
            sc.caps.resize(if prog.memo { out.len() } else { prog.slots.max(out.len()) }, None);
        }
        sc.loops.clear();
        sc.loops.resize(prog.loops, None);
        sc.cuts.clear();
        sc.cuts.resize(prog.cuts, 0);
        let base = first + skip;
        sc.visited.clear();
        let mut run = Run {
            prog, hay, base, restart: false, bounded: true, memo: prog.memo, must_end: None, steps: 0, pending: false,
        };
        let retry = prog.retry.as_ref().filter(|_| !absolute && memchr::memchr(b'\n', hay).is_none())
            .or(prog.first.as_ref());
        let mut s = first;
        loop {
            if !BOOLEAN && !sc.caps.is_empty() {
                sc.caps[0] = Some(s);
            }
            if run.attempt::<BOOLEAN, false>(1 + skip, s + skip, sc) {
                if !BOOLEAN {
                    out.copy_from_slice(&sc.caps[..out.len()]);
                }
                return true;
            }
            if run.restart {
                sc.stack.clear();
                return super::pike::search(prog, hay, first, out, boundary);
            }
            if absolute || s >= hay.len() {
                return false;
            }
            s += 1;
            if let Some((d, set)) = locator {
                let Some(i) = run_start(hay, &mut cursor, d, set) else { return false };
                s = i;
            } else if let Some(prefix) = &prog.prefix {
                let Some(i) = prefix.find(&hay[s..]) else { return false };
                s += i;
            } else if let Some(fb) = retry {
                let Some(i) = hay[s..].iter().position(|&b| fb[b as usize]) else { return false };
                s += i;
            } else if boundary {
                while s < hay.len() && hay[s] & 0xC0 == 0x80 && hay[s - 1] >= 0x80 {
                    s += 1;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use crate::engine::{Regex, Flags};

    #[test]
    fn repeated_classes_share_ranges() {
        let r = Regex::new(r"\w{1000}", Flags::default()).unwrap();
        let first = &r.prog.insts[1];
        let last = &r.prog.insts[1000];
        if let (super::Inst::Class { ranges: a, .. }, super::Inst::Class { ranges: b, .. }) = (first, last) {
            assert!(std::sync::Arc::ptr_eq(a, b));
        } else { panic!("expected class instructions"); }
        assert!(r.is_match("π".repeat(1000).as_bytes()));
        assert!(Regex::new("(?:(?:(?:){1000}){1000}){1000}", Flags::default()).unwrap().is_match(b""));
    }

    #[test]
    fn disjoint_delimiters_keep_leftmost_captures() {
        let r = Regex::new("([a-z]+)=([0-9]+)", Flags::default()).unwrap();
        let mut caps = [None; 6];
        let hay = b"==bad=x good=123";
        for start in 0..12 {
            assert!(r.captures_at(hay, start, &mut caps));
            let s = start.max(8);
            assert_eq!(caps, [s, 16, s, 12, 13, 16].map(Some));
        }
        assert!(!r.captures_at(hay, 12, &mut caps));
        for p in ["[a-z]+a", "[a-z]{1,3}=", "([a-z])+=x", "[a-z]+(?=x)"] {
            let r = Regex::new(p, Flags { pcre: true, ..Flags::default() }).unwrap();
            assert!(r.prog.delimiter.is_none());
        }
    }
}
