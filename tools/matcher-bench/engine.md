# Native regex engine comparison

The reference is the original `engine::Regex::is_match` from Rust 1.0.1 (`56e3b2b`). The candidate is the C engine's `rx_test`. Both ran on core 1 of the same Core Ultra 7 258V using the [CLI comparison](parity.md) toolchains. These timings cover line selection. They exclude compilation, line splitting, process startup, indexing, printing and capture extraction.

Each cell sums the median milliseconds for each pattern over 11 timed passes after one warm-up. Each pass collects matching line numbers. The C harness checks its warm-up line numbers against ripgrep and rejects literal fallback. All 148 hit counts also agreed with the Rust engine on each corpus.

| Suite | Patterns | Mixed Rust | Mixed C | Kernel Rust | Kernel C |
| --- | ---: | ---: | ---: | ---: | ---: |
| cases | 16 | 3.020 | 2.358 | 13.253 | 13.184 |
| complex | 16 | 3.503 | 2.953 | 13.125 | 12.828 |
| vm | 8 | 5.827 | 3.438 | 9.279 | 7.643 |
| wide | 108 | 59.759 | 48.828 | 104.087 | 102.894 |
| Total | 148 | 72.110 | 57.577 | 139.744 | 136.549 |

C took 20.2% less time on the 12,000 mixed lines and 2.3% less on the first 60,000 lines of the kernel corpus. The smaller difference is sensitive to system load. Weighting patterns equally, the geometric mean C/Rust ratios were 0.929 and 0.945. C was faster on 73 mixed patterns and 92 kernel patterns. Individual expressions can still be slower. For example, `(?i)timeout|denied|refused|failed` took about 2.37 ms in C and 0.98 ms in Rust on kernel source.

## Reproduce on Linux

Run the setup in [the CLI comparison](parity.md#reproduce) first. Keep the same shell and `work` directory. The standalone driver below uses the old release's engine and locked `memchr` dependency directly. It does not require the external matcher crates from the old benchmark suite. Choose an available CPU with `core`.

```bash
set -eu
core=1
suite=tools/matcher-bench
make target/release/matcher-bench
python3 "$suite/mixed.py" > "$work/mixed"
head -n 60000 "$work/corpus" > "$work/source"
cat > "$work/src/binbench.rs" <<'RS'
#![allow(dead_code)]
mod engine;
use std::{env, fs, hint::black_box, time::Instant};
fn main() {
    let a: Vec<_> = env::args().collect();
    let data = fs::read(&a[1]).unwrap();
    let lines: Vec<_> = data
        .split_inclusive(|b| *b == 10)
        .map(|s| s.strip_suffix(b"\n").unwrap_or(s))
        .collect();
    for p in fs::read_to_string(&a[2]).unwrap().lines() {
        if p.is_empty() {
            continue;
        }
        let re = engine::Regex::new(p, Default::default()).unwrap();
        let mut times = vec![];
        let mut count = 0;
        for i in 0..=a[3].parse::<usize>().unwrap() {
            let start = Instant::now();
            let v: Vec<_> = lines
                .iter()
                .enumerate()
                .filter_map(|(i, l)| re.is_match(l).then_some(i + 1))
                .collect();
            let t = start.elapsed().as_secs_f64() * 1000.;
            if i != 0 {
                times.push(t)
            }
            count = black_box(v).len();
        }
        times.sort_by(f64::total_cmp);
        println!("{}\t{}\t{:.4}", p, count, times[times.len() / 2]);
    }
}
RS
rustc --edition 2021 -Copt-level=3 -Clto=fat -Ccodegen-units=1 -Cpanic=abort \
    "$work/src/binbench.rs" -o "$work/rust-rx" \
    --extern memchr="$(find "$work/target/release/deps" -name 'libmemchr*.rlib' -print -quit)"
for data in source mixed; do
    for patterns in "$suite"/*.txt; do
        base="$work/$data-$(basename "$patterns")"
        taskset -c "$core" "$work/rust-rx" "$work/$data" "$patterns" 11 > "$base.rust"
        taskset -c "$core" target/release/matcher-bench "$work/$data" "$patterns" 11 > "$base.c"
        diff <(cut -f1,2 "$base.rust") <(tail -n +2 "$base.c" | cut -f1,2)
        for result in "$base.rust" "$base.c"; do
            awk -F '\t' '{sum += $3} END {print FILENAME, sum}' "$result"
        done
    done
done
```
