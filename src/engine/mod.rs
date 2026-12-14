pub mod class;
mod exec;
pub mod parse;
mod tables;

use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    StartLine,
    EndLine,
    StartText,
    EndText,
    Word,
    NotWord,
    WordStart,
    WordEnd,
    NotPrevWord,
    NotNextWord,
}

#[derive(Clone, Debug)]
pub enum Node {
    Empty,
    Lit { c: char, ci: bool },
    Class(class::Ranges),
    Any { nl: bool },
    Look(Look),
    Group { node: Box<Node>, cap: Option<usize> },
    Concat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat { node: Box<Node>, min: u32, max: Option<u32>, greedy: bool },
    Backref { group: usize, ci: bool },
    Around { node: Box<Node>, ahead: bool, negate: bool },
}

#[derive(Clone, Copy, Default)]
pub struct Flags {
    pub ci: bool,
    pub word: bool,
    pub pcre: bool,
    pub multiline: bool,
}

pub struct Regex {
    pub multiline: bool,
    pub(crate) prog: exec::Prog,
    pub groups: usize,
    names: HashMap<String, usize>,
    pub ast: Node,
    literal: Option<Vec<Literal>>,
}

#[derive(Clone)]
struct Literal {
    bytes: Vec<u8>,
    ci: bool,
}

pub struct LitScan<'r> {
    finders: Vec<(Option<memchr::memmem::Finder<'r>>, &'r [u8], bool)>,
    next: Vec<Option<usize>>,
}

impl LitScan<'_> {
    pub fn next_at(&mut self, hay: &[u8], from: usize) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (k, (f, bytes, ci)) in self.finders.iter().enumerate() {
            let stale = match self.next[k] {
                Some(p) => p != usize::MAX && p < from,
                None => true,
            };
            if stale {
                let found = if from > hay.len() {
                    None
                } else if let Some(f) = f {
                    f.find(&hay[from..]).map(|i| i + from)
                } else {
                    find_lit(bytes, *ci, hay, from)
                };
                self.next[k] = Some(found.unwrap_or(usize::MAX));
            }
            let p = self.next[k].unwrap();
            if p != usize::MAX {
                best = Some(best.map_or(p, |b| b.min(p)));
            }
        }
        best
    }
}

pub fn can_match_newline(n: &Node) -> bool {
    match n {
        Node::Lit { c, .. } => *c == '\n',
        Node::Class(r) => class::contains(r, 10),
        Node::Any { nl } => *nl,
        Node::Group { node, .. } | Node::Repeat { node, .. } => can_match_newline(node),
        Node::Concat(v) | Node::Alt(v) => v.iter().any(can_match_newline),
        Node::Backref { .. } => true,
        _ => false,
    }
}

fn has_newline_lit(n: &Node) -> bool {
    match n {
        Node::Lit { c, .. } => *c == '\n',
        Node::Group { node, .. } | Node::Repeat { node, .. } | Node::Around { node, .. } => has_newline_lit(node),
        Node::Concat(v) | Node::Alt(v) => v.iter().any(has_newline_lit),
        _ => false,
    }
}

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn lit_bytes(c: char) -> Vec<u8> {
    let mut b = [0u8; 4];
    c.encode_utf8(&mut b).as_bytes().to_vec()
}

fn finish(mut l: Literal) -> Literal {
    if l.ci {
        l.bytes.make_ascii_lowercase();
    }
    l
}

type Lits = Vec<Literal>;

fn score(l: &Lits) -> usize {
    l.iter().map(|x| x.bytes.len()).min().unwrap_or(0) * 16 / l.len().max(1)
}

fn better(a: Option<Lits>, b: Option<Lits>) -> Option<Lits> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if score(&y) > score(&x) { y } else { x }),
        (x, None) => x,
        (None, y) => y,
    }
}

fn required(n: &Node) -> Option<Lits> {
    match n {
        Node::Lit { c, ci } if !(*ci && !c.is_ascii()) => Some(vec![finish(Literal { bytes: lit_bytes(*c), ci: *ci })]),
        Node::Group { node, .. } => required(node),
        Node::Repeat { node, min, .. } if *min >= 1 => required(node),
        Node::Alt(branches) => {
            let mut all = Vec::new();
            for b in branches {
                all.extend(required(b)?);
                if all.len() > 8 {
                    return None;
                }
            }
            Some(all)
        }
        Node::Concat(items) => {
            let mut best: Option<Lits> = None;
            let mut run: Option<Literal> = None;
            for it in items {
                match it {
                    Node::Lit { c, ci } if !(*ci && !c.is_ascii()) => {
                        let r = run.get_or_insert(Literal { bytes: Vec::new(), ci: false });
                        r.ci |= *ci;
                        r.bytes.extend_from_slice(&lit_bytes(*c));
                    }
                    Node::Look(_) | Node::Around { .. } => {}
                    other => {
                        best = better(best, run.take().map(|r| vec![finish(r)]));
                        best = better(best, required(other));
                    }
                }
            }
            better(best, run.map(|r| vec![finish(r)]))
        }
        _ => None,
    }
}

impl Regex {
    pub fn new(pattern: &str, f: Flags) -> Result<Regex, String> {
        let parsed = parse::parse(pattern, f.ci, f.pcre).map_err(|e| e.to_string())?;
        if parsed.has_backref {
            check_backrefs(&parsed.node, parsed.groups)?;
        }
        let user = parsed.node;
        if !f.multiline && has_newline_lit(&user) {
            return Err("the literal \"\\n\" is not allowed in a regex, use -U to match across lines".into());
        }
        let node = if f.word {
            Node::Concat(vec![
                Node::Look(Look::NotPrevWord),
                Node::Group { node: Box::new(user.clone()), cap: None },
                Node::Look(Look::NotNextWord),
            ])
        } else {
            user.clone()
        };
        let literal = required(&node).filter(|l| l.iter().all(|x| !x.bytes.is_empty()));
        let multiline = f.multiline && can_match_newline(&user);
        let prog = exec::compile(&node, parsed.groups, !multiline)?;
        Ok(Regex { multiline, prog, groups: parsed.groups, names: parsed.names, ast: user, literal })
    }

    pub fn group_index(&self, name: &str) -> Option<usize> {
        self.names.get(name).copied()
    }

    pub fn slots(&self) -> usize {
        (self.groups + 1) * 2
    }

    pub fn captures_at(&self, hay: &[u8], start: usize, caps: &mut [Option<usize>]) -> bool {
        exec::search(&self.prog, hay, start, caps)
    }

    pub fn captures_at_any(&self, hay: &[u8], start: usize, caps: &mut [Option<usize>]) -> bool {
        exec::search_mode(&self.prog, hay, start, caps, false)
    }

    pub fn find_at(&self, hay: &[u8], start: usize) -> Option<(usize, usize)> {
        let mut caps = [None, None];
        if exec::search(&self.prog, hay, start, &mut caps) {
            Some((caps[0].unwrap(), caps[1].unwrap()))
        } else {
            None
        }
    }

    pub fn is_match(&self, hay: &[u8]) -> bool {
        self.find_at(hay, 0).is_some()
    }

    pub fn find_literal(&self, hay: &[u8], from: usize) -> Option<usize> {
        let lits = self.literal.as_ref()?;
        Some(lits.iter().filter_map(|l| find_lit(&l.bytes, l.ci, hay, from)).min().unwrap_or(usize::MAX))
    }

    pub fn lit_scan(&self) -> Option<LitScan<'_>> {
        let lits = self.literal.as_ref()?;
        let finders: Vec<_> = lits
            .iter()
            .map(|l| (if l.ci { None } else { Some(memchr::memmem::Finder::new(&l.bytes)) }, l.bytes.as_slice(), l.ci))
            .collect();
        let n = finders.len();
        Some(LitScan { finders, next: vec![None; n] })
    }

    pub fn has_literal(&self) -> bool {
        self.literal.is_some()
    }

    pub fn interpolate(&self, caps: &[Option<usize>], hay: &[u8], rep: &[u8], dst: &mut Vec<u8>) {
        let mut i = 0;
        while i < rep.len() {
            if rep[i] != b'$' {
                dst.push(rep[i]);
                i += 1;
                continue;
            }
            if rep.get(i + 1) == Some(&b'$') {
                dst.push(b'$');
                i += 2;
                continue;
            }
            let (name, next) = if rep.get(i + 1) == Some(&b'{') {
                match rep[i + 2..].iter().position(|&b| b == b'}') {
                    Some(end) => (&rep[i + 2..i + 2 + end], i + 3 + end),
                    None => {
                        dst.push(b'$');
                        i += 1;
                        continue;
                    }
                }
            } else {
                let s = i + 1;
                let mut e = s;
                while e < rep.len() && (rep[e].is_ascii_alphanumeric() || rep[e] == b'_') {
                    e += 1;
                }
                (&rep[s..e], e)
            };
            if name.is_empty() {
                dst.push(b'$');
                i += 1;
                continue;
            }
            let name = String::from_utf8_lossy(name);
            let idx = match name.parse::<usize>() {
                Ok(n) => Some(n),
                Err(_) => self.group_index(&name),
            };
            if let Some(g) = idx {
                if let (Some(Some(s)), Some(Some(e))) = (caps.get(2 * g), caps.get(2 * g + 1)) {
                    dst.extend_from_slice(&hay[*s..*e]);
                }
            }
            i = next;
        }
    }
}

fn check_backrefs(n: &Node, groups: usize) -> Result<(), String> {
    match n {
        Node::Backref { group, .. } if *group > groups || *group == 0 => Err(format!("backreference \\{group} has no group")),
        Node::Group { node, .. } | Node::Repeat { node, .. } | Node::Around { node, .. } => check_backrefs(node, groups),
        Node::Concat(v) | Node::Alt(v) => v.iter().try_for_each(|x| check_backrefs(x, groups)),
        _ => Ok(()),
    }
}

pub fn find_lit(lit: &[u8], ci: bool, hay: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    if !ci {
        return memchr::memmem::find(&hay[from..], lit).map(|i| i + from);
    }
    let first = lit[0];
    let (a, b) = (first.to_ascii_lowercase(), first.to_ascii_uppercase());
    let mut at = from;
    while at + lit.len() <= hay.len() {
        let i = if a == b { memchr::memchr(a, &hay[at..])? } else { memchr::memchr2(a, b, &hay[at..])? } + at;
        if i + lit.len() > hay.len() {
            return None;
        }
        if hay[i..i + lit.len()].eq_ignore_ascii_case(lit) {
            return Some(i);
        }
        at = i + 1;
    }
    None
}
