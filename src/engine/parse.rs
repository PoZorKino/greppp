use super::class::{self, Ranges};
use super::{Look, Node};
use std::collections::HashMap;

#[derive(Debug)]
pub struct ParseError {
    pub msg: String,
    pub at: usize,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "regex parse error at {}: {}", self.at, self.msg)
    }
}

#[derive(Clone, Copy)]
struct Fl {
    i: bool,
    m: bool,
    s: bool,
    u: bool,
    x: bool,
    g: bool,
}

pub struct Parsed {
    pub node: Node,
    pub groups: usize,
    pub names: HashMap<String, usize>,
    pub has_backref: bool,
}

struct P<'a> {
    c: Vec<char>,
    pos: usize,
    pcre: bool,
    groups: usize,
    names: HashMap<String, usize>,
    has_backref: bool,
    has_around: bool,
    _src: &'a str,
}

pub fn parse(src: &str, ci: bool, pcre: bool) -> Result<Parsed, ParseError> {
    let mut p = P {
        c: src.chars().collect(),
        pos: 0,
        pcre,
        groups: 0,
        names: HashMap::new(),
        has_backref: false,
        has_around: false,
        _src: src,
    };
    let mut fl = Fl { i: ci, m: true, s: false, u: true, x: false, g: false };
    let node = p.alt(&mut fl, 0)?;
    if p.pos < p.c.len() {
        return Err(p.err("unopened group"));
    }
    Ok(Parsed { node, groups: p.groups, names: p.names, has_backref: p.has_backref })
}

impl P<'_> {
    fn err(&self, msg: &str) -> ParseError {
        ParseError { msg: msg.to_string(), at: self.pos }
    }

    fn peek(&self) -> Option<char> {
        self.c.get(self.pos).copied()
    }

    fn peek_at(&self, k: usize) -> Option<char> {
        self.c.get(self.pos + k).copied()
    }

    fn eat(&mut self, ch: char) -> bool {
        if self.peek() == Some(ch) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn skip_x(&mut self, fl: &Fl) {
        if !fl.x {
            return;
        }
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => self.pos += 1,
                Some('#') => {
                    while let Some(c) = self.peek() {
                        self.pos += 1;
                        if c == '\n' {
                            break;
                        }
                    }
                }
                _ => break,
            }
        }
    }

    fn alt(&mut self, fl: &mut Fl, depth: usize) -> Result<Node, ParseError> {
        if depth > 250 {
            return Err(self.err("nesting too deep"));
        }
        let mut alts = vec![self.concat(fl, depth)?];
        while self.eat('|') {
            alts.push(self.concat(fl, depth)?);
        }
        Ok(if alts.len() == 1 { alts.pop().unwrap() } else { Node::Alt(alts) })
    }

    fn concat(&mut self, fl: &mut Fl, depth: usize) -> Result<Node, ParseError> {
        let mut items = Vec::new();
        loop {
            self.skip_x(fl);
            match self.peek() {
                None | Some('|') | Some(')') => break,
                _ => {}
            }
            let start = self.pos;
            let atom = match self.atom(fl, depth)? {
                Some(a) => a,
                None => continue,
            };
            self.skip_x(fl);
            let atom = self.repeat(atom, fl, start)?;
            items.push(atom);
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap(),
            _ => Node::Concat(items),
        })
    }

    fn repeat(&mut self, mut atom: Node, fl: &Fl, start: usize) -> Result<Node, ParseError> {
        let mut seen = false;
        loop {
            let (min, max) = match self.peek() {
                Some('*') => {
                    self.pos += 1;
                    (0, None)
                }
                Some('+') => {
                    self.pos += 1;
                    (1, None)
                }
                Some('?') => {
                    self.pos += 1;
                    (0, Some(1))
                }
                Some('{') => match self.counted()? {
                    Some(r) => r,
                    None => return Err(self.err("unclosed counted repetition")),
                },
                _ => return Ok(atom),
            };
            if seen && !self.pcre {
                return Err(self.err("nested repetition, wrap it in a group"));
            }
            if matches!(atom, Node::Look(_)) || matches!(atom, Node::Empty) && start == self.pos {
                return Err(self.err("repetition operator missing expression"));
            }
            let mut greedy = !self.eat('?');
            if fl.g {
                greedy = !greedy;
            }
            let possessive = self.pcre && self.eat('+');
            if possessive {
                greedy = true;
            }
            atom = Node::Repeat { node: Box::new(atom), min, max, greedy };
            if possessive {
                atom = Node::Atomic(Box::new(atom));
            }
            seen = true;
            self.skip_x(fl);
        }
    }

    fn counted(&mut self) -> Result<Option<(u32, Option<u32>)>, ParseError> {
        let save = self.pos;
        self.pos += 1;
        let num = |p: &mut P| -> Option<u32> {
            let s = p.pos;
            while p.peek().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                p.pos += 1;
            }
            if p.pos == s {
                return None;
            }
            p.c[s..p.pos].iter().collect::<String>().parse().ok()
        };
        let Some(min) = num(self) else {
            self.pos = save;
            return Ok(None);
        };
        let max = if self.eat(',') {
            if self.peek() == Some('}') {
                None
            } else {
                match num(self) {
                    Some(m) => Some(m),
                    None => {
                        self.pos = save;
                        return Ok(None);
                    }
                }
            }
        } else {
            Some(min)
        };
        if !self.eat('}') {
            self.pos = save;
            return Ok(None);
        }
        if let Some(m) = max {
            if m < min {
                return Err(self.err("invalid repetition range, min is bigger than max"));
            }
        }
        if min > 1000 || max.map(|m| m > 1000).unwrap_or(false) {
            return Err(self.err("repetition count too big, keep it under 1000"));
        }
        Ok(Some((min, max)))
    }

    fn lit(&self, c: char, fl: &Fl) -> Node {
        if !fl.i {
            return Node::Lit { c, ci: false };
        }
        let variants = class::fold_variants(c as u32);
        if fl.u && c.is_ascii() && variants.iter().any(|&v| v >= 128) {
            return self.cls(vec![(c as u32, c as u32)], fl);
        }
        Node::Lit { c, ci: !variants.is_empty() }
    }

    fn cls(&self, r: Ranges, fl: &Fl) -> Node {
        Node::Class(if fl.i { class::case_fold(&r) } else { class::norm(r) })
    }

    fn atom(&mut self, fl: &mut Fl, depth: usize) -> Result<Option<Node>, ParseError> {
        let c = self.peek().unwrap();
        self.pos += 1;
        Ok(Some(match c {
            '(' => return self.group(fl, depth),
            '[' => Node::Class(self.class_body(fl, depth + 1)?),
            '.' => Node::Any { nl: fl.s },
            '^' => Node::Look(if fl.m { Look::StartLine } else { Look::StartText }),
            '$' => Node::Look(if fl.m { Look::EndLine } else { Look::EndText }),
            '\\' => self.escape(fl, false)?,
            '*' | '+' | '?' => {
                self.pos -= 1;
                return Err(self.err("repetition operator missing expression"));
            }
            '{' => {
                self.pos -= 1;
                if self.counted()?.is_some() {
                    return Err(self.err("repetition operator missing expression"));
                }
                self.pos += 1;
                self.lit('{', fl)
            }
            c => self.lit(c, fl),
        }))
    }

    fn named_reference(&mut self, close: char, ci: bool) -> Result<Node, ParseError> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c != close) { self.pos += 1; }
        let name: String = self.c[start..self.pos].iter().collect();
        if name.is_empty() || !self.eat(close) {
            return Err(self.err("invalid named backreference"));
        }
        let group = *self.names.get(&name).ok_or_else(|| self.err("unknown capture name"))?;
        self.has_backref = true;
        Ok(Node::Backref { group, ci })
    }

    fn group(&mut self, fl: &mut Fl, depth: usize) -> Result<Option<Node>, ParseError> {
        if self.eat('?') {
            if self.pcre {
                for (pfx, ahead, negate) in [("=", true, false), ("!", true, true), ("<=", false, false), ("<!", false, true)] {
                    let chars: Vec<char> = pfx.chars().collect();
                    if self.c[self.pos..].starts_with(&chars) {
                        self.pos += chars.len();
                        let mut inner = *fl;
                        let node = self.alt(&mut inner, depth + 1)?;
                        if !self.eat(')') {
                            return Err(self.err("unclosed group"));
                        }
                        self.has_around = true;
                        return Ok(Some(Node::Around { node: Box::new(node), ahead, negate }));
                    }
                }
                if self.eat('>') {
                    let mut inner = *fl;
                    let node = self.alt(&mut inner, depth + 1)?;
                    if !self.eat(')') {
                        return Err(self.err("unclosed group"));
                    }
                    return Ok(Some(Node::Atomic(Box::new(node))));
                }
            } else if matches!(self.peek(), Some('=') | Some('!')) || (self.peek() == Some('<') && matches!(self.peek_at(1), Some('=') | Some('!'))) {
                return Err(self.err("look-around is not supported, use -P"));
            }
            let quoted = self.pcre && self.eat('\'');
            let named = if quoted {
                true
            } else if self.eat('P') {
                if self.pcre && self.eat('=') {
                    return self.named_reference(')', fl.i).map(Some);
                }
                if !self.eat('<') {
                    return Err(self.err("expected < after (?P"));
                }
                true
            } else {
                self.eat('<')
            };
            if named {
                let close = if quoted { '\'' } else { '>' };
                let s = self.pos;
                while let Some(c) = self.peek() {
                    if c == close {
                        break;
                    }
                    if !(c.is_alphanumeric() || c == '_' || c == '.' || c == '[' || c == ']') {
                        return Err(self.err("invalid character in group name"));
                    }
                    self.pos += 1;
                }
                let name: String = self.c[s..self.pos].iter().collect();
                if !self.eat(close) || name.is_empty() {
                    return Err(self.err("invalid group name"));
                }
                if name.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
                    return Err(self.err("group name can't start with a digit"));
                }
                self.groups += 1;
                let idx = self.groups;
                if self.names.insert(name, idx).is_some() {
                    return Err(self.err("duplicate group name"));
                }
                let mut inner = *fl;
                let node = self.alt(&mut inner, depth + 1)?;
                if !self.eat(')') {
                    return Err(self.err("unclosed group"));
                }
                return Ok(Some(Node::Group { node: Box::new(node), cap: Some(idx) }));
            }
            let mut on = true;
            let mut newf = *fl;
            let mut any = false;
            loop {
                match self.peek() {
                    Some('i') => newf.i = on,
                    Some('m') => newf.m = on,
                    Some('s') => newf.s = on,
                    Some('u') => newf.u = on,
                    Some('x') => newf.x = on,
                    Some('U') => newf.g = on,
                    Some('R') => {}
                    Some('-') => {
                        if !on {
                            return Err(self.err("repeated negation in flags"));
                        }
                        on = false;
                        self.pos += 1;
                        continue;
                    }
                    Some(':') => {
                        self.pos += 1;
                        let node = self.alt(&mut newf, depth + 1)?;
                        if !self.eat(')') {
                            return Err(self.err("unclosed group"));
                        }
                        return Ok(Some(Node::Group { node: Box::new(node), cap: None }));
                    }
                    Some(')') => {
                        self.pos += 1;
                        if !any {
                            return Err(self.err("empty flag group"));
                        }
                        *fl = newf;
                        return Ok(None);
                    }
                    _ => return Err(self.err("unrecognized flag")),
                }
                any = true;
                self.pos += 1;
            }
        }
        self.groups += 1;
        let idx = self.groups;
        let mut inner = *fl;
        let node = self.alt(&mut inner, depth + 1)?;
        if !self.eat(')') {
            return Err(self.err("unclosed group"));
        }
        Ok(Some(Node::Group { node: Box::new(node), cap: Some(idx) }))
    }

    fn hex(&mut self, digits: usize) -> Result<char, ParseError> {
        let braced = self.eat('{');
        let s = self.pos;
        if braced {
            while self.peek().map(|c| c != '}').unwrap_or(false) {
                self.pos += 1;
            }
        } else {
            for _ in 0..digits {
                if self.peek().map(|c| c.is_ascii_hexdigit()).unwrap_or(false) {
                    self.pos += 1;
                }
            }
            if self.pos - s != digits {
                return Err(self.err("invalid hex escape"));
            }
        }
        let txt: String = self.c[s..self.pos].iter().collect();
        if braced && !self.eat('}') {
            return Err(self.err("unclosed hex escape"));
        }
        u32::from_str_radix(&txt, 16).ok().and_then(char::from_u32).ok_or_else(|| self.err("invalid hex escape"))
    }

    fn uclass(&mut self, neg: bool, ci: bool) -> Result<Ranges, ParseError> {
        let name: String = if self.eat('{') {
            let s = self.pos;
            while self.peek().map(|c| c != '}').unwrap_or(false) {
                self.pos += 1;
            }
            let n: String = self.c[s..self.pos].iter().collect();
            if !self.eat('}') {
                return Err(self.err("unclosed unicode class"));
            }
            n
        } else {
            match self.peek() {
                Some(c) => {
                    self.pos += 1;
                    c.to_string()
                }
                None => return Err(self.err("incomplete unicode class")),
            }
        };
        let (name, inner_neg) = match name.strip_prefix('^') {
            Some(n) => (n.to_string(), true),
            None => (name, false),
        };
        let r = class::unicode_class(&name).ok_or_else(|| self.err(&format!("unsupported unicode class {name}")))?;
        let r = if ci { class::case_fold(&r) } else { r };
        Ok(if neg ^ inner_neg { class::complement(&r) } else { r })
    }

    fn escape_char(&mut self) -> Result<Option<char>, ParseError> {
        let Some(c) = self.peek() else { return Err(self.err("incomplete escape")) };
        self.pos += 1;
        Ok(Some(match c {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'f' => '\x0C',
            'v' if !self.pcre => '\x0B',
            'a' => '\x07',
            'e' if self.pcre => '\x1B',
            'x' => self.hex(2)?,
            'u' => self.hex(4)?,
            'U' => self.hex(8)?,
            c if c.is_ascii() && !c.is_ascii_alphanumeric() && c != '<' && c != '>' => c,
            _ => {
                self.pos -= 1;
                return Ok(None);
            }
        }))
    }

    fn pcre_space(c: char) -> Ranges {
        let r = match c {
            'h' | 'H' => vec![(9, 9), (32, 32), (160, 160), (0x1680, 0x1680), (0x180e, 0x180e),
                (0x2000, 0x200a), (0x202f, 0x202f), (0x205f, 0x205f), (0x3000, 0x3000)],
            _ => vec![(10, 13), (0x85, 0x85), (0x2028, 0x2029)],
        };
        if c.is_ascii_uppercase() { class::complement(&r) } else { r }
    }

    fn escape(&mut self, fl: &Fl, _in_class: bool) -> Result<Node, ParseError> {
        if let Some(c) = self.escape_char()? {
            return Ok(self.lit(c, fl));
        }
        let c = self.peek().unwrap();
        self.pos += 1;
        Ok(match c {
            'd' => self.cls(if fl.u { class::digit() } else { class::ascii_class("digit").unwrap() }, fl),
            'D' => Node::Class(class::complement(&if fl.u { class::digit() } else { class::ascii_class("digit").unwrap() })),
            'w' => self.cls(if fl.u { class::word().clone() } else { class::ascii_class("word").unwrap() }, fl),
            'W' => Node::Class(class::complement(&if fl.u { class::word().clone() } else { class::ascii_class("word").unwrap() })),
            'h' | 'H' | 'v' | 'V' if self.pcre => Node::Class(Self::pcre_space(c)),
            's' => self.cls(class::space(), fl),
            'S' => Node::Class(class::complement(&class::space())),
            'p' => Node::Class(self.uclass(false, fl.i)?),
            'P' => Node::Class(self.uclass(true, fl.i)?),
            'b' => {
                if self.peek() == Some('{') {
                    let s = self.pos;
                    while self.peek().map(|c| c != '}').unwrap_or(false) {
                        self.pos += 1;
                    }
                    let kind: String = self.c[s + 1..self.pos].iter().collect();
                    if !self.eat('}') {
                        return Err(self.err("unclosed word boundary"));
                    }
                    match kind.as_str() {
                        "start" => Node::Look(Look::WordStart),
                        "end" => Node::Look(Look::WordEnd),
                        "start-half" => Node::Look(Look::NotPrevWord),
                        "end-half" => Node::Look(Look::NotNextWord),
                        _ => return Err(self.err("unknown word boundary kind")),
                    }
                } else {
                    Node::Look(Look::Word)
                }
            }
            'B' => Node::Look(Look::NotWord),
            'A' => Node::Look(Look::StartText),
            'z' => Node::Look(Look::EndText),
            'Z' if self.pcre => Node::Look(Look::EndText),
            '<' => Node::Look(Look::WordStart),
            '>' => Node::Look(Look::WordEnd),
            'k' | 'g' if self.pcre => {
                let close = if self.eat('{') {
                    '}'
                } else if c == 'k' && self.eat('<') {
                    '>'
                } else if c == 'k' && self.eat('\'') {
                    '\''
                } else {
                    return Err(self.err("expected a delimited capture name"));
                };
                self.named_reference(close, fl.i)?
            }
            '1'..='9' => {
                if !self.pcre {
                    return Err(self.err("backreferences are not supported, use -P"));
                }
                let mut n = c.to_digit(10).unwrap() as usize;
                while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
                    n = n.checked_mul(10)
                        .and_then(|v| v.checked_add(d as usize))
                        .ok_or_else(|| self.err("backreference number too big"))?;
                    self.pos += 1;
                }
                self.has_backref = true;
                Node::Backref { group: n, ci: fl.i }
            }
            '0' if self.pcre => self.lit('\0', fl),
            _ => return Err(self.err(&format!("unrecognized escape \\{c}"))),
        })
    }

    fn class_body(&mut self, fl: &Fl, depth: usize) -> Result<Ranges, ParseError> {
        if depth > 250 {
            return Err(self.err("regex is nested too deep"));
        }
        let neg = self.eat('^');
        let mut set: Ranges = Vec::new();
        let mut acc: Option<(u8, Ranges)> = None;
        let mut first = true;
        let apply = |acc: Option<(u8, Ranges)>, cur: Ranges| -> Ranges {
            let b = if fl.i { class::case_fold(&cur) } else { class::norm(cur) };
            match acc {
                None => b,
                Some((0, a)) => class::intersect(&a, &b),
                Some((1, a)) => class::difference(&a, &b),
                Some((_, a)) => class::sym_diff(&a, &b),
            }
        };
        loop {
            let Some(c) = self.peek() else { return Err(self.err("unclosed character class")) };
            if c == ']' && !first {
                self.pos += 1;
                break;
            }
            let mut matched_op = None;
            if !first {
                for (op, kind) in [(['&', '&'], 0u8), (['-', '-'], 1u8), (['~', '~'], 2u8)] {
                    if self.c[self.pos..].starts_with(&op) {
                        matched_op = Some(kind);
                        break;
                    }
                }
            }
            if let Some(kind) = matched_op {
                self.pos += 2;
                let left = apply(acc.take(), std::mem::take(&mut set));
                acc = Some((kind, left));
                continue;
            }
            first = false;
            let item = self.class_item(fl, depth)?;
            set.extend(item);
        }
        let set = apply(acc, set);
        Ok(if neg { class::complement(&set) } else { set })
    }

    fn class_item(&mut self, fl: &Fl, depth: usize) -> Result<Ranges, ParseError> {
        if self.c[self.pos..].starts_with(&['[', ':']) {
            let s = self.pos;
            self.pos += 2;
            let neg = self.eat('^');
            let ns = self.pos;
            while self.peek().map(|c| c.is_ascii_alphabetic()).unwrap_or(false) {
                self.pos += 1;
            }
            let name: String = self.c[ns..self.pos].iter().collect();
            if self.c[self.pos..].starts_with(&[':', ']']) {
                self.pos += 2;
                let r = class::ascii_class(&name).ok_or_else(|| self.err("unknown ascii class"))?;
                return Ok(if neg { class::complement(&r) } else { r });
            }
            self.pos = s;
        }
        if self.peek() == Some('[') {
            self.pos += 1;
            return self.class_body(fl, depth + 1);
        }
        let lo = self.class_char(fl)?;
        let lo = match lo {
            Err(r) => return Ok(r),
            Ok(c) => c,
        };
        if self.peek() == Some('-') && self.peek_at(1).map(|c| c != ']').unwrap_or(false) && self.peek_at(1) != Some('-') {
            self.pos += 1;
            let hi = match self.class_char(fl)? {
                Ok(c) => c,
                Err(_) => return Err(self.err("invalid range in character class")),
            };
            if hi < lo {
                return Err(self.err("invalid range in character class"));
            }
            return Ok(vec![(lo as u32, hi as u32)]);
        }
        Ok(vec![(lo as u32, lo as u32)])
    }

    fn class_char(&mut self, fl: &Fl) -> Result<Result<char, Ranges>, ParseError> {
        let c = self.peek().unwrap();
        self.pos += 1;
        if c != '\\' {
            return Ok(Ok(c));
        }
        if let Some(ch) = self.escape_char()? {
            return Ok(Ok(ch));
        }
        let e = self.peek().unwrap();
        self.pos += 1;
        let r = match e {
            'd' => if fl.u { class::digit() } else { class::ascii_class("digit").unwrap() },
            'D' => class::complement(&if fl.u { class::digit() } else { class::ascii_class("digit").unwrap() }),
            'w' => if fl.u { class::word().clone() } else { class::ascii_class("word").unwrap() },
            'W' => class::complement(&if fl.u { class::word().clone() } else { class::ascii_class("word").unwrap() }),
            'h' | 'H' | 'v' | 'V' if self.pcre => Self::pcre_space(e),
            's' => class::space(),
            'S' => class::complement(&class::space()),
            'p' => self.uclass(false, fl.i)?,
            'P' => self.uclass(true, fl.i)?,
            'b' if self.pcre => return Ok(Ok('\x08')),
            _ => return Err(self.err(&format!("unrecognized escape \\{e} in class"))),
        };
        Ok(Err(r))
    }
}
