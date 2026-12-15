use super::{class, exec::{decode, look, Inst, Prog}};
use std::{cell::RefCell, collections::HashMap, sync::atomic::{AtomicU64, Ordering}};

const LIMIT: usize = 512;
const HIT: u16 = u16::MAX;
const MISS: u16 = HIT - 1;
const ROW_LIMIT: usize = 2048;
const END: u32 = 0x110000;

pub(super) fn id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Default)]
struct Cache {
    id: u64,
    states: Vec<Vec<u16>>,
    index: HashMap<(Vec<u16>, u8), u16>,
    rows: Vec<u32>,
    origins: Vec<(u16, usize)>,
    starts: Vec<u32>,
    ends: Vec<u16>,
    stack: Vec<u16>,
    next: Vec<u16>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::default();
}

impl Cache {
    fn row(&mut self, state: u16, depth: usize) -> Option<u32> {
        if self.origins.len() == ROW_LIMIT { return None; }
        let base = self.rows.len();
        self.origins.push((state, depth));
        self.rows.resize(base + 256, u32::MAX);
        Some(base as u32)
    }

    fn intern(&mut self, context: u8) -> Option<u16> {
        self.next.sort_unstable();
        self.next.dedup();
        let key = (std::mem::take(&mut self.next), context);
        if let Some(&i) = self.index.get(&key) {
            self.next = key.0;
            self.next.clear();
            return Some(i);
        }
        let i = self.states.len();
        if i >= LIMIT { return None; }
        self.states.push(key.0.clone());
        self.index.insert(key, i as u16);
        let row = self.row(i as u16, 0)?;
        self.starts.push(row);
        self.ends.push(MISS);
        Some(i as u16)
    }

    fn step(&mut self, prog: &Prog, state: u16, h: &[u8], pos: usize, c: u32) -> Option<u16> {
        let mut seen = [0u64; LIMIT / 64];
        self.next.clear();
        self.stack.clear();
        self.stack.extend_from_slice(&self.states[state as usize]);
        self.stack.push(0);
        while let Some(pc) = self.stack.pop() {
            let i = usize::from(pc);
            let bits = &mut seen[i >> 6];
            if *bits & (1 << (i & 63)) != 0 { continue; }
            *bits |= 1 << (i & 63);
            match &prog.insts[i] {
                Inst::Split(a, b) => self.stack.extend([*a as u16, *b as u16]),
                Inst::Jmp(a) => self.stack.push(*a as u16),
                Inst::Save(_) => self.stack.push(pc + 1),
                Inst::Look(l) if look(*l, h, pos) => self.stack.push(pc + 1),
                Inst::Match => return Some(HIT),
                Inst::Byte(b) if c == u32::from(*b) => self.next.push(pc + 1),
                Inst::ByteCi(b) if c < 128 && (c as u8).to_ascii_lowercase() == *b => self.next.push(pc + 1),
                Inst::Class { ascii, ranges } if c != END => {
                    let yes = if c < 128 {
                        ascii[(c >> 6) as usize] & (1 << (c & 63)) != 0
                    } else {
                        class::contains(ranges, c)
                    };
                    if yes { self.next.push(pc + 1); }
                }
                Inst::Any { nl } if c != END && (*nl || c != 10) => self.next.push(pc + 1),
                _ => {}
            }
        }
        if c == END { return Some(0); }
        self.intern(if c == 10 { 1 } else if class::is_word_char(c) { 2 } else { 3 })
    }

    #[cold]
    fn fill(&mut self, prog: &Prog, mut row: u32, h: &[u8], i: usize) -> Option<()> {
        let (state, depth) = self.origins[(row >> 8) as usize];
        let pos = i - depth;
        let (c, len) = decode(h, pos)?;
        let to = self.step(prog, state, h, pos, c)?;
        for offset in depth..len-1 {
            let child = self.row(state, offset+1)?;
            self.rows[row as usize + h[pos+offset] as usize] = child;
            row = child;
        }
        let dest = if to == HIT { u32::MAX - 1 } else { self.starts[to as usize] };
        self.rows[row as usize + h[pos+len-1] as usize] = dest;
        Some(())
    }

    fn run(&mut self, prog: &Prog, h: &[u8]) -> Option<bool> {
        if self.id != prog.cache_id || self.states.len() == LIMIT || self.origins.len() == ROW_LIMIT {
            *self = Self::default();
            self.id = prog.cache_id;
            self.intern(0)?;
        }
        let mut row = 0;
        for (i, &b) in h.iter().enumerate() {
            let slot = row as usize + b as usize;
            let mut dest = self.rows[slot];
            if dest >= u32::MAX - 1 {
                if dest != u32::MAX { return Some(true); }
                self.fill(prog, row, h, i)?;
                dest = self.rows[slot];
                if dest == u32::MAX - 1 { return Some(true); }
            }
            row = dest;
        }
        let (state, depth) = self.origins[(row >> 8) as usize];
        if depth != 0 { return None; }
        if self.ends[state as usize] == MISS {
            self.ends[state as usize] = self.step(prog, state, h, h.len(), END)?;
        }
        Some(self.ends[state as usize] == HIT)
    }
}

pub(super) fn is_match(prog: &Prog, h: &[u8]) -> Option<bool> {
    if prog.cache_id == 0 { return None; }
    CACHE.with(|cache| cache.borrow_mut().run(prog, h))
}

pub(super) fn eligible(code: &[Inst]) -> bool {
    code.len() <= LIMIT && !code.iter().any(|i| matches!(i, Inst::Byte(128..=255)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Flags, Regex};

    #[test]
    fn contexts_and_cache_reuse() {
        for p in [r"\b\p{L}+\b", r"\B[A-Z]\w+", r"^\s*$", r"(?i)[ks]+\b",
                  r"\w+\d{2,80}", r"(a|aa)*b", r"^\w+|\s\d+", r"\A\w+\z"] {
            let mut r = Regex::new(p, Flags::default()).unwrap();
            assert!(eligible(&r.prog.insts));
            r.prog.cache_id = id();
            for _ in 0..2 {
                for h in ["x\n \nα", "Kſ", "é", "!", "🙂", "abc", "a12", "xA1", "", " ٣", "aab"] {
                    let h = h.as_bytes();
                    assert_eq!(is_match(&r.prog, h), Some(r.find_at(h, 0).is_some()), "{p} {h:?}");
                }
            }
            assert_eq!(r.is_match(b"\xffx9"), r.find_at(b"\xffx9", 0).is_some());
        }
    }

    #[test]
    fn shared_utf8_prefixes_and_invalid_tails() {
        let mut r = Regex::new(r"^\p{L}+$", Flags::default()).unwrap();
        r.prog.cache_id = id();
        for _ in 0..2 {
            for text in ["À", "×", "K", "™", "𐐀", "𐐀🙂", "π", "πK"] {
                let h = text.as_bytes();
                assert_eq!(is_match(&r.prog, h), Some(r.find_at(h, 0).is_some()), "{text}");
                for end in 1..h.len() {
                    if !text.is_char_boundary(end) {
                        assert_eq!(is_match(&r.prog, &h[..end]), None);
                    }
                }
            }
            for invalid in [b"\xc3\xff".as_slice(), b"\xe2\x84a", b"\xf0\x90\x90\xff"] {
                assert_eq!(is_match(&r.prog, invalid), None);
            }
        }
    }

    #[test]
    fn cache_overflow_recovers() {
        let r = Regex::new("[abcd]*a[ab]{12}z", Flags::default()).unwrap();
        let mut seed = 12345u32;
        let data: Vec<_> = (0..10000).map(|_| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            b'a' + (seed >> 31) as u8
        }).collect();
        assert_eq!(is_match(&r.prog, &data), None);
        assert_eq!(is_match(&r.prog, b"aaaaaaaaaaaaaz"), Some(true));
    }
}
