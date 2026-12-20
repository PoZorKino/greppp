# Native regex engine comparison

The reference is the original single-threaded `engine::Regex::is_match` from Rust 1.0.1 (`56e3b2b`). We measured three C modes on the [same machine as the CLI comparison](parity.md). The one-line driver calls `rx_test` per line. The batch driver calls `rx_select` with the same pre-split input. The Rust driver and both single-worker C modes ran on core 1. The eight-worker C run used all eight CPUs and measures parallel throughput.

Speedup is Rust time divided by C time. The geometric mean gives each pattern and corpus combination equal weight. The total column divides summed Rust times by summed C times. The last column counts cases at least 10% faster than Rust.

| C mode | Corpus | Geometric mean | Total | Minimum | ≥1.10× |
| --- | --- | ---: | ---: | ---: | ---: |
| One line, 1 worker | mixed | 1.368× | 1.646× | 0.574× | 79/148 |
| One line, 1 worker | source | 1.209× | 1.222× | 0.728× | 89/148 |
| One line, 1 worker | both | 1.286× | 1.340× | 0.574× | 168/296 |
| Batch, 1 worker | mixed | 1.569× | 1.742× | 0.528× | 102/148 |
| Batch, 1 worker | source | 3.013× | 1.973× | 0.790× | 128/148 |
| Batch, 1 worker | both | 2.174× | 1.888× | 0.528× | 230/296 |
| Batch, 8 workers | mixed | 5.196× | 6.665× | 1.828× | 148/148 |
| Batch, 8 workers | source | 10.500× | 7.740× | 1.509× | 148/148 |
| Batch, 8 workers | both | 7.386× | 7.335× | 1.509× | 296/296 |

The parallel batch run cleared both targets on both corpora. With one worker, individual cases still missed the 1.10× floor. The [per-pattern results](engine-times.csv) include every round's median time in milliseconds and the speedups. The `mixed` corpus contains 12,000 generated lines. The `source` corpus contains the first 60,000 lines of the kernel sample.

Each of five rounds reran Rust and all C modes for every suite, alternating the driver order. Each timing is the median of 15 passes after one warm-up. The table uses the median of the five round medians for each pattern. Each pass collects matching line numbers. C checks them against ripgrep and rejects literal fallback. The comparison also checks hit counts against Rust. Timings exclude compilation, line splitting, process and worker startup, indexing, printing and capture extraction.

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
python3 "$suite/compare.py" "$work/rust-rx" "$work/mixed" "$work/source" \
    --core "$core" --workers 8 --rounds 5 --runs 15 --check batch \
    --output "$work/engine-times.csv"
```

Use `--check single` or `--check serial_batch` to enforce the same thresholds for a single-worker mode. A check writes the CSV and exits unsuccessfully if any corpus falls below 1.25× geometric mean or 1.10× minimum. Omit `--check` to report all results without enforcing a threshold.
