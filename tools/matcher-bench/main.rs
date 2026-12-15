#[allow(dead_code)]
mod engine {
    include!("../../src/engine/mod.rs");

    impl Regex {
        pub fn vm_min_bytes(&self) -> usize {
            assert!(self.ascii_run.is_none() && self.folded.is_none() && !self.exact_literal);
            assert!(self.edges.is_none() && self.literal.is_none() && self.dfa.is_none() && !self.prog.has_prefix());
            assert!(self.prog.runs.is_some());
            assert!(self.special.is_none());
            self.min_bytes
        }
    }
}

use engine::{Flags, Regex};
use grep_matcher::Matcher;
use std::time::{Duration, Instant};

const CASES: &[(&str, bool)] = &[
    ("kmem_cache_alloc_node", false),
    ("copy_from_user|copy_to_user", false),
    ("copy_from_user|copy_to_user|copy_from_iter|copy_to_iter", false),
    ("kmem_cache", true),
    ("struct", true),
    ("[0-9]{10}", false),
    (r"spin_lock_irqsave\(&.*->lock", false),
    ("struct [a-z_]+", false),
    ("[a-zA-Z_][a-zA-Z_0-9]*", false),
    (r"\bstruct\b", false),
    (r"^\s*#\s*include", false),
    ("[0-9]+", false),
    (r"\w+\(", false),
    (r"(?:int|long|void)\s+\w+", false),
    (r"^\s*$", false),
    ("[A-Z]{2,}_[A-Z]+", false),
];

const COMPLEX: &[(&str, bool)] = &[
    (r"\b(?:static\s+)?(?:inline\s+)?\w+\s+\w+\([^)]*\)\s*\{", false),
    (r#"^\s*#\s*include\s*[<"][^>"]+[>"]"#, false),
    (r"\b(?:TODO|FIXME|XXX|HACK)\b", false),
    (r"av_(?:malloc|free|log)\w*\(", false),
    (r"\b(?:std|base|absl)::(?:vector|optional|string|span)\b", false),
    (r"0x[0-9a-fA-F]{8,}", false),
    (r"\d+\.\d+\.\d+", false),
    (r"[A-Z][a-z]+[A-Z]\w*", false),
    (r"\p{L}{4,}", false),
    (r"(\w+)::(\w+)", false),
    (r"\b(?:if|while)\s*\([^)]*(?:==|!=|<=|>=)[^)]*\)", false),
    (r"(?:error|warning|failed|invalid)[^;]{0,48}(?:code|data|format)", true),
    (r"^\s*(?:const\s+)?(?:unsigned\s+)?(?:int|char|float|double)\s+\*?\w+\s*=", false),
    (r"\b[A-Z_]{3,}\s*\([^)]*,[^)]*\)", false),
    (r"//.*\b(?:bug|issue|fix|workaround)\b", true),
    (r"\b(?:return|throw)\s+[^;]{1,80};", false),
];

const VM: &[(&str, bool)] = &[
    (r"^\s*[A-Za-z_]\w{0,80}\s*[(=]", false),
    (r"^.{100,}$", false),
    (r"\B[A-Z][a-z]+[0-9]*\b", false),
    (r"(?:^|[,;])\s*(\w+)\s*[=:]", false),
    (r#"["'][^"'\r\n]{1,96}["']"#, false),
    (r"[0-9a-fA-F]{32,128}\b", false),
    (r"^\s*(?:[A-Z_][A-Z_0-9]{1,64}|[a-z_][a-z_0-9]{1,64})\s*[(]", false),
    (r"(?:^|\s)[+-]?\d+(?:[.]\d+)?(?:[eE][+-]?\d+)?(?:$|[,;\s])", false),
];

fn measure(lines: &[&[u8]], test: impl Fn(&[u8]) -> bool) -> (Duration, Vec<usize>) {
    let start = Instant::now();
    let hits = lines.iter().enumerate().filter_map(|(i, line)| test(line).then_some(i)).collect();
    (start.elapsed(), hits)
}

fn full(lines: &[&[u8]], mode: &str) {
    let vm = mode == "vm";
    let cases = if mode == "wide" {
        include_str!("wide.txt").lines().map(|p| (p, false)).collect()
    } else if vm { VM.to_vec() } else { [COMPLEX, CASES].concat() };
    use std::sync::atomic::{AtomicUsize, Ordering};
    let arg = |n, default| std::env::args().nth(n).map_or(default, |s| s.parse::<usize>().unwrap());
    let passes = arg(3, 3);
    let jobs = arg(4, 1);
    let ids: Vec<usize> = std::env::args().skip(5).map(|s| s.parse().unwrap()).collect();
    assert!(ids.iter().all(|&id| (1..=cases.len()).contains(&id)));
    assert!(passes % 2 == 1 && jobs > 0);
    println!("{} lines, median of {passes} runs (ms), workers={jobs}, up to 4096 warm-up lines", lines.len());
    println!("grep-regex\tgpp\tspeedup\thits\tid\tpattern");
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| loop {
                let id = next.fetch_add(1, Ordering::Relaxed);
                let Some(&(pattern, ci)) = cases.get(id) else { break };
                if !ids.is_empty() && !ids.contains(&(id + 1)) {
                    continue;
                }
                let g = grep_regex::RegexMatcherBuilder::new().case_insensitive(ci)
                    .multi_line(true).build(pattern).unwrap();
                let r = Regex::new(pattern, Flags { ci, ..Flags::default() }).unwrap();
                if mode == "wide" {
                    let mut compile = [0u128; 9];
                    for t in &mut compile {
                        let now = Instant::now();
                        let compiled = Regex::new(pattern, Flags::default()).unwrap();
                        *t = now.elapsed().as_nanos();
                        std::hint::black_box(compiled);
                    }
                    compile.sort_unstable();
                    eprintln!("{}\t{}", id + 1, compile[4]);
                }
                if vm {
                    let min = r.vm_min_bytes();
                    let calls = lines.iter().filter(|line| line.len() >= min).count();
                    eprintln!("id={} VM calls per pass={calls}", id + 1);
                }
                let mut times = [vec![Duration::ZERO; passes], vec![Duration::ZERO; passes]];
                let mut count = 0;
                const BLOCK: usize = 262144;
                for line in lines.iter().take(4096) {
                    std::hint::black_box((g.is_match(line).unwrap(), r.is_match(line)));
                }
                for (chunk, block) in lines.chunks(BLOCK).enumerate() {
                    for pass in 0..passes {
                        let mut hits = [Vec::new(), Vec::new()];
                        let first = (chunk + pass) % 2;
                        for i in [first, 1 - first] {
                            let (elapsed, ids) = if i == 0 {
                                measure(block, |line| g.is_match(line).unwrap())
                            } else {
                                measure(block, |line| r.is_match(line))
                            };
                            times[i][pass] += elapsed;
                            hits[i] = ids;
                        }
                        if hits[0] != hits[1] {
                            let i = (0..block.len()).find(|i| hits[0].binary_search(i).is_ok()
                                != hits[1].binary_search(i).is_ok()).unwrap();
                            panic!("{pattern} differs at line {}: {:?}", chunk * BLOCK + i + 1,
                                &block[i][..block[i].len().min(120)]);
                        }
                        if pass == 0 {
                            count += hits[0].len();
                        }
                    }
                }
                let [old, new] = times.map(|mut v| {
                    v.sort_unstable();
                    v[passes / 2].as_secs_f64() * 1000.0
                });
                let flag = if ci { "-i " } else { "" };
                println!("{old:.2}\t{new:.2}\t{:.3}x\t{count}\t{}\t{flag}{pattern}", old / new, id + 1);
            });
        }
    });
}

fn main() {
    let path = std::env::args_os().nth(1).expect("pass a text corpus path");
    let data = std::fs::read(path).expect("read corpus");
    let lines: Vec<_> = data.split_inclusive(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\n").unwrap_or(line)).collect();
    assert!(!lines.is_empty(), "empty corpus");
    if let Some(mode @ ("full" | "vm" | "wide")) = std::env::args().nth(2).as_deref() {
        return full(&lines, mode);
    }
    println!("{} bytes, {} lines, median of 7 runs (ms)", data.len(), lines.len());
    println!("grep-regex\tgpp\tspeedup\thits\tpattern");
    let cases = match std::env::args().nth(2).as_deref() {
        None => CASES,
        Some("complex") => COMPLEX,
        _ => panic!("expected complex, full, wide or vm after the path"),
    };
    for &(pattern, ci) in cases {
        let g = grep_regex::RegexMatcherBuilder::new().case_insensitive(ci)
            .multi_line(true).build(pattern).unwrap();
        let r = Regex::new(pattern, Flags { ci, ..Flags::default() }).unwrap();
        let mut times = [[Duration::ZERO; 7]; 2];
        let mut count = 0;
        for pass in 0..8 {
            let mut hits = [Vec::new(), Vec::new()];
            for i in [pass % 2, 1 - pass % 2] {
                let (elapsed, ids) = if i == 0 {
                    measure(&lines, |line| g.is_match(line).unwrap())
                } else {
                    measure(&lines, |line| r.is_match(line))
                };
                if pass > 0 {
                    times[i][pass - 1] = elapsed;
                }
                hits[i] = ids;
            }
            assert!(hits[0] == hits[1], "different matching lines for {pattern}");
            count = hits[0].len();
        }
        let [old, new] = times.map(|mut v| {
            v.sort_unstable();
            v[3].as_secs_f64() * 1000.0
        });
        let flag = if ci { "-i " } else { "" };
        println!("{old:.2}\t{new:.2}\t{:.2}x\t{count}\t{flag}{pattern}", old / new);
    }
}

#[test]
fn compare_generated_patterns() {
    let alphabet = ["a", "b", "c", " ", "_", "9", "ſ", "K", "é"];
    let mut inputs = vec![String::new()];
    for _ in 0..3 {
        inputs = inputs.iter().flat_map(|s| alphabet.iter().map(move |ch| format!("{s}{ch}"))).collect();
    }
    inputs.extend(["", "ababc", "ab", "sk", "é", "Kſ", "aabc", "c", "abbbbbcc"].map(String::from));
    for atom in ["a", "ab", "k", "s", "[a-z]", "[^bc]", r"\w", r"\s", ".", "(?:ab|c)", "(?:a?b)"] {
        for repeat in ["", "?", "*", "+", "{1,3}"] {
            for (before, after) in [("", ""), ("^", "$"), ("", "c"), ("ab", r"\b"), (r"\A", ""), ("", r"\z")] {
                let pattern = format!("{before}(?:{atom}){repeat}{after}");
                for ci in [false, true] {
                    let g = grep_regex::RegexMatcherBuilder::new().case_insensitive(ci)
                        .multi_line(true).build(&pattern).unwrap();
                    let r = Regex::new(&pattern, Flags { ci, ..Flags::default() }).unwrap();
                    for s in &inputs {
                        let want = g.is_match(s.as_bytes()).unwrap();
                        assert_eq!(r.is_match(s.as_bytes()), want, "{pattern} ci={ci} on {s:?}");
                        assert_eq!(r.find_at(s.as_bytes(), 0).is_some(), want, "{pattern} ci={ci} on {s:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn complex_matches_agree() {
    let mut inputs = vec![
        "static inline int f(void) {", "inline int a(b) {", "#include <stdio.h>",
        "av_freep(&p);", "foo_ foo xfoo éfoo fooé", "foo", "FOO", "foo\nbar",
        "TODO TODO_ éTODO TODOé", "// workaround", "// BUG 1024", "Ÿçøλ",
        "base::span<T>", "std::vector", "absl::optional", "av::φ", "π::σ",
        "0xABC12345", "1.0.42", "١.٢.٣", "3.4", "CamelCase", "if (x != y)",
        "ERROR: Invalid format", "error; code", "ERROR 1 CODE", "warning: data",
        "const unsigned int a = 1;", "FFMAX(a, b)", "return value;", "throw x;",
        "1.2", "x@y", "x\x60y", "Foo", "fooé", "", "π", "π1", "λfooλ",
    ].into_iter().map(String::from).collect::<Vec<_>>();
    for n in 0..=82 {
        for tail in ["STRUCT", "ſtruct", "KMEM_CACHE", "éCamelCase", "éA", "X_Y", "AB_C"] {
            inputs.push(format!("{}{tail}", "x".repeat(n)));
        }
        inputs.push(format!("{}TODO", " ".repeat(n)));
        inputs.push(format!("return {};", "x".repeat(n)));
        inputs.push(format!("error{}DATA", "λ".repeat(n)));
        inputs.push(format!("{}invalid format", "x".repeat(n)));
    }
    let extra = [
        (r"\bfoo\b", false), (r"\b\d+\b", false), (r"foo\b$", false),
        (r"\b\bfoo\b\b", false), (r"\bfoo|ab\b", false),
        (r"\b(?:x@y|abc|def)\b", false), (r"(?:a\.b|c)\.d", false),
        (r"(?:ab\.){2,4}", false), (r"\b", false), (r"^\b$", false),
    ];
    for &(pattern, ci) in COMPLEX.iter().chain(CASES).chain(&extra) {
        let g = grep_regex::RegexMatcherBuilder::new().case_insensitive(ci)
            .multi_line(true).build(pattern).unwrap();
        let r = Regex::new(pattern, Flags { ci, ..Flags::default() }).unwrap();
        for line in &inputs {
            let bytes = line.as_bytes();
            let want = g.is_match(bytes).unwrap();
            assert_eq!(r.is_match(bytes), want, "{pattern} on {line:?}");
            assert_eq!(r.find_at(bytes, 0).is_some(), want, "{pattern} on {line:?}");
        }
    }
}

#[test]
fn vm_matches_agree() {
    let mut inputs = vec![
        b"a=1, bb: 23".to_vec(), b"abc\n foo=".to_vec(), b" x=-1.2e+3 ".to_vec(),
        b"\xffaBc \xfe".to_vec(), b"\xff".repeat(100), b" \t-12.4E+02;".to_vec(),
        "éAa, π=1".as_bytes().to_vec(), "é".repeat(100).into_bytes(),
        " λ\u{2003}٣.٤ ".as_bytes().to_vec(), "é\nABC(".as_bytes().to_vec(),
    ];
    for n in 0..=132 {
        for (left, unit, right) in [
            ("", "a", " "), ("x", "A", "Bc9"), (" ", "A", "("), ("", "a", "="),
            ("'", "x", "\""), ("", "f", "g"), ("", "x", " +1.25e-2,"),
            ("", " ", "1.0"), ("", "x", ", name:"), ("", "x", "aBc"),
        ] {
            inputs.push(format!("{left}{}{right}", unit.repeat(n)).into_bytes());
        }
    }
    for &(pattern, ci) in VM {
        let g = grep_regex::RegexMatcherBuilder::new().case_insensitive(ci)
            .multi_line(true).build(pattern).unwrap();
        let r = Regex::new(pattern, Flags { ci, ..Flags::default() }).unwrap();
        r.vm_min_bytes();
        for line in &inputs {
            let want = g.is_match(line).unwrap();
            assert_eq!(r.is_match(line), want, "{pattern} on {line:?}");
            assert_eq!(r.find_at(line, 0).is_some(), want, "{pattern} on {line:?}");
        }
    }
}

#[test]
fn boolean_search_boundaries() {
    for (pattern, samples) in [
        (r"(?i)i", ["ı", "İ", "i", "I", "ſ"]),
        (r"(?i)straße|über", ["Straẞe", "ÜBER", "ſtraße", "Über", "Strasse"]),
        (r"(?i)service", ["servıce", "ſervıce", "ſErViCe", "ſervİce", "śervice"]),
        (r"\b(?:an?|abc|x|ab)\b", ["a", "x", "abπ", "abc", "an"]),
        (r"\babc(?:d|_)?[:=]\w+", ["abc=x", "zabc:π", "abc_=1", "abcd:", "abcd=π"]),
        (r"(?:\w+\s+){2,5}\w+", ["a b c", "π α 1", "a  b,c", "a b 𐐀", "1 2"]),
        (r"(?:^|\s)\S{4,8}(?:$|\s)", [" éééé ", " 🐈🐈🐈 ", " 猫犬πk\u{2003}", " abcdefghj ", " abc "]),
        (r"(?i)service", ["ſervice", "Service", "ſſervice", "ſervic", "Kervice"]),
        (r"(?i)ticket", ["ticKet", "ticKET", "Ket", "ticſet", "ſticKet"]),
        (r"(?i)ks", ["Kſ", "kſ", "KS", "ſK", "K"]),
        (r"(?:^|\s)\w+=[^ ]+", ["foo=x", " α=1", "€abc=x", " a=", "\u{2003}π=é"]),
        (r#""(\w+)":\s*\["#, [r#""a": ["#, r#""π":["#, r#""": ["#, "a: [", ":[\""]),
        (r":\s*(?:true|false|null)\b", [":true", ":\u{2003}null", "true", ":falseπ", ": false"]),
        (r"\p{L}*\p{N}+\p{L}+", ["12a", "١π", "1!", "a2", "²É"]),
        (r"\d(?:[\s.-]?\d){2,5}", ["١.٢-٣", "2.2", "12 3", "1  23", "12.0"]),
        (r"(?:^|\s)\S{2,4}(?:\s|$)", ["hello", " éé ", " αa ", "12345", "a "]),
        (r"(?:^|\W)(\w+)(?:$|\W)", ["!a!", "π!", "!!!", "_", "1π"]),
        (r"abc|qrs|ABC|def|XYZ|xyz|pqr|stu", ["QRS", "ABC", "stu", "pqr", "abc"]),
        (r"aaa[0-9]{2,}", ["aaaa13", "aaa2", "aaa03", "aab13", "aaaaa2"]),
        (r"xy\s*=[a-z]+", ["xy =q", "xy=3", "xy=q", "xy=é", "xy\u{2003}=k"]),
        (r"\b[0-9]+(?:\.\d+)?(?:ms|us|s)\b", ["3ms", "2.٣s", "1us", "as", "5s"]),
        (r"π(?:ts|s)", ["πs", "πts", "s", "ςs", "πtt"]),
        (r"[a-z]?(?:ts|s)", ["s", "ts", "as", "x", "ats"]),
        (r"ab|cd|ef", ["ab", "ae", "cd", "ef", "ea"]),
        (r"abc|def|ghi", ["abc", "dec", "ghi", "def", "g"]),
        (r"abcd|efgh|ijkl", ["abcd", "afgd", "efgh", "ijkl", "abc"]),
        (r"(?i)skip|kelvin|über", ["ſkip", "Kelvin", "Über", "Üx", "sKip"]),
        (r"(?i)\b(?:yes|no|why)\b", ["YES", "NO!", "whyπ", "WHY", "yEsX"]),
        (r"[a-z]{2,3}@x", ["a@x bc@x", "abc@x", "z@x", "abcd@x", "é@x"]),
        (r"\w+\s*[—–-]\s*\w+", ["é — α", "3–a", "a-!", "-a", "π\u{2003}-1"]),
        (r"(?:\d+|[[:alpha:]]+){2,}[.:]", ["2.", "٢a:", "ab.", "a_:", "١٢."]),
        (r"[\x{400}-\x{4ff}]{2,4}", ["Яя", "я1я", "ππ", "яяя", "я"]),
        (r"[0-3A-C]{3}", ["0A2", "33", "C3C", "00a", "A0B"]),
        (r"\{[^{}]{1,3}\}", ["{🙂πé}", "{ππππ}", "{a{b}", "{}", "{abc}"]),
        (r"^[^,]*,[^,]{2,3},", ["a,bc,", ",ππ,", ",a,", ",abcd,", ",🙂🙂,"]),
        (r"[}\]]\s*$", ["}  ", "]\u{2003}", "} q", "}\nx", "}]"]),
    ] {
        let r = Regex::new(pattern, Flags::default()).unwrap();
        let g = grep_regex::RegexMatcherBuilder::new().multi_line(true).build(pattern).unwrap();
        for n in 0..=67 {
            for sample in samples {
                for s in [format!("{}{sample}", "!".repeat(n)),
                          format!("{}{sample}{}", "!".repeat(n), "!".repeat(68-n))] {
                    let h = s.as_bytes();
                    let expected = g.is_match(h).unwrap();
                    assert_eq!(r.is_match(h), expected, "{pattern} {s:?}");
                    assert_eq!(r.find_at(h, 0).is_some(), expected, "{pattern} {s:?}");
                }
            }
        }
    }
}

#[test]
fn invalid_utf8_and_dense_candidates() {
    for pattern in [r"\p{L}*\p{N}+\p{L}+", r"\d(?:[\s.-]?\d){2,5}", r"(?:^|\s)\w+=[^ ]+",
                    r"(?i)service", r":\s*(?:true|false|null)\b", r"abcd|efgh", r"\w+\s*[-–]\w+", r"\{[^{}]{1,4}\}",
                    r"\b\p{L}+\b", r"[\x{400}-\x{4ff}]+", r"(?i)skip|king"] {
        let r = Regex::new(pattern, Flags::default()).unwrap();
        for tail in [b"abcd".as_slice(), b"abce", b"{\xff}", b"{\xe2\x80}", b"a-\xff",
                     "я".as_bytes(), b"\xd1", b"\xd1\x80", b"\xd1\xff", b"\xf0\x9f\x99",
                     "ſkip".as_bytes(), b"\xffabc", b"\xffa-b"] {
            for prefix in [vec![], b"axxd".repeat(200), b"!".repeat(65)] {
                let mut h = prefix;
                h.extend_from_slice(tail);
                assert_eq!(r.is_match(&h), r.find_at(&h, 0).is_some(), "{pattern} {tail:?}");
            }
        }
    }
}

#[test]
fn line_mode_classes_follow_the_program() {
    for pattern in [r"\w+\s*[-–]\w+", r"(?:\s+|\d+){2,}[.:]"] {
        for multiline in [true, false] {
            let r = Regex::new(pattern, Flags { multiline, ..Flags::default() }).unwrap();
            for h in [b"ab\n-c".as_slice(), b"1\n.", b"\n2:", b"ab -c", b"1 :"] {
                assert_eq!(r.is_match(h), r.find_at(h, 0).is_some(), "{pattern} {multiline} {h:?}");
            }
        }
    }
}
