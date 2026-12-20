use super::{class, Look, Node};

enum Piece {
    Literal(Vec<u8>),
    Run(Box<[bool; 128]>, usize),
}

pub(super) struct Anchored(Vec<Piece>);

impl Anchored {
    pub(super) fn compile(node: &Node) -> Option<Self> {
        let Node::Concat(items) = node else { return None };
        let [Node::Look(Look::StartLine | Look::StartText), body @ ..] = items.as_slice() else { return None };
        if body.len() > 64 { return None; }
        let mut pieces = Vec::new();
        let mut runs = 0;
        for item in body {
            let piece = match item {
                Node::Lit { c, ci: false } if c.is_ascii() => {
                    if let Some(Piece::Literal(bytes)) = pieces.last_mut() {
                        bytes.push(*c as u8);
                        continue;
                    }
                    Piece::Literal(vec![*c as u8])
                }
                Node::Repeat { node, min, max: None, .. } => {
                    let Node::Class(r) = node.as_ref() else { return None };
                    runs += 1;
                    Piece::Run(Box::new(std::array::from_fn(|i| class::contains(r, i as u32))), *min as usize)
                }
                _ => return None,
            };
            if let Some(Piece::Run(prev, _)) = pieces.last() {
                match &piece {
                    Piece::Literal(bytes) if prev[bytes[0] as usize] => return None,
                    Piece::Run(set, min) if *min == 0 || prev.iter().zip(set.iter()).any(|(a, b)| *a && *b) => return None,
                    _ => {}
                }
            }
            pieces.push(piece);
        }
        (runs >= 2).then_some(Self(pieces))
    }

    pub(super) fn search(&self, mut line: &[u8]) -> Option<bool> {
        if !line.is_ascii() || memchr::memchr(b'\n', line).is_some() { return None; }
        for piece in &self.0 {
            match piece {
                Piece::Literal(lit) => {
                    let Some(rest) = line.strip_prefix(lit.as_slice()) else { return Some(false) };
                    line = rest;
                }
                Piece::Run(set, min) => {
                    let len = line.iter().take_while(|&&b| set[b as usize]).count();
                    if len < *min { return Some(false); }
                    line = &line[len..];
                }
            }
        }
        Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Flags, Regex};

    #[test]
    fn anchored_runs_agree_with_vm() {
        for pattern in [
            r"^\s*#define\s+\w+\s+0x[0-9a-f]+", r"^[a-z]+[0-9]+", r"^a*b*c+",
            r"^[ab]*[bc]+", r"^[ab]+[0-9]*[bc]+", r"^\w+\s+\w+", r"^\s*hi\s{2,}z",
        ] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            for line in [
                "", "a", "abc", "bc", "abc123", "ab1bc", "  hi   z", " hi z", "a\nb",
                "あ b", "#define ABC 0x1", " #define é 0xaf", " #define ABC 0xg",
            ] {
                let h = line.as_bytes();
                assert_eq!(re.is_match(h), re.find_at(h, 0).is_some(), "{pattern} {line:?}");
            }
        }
    }
}
