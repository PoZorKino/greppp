# One large file, counts and numbered output

On December 15, 2026, gpp had a lower median elapsed time than ripgrep on **11/11 multithreaded counts**, **8/11 single-worker counts** and **8/11 single-worker numbered searches**. All counts, numbered output bytes and exit statuses agreed. Small timing differences can change between runs.

These CLI measurements include startup, mapping the file, searching and writing to a regular file on tmpfs. The [raw matcher benchmark](race-results.md) starts with previously split lines in memory. Parallel counting trades CPU time for latency.

## Elapsed time in milliseconds

| Pattern | Lines | rg -c | gpp -c (one) | gpp -c (default, threaded) | rg -n | gpp -n (one) |
|---|---:|---:|---:|---:|---:|---:|
| `EXPORT_SYMBOL` | 11,069 | 102.49 | 110.11 | 51.65 | 130.59 | 135.08 |
| `-i mutex_lock` | 6,429 | 128.42 | 125.33 | 49.00 | 162.44 | 153.07 |
| `spin_lock\|spin_unlock\|mutex_lock` | 23,387 | 125.33 | 107.53 | 46.71 | 163.06 | 147.65 |
| `[A-Z]{3,}_[0-9]+` | 1,185,323 | 1341.06 | 397.35 | 67.88 | 1530.37 | 590.35 |
| `\bstatic\s+inline\b` | 24,183 | 133.68 | 106.09 | 48.30 | 177.32 | 158.69 |
| `\w+_init\(` | 30,801 | 107.35 | 107.68 | 47.13 | 145.19 | 152.80 |
| `^\s*#define\s+\w+\s+0x[0-9a-f]+` | 4,310,795 | 1493.83 | 1164.28 | 133.67 | 2263.36 | 1678.37 |
| `(struct\|union)\s+\w+\s*\{` | 27,040 | 181.47 | 164.73 | 52.66 | 219.01 | 200.20 |
| `\p{Lu}\p{Ll}+ \p{Ll}+` | 338,966 | 1297.04 | 209.73 | 50.34 | 1370.29 | 300.91 |
| `[a-z]+\.[a-z]+@[a-z]+\.(com\|org)` | 3,367 | 1273.68 | 122.55 | 48.61 | 1297.65 | 161.33 |
| `for \(.*;.*;.*\)` | 32,511 | 97.44 | 109.28 | 53.27 | 139.88 | 147.41 |

## CPU time summed across threads in milliseconds

| Pattern | Lines | rg -c | gpp -c (one) | gpp -c (default, threaded) | rg -n | gpp -n (one) |
|---|---:|---:|---:|---:|---:|---:|
| `EXPORT_SYMBOL` | 11,069 | 101.14 | 107.11 | 300.52 | 129.10 | 130.56 |
| `-i mutex_lock` | 6,429 | 126.66 | 122.14 | 316.02 | 160.16 | 148.87 |
| `spin_lock\|spin_unlock\|mutex_lock` | 23,387 | 123.37 | 105.24 | 313.90 | 161.11 | 145.77 |
| `[A-Z]{3,}_[0-9]+` | 1,185,323 | 1322.91 | 394.53 | 606.39 | 1519.03 | 570.74 |
| `\bstatic\s+inline\b` | 24,183 | 131.68 | 104.41 | 322.45 | 175.16 | 153.34 |
| `\w+_init\(` | 30,801 | 106.24 | 105.44 | 303.73 | 143.70 | 149.02 |
| `^\s*#define\s+\w+\s+0x[0-9a-f]+` | 4,310,795 | 1484.39 | 1145.15 | 1380.83 | 2239.54 | 1650.91 |
| `(struct\|union)\s+\w+\s*\{` | 27,040 | 180.16 | 160.46 | 308.67 | 215.80 | 196.27 |
| `\p{Lu}\p{Ll}+ \p{Ll}+` | 338,966 | 1278.87 | 205.78 | 337.89 | 1356.86 | 297.96 |
| `[a-z]+\.[a-z]+@[a-z]+\.(com\|org)` | 3,367 | 1249.03 | 120.26 | 301.61 | 1288.06 | 159.46 |
| `for \(.*;.*;.*\)` | 32,511 | 96.51 | 107.19 | 300.99 | 134.50 | 145.99 |

## Reproduction

The original screenshot's input was unavailable. This reconstructed corpus uses the same eleven patterns on a single warm-cache file made from Linux checkout `0c2bc7e77f8a46125d6da37a048612fe7dd4be24`. The generator reads tracked C sources and headers in Git index order, skipping symlinks, empty files and files containing NUL. It appends a missing final LF and stops at the first complete file reaching 774 MiB. The result contains 811,615,024 bytes and 14,490,876 lines. SHA-256 is `b73df5ac9be42f13bd9bc1be6d9781edc14a65df3f3ab4fb2056cb042797484e`.

The machine ran x86-64 Linux on an AMD Ryzen 7 PRO 4750G with 16 logical CPUs. Tools were rustc 1.100.1, ripgrep 16.0.0 and hyperfine 2.0.0. Each command had one warm-up and five measured runs without a shell. Config files and the gpp daemon were disabled. Output and exit status were checked before timing. The script also checks all timed exit statuses.

~~~sh
cargo build --release --locked
python3 tools/matcher-bench/large.py "$HOME/bench/linux"
python3 tools/matcher-bench/large.py "$HOME/bench/linux" --print-lines
~~~

Pass `--before /path/to/previous/gpp` to include a one-worker baseline executable. The one-worker invocation sets `GPP_THREADS=1`. The default uses the shared Rayon pool for ordinary, unlimited line counts on inputs of at least 8 MiB. Multiline searches, early exits and count limits retain their ordered paths. This result depends on the corpus, cache warmth, memory bandwidth and available CPU cores.

## Follow-up on Chromium and Linux

This run measures the change to numbered output and anchored matching against the local release executable saved before the change. It covers a subset of the patterns above and five Chromium queries. All gpp commands used `GPP_THREADS=1`. Times are median wall milliseconds over three runs after one warm-up, rotating the order of the three programs. The warm-up verified identical stdout and successful exits for all three. Output went to regular files on tmpfs. Small differences can change between runs.

The Chromium input combines all 479,367 eligible tracked text files at `437456114573263c989fa4ca004f6849a62d40df` into one file. This measures single-file CLI performance and excludes directory traversal and index lookups. The corpus has 3,289,483,371 bytes and 69,971,784 lines. SHA-256 is `1aa95fba09e934993995e807e607abbd50dc5e4bea07b690bb29c01ad197afb5`. The Linux input is the same 774 MiB file used above.

~~~sh
python3 tools/matcher-bench/corpus.py "$HOME/bench/chromium" --all-text > /tmp/chromium.txt
GPP_NO_DAEMON=1 GPP_THREADS=1 target/release/gpp --no-config -n WebContents /tmp/chromium.txt
rg --no-config -n WebContents /tmp/chromium.txt
~~~

| Input | Pattern | Mode | Lines | Previous gpp | New gpp | rg |
|---|---|---|---:|---:|---:|---:|
| Chromium | `WebContents` | `-n` | 139,186 | 568.8 | 503.6 | 567.3 |
| Chromium | `WebContents` | `-c` | 139,186 | 437.6 | 438.6 | 404.0 |
| Chromium | `\w+ForTesting\(` | `-n` | 138,211 | 594.1 | 534.6 | 564.9 |
| Chromium | `\w+ForTesting\(` | `-c` | 138,211 | 445.2 | 456.6 | 431.4 |
| Chromium | `for \(.*;.*;.*\)` | `-n` | 69,166 | 658.5 | 592.2 | 573.3 |
| Chromium | `for \(.*;.*;.*\)` | `-c` | 69,166 | 466.6 | 466.1 | 449.8 |
| Chromium | `^\s*class\s+\w+` | `-n` | 222,822 | 663.9 | 605.2 | 628.4 |
| Chromium | `^\s*class\s+\w+` | `-c` | 222,822 | 501.4 | 519.3 | 527.4 |
| Chromium | `\bstatic\s+inline\b` | `-n` | 1,685 | 623.1 | 568.3 | 630.8 |
| Chromium | `\bstatic\s+inline\b` | `-c` | 1,685 | 478.4 | 471.2 | 454.9 |
| Linux | `EXPORT_SYMBOL` | `-n` | 11,069 | 140.1 | 126.0 | 133.4 |
| Linux | `EXPORT_SYMBOL` | `-c` | 11,069 | 118.0 | 110.5 | 107.0 |
| Linux | `\w+_init\(` | `-n` | 30,801 | 156.9 | 139.8 | 150.4 |
| Linux | `\w+_init\(` | `-c` | 30,801 | 124.3 | 120.5 | 119.3 |
| Linux | `for \(.*;.*;.*\)` | `-n` | 32,511 | 160.6 | 134.6 | 152.6 |
| Linux | `for \(.*;.*;.*\)` | `-c` | 32,511 | 125.0 | 120.9 | 129.0 |
| Linux | `^\s*#define\s+\w+\s+0x[0-9a-f]+` | `-n` | 4,310,795 | 1726.4 | 1294.8 | 2302.5 |
| Linux | `^\s*#define\s+\w+\s+0x[0-9a-f]+` | `-c` | 4,310,795 | 1189.1 | 818.8 | 1551.8 |
