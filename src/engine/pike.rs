use super::{class, exec::{decode, look, Inst, Prog}};
use std::rc::Rc;

#[derive(Clone)]
struct Thread {
    pc: usize,
    wait: usize,
    caps: Rc<Vec<Option<usize>>>,
}

pub(super) fn search(prog: &Prog, h: &[u8], start: usize, out: &mut [Option<usize>], boundary: bool) -> bool {
    let mut seen = vec![usize::MAX; prog.insts.len()];
    let mut stack = Vec::new();
    let mut next = Vec::new();
    let empty = Rc::new(vec![None; out.len()]);
    let mut matched = false;
    for pos in start..=h.len() {
        if !matched && (!boundary || pos == start || pos == h.len() || h[pos] & 0xc0 != 0x80 || h[pos-1] < 128) {
            next.push(Thread { pc: 0, wait: 0, caps: empty.clone() });
        }
        if next.is_empty() && matched { break; }
        std::mem::swap(&mut stack, &mut next);
        stack.reverse();
        while let Some(mut t) = stack.pop() {
            if t.wait != 0 {
                t.wait -= 1;
                next.push(t);
                continue;
            }
            loop {
                if seen[t.pc] == pos { break; }
                seen[t.pc] = pos;
                let width = match &prog.insts[t.pc] {
                    Inst::Byte(b) if h.get(pos) == Some(b) => 1,
                    Inst::ByteCi(b) if h.get(pos).is_some_and(|x| x.to_ascii_lowercase() == *b) => 1,
                    Inst::Class { ascii, ranges } => match decode(h, pos) {
                        Some((b, 1)) if ascii[(b >> 6) as usize] & (1 << (b & 63)) != 0 => 1,
                        Some((c, n)) if n > 1 && class::contains(ranges, c) => n,
                        _ => break,
                    },
                    Inst::Any { nl } => match decode(h, pos) {
                        Some((c, n)) if *nl || c != 10 => n,
                        _ => break,
                    },
                    Inst::Split(a, b) => {
                        stack.push(Thread { pc: *b, ..t.clone() });
                        t.pc = *a;
                        continue;
                    }
                    Inst::Jmp(a) => {
                        t.pc = *a;
                        continue;
                    }
                    Inst::Save(slot) => {
                        if *slot < out.len() { Rc::make_mut(&mut t.caps)[*slot] = Some(pos); }
                        t.pc += 1;
                        continue;
                    }
                    Inst::Look(l) if look(*l, h, pos) => {
                        t.pc += 1;
                        continue;
                    }
                    Inst::Match => {
                        if out.is_empty() { return true; }
                        out.copy_from_slice(&t.caps);
                        matched = true;
                        stack.clear();
                        break;
                    }
                    _ => break,
                };
                t.pc += 1;
                t.wait = width - 1;
                next.push(t);
                break;
            }
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Flags, Regex};

    #[test]
    fn capture_priority() {
        for pattern in [
            "(a|ab)(c|bcd)", "(a*)(a?)", "(a+?)(a*)", "((ab)?a)*", "(a|aa)*b",
            "(é|.)(\\w+)", "(\\p{L}+)(.?)", "(?:^|,)\\s*(\\w+)", "(a?)*", "(a*)(b|$)",
        ] {
            let r = Regex::new(pattern, Flags::default()).unwrap();
            for h in ["", "abcd", "aaab", "a", "éπ日", "abc, a", "a\nb", "baaaa", "🙂abc"] {
                for i in 0..=h.len() {
                    let mut want = vec![None; r.slots()];
                    let mut got = want.clone();
                    let matched = r.captures_at_any(h.as_bytes(), i, &mut want);
                    assert_eq!(search(&r.prog, h.as_bytes(), i, &mut got, false), matched, "{pattern} {h} {i}");
                    if matched { assert_eq!(got, want, "{pattern} {h} {i}"); }
                }
            }
        }
    }

    #[test]
    fn long_retry_preserves_groups() {
        let mut h = vec![b'a'; 1_100_000];
        let r = Regex::new("^(a|aa)+([bz])$", Flags::default()).unwrap();
        assert_eq!(r.find_at(&h, 0), None);
        h.push(b'z');
        let mut caps = vec![None; r.slots()];
        assert!(r.captures_at(&h, 0, &mut caps));
        assert_eq!(caps, [0, 1100001, 1099999, 1100000, 1100000, 1100001].map(Some));
    }
}
