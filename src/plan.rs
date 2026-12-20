use crate::scan::{fold, trigram};
use crate::seg::Segment;
use crate::engine::Node;
use std::collections::BTreeSet;
use std::fmt;

const MAX_SET: usize = 64;
const MAX_CLASS: u32 = 16;

#[derive(Debug, Clone, PartialEq)]
pub enum Query {
    All,
    Tri(u32),
    And(Vec<Query>),
    Or(Vec<Query>),
}

type Set = BTreeSet<Vec<u8>>;

enum Info {
    Exact(Set),
    Match(Query),
}

pub fn plan(n: &Node) -> Query {
    simplify(to_query(analyze(n)))
}

fn one(s: Vec<u8>) -> Set {
    let mut set = Set::new();
    set.insert(s);
    set
}

fn fold_all(b: &[u8]) -> Vec<u8> {
    b.iter().map(|&c| fold(c)).collect()
}

fn char_bytes(c: u32) -> Option<Vec<u8>> {
    let ch = char::from_u32(c)?;
    let mut b = [0u8; 4];
    Some(fold_all(ch.encode_utf8(&mut b).as_bytes()))
}

fn analyze(n: &Node) -> Info {
    match n {
        Node::Empty | Node::Look(_) | Node::Around { .. } => Info::Exact(one(Vec::new())),
        Node::Lit { c, ci } => {
            let mut set = Set::new();
            set.extend(char_bytes(*c as u32));
            if *ci {
                for &v in crate::engine::class::fold_variants(*c as u32) {
                    set.extend(char_bytes(v));
                }
            }
            Info::Exact(set)
        }
        Node::Class(r) => {
            let mut n = 0u32;
            for &(a, b) in r {
                n += b - a + 1;
                if n > MAX_CLASS {
                    return Info::Match(Query::All);
                }
            }
            let mut set = Set::new();
            for &(a, b) in r {
                for c in a..=b {
                    set.extend(char_bytes(c));
                }
            }
            Info::Exact(set)
        }
        Node::Any { .. } | Node::Backref { .. } => Info::Match(Query::All),
        Node::Group { node, .. } | Node::Atomic(node) => analyze(node),
        Node::Repeat { node, min, max, .. } => {
            if *min == 0 {
                Info::Match(Query::All)
            } else if *min == 1 && *max == Some(1) {
                analyze(node)
            } else {
                Info::Match(to_query(analyze(node)))
            }
        }
        Node::Concat(subs) => concat(subs),
        Node::Alt(subs) => alternation(subs),
    }
}

fn cross(a: &Set, b: &Set) -> Set {
    let mut out = Set::new();
    for x in a {
        for y in b {
            let mut s = x.clone();
            s.extend_from_slice(y);
            out.insert(s);
        }
    }
    out
}

fn concat(subs: &[Node]) -> Info {
    let mut cur = one(Vec::new());
    let mut parts = Vec::new();
    for s in subs {
        match analyze(s) {
            Info::Exact(set) => {
                if cur.len() * set.len() > MAX_SET {
                    parts.push(exact_query(&cur));
                    cur = set;
                } else {
                    cur = cross(&cur, &set);
                }
            }
            Info::Match(q) => {
                parts.push(exact_query(&cur));
                parts.push(q);
                cur = one(Vec::new());
            }
        }
    }
    if parts.is_empty() {
        Info::Exact(cur)
    } else {
        parts.push(exact_query(&cur));
        Info::Match(Query::And(parts))
    }
}

fn alternation(subs: &[Node]) -> Info {
    let infos: Vec<Info> = subs.iter().map(analyze).collect();
    let all_exact = infos.iter().all(|i| matches!(i, Info::Exact(_)));
    let total: usize = infos.iter().map(|i| if let Info::Exact(s) = i { s.len() } else { 0 }).sum();
    if all_exact && total <= MAX_SET {
        let mut set = Set::new();
        for i in infos {
            if let Info::Exact(s) = i {
                set.extend(s);
            }
        }
        Info::Exact(set)
    } else {
        Info::Match(Query::Or(infos.into_iter().map(to_query).collect()))
    }
}

fn to_query(i: Info) -> Query {
    match i {
        Info::Exact(s) => exact_query(&s),
        Info::Match(q) => q,
    }
}

fn exact_query(set: &Set) -> Query {
    let mut branches = Vec::with_capacity(set.len());
    for s in set {
        if s.len() < 3 {
            return Query::All;
        }
        branches.push(s.windows(3).map(trigram).collect::<BTreeSet<_>>());
    }
    let and = |ts: BTreeSet<u32>| Query::And(ts.into_iter().map(Query::Tri).collect());
    if branches.len() == 1 {
        return and(branches.pop().unwrap());
    }
    let mut common = branches.first().cloned().unwrap_or_default();
    for ts in branches.iter().skip(1) {
        common.retain(|t| ts.contains(t));
    }
    if common.is_empty() {
        return Query::Or(branches.into_iter().map(and).collect());
    }
    let mut alts = Vec::new();
    for mut ts in branches {
        ts.retain(|t| !common.contains(t));
        if ts.is_empty() {
            return and(common);
        }
        alts.push(and(ts));
    }
    Query::And(vec![and(common), Query::Or(alts)])
}

fn simplify(q: Query) -> Query {
    match q {
        Query::And(qs) => {
            let mut out = Vec::new();
            for q in qs.into_iter().map(simplify) {
                match q {
                    Query::All => {}
                    Query::And(inner) => out.extend(inner),
                    q => {
                        if !out.contains(&q) {
                            out.push(q)
                        }
                    }
                }
            }
            match out.len() {
                0 => Query::All,
                1 => out.pop().unwrap(),
                _ => Query::And(out),
            }
        }
        Query::Or(qs) => {
            let mut out = Vec::new();
            for q in qs.into_iter().map(simplify) {
                match q {
                    Query::All => return Query::All,
                    Query::Or(inner) => out.extend(inner),
                    q => {
                        if !out.contains(&q) {
                            out.push(q)
                        }
                    }
                }
            }
            if out.len() == 1 {
                out.pop().unwrap()
            } else {
                Query::Or(out)
            }
        }
        q => q,
    }
}

pub fn eval(q: &Query, idx: &Segment) -> Option<Vec<u32>> {
    match q {
        Query::All => None,
        Query::Tri(t) => Some(idx.postings(*t)),
        Query::And(qs) => {
            let mut order: Vec<(usize, &Query)> = qs.iter().map(|q| (cost(q, idx), q)).collect();
            order.sort_by_key(|&(c, _)| c);
            let mut acc: Option<Vec<u32>> = None;
            for (c, q) in order {
                if let Some(a) = &acc {
                    if a.is_empty() || (a.len() <= 64 && c > a.len() * 256) {
                        break;
                    }
                }
                match (q, &mut acc) {
                    (Query::Tri(t), Some(a)) => idx.intersect_into(*t, a),
                    _ => {
                        if let Some(l) = eval(q, idx) {
                            acc = Some(match acc {
                                None => l,
                                Some(a) => intersect(&a, &l),
                            });
                        }
                    }
                }
                if acc.as_ref().map(|a| a.is_empty()).unwrap_or(false) {
                    break;
                }
            }
            acc
        }
        Query::Or(qs) => {
            let mut acc = Vec::new();
            for q in qs {
                match eval(q, idx) {
                    None => return None,
                    Some(l) => acc.extend_from_slice(&l),
                }
            }
            acc.sort_unstable();
            acc.dedup();
            Some(acc)
        }
    }
}

fn cost(q: &Query, idx: &Segment) -> usize {
    match q {
        Query::All => usize::MAX,
        Query::Tri(t) => idx.count(*t),
        Query::And(qs) => qs.iter().map(|q| cost(q, idx)).min().unwrap_or(usize::MAX),
        Query::Or(qs) => qs.iter().map(|q| cost(q, idx)).fold(0usize, |a, b| a.saturating_add(b)),
    }
}

fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(a.len().min(b.len()));
    while i < a.len() && j < b.len() {
        if a[i] < b[j] {
            i += 1;
        } else if a[i] > b[j] {
            j += 1;
        } else {
            out.push(a[i]);
            i += 1;
            j += 1;
        }
    }
    out
}

impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Query::All => write!(f, "*"),
            Query::Tri(t) => {
                let b = [(t >> 16) as u8, (t >> 8) as u8, *t as u8];
                write!(f, "{:?}", String::from_utf8_lossy(&b))
            }
            Query::And(qs) | Query::Or(qs) => {
                let sep = if matches!(self, Query::And(_)) { " " } else { " | " };
                write!(f, "(")?;
                for (i, q) in qs.iter().enumerate() {
                    if i > 0 {
                        write!(f, "{sep}")?;
                    }
                    write!(f, "{q}")?;
                }
                write!(f, ")")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Flags, Regex};

    fn p(re: &str, ci: bool) -> String {
        let r = Regex::new(re, Flags { ci, ..Default::default() }).unwrap();
        plan(&r.ast).to_string()
    }

    #[test]
    fn literal() {
        assert_eq!(p("hello", false), r#"("ell" "hel" "llo")"#);
    }

    #[test]
    fn case_folds() {
        assert_eq!(p("HeLLo", true), p("hello", false));
        assert_eq!(p("HeLLo", false), p("hello", false));
    }

    #[test]
    fn short_is_all() {
        assert_eq!(p("ab", false), "*");
        assert_eq!(p("a.*b", false), "*");
    }

    #[test]
    fn alternation() {
        assert_eq!(p("foo|bar", false), r#"("bar" | "foo")"#);
    }

    #[test]
    fn shared_trigrams() {
        assert_eq!(p("abcd|abce", false), r#"("abc" ("bcd" | "bce"))"#);
        assert_eq!(p("abc|abcd", false), p("abc", false));
        assert_eq!(p("abc|ab", false), "*");
    }

    #[test]
    fn star_splits() {
        assert_eq!(p("abcd.*wxyz", false), r#"("abc" "bcd" "wxy" "xyz")"#);
    }

    #[test]
    fn small_class() {
        assert_eq!(p("ab[cd]", false), r#"("abc" | "abd")"#);
    }
}
