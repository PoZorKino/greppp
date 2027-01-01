# greppp benchmarks

see the [1.2.0 indexed and plain searches](indexed-1.2.0.tsv), [index build and refresh times](build-1.2.0.tsv), [1.1.0 vs 1.2.0 workloads](workloads-1.2.0.tsv) and [single-file results](large-results.md). [run the indexed search comparison](#indexed-and-plain-searches) on linux.

## plain searches since 1.2.0

a development build of 1.3.0 took 19–39% less time than 1.2.0. the median reduction across queries was 24.8% for elapsed time and 22.3% for cpu time. compared with the previous local build, the median reductions were 7.9% and 2.0%. gpp had a lower elapsed median than ripgrep 16.0.0 on 7 of 7 queries. one query, `[0-9]{17}`, took 2.1% longer than the previous local build. small differences can change between runs. [timings and line counts](plain-results.tsv)

| tree | pattern | 1.2.0 | previous build | current build | rg |
|---|---|---:|---:|---:|---:|
| linux | `kmem_cache_alloc_node` | 176.78 ms | 146.28 ms | 134.74 ms | 140.84 ms |
| linux | `-w EXPORT_SYMBOL_GPL` | 227.45 ms | 159.90 ms | 138.91 ms | 152.98 ms |
| linux | `spin_lock_irqsave\(&.*->lock` | 183.25 ms | 162.60 ms | 137.81 ms | 147.28 ms |
| linux | `-i drm_atomic_helper_commit` | 187.26 ms | 152.63 ms | 150.01 ms | 161.72 ms |
| linux | `copy_from_user\|copy_to_user` | 192.25 ms | 198.86 ms | 141.66 ms | 197.58 ms |
| linux | `[0-9]{17}` | 206.59 ms | 163.83 ms | 167.31 ms | 432.18 ms |
| chromium | `RenderFrameHostImpl::GetProcess` | 889.53 ms | 640.98 ms | 632.87 ms | 706.99 ms |

the [runner](plain.py) uses the same [checkouts and queries](#indexed-and-plain-searches) as the release benchmark. the january 1, 2027 run used six workers on a ryzen 7 pro 4750g with a warm filesystem cache. each row reports the median of eight timed runs after one warm-up. the four programs rotate through each position twice. the runner checks sorted output on every pass and fails if an index appears.

the previous build already reused small file buffers and supported `--no-index`. the current build uses shorter paths where possible, batches piped output and checks large files for required literals before mapping them. both local builds use `--no-index`. the runner sets the checkout as `HOME` for all tools to suppress automatic indexing by 1.2.0. omit `--previous` to run with just the released binary, the current build and ripgrep.

~~~sh
cargo build --release --locked
taskset -c 0-5 python3 -B tools/matcher-bench/plain.py --before /path/to/gpp-1.2.0 \
    --previous /path/to/previous/gpp --runs 8 --linux "$HOME/bench/linux" \
    --chromium "$HOME/bench/chromium" > target/plain.tsv
~~~

## listing files

with the default thread settings and no index, `gpp --files` in the 1.3.0 development build took 29.03 ms on linux and 148.47 ms on chromium. ripgrep took 42.59 ms and 248.80 ms respectively. these are [seven-run medians](files-default.tsv) with no path argument, a warm filesystem cache and output on tmpfs. a separate launcher recorded peak resident memory with `wait4`. the warm-up compared sorted output byte for byte.

`gpp --files .` lists paths without fetching each file’s size. when an index exists, the default unsorted listing writes names directly from its segments. both modes include binary and oversized files. [wall and cpu timings](files-results.tsv)

| tree | files | previous plain | current plain | rg | previous indexed | current indexed |
|---|---:|---:|---:|---:|---:|---:|
| linux | 97,291 | 54.80 ms | 35.17 ms | 45.70 ms | 40.70 ms | 6.78 ms |
| chromium | 523,000 | 310.44 ms | 201.85 ms | 277.09 ms | 235.35 ms | 38.83 ms |

the [runner](files.py) compares the same two checkouts with ripgrep 16.0.0 and the local build from before the file listing changes. these are medians of ten runs after a warm-up on january 1, 2027 with six workers and a warm filesystem cache. program order rotates. output goes to a regular file on tmpfs. the runner checks sorted output byte for byte after every pass, outside the timer. it builds an isolated index before timing. the two plain scans run with an empty cache.

~~~sh
cargo build --release --locked
taskset -c 0-5 python3 tools/matcher-bench/files.py --before /path/to/previous/gpp \
    --linux "$HOME/bench/linux" --chromium "$HOME/bench/chromium" > target/files.tsv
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
python3 "$suite/race.py" --bench "$suite/target/release/matcher-bench" \
    --corpora "$corpora" --output target/race.tsv
~~~

The runner executes full and VM suites with three passes and six concurrent patterns per repository, then the mixed suite with five passes and one worker. It verifies all IDs and patterns against `race-results.tsv` and sorts the rows by corpus, suite and numeric ID. It reports every speedup at or below 1.000×, counting only ratios above 1.000× as wins. The matcher writes VM call counts and mixed compilation timings to standard error.

## Individual measurements

For single-worker and multithreaded counts (`-c`) and single-worker numbered output (`-n`) on a 774 MiB Linux source file, see [large-file results and reproduction](large-results.md). The [latest run](single-results.tsv) compares 1.1.0, 1.2.0 and ripgrep on Chromium and Linux.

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

See [recorded timings](single-results.tsv) for 1.2.0 against 1.1.0 and ripgrep 16.0.0. Save the earlier release binary as `target/gpp-before` before rebuilding. Generate the full Chromium text corpus and the 774 MiB Linux sample with the same generators used in the [large-file benchmarks](large-results.md).

~~~sh
cargo build --release --locked
suite=tools/matcher-bench
python3 "$suite/corpus.py" "$HOME/bench/chromium" --all-text > target/chromium.txt
PYTHONPATH="$suite" python3 -c 'from pathlib import Path; from large import corpus; corpus(Path.home() / "bench/linux", Path("target/kernel.txt"))'
python3 "$suite/single.py" --chromium target/chromium.txt --linux target/kernel.txt \
    --before target/gpp-before --gpp target/release/gpp --runs 3 > target/single.tsv
~~~

Each pattern runs with both `-c` and `-n`. One warm-up compares stdout byte for byte and checks exit statuses. Timed runs rotate program order and write to regular temporary files. The TSV reports median wall and child CPU time in milliseconds. Both gpp builds use one worker with the daemon disabled. Cache state and the filesystem used for input and temporary output can affect the measurements.

## compare two builds on linux

run from the repository root with a separate copy of the earlier binary. use a tree that stays still during the run.

~~~sh
python3 tools/matcher-bench/workloads.py --before /path/to/earlier/gpp --tree "$HOME/bench/linux" --workers 3 --runs 3
~~~

the [1.2.0 results](workloads-1.2.0.tsv) use each version’s default cache format. add `--compact` if both builds support bitmap indexes. each binary gets its own temporary index. the script uses a warm-up to check output and exit status, then alternates the running order. it reports median elapsed time, child CPU time and peak resident memory. the log search and replacement preview use a generated 19.8 MB file. the source tree is read-only throughout.

the before columns use 1.1.0 and the after columns use 1.2.0. the three-worker run used cpus 1–3. the rss columns include the process footprint inherited from the python runner, which can hide differences for small processes.

for the cache sizes in the main readme, each version started in a separate empty `GPP_INDEX_DIR` on the same linux checkout. after `gpp index --full .` and `gpp find --fresh -c`, the content index covered 97,286 files and the names cache had 103,783 entries. sizes sum regular file lengths, including metadata. 1.1.0 used 157,969,757 bytes for content and 7,653,663 for names. 1.2.0 used 90,584,417 and 2,452,442 bytes respectively.

## indexed and plain searches

run from the repository root with clean checkouts of [linux](https://github.com/torvalds/linux/tree/0c2bc7e77f8a46125d6da37a048612fe7dd4be24) and [chromium](https://github.com/chromium/chromium/tree/437456114573263c989fa4ca004f6849a62d40df).

~~~sh
cargo build --release --locked
taskset -c 0-5 python3 tools/matcher-bench/indexed.py --linux "$HOME/bench/linux" \
    --chromium "$HOME/bench/chromium" > target/indexed.tsv 2> target/build.tsv
~~~

the january 1, 2027 run used gpp 1.2.0, ripgrep 16.0.0 and GNU grep 3.12-modified on a ryzen 7 pro 4750g. gpp and ripgrep used six workers. grep ran only on linux. the daemon was off. the filesystem cache stayed warm. the [build timings](build-1.2.0.tsv) cover a full content index and a refresh with no changes. sizes include index metadata. each operation ran once to warm up and three more times for the median.

the [search timings](indexed-1.2.0.tsv) include startup and reading numbered output through a pipe. the order rotates. the script compares sorted output lines on every pass. both gpp commands use the same binary and arguments. the plain scan uses a separate empty cache. the runner sets `HOME` to the checkout for its child processes so gpp skips automatic indexing during the plain scan.
