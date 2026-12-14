use crate::scan::{fold, trigram};
use crate::seg::Segment;
use crate::engine::Regex;
use regex_syntax::hir::{Class, Hir, HirKind};
use std::collections::BTreeSet;
use std::fmt;

const MAX_SET: usize = 64;
const MAX_CLASS: usize = 16;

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

pub fn plan(re: &Regex) -> Query {
    match &re.hints {
        Some(hir) => simplify(to_query(analyze(hir))),
        None => Query::All,
    }
}

fn one(s: Vec<u8>) -> Set {
    let mut set = Set::new();
    set.insert(s);
    set
}

fn fold_all(b: &[u8]) -> Vec<u8> {
    b.iter().map(|&c| fold(c)).collect()
}

fn analyze(n: &Hir) -> Info {
    match n.kind() {
        HirKind::Empty | HirKind::Look(_) => Info::Exact(one(Vec::new())),
        HirKind::Literal(lit) => Info::Exact(one(fold_all(&lit.0))),
        HirKind::Class(Class::Unicode(class)) => {
            let size: usize = class.ranges().iter().map(|range| range.len()).sum();
            if size == 0 || size > MAX_CLASS {
                return Info::Match(Query::All);
            }
            let mut set = Set::new();
            for range in class.ranges() {
                for c in range.start()..=range.end() {
                    set.insert(fold_all(c.encode_utf8(&mut [0; 4]).as_bytes()));
                }
            }
            Info::Exact(set)
        }
        HirKind::Class(_) => Info::Match(Query::All),
        HirKind::Capture(group) => analyze(&group.sub),
        HirKind::Repetition(rep) => {
            if rep.min == 0 {
                Info::Match(Query::All)
            } else if rep.min == 1 && rep.max == Some(1) {
                analyze(&rep.sub)
            } else {
                Info::Match(to_query(analyze(&rep.sub)))
            }
        }
        HirKind::Concat(subs) => concat(subs),
        HirKind::Alternation(subs) => alternation(subs),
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

fn concat(subs: &[Hir]) -> Info {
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

fn alternation(subs: &[Hir]) -> Info {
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
    let mut alts = Vec::with_capacity(set.len());
    for s in set {
        if s.len() < 3 {
            return Query::All;
        }
        let tris: BTreeSet<u32> = s.windows(3).map(trigram).collect();
        alts.push(Query::And(tris.into_iter().map(Query::Tri).collect()));
    }
    Query::Or(alts)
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
            let mut order: Vec<&Query> = qs.iter().collect();
            order.sort_by_key(|q| cost(q, idx));
            let mut acc: Option<Vec<u32>> = None;
            for q in order {
                if let Some(l) = eval(q, idx) {
                    acc = Some(match acc {
                        None => l,
                        Some(a) => intersect(&a, &l),
                    });
                    if acc.as_ref().map(|a| a.is_empty()).unwrap_or(false) {
                        break;
                    }
                }
            }
            acc
        }
        Query::Or(qs) => {
            let mut acc = Vec::new();
            for q in qs {
                match eval(q, idx) {
                    None => return None,
                    Some(l) => acc = union(&acc, &l),
                }
            }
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

fn union(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::with_capacity(a.len() + b.len());
    while i < a.len() && j < b.len() {
        if a[i] < b[j] {
            out.push(a[i]);
            i += 1;
        } else if a[i] > b[j] {
            out.push(b[j]);
            j += 1;
        } else {
            out.push(a[i]);
            i += 1;
            j += 1;
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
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
        plan(&r).to_string()
    }

    #[test]
    fn literal() {
        assert_eq!(p("hello", false), r#"("ell" "hel" "llo")"#);
    }

    #[test]
    fn case_folds() {
        assert_eq!(p("HeLLo", true), p("hello", false));
        assert_eq!(p("HeLLo", false), p("hello", false));
        assert_eq!(p("(?i)HeLLo", false), p("hello", true));
    }

    #[test]
    fn fixed_metacharacters_are_indexed_literally() {
        let re = Regex::from_patterns(&["a[i]".into(), "a{b}".into()], true, Flags::default()).unwrap();
        assert_eq!(plan(&re).to_string(), r#"(("[i]" "a[i") | ("a{b" "{b}"))"#);
        assert_eq!(re.candidate_lines(b"ai\na[i]\na{b}").collect::<Vec<_>>(), [(3, 7), (8, 12)]);
    }

    #[test]
    fn exact_repetition_preserves_adjacent_literals() {
        assert_eq!(p("abc[0-9]{2,4}", false), p("abc", false));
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
    fn star_splits() {
        assert_eq!(p("abcd.*wxyz", false), r#"("abc" "bcd" "wxy" "xyz")"#);
    }

    #[test]
    fn small_class() {
        assert_eq!(p("ab[cd]", false), r#"("abc" | "abd")"#);
    }

    #[test]
    fn tre_extensions_do_not_require_exact_trigrams() {
        for pattern in [r"(hello){~1}", r"(abc)\1", "(?i:hello)", r"\Qfoo.bar\E"] {
            let re = Regex::new(pattern, Flags::default()).unwrap();
            assert_eq!(plan(&re), Query::All);
            assert_eq!(re.candidate_lines(b"other").next(), Some((0, 5)));
        }
    }
}
