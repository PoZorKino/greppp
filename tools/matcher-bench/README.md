# greppp benchmarks

the january 1, 2027 rerun compares **greppp 1.3.0 and 1.2.0** installed from crates.io with `cargo install --locked`. the [raw matcher](race-results.md) uses the engine from [v1.3.0](https://github.com/PoZorKino/greppp/tree/v1.3.0). we ran one suite at a time on a ryzen 7 pro 4750g with x86-64 linux, rustc 1.101.0 and ripgrep 16.0.0. file reads used a warm filesystem cache, the daemon was off and temporary output went to tmpfs.

[plain search](#plain-searches-since-120) · [file lists](#listing-files) · [indexing and log searches](#compare-two-builds-on-linux) · [indexed search](#indexed-and-plain-searches) · [large files](large-results.md) · [previous measurements](https://github.com/PoZorKino/greppp/tree/v1.3.0/tools/matcher-bench)

## plain searches since 1.2.0

1.3.0 had a lower elapsed median in 7 of 7 searches against 1.2.0 and 7 of 7 against ripgrep 16.0.0. the median reduction from 1.2.0 was 25.4% in elapsed time and 22.0% in cpu time. [timings and line counts](plain-results.tsv)

| tree | pattern | gpp 1.2.0 | gpp 1.3.0 | rg | time saved vs 1.2.0 |
|---|---|---:|---:|---:|---:|
| linux | `kmem_cache_alloc_node` | 173.53 ms | 132.21 ms | 141.67 ms | 23.8% |
| linux | `-w EXPORT_SYMBOL_GPL` | 231.81 ms | 141.92 ms | 180.25 ms | 38.8% |
| linux | `spin_lock_irqsave\(&.*->lock` | 194.87 ms | 136.48 ms | 152.33 ms | 30.0% |
| linux | `-i drm_atomic_helper_commit` | 187.73 ms | 149.73 ms | 162.01 ms | 20.2% |
| linux | `copy_from_user\|copy_to_user` | 186.99 ms | 139.42 ms | 196.28 ms | 25.4% |
| linux | `[0-9]{17}` | 200.97 ms | 171.65 ms | 427.72 ms | 14.6% |
| chromium | `RenderFrameHostImpl::GetProcess` | 836.42 ms | 620.70 ms | 692.04 ms | 25.8% |

the `before` columns use 1.2.0 and the `gpp` columns use 1.3.0. the [runner](plain.py) uses the [same checkouts](#indexed-and-plain-searches) and compares numbered output after sorting on every pass. the three tools rotate through each position three times. each measurement is the median of nine runs after one warm-up. 1.3.0 uses `--no-index`. the runner sets the checkout as `HOME` to suppress automatic indexing by 1.2.0. it fails if a cache appears.

~~~sh
taskset -c 0-5 python3 -B tools/matcher-bench/plain.py --before /path/to/gpp-1.2.0 \
    --gpp /path/to/gpp-1.3.0 --runs 9 --linux "$HOME/bench/linux" --chromium "$HOME/bench/chromium" > target/plain.tsv
~~~

## listing files

with the default thread settings, `--files` lists the current directory without a path prefix. these [seven-run medians](files-default.tsv) use no index. the warm-up compared sorted output byte for byte. a separate launcher measured peak resident memory with `wait4`.

| tree | gpp 1.2.0 | gpp 1.3.0 | rg | peak 1.2.0 | peak 1.3.0 |
|---|---:|---:|---:|---:|---:|
| linux | 62.69 ms | 27.34 ms | 41.71 ms | 20.88 MiB | 12.77 MiB |
| chromium | 358.67 ms | 149.33 ms | 251.56 ms | 92.20 MiB | 21.26 MiB |

the second test uses `--files .` with the explicit `./` prefix and six workers. the [runner](files.py) rotates all five commands, checks the same sorted paths on every pass and reports the median of ten runs after one warm-up. both versions read the same 1.3.0 index for the indexed runs. both plain runs start with an empty cache. [all timings](files-results.tsv)

| tree | files | 1.2.0 plain | 1.3.0 plain | rg | 1.2.0 indexed | 1.3.0 indexed |
|---|---:|---:|---:|---:|---:|---:|
| linux | 97,291 | 93.64 ms | 36.66 ms | 47.12 ms | 42.96 ms | 7.10 ms |
| chromium | 523,000 | 553.45 ms | 207.59 ms | 281.91 ms | 250.60 ms | 39.57 ms |

~~~sh
taskset -c 0-5 python3 tools/matcher-bench/files.py --before /path/to/gpp-1.2.0 \
    --gpp /path/to/gpp-1.3.0 --linux "$HOME/bench/linux" --chromium "$HOME/bench/chromium" > target/files.tsv
~~~

omit `--before` to compare just the current build and ripgrep. use `--implicit` to test `--files` without the final `.`.

## Raw matcher comparison

See [the combined 228-case run](race-results.md) for the latest full, VM and mixed measurements and [per-pattern timings](race-results.tsv).

## Reproduce all 228 comparisons

From the repository root, generate the four inputs once and keep them for subsequent runs. The repository files use about 5 GiB of disk space combined. Compare the hashes with [full repository inputs](full-results.md) and [mixed input](wide-results.md).

~~~sh
set -e
suite=tools/matcher-bench
corpora=target/matcher-corpora
mkdir -p "$corpora"
for repo in FFmpeg linux chromium; do
    python3 "$suite/corpus.py" --all-text "$HOME/bench/$repo" > "$corpora/$repo"
done
python3 "$suite/mixed.py" > "$corpora/mixed"
sha256sum "$corpora/FFmpeg" "$corpora/linux" "$corpora/chromium" "$corpora/mixed"
cargo build --release --locked --manifest-path "$suite/Cargo.toml"
taskset -c 0-5 python3 "$suite/race.py" --bench "$suite/target/release/matcher-bench" \
    --corpora "$corpora" --output target/race.tsv
~~~

The runner executes full and VM suites with three passes and six concurrent patterns per repository, then the mixed suite with five passes and one worker. It verifies all IDs and patterns against `race-results.tsv` and sorts the rows by corpus, suite and numeric ID. It reports every speedup at or below 1.000×, counting only ratios above 1.000× as wins. The matcher writes VM call counts and mixed compilation timings to standard error.

## Individual measurements

For single-worker and multithreaded counts (`-c`) and single-worker numbered output (`-n`) on a 774 MiB Linux source file, see [large-file results and reproduction](large-results.md). The [latest run](single-results.tsv) compares 1.2.0, 1.3.0 and ripgrep on Chromium and Linux.

Run this from the repository root with a path to a text file.

~~~sh
cargo run --release --locked --manifest-path tools/matcher-bench/Cargo.toml -- /path/to/corpus
~~~

The benchmark builds both matchers once per pattern, loads the file into memory and calls each matcher’s `is_match` on every line. The timer includes collecting matching line numbers. Each pass verifies the same lines matched. The two engines alternate order, with one warm-up and seven timed passes. Speedup is the median time for grep-regex divided by the median time for gpp. Values above 1 favor gpp.

To generate a second corpus from a Linux kernel checkout on Linux, use the following commands.

~~~sh
corpus=$(mktemp)
find "$HOME/bench/linux/mm" "$HOME/bench/linux/kernel" -type f -name '*.c' -print0 |
  LC_ALL=C sort -z | xargs -0 cat > "$corpus"
cargo run --release --locked --manifest-path tools/matcher-bench/Cargo.toml -- "$corpus"
~~~

This crate has its own dependencies and lockfile so the gpp binary stays independent of grep-regex.

Run the generated correctness checks with `cargo test --locked --manifest-path tools/matcher-bench/Cargo.toml`. They compare both gpp's boolean and span searches against grep-regex on 660 pattern and flag combinations.

## Complex patterns on Chromium and FFmpeg

The complex suite runs 16 expressions with word boundaries, grouped alternatives, bounded gaps, Unicode classes, anchors and repetitions. Use the optional `complex` argument after the corpus path.

~~~sh
for repo in chromium FFmpeg; do
    corpus=$(mktemp)
    python3 tools/matcher-bench/corpus.py "$HOME/bench/$repo" > "$corpus"
    cargo run --release --locked --manifest-path tools/matcher-bench/Cargo.toml -- "$corpus" complex
done
~~~

The sampler sorts tracked C and C++ source and header paths by SHA-256 of the relative path. It reads whole files in that order until reaching 32 MiB, skipping symlinks, empty files and files containing NUL. It adds a final newline where needed. Set `--mib 0` to include all eligible files, or specify a different target size. The benchmark loads the complete sample into memory.

See [the recorded results](results.md) for timings, hit counts and sample hashes.

## Full repositories

Use `--all-text` to include tracked files of all extensions in Git index order with no byte or line limit. This reads the working tree and skips symlinks, submodules, empty files and files with a NUL anywhere. The only byte change is an LF added where a file lacks a final LF. Lines retain any CR or invalid UTF-8. Submodule contents and untracked files are outside the corpus.

~~~sh
set -e
cargo build --release --locked --manifest-path tools/matcher-bench/Cargo.toml
bench=tools/matcher-bench/target/release/matcher-bench
corpus=$(mktemp)
trap 'rm -f "$corpus"' EXIT
for repo in FFmpeg linux chromium; do
    git -C "$HOME/bench/$repo" rev-parse HEAD
    python3 tools/matcher-bench/corpus.py --all-text "$HOME/bench/$repo" > "$corpus"
    sha256sum "$corpus"
    "$bench" "$corpus" full 3 6
done
~~~

The arguments after `full` are an odd number of timed passes (default 3), the number of concurrent patterns (default 1), then optional pattern IDs. IDs 1–16 are the complex suite and 17–32 are the original suite. For example, `full 5 1 21` isolates case-insensitive `struct` on one worker. The full mode keeps the corpus and a slice per line in RAM. Allow roughly 5 GiB for Chromium plus space for the corpus file.

Each worker compiles both matchers once per pattern and warms them on the first 4,096 lines. For each block of 262,144 lines it runs both matchers on a single thread, alternating which goes first by block and pass. The timer covers boolean matching and collecting matching line indices. Every pair must return identical indices. The reported median for each engine uses the sum of its block times for each pass. Running multiple patterns concurrently can affect wall times through scheduling and memory bandwidth.

See [the full results](full-results.md) for timings, hit counts, revisions and corpus hashes.

## VM fallback suite

Use the [full repository procedure](#full-repositories) with `"$bench" "$corpus" vm 3 6` in the loop. IDs 1–8 select the [VM patterns](vm-results.md). The same optional pass count, worker count and list of IDs apply.

The benchmark asserts that these patterns compile without a DFA, exact or folded literal, ASCII range shortcut, prefix finder or required-literal filter. It uses normal `Regex::is_match` dispatch and checks that the compact boolean VM program is present. The VM call counts on stderr are calculated outside the timer by counting lines that pass the only remaining gate, the minimum byte length. The counts include any rejections inside the VM. Only the boolean search is timed, including collecting matching line numbers. The tests also compare span existence against grep-regex.

## Mixed workloads and stress checks

Run from the repository root on Linux. The 108 expressions in [wide.txt](wide.txt) were frozen before tuning on this suite. The corpus is generated locally from synthetic JSON, HTTP logs and multilingual sentences. Use Python 3 with UTF-8 output. The CLI comparison requires ripgrep and GNU grep.

~~~sh
set -e
cargo build --locked --release
cargo build --locked --release --manifest-path tools/matcher-bench/Cargo.toml
suite=tools/matcher-bench
python3 "$suite/mixed.py" > target/mixed.txt
"$suite/target/release/matcher-bench" target/mixed.txt wide 5 1 > target/wide.tsv 2> target/compile.tsv
python3 "$suite/cli.py" target/mixed.txt
python3 "$suite/stress.py"
~~~

The wide mode uses the full mode's line comparison and optional IDs. Standard error contains each pattern ID and the median of nine warm gpp compilation times in nanoseconds. This excludes destruction and deferred DFA state construction. Matching includes deferred work after the 4,096-line warm-up. The CLI script checks byte-for-byte output first, then rotates tool order and reports median milliseconds across nine processes per tool in gpp, rg, grep order. The timed commands write to a real temporary file because a null device may allow early exit. The stress script enforces a ten-second per-case timeout and checks exact stdout and exit status.

See [mixed benchmark results](wide-results.md) for remaining losses, compile times and memory measurements.

## One-worker CLI comparison

See [recorded timings](single-results.tsv) for 1.3.0 against 1.2.0 and ripgrep 16.0.0. Save the earlier release binary as `target/gpp-before` before rebuilding. Generate the full Chromium text corpus and the 774 MiB Linux sample with the same generators used in the [large-file benchmarks](large-results.md).

~~~sh
cargo build --release --locked
suite=tools/matcher-bench
python3 "$suite/corpus.py" "$HOME/bench/chromium" --all-text > target/chromium.txt
PYTHONPATH="$suite" python3 -c 'from pathlib import Path; from large import corpus; corpus(Path.home() / "bench/linux", Path("target/kernel.txt"))'
taskset -c 4 python3 "$suite/single.py" --chromium target/chromium.txt --linux target/kernel.txt \
    --before target/gpp-before --gpp target/release/gpp --runs 3 > target/single.tsv
~~~

Each pattern runs with both `-c` and `-n`. One warm-up compares stdout byte for byte and checks exit statuses. Timed runs rotate program order and write to regular temporary files. The TSV reports median wall and child CPU time in milliseconds. Both gpp builds use one worker with the daemon disabled. Cache state and the filesystem used for input and temporary output can affect the measurements.

## compare two builds on linux

run from the repository root with a separate copy of the earlier binary. use a tree that stays still during the run.

~~~sh
taskset -c 1-3 python3 tools/matcher-bench/workloads.py --before /path/to/gpp-1.2.0 --gpp /path/to/gpp-1.3.0 --tree "$HOME/bench/linux" --workers 3 --runs 3
~~~

the [1.3.0 results](workloads-1.3.0.tsv) use each version’s default cache format. add `--compact` if both builds support bitmap indexes. each binary gets its own temporary index. the script uses a warm-up to check output and exit status, then alternates the running order. it reports median elapsed time, child CPU time and peak resident memory. the log search and replacement preview use a generated 19.8 MB file. the source tree is read-only throughout.

the before columns use 1.2.0 and the after columns use 1.3.0. the three-worker run used cpus 1–3. the rss columns include the process footprint inherited from the python runner, which can hide differences for small processes.

| linux, three workers | 1.2.0 | 1.3.0 |
|---|---:|---:|
| full index, 97,286 files | 2.17 s | 2.14 s |
| refresh with no edits | 55.72 ms | 53.98 ms |
| `-c 'kmem_cache_alloc_node'` | 5.96 ms | 6.27 ms |
| `-c 'km(?:em)?_cache'` | 12.19 ms | 14.08 ms |
| `-c '0x[0-9a-fA-F]{8}'` | 180.52 ms | 179.75 ms |
| `-c 'id[a-z]+'` | 206.52 ms | 205.80 ms |
| `--files` with an index | 8.23 ms | 6.64 ms |
| `find -n 5` | 2.98 ms | 2.85 ms |
| `du -b` | 2.36 ms | 2.33 ms |

| generated log | 1.2.0 | 1.3.0 |
|---|---:|---:|
| `-Uc '[0-9]{10}'` | 5.31 ms | 5.44 ms |
| `-Uc '\d+'` | 5.18 ms | 6.04 ms |
| `-Uc '\s+'` | 4.95 ms | 5.45 ms |
| `-Uc 'event'` | 5.92 ms | 6.17 ms |
| `-Uc 'abc[0-9]{2}'` | 11.40 ms | 11.45 ms |
| `-Uc '(?s)event.*RECORDED'` | 5.14 ms | 5.53 ms |
| replace preview | 11.41 ms | 10.62 ms |

### cache sizes

we ran `gpp index --full .` and `gpp find --fresh -c` with three workers and an empty `GPP_INDEX_DIR` per version on the linux checkout. both indexed 97,286 files and recorded 103,783 names. these [file sizes](cache-sizes-1.3.0.tsv) include metadata. segment sizes can vary slightly between builds.

| version | content | names | total |
|---|---:|---:|---:|
| 1.2.0 | 86.32 MiB | 2.34 MiB | 88.65 MiB |
| 1.3.0 | 86.31 MiB | 2.34 MiB | 88.65 MiB |

## indexed and plain searches

run from the repository root with clean checkouts of [linux](https://github.com/torvalds/linux/tree/0c2bc7e77f8a46125d6da37a048612fe7dd4be24) and [chromium](https://github.com/chromium/chromium/tree/437456114573263c989fa4ca004f6849a62d40df).

~~~sh
cargo build --release --locked
taskset -c 0-5 python3 tools/matcher-bench/indexed.py --gpp /path/to/gpp-1.3.0 --linux "$HOME/bench/linux" \
    --chromium "$HOME/bench/chromium" > target/indexed.tsv 2> target/build.tsv
~~~

the january 1, 2027 rerun used gpp 1.3.0, ripgrep 16.0.0 and GNU grep 3.12-modified on a ryzen 7 pro 4750g. gpp and ripgrep used six workers. grep ran only on linux. the daemon was off. the filesystem cache stayed warm. the [build timings](build-1.3.0.tsv) cover a full content index and a refresh with no changes. sizes include index metadata. each operation ran once to warm up and three more times for the median.

the [search timings](indexed-1.3.0.tsv) include startup and reading numbered output through a pipe. the order rotates. the script compares sorted output lines on every pass. both gpp commands use the same binary and arguments. the plain scan uses a separate empty cache. the runner sets `HOME` to the checkout for its child processes so gpp skips automatic indexing during the plain scan.
