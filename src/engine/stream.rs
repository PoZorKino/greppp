use super::exec::{self, Inst, Prog};
use super::{delimited::Delimited, Look, Regex, Special};

#[derive(Clone, Copy)]
struct Thread {
    pc: usize,
    start: usize,
    wait: usize,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Step {
    Match(usize, usize),
    Pending(usize),
    Done,
}

pub(crate) struct Cursor {
    pos: usize,
    from: usize,
    next: Vec<Thread>,
    stack: Vec<Thread>,
    seen: Vec<usize>,
    epoch: usize,
    best: Option<(usize, usize)>,
    gap: Option<usize>,
}

impl Cursor {
    pub fn new(re: &Regex) -> Self {
        Self {
            pos: 0,
            from: 0,
            next: Vec::new(),
            stack: Vec::new(),
            seen: vec![0; re.prog.insts.len()],
            epoch: 0,
            best: None,
            gap: None,
        }
    }

    pub fn restart(&mut self, pos: usize) {
        self.pos = pos;
        self.from = pos;
        self.next.clear();
        self.stack.clear();
        self.best = None;
        self.gap = None;
    }

    pub fn discard(&mut self, bytes: usize) {
        self.pos -= bytes;
        self.from = self.from.saturating_sub(bytes);
        self.gap = self.gap.map(|s| s.saturating_sub(bytes));
        for t in &mut self.next {
            t.start = t.start.saturating_sub(bytes);
        }
        if let Some((s, e)) = &mut self.best {
            *s = s.saturating_sub(bytes);
            *e -= bytes;
        }
    }

    pub fn replay_from(&self) -> usize {
        self.best.map_or(self.pos, |(_, end)| self.pos.min(end))
    }

    pub fn confirmed(&self) -> Option<(usize, usize)> {
        let (start, end) = self.best?;
        let active = self.gap.or_else(|| self.next.first().map(|t| t.start))?;
        (start < end && active == start).then_some((start, end))
    }

    fn pending(&self) -> Step {
        let start = self.next.first().map(|t| t.start)
            .or_else(|| self.best.map(|(s, _)| s))
            .unwrap_or(self.pos);
        Step::Pending(start)
    }

    fn ordered(&mut self, pieces: &[memchr::memmem::Finder<'_>], greedy: bool, h: &[u8], eof: bool) -> Step {
        fn partial(bytes: &[u8], needle: &[u8]) -> usize {
            let max = bytes.len().min(needle.len() - 1);
            (1..=max).rev().find(|&n| bytes.ends_with(&needle[..n])).unwrap_or(0)
        }
        let (left, right) = (&pieces[0], &pieces[1]);
        while self.pos <= h.len() {
            if self.gap.is_none() {
                let rest = &h[self.pos..];
                let Some(i) = left.find(rest) else {
                    if eof { return Step::Done; }
                    self.pos = h.len() - partial(rest, left.needle());
                    return Step::Pending(self.pos);
                };
                self.pos += i;
                self.gap = Some(self.pos);
                self.pos += left.needle().len();
            }
            let start = self.gap.unwrap();
            let rest = &h[self.pos..];
            let first = if greedy { None } else { right.find(rest) };
            let check = &rest[..first.unwrap_or(rest.len())];
            let valid = std::str::from_utf8(check).map_or_else(|e| e.valid_up_to(), |s| s.len());
            if greedy {
                if let Some(i) = memchr::memmem::rfind(&rest[..valid], right.needle()) {
                    self.best = Some((start, self.pos + i + right.needle().len()));
                }
            } else if first == Some(valid) {
                return Step::Match(start, self.pos + valid + right.needle().len());
            }
            if valid < check.len() || eof {
                if let Some((s, e)) = self.best { return Step::Match(s, e); }
                if valid == check.len() { break; }
                self.gap = None;
                self.pos += valid + 1;
                continue;
            }
            self.pos = h.len() - partial(rest, right.needle());
            return Step::Pending(start);
        }
        Step::Done
    }

    pub fn advance(&mut self, re: &Regex, h: &[u8], eof: bool, any: bool, invert: bool) -> Step {
        if let Some(Special::Delimited(d)) = &re.special {
            if let Delimited::Ordered { pieces, gap: Some((greedy, true)) } = d.as_ref() {
                return self.ordered(pieces, *greedy && !any, h, eof);
            }
        }
        let prog = &re.prog;
        if !prog.memo {
            return self.extended(prog, h, eof);
        }
        if matches!(prog.insts.as_slice(), [Inst::Save(0), Inst::Look(Look::EndText), Inst::Save(1), Inst::Match]) {
            if self.pos > h.len() { return Step::Done; }
            self.pos = h.len();
            return if eof { Step::Match(self.pos, self.pos) } else { Step::Pending(self.pos) };
        }
        let absolute = prog.starts_at_text();
        let mut prefix = prog.prefix();
        loop {
            if self.next.is_empty() {
                if let Some((s, e)) = self.best {
                    return Step::Match(s, e);
                }
                if self.pos > h.len() || absolute && self.pos > self.from {
                    return Step::Done;
                }
                if self.pos == h.len() && !eof {
                    return Step::Pending(self.pos);
                }
                if let Some(finder) = prefix {
                    let rest = &h[self.pos..];
                    if let Some(i) = finder.find(rest) {
                        self.pos += i;
                        if re.exact_literal && re.groups == 0 {
                            return Step::Match(self.pos, self.pos + finder.needle().len());
                        }
                    } else if eof {
                        return Step::Done;
                    } else {
                        prefix = None;
                        self.pos = self.pos.max(h.len().saturating_sub(finder.needle().len() - 1));
                    }
                }
            }
            let pos = self.pos;
            let edge = pos == h.len() && !eof;
            if !edge && self.best.is_none() && (!absolute || pos == self.from)
                && (absolute || pos == 0 || pos == h.len() || h[pos] & 0xc0 != 0x80 || h[pos - 1] < 128)
                && prog.first.as_ref().is_none_or(|set| h.get(pos).is_some_and(|b| set[*b as usize]))
            {
                self.next.push(Thread { pc: 0, start: pos, wait: 0 });
            }
            std::mem::swap(&mut self.stack, &mut self.next);
            self.stack.reverse();
            self.epoch = self.epoch.wrapping_add(1);
            if self.epoch == 0 {
                self.seen.fill(0);
                self.epoch = 1;
            }
            while let Some(mut t) = self.stack.pop() {
                if t.wait != 0 {
                    t.wait -= 1;
                    self.next.push(t);
                    continue;
                }
                loop {
                    if self.seen[t.pc] == self.epoch { break; }
                    self.seen[t.pc] = self.epoch;
                    let width = match &prog.insts[t.pc] {
                        Inst::Split(a, b) => {
                            self.stack.push(Thread { pc: *b, ..t });
                            t.pc = *a;
                            continue;
                        }
                        Inst::Jmp(a) => {
                            t.pc = *a;
                            continue;
                        }
                        Inst::Save(_) => {
                            t.pc += 1;
                            continue;
                        }
                        Inst::Match => {
                            if any { return Step::Match(t.start, pos); }
                            self.best = Some((t.start, pos));
                            self.stack.clear();
                            break;
                        }
                        Inst::Look(l) if !edge || matches!(l, Look::StartLine | Look::StartText) => {
                            if !((absolute || invert) && *l == Look::StartText && pos == self.from) && !exec::look(*l, h, pos) {
                                break;
                            }
                            t.pc += 1;
                            continue;
                        }
                        _ if edge => {
                            self.next.push(t);
                            break;
                        }
                        inst => match inst.consume(h, pos) {
                            Some(width) => width,
                            None => break,
                        },
                    };
                    t.pc += 1;
                    t.wait = width - 1;
                    self.next.push(t);
                    break;
                }
            }
            if edge {
                if self.next.is_empty() {
                    if let Some((s, e)) = self.best { return Step::Match(s, e); }
                }
                return self.pending();
            }
            self.pos += 1;
        }
    }

    fn extended(&mut self, prog: &Prog, h: &[u8], eof: bool) -> Step {
        while self.pos < h.len() || eof && self.pos == h.len() {
            let pos = self.pos;
            if prog.starts_at_text() && pos != self.from { return Step::Done; }
            if prog.first.as_ref().is_none_or(|set| h.get(pos).is_some_and(|b| set[*b as usize])) {
                match exec::probe(prog, h, pos, eof) {
                    Step::Done => {}
                    result => return result,
                }
            }
            self.pos += 1;
            while self.pos < h.len() && h[self.pos] & 0xc0 == 0x80 && h[self.pos - 1] >= 128 {
                self.pos += 1;
            }
        }
        if eof { Step::Done } else { Step::Pending(self.pos) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Flags;

    #[test]
    fn first_match_agrees_with_complete_input() {
        let flags = Flags { multiline: true, ..Flags::default() };
        for pattern in [
            r"ab\na", r"ab\na|ab", r"ab|ab\na", r"ab\s*ba", r"(?:a\n)+b",
            r"(?s)a.*b", r"(?s)a.*?b", r"(?s)(a.*b|b)", r"(?s:a.{0,4})b",
            r"\Aa|b\z", r"\Aab\n", r"\z", r"\n\z", r"ab\n\z|a",
            r"\ba\s+\bb", r"(?s:.)", r"\s+", r"^\s*$", r"(?s)(?:ab|a)*.b",
        ] {
            let re = Regex::new(pattern, flags).unwrap();
            for n in 1..256usize {
                let mut input: Vec<u8> = (0..n.ilog2()).map(|i| if n & (1 << i) == 0 { b'a' } else { b'b' }).collect();
                input.insert(n % (input.len() + 1), b'\n');
                let mut caps = [None; 2];
                let expected = if exec::search(&re.prog, &input, 0, &mut caps) {
                    Step::Match(caps[0].unwrap(), caps[1].unwrap())
                } else { Step::Done };
                let mut cursor = Cursor::new(&re);
                for size in 0..=input.len() {
                    let result = cursor.advance(&re, &input[..size], false, false, false);
                    if !matches!(result, Step::Pending(_)) {
                        assert_eq!(result, expected, "{pattern}, {input:?} at {size}");
                        break;
                    }
                    if size == input.len() {
                        assert_eq!(cursor.advance(&re, &input, true, false, false), expected, "{pattern}, {input:?}");
                    }
                }
            }
        }
    }
}
