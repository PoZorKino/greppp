# Matcher benchmarks

See the [C and Rust comparison](parity.md) for paired CLI timings, index size, and reproduction steps.

See the [native matcher comparison](engine.md) for engine-only measurements against Rust 1.0.1. The harness requires every expression to compile in the C engine and fails if a pattern uses literal fallback.

Build the C harness and generate a UTF-8 corpus from the repository root.

```sh
make all target/release/matcher-bench
suite=tools/matcher-bench
python3 "$suite/mixed.py" > target/mixed.txt
target/release/matcher-bench target/mixed.txt "$suite/wide.txt" 5
GPP_THREADS=8 target/release/matcher-bench --batch target/mixed.txt "$suite/wide.txt" 5
python3 "$suite/cli.py" target/mixed.txt
python3 "$suite/stress.py"
```

The harness takes a text file, an optional pattern file and an odd number of timed passes (default 7). It compiles each pattern once, checks matching line numbers against ripgrep on a warm-up pass, then reports the median time to collect matching line numbers in memory. Run the other suites with `cases.txt` (default), `complex.txt` and `vm.txt`. Use `corpus.py` to sample source files from a local Git checkout.

By default the harness calls `rx_test` once per line. With `--batch` it passes the same pre-split lines to `rx_select`. Use `GPP_THREADS=1` to isolate the benefit of scanning across lines. Worker startup takes place during warm-up. The [paired engine benchmark](engine.md#reproduce-on-linux) runs both modes, repeats the Rust baseline for each suite in every round, and saves individual timings to CSV.

The CLI comparison checks output against GNU grep and ripgrep, then measures process time. The stress checks cover backtracking, captures and branch priority. The older Rust result files in this directory are historical.
