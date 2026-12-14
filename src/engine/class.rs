use super::tables;
use std::sync::OnceLock;

pub type Ranges = Vec<(u32, u32)>;

pub const MAX: u32 = 0x10FFFF;

pub fn norm(mut r: Ranges) -> Ranges {
    r.retain(|&(a, b)| a <= b);
    r.sort_unstable();
    let mut out: Ranges = Vec::with_capacity(r.len());
    for (a, b) in r {
        if let Some(last) = out.last_mut() {
            if a <= last.1.saturating_add(1) {
                last.1 = last.1.max(b);
                continue;
            }
        }
        out.push((a, b));
    }
    out
}

pub fn union(a: &Ranges, b: &Ranges) -> Ranges {
    let mut v = a.clone();
    v.extend_from_slice(b);
    norm(v)
}

pub fn complement(r: &Ranges) -> Ranges {
    let r = norm(r.clone());
    let mut out = Vec::new();
    let mut next = 0u32;
    for &(a, b) in &r {
        if a > next {
            out.push((next, a - 1));
        }
        next = b.saturating_add(1);
    }
    if next <= MAX {
        out.push((next, MAX));
    }
    out
}

pub fn intersect(a: &Ranges, b: &Ranges) -> Ranges {
    let (a, b) = (norm(a.clone()), norm(b.clone()));
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        let lo = a[i].0.max(b[j].0);
        let hi = a[i].1.min(b[j].1);
        if lo <= hi {
            out.push((lo, hi));
        }
        if a[i].1 < b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

pub fn difference(a: &Ranges, b: &Ranges) -> Ranges {
    intersect(a, &complement(b))
}

pub fn sym_diff(a: &Ranges, b: &Ranges) -> Ranges {
    union(&difference(a, b), &difference(b, a))
}

pub fn contains(r: &[(u32, u32)], c: u32) -> bool {
    let mut lo = 0;
    let mut hi = r.len();
    while lo < hi {
        let mid = (lo + hi) / 2;
        if c < r[mid].0 {
            hi = mid;
        } else if c > r[mid].1 {
            lo = mid + 1;
        } else {
            return true;
        }
    }
    false
}

pub fn fold_variants(c: u32) -> &'static [u32] {
    match tables::FOLD.binary_search_by_key(&c, |e| e.0) {
        Ok(i) => tables::FOLD[i].1,
        Err(_) => &[],
    }
}

pub fn case_fold(r: &Ranges) -> Ranges {
    let mut out = r.clone();
    for &(a, b) in r {
        let start = tables::FOLD.partition_point(|e| e.0 < a);
        for e in &tables::FOLD[start..] {
            if e.0 > b {
                break;
            }
            for &v in e.1 {
                out.push((v, v));
            }
        }
    }
    norm(out)
}

fn statics(t: &[(u32, u32)]) -> Ranges {
    t.to_vec()
}

pub fn word() -> &'static Ranges {
    static W: OnceLock<Ranges> = OnceLock::new();
    W.get_or_init(|| statics(tables::WORD))
}

pub fn digit() -> Ranges {
    statics(tables::DIGIT)
}

pub fn space() -> Ranges {
    vec![
        (0x9, 0xD),
        (0x20, 0x20),
        (0x85, 0x85),
        (0xA0, 0xA0),
        (0x1680, 0x1680),
        (0x2000, 0x200A),
        (0x2028, 0x2029),
        (0x202F, 0x202F),
        (0x205F, 0x205F),
        (0x3000, 0x3000),
    ]
}

pub fn is_word_char(c: u32) -> bool {
    if c < 128 {
        let b = c as u8;
        return b.is_ascii_alphanumeric() || b == b'_';
    }
    contains(word(), c)
}

fn category(name: &str) -> Option<Ranges> {
    let alias = match name {
        "letter" => "l",
        "uppercase_letter" | "uppercaseletter" => "lu",
        "lowercase_letter" | "lowercaseletter" => "ll",
        "titlecase_letter" => "lt",
        "modifier_letter" => "lm",
        "other_letter" => "lo",
        "mark" | "combining_mark" => "m",
        "number" => "n",
        "decimal_number" | "digit" => "nd",
        "letter_number" => "nl",
        "other_number" => "no",
        "punctuation" | "punct" => "p",
        "symbol" => "s",
        "math_symbol" => "sm",
        "currency_symbol" => "sc",
        "separator" => "z",
        "space_separator" => "zs",
        "other" => "c",
        "control" | "cntrl" => "cc",
        "format" => "cf",
        "private_use" => "co",
        n => n,
    };
    let mut out = Vec::new();
    let mut hit = false;
    for (g, r) in tables::CATEGORIES {
        let g = g.to_ascii_lowercase();
        if g == alias || (alias.len() == 1 && g.starts_with(alias)) {
            out.extend_from_slice(r);
            hit = true;
        }
    }
    hit.then(|| norm(out))
}

pub fn unicode_class(name: &str) -> Option<Ranges> {
    let n: String = name.chars().filter(|c| !matches!(c, ' ' | '-')).collect::<String>().to_ascii_lowercase();
    let n = n.replace("__", "_");
    match n.as_str() {
        "any" => Some(vec![(0, MAX)]),
        "ascii" => Some(vec![(0, 0x7F)]),
        "alphabetic" | "alpha" => Some(statics(tables::ALPHABETIC)),
        "white_space" | "whitespace" | "space" => Some(space()),
        "word" | "w" => Some(word().clone()),
        "uppercase" | "upper" => category("lu").map(|r| union(&r, &category("lt").unwrap_or_default())),
        "lowercase" | "lower" => category("ll"),
        _ => category(&n),
    }
}

pub fn ascii_class(name: &str) -> Option<Ranges> {
    let r: Ranges = match name {
        "alnum" => vec![(0x30, 0x39), (0x41, 0x5A), (0x61, 0x7A)],
        "alpha" => vec![(0x41, 0x5A), (0x61, 0x7A)],
        "ascii" => vec![(0, 0x7F)],
        "blank" => vec![(0x9, 0x9), (0x20, 0x20)],
        "cntrl" => vec![(0, 0x1F), (0x7F, 0x7F)],
        "digit" => vec![(0x30, 0x39)],
        "graph" => vec![(0x21, 0x7E)],
        "lower" => vec![(0x61, 0x7A)],
        "print" => vec![(0x20, 0x7E)],
        "punct" => vec![(0x21, 0x2F), (0x3A, 0x40), (0x5B, 0x60), (0x7B, 0x7E)],
        "space" => vec![(0x9, 0xD), (0x20, 0x20)],
        "upper" => vec![(0x41, 0x5A)],
        "word" => vec![(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)],
        "xdigit" => vec![(0x30, 0x39), (0x41, 0x46), (0x61, 0x66)],
        _ => return None,
    };
    Some(r)
}
