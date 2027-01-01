use super::{exec::Inst, AsciiRun, Look};

const MAX_STATES: usize = 64;
const FALLBACK: u8 = 253;
const DEAD: u8 = 254;
const MATCH: u8 = 255;

pub(super) struct Dfa {
    transitions: Vec<u16>,
    at_end: u64,
    line_anchor: bool,
    leading_boundary: bool,
    starts: Starts,
}

enum Starts {
    Bytes(Vec<u8>),
    Range(AsciiRun),
}

impl Starts {
    fn compile(first: Option<&[bool; 256]>) -> Self {
        let Some(first) = first else { return Self::Bytes(Vec::new()) };
        let bytes: Vec<u8> = (0..=255u8).filter(|&b| first[b as usize]).collect();
        if bytes.len() <= 3 {
            return Self::Bytes(bytes);
        }
        let low = bytes[0];
        let high = bytes[bytes.len() - 1];
        if high < 128 && bytes.len() == usize::from(high - low) + 1 {
            return Self::Range(AsciiRun { low, width: high - low, len: 1 });
        }
        Self::Bytes(Vec::new())
    }

    fn find(&self, hay: &[u8]) -> Option<usize> {
        let bytes = match self {
            Self::Range(run) => return run.find(hay, 0),
            Self::Bytes(bytes) => bytes,
        };
        match bytes.as_slice() {
            [a] => memchr::memchr(*a, hay),
            [a, b] => memchr::memchr2(*a, *b, hay),
            [a, b, c] => memchr::memchr3(*a, *b, *c, hay),
            _ => Some(0),
        }
    }
}

fn closure(code: &[Inst], mut pending: u128) -> u128 {
    let mut seen = 0;
    let mut live = 0;
    while pending != 0 {
        let pc = pending.trailing_zeros() as usize;
        let bit = 1u128 << pc;
        seen |= bit;
        match code[pc] {
            Inst::Split(a, b) => pending |= (1 << a) | (1 << b),
            Inst::Jmp(a) => pending |= 1 << a,
            Inst::Save(_) => pending |= bit << 1,
            _ => live |= bit,
        }
        pending &= !seen;
    }
    live
}

impl Dfa {
    pub(super) fn compile(code: &[Inst], first: Option<&[bool; 256]>) -> Option<Self> {
        if code.len() > 128 {
            return None;
        }
        let mut consume = [0u128; 128];
        let mut anchored = false;
        let mut line_anchor = false;
        let mut end = 0;
        let mut word = 0;
        for (pc, inst) in code.iter().enumerate() {
            let bit = 1u128 << pc;
            match inst {
                Inst::Byte(b) if *b < 128 => consume[*b as usize] |= bit,
                Inst::ByteCi(b) => {
                    consume[*b as usize] |= bit;
                    consume[b.to_ascii_uppercase() as usize] |= bit;
                }
                Inst::Class { ascii, .. } => {
                    for (b, mask) in consume.iter_mut().enumerate() {
                        if ascii[b >> 6] & (1 << (b & 63)) != 0 {
                            *mask |= bit;
                        }
                    }
                }
                Inst::Any { nl } => {
                    for (b, mask) in consume.iter_mut().enumerate() {
                        if *nl || b != 10 {
                            *mask |= bit;
                        }
                    }
                }
                Inst::Look(Look::Word) => word |= bit,
                Inst::Look(l @ (Look::StartText | Look::StartLine)) if pc == 1 => {
                    anchored = true;
                    line_anchor |= *l == Look::StartLine;
                }
                Inst::Look(l @ (Look::EndText | Look::EndLine)) if pc == code.len() - 3 => {
                    end = bit;
                    line_anchor |= *l == Look::EndLine;
                }
                Inst::Save(_) | Inst::Jmp(_) | Inst::Split(..) | Inst::Match => {}
                _ => return None,
            }
        }
        let mut classes = Vec::new();
        let mut representatives = [0usize; 128];
        for (b, &mask) in consume.iter().enumerate() {
            let is_word = word != 0 && ((b as u8).is_ascii_alphanumeric() || b == 95);
            representatives[b] = if let Some(&(rep, _, _)) = classes.iter()
                .find(|&&(_, m, w)| m == mask && w == is_word) {
                rep
            } else {
                classes.push((b, mask, is_word));
                b
            };
        }
        let accept = 1u128 << (code.len() - 1);
        let initial = closure(code, if anchored { 1 << 2 } else { 1 });
        if initial & accept != 0 {
            return None;
        }
        let restart = if anchored { 0 } else { initial };
        let mut states = vec![(initial, false)];
        let mut transitions = Vec::new();
        let mut at_end = 0;
        while transitions.len() / 256 < states.len() {
            let id = transitions.len() / 256;
            let (state, prev_word) = states[id];
            let mut boundary = state;
            let mut pending = state & word;
            while pending != 0 {
                let more = closure(code, pending << 1) & !boundary;
                boundary |= more;
                pending = more & word;
            }
            let at = |next_word| if prev_word != next_word { boundary } else { state };
            if at(false) & (accept | end) != 0 {
                at_end |= 1 << id;
            }
            let mut row = [FALLBACK; 256];
            for &(b, mask, is_word) in &classes {
                let current = at(is_word);
                if current & accept != 0 {
                    row[b] = MATCH;
                    continue;
                }
                let next = closure(code, (current & mask) << 1) | restart;
                let key = (next, is_word && next & word != 0);
                row[b] = if next == 0 {
                    DEAD
                } else if next & accept != 0 {
                    MATCH
                } else if let Some(i) = states.iter().position(|&s| s == key) {
                    i as u8
                } else {
                    if states.len() == MAX_STATES {
                        return None;
                    }
                    states.push(key);
                    (states.len() - 1) as u8
                };
            }
            for (b, &rep) in representatives.iter().enumerate() {
                row[b] = row[rep];
            }
            transitions.extend(row.map(|s| (s as u16) << 8));
        }
        let starts = Starts::compile(first.filter(|_| !anchored));
        Some(Self { transitions, at_end, line_anchor, starts, leading_boundary: initial & word != 0 })
    }

    pub(super) fn is_match(&self, hay: &[u8]) -> Option<bool> {
        if self.line_anchor && memchr::memchr(b'\n', hay).is_some() {
            return None;
        }
        let Some(from) = self.starts.find(hay) else { return Some(false) };
        let from = from.saturating_sub(usize::from(self.leading_boundary));
        let mut state = 0;
        for &b in &hay[from..] {
            let next = self.transitions[state + b as usize];
            if next >= (FALLBACK as u16) << 8 {
                return match (next >> 8) as u8 {
                    MATCH => Some(true),
                    DEAD => Some(false),
                    _ => None,
                };
            }
            state = next as usize;
        }
        Some(self.at_end & (1 << (state >> 8)) != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Flags, Regex};

    #[test]
    fn skipped_prefix_preserves_word_boundaries() {
        for pattern in [r"\b[0-9]+[a-z]+\b", r"\b[ab]", r"\b[0-9]+|[a-b]", r"\b[0-9]*\b"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            let dfa = re.dfa.as_ref().unwrap();
            for prefix in ["", "α", "я ", "漢", "!", "_", "   x", "???", "😀", "é", "a ", " "] {
                for tail in ["", "a", "9kg", "2", "12ab", "4! 6ms", "ab", " word "] {
                    let input = format!("{prefix}{tail}");
                    let h = input.as_bytes();
                    if let Some(result) = dfa.is_match(h) {
                        assert_eq!(result, re.find_at(h, 0).is_some(), "{pattern} on {input:?}");
                    }
                }
            }
        }
    }
}
