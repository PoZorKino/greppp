# One large file, counts and numbered output

## 1.3.0 against 1.2.0 and ripgrep

on january 1, 2027, gpp 1.3.0 had a lower median elapsed time in 10 of 22 cases against 1.2.0 and 20 of 22 against ripgrep 16.0.0. all three tools returned identical bytes and exit codes in the warm-up. the [raw data](single-results.tsv) includes wall and cpu time. in the table, positive savings mean 1.3.0 took less time.

| mode | faster than 1.2.0 | faster than rg | median time saved vs 1.2.0 | median time saved vs rg |
|---|---:|---:|---:|---:|
| count | 5/11 | 9/11 | -0.5% | 3.3% |
| numbered output | 5/11 | 11/11 | -0.7% | 20.2% |

ripgrep was faster on two counts. `WebContents` on chromium took 375.20 ms with gpp and 369.27 ms with rg. `EXPORT_SYMBOL` on linux took 85.55 ms with gpp and 85.49 ms with rg.

the table below shows the largest relative changes from 1.2.0 in each direction. the [runner](README.md#one-worker-cli-comparison) used one cpu on a ryzen 7 pro 4750g with tmpfs for both input and output. each case used one warm-up and three timed runs in rotating order. inputs were 3,289,483,371 bytes of chromium text and 811,615,024 bytes of linux C and header files. the measurements include startup and writing output. the daemon and index were off. small changes can be timing noise.

| tree | pattern | mode | 1.2.0 | 1.3.0 | rg | time saved |
|---|---|---|---:|---:|---:|---:|
| linux | `\p{Lu}\p{Ll}+ \p{Ll}+` | `-n` | 213.70 ms | 224.16 ms | 1331.40 ms | -4.9% |
| chromium | `^\s*class\s+\w+` | `-c` | 435.69 ms | 456.59 ms | 459.93 ms | -4.8% |
| chromium | `for \(.*;.*;.*\)` | `-n` | 474.26 ms | 452.67 ms | 586.15 ms | 4.6% |
| linux | `[A-Z]{3,}_[0-9]+` | `-n` | 244.08 ms | 236.45 ms | 1502.35 ms | 3.1% |

## 1.2.0 against 1.1.0 and ripgrep

on january 1, 2027, gpp 1.2.0 had a lower wall time in 17 of 22 searches against 1.1.0 and 22 of 22 against ripgrep 16.0.0. the three tools returned identical bytes and exit codes in the warm-up. the median change from 1.1.0 was small. [all 22 measurements](https://github.com/PoZorKino/greppp/blob/v1.2.0/tools/matcher-bench/single-results.tsv) include wall and cpu time.

| mode | faster than 1.1.0 | faster than rg | median time saved vs 1.1.0 | median time saved vs rg |
|---|---:|---:|---:|---:|
| count | 8/11 | 11/11 | 0.6% | 2.3% |
| numbered output | 9/11 | 11/11 | 1.3% | 19.7% |

the largest slowdown was printing 4,310,795 matching linux lines for `^\s*#define\s+\w+\s+0x[0-9a-f]+`. that went from 1,163 to 1,278 ms. counting `\p{Lu}\p{Ll}+ \p{Ll}+` took 184 ms, up from 174 ms.

the [runner](README.md#one-worker-cli-comparison) used a single cpu on a ryzen 7 pro 4750g, rustc 1.101.0 and tmpfs for both input and output. it rotated program order for three timed runs per case and took the median. inputs were 3,289,483,371 bytes of chromium text and 811,615,024 bytes of linux C and header files. startup and writing results are included. no index or daemon was used. other activity can affect close results.

## Single-worker comparison against 87f038e and ripgrep

The [22 measured cases](https://github.com/PoZorKino/greppp/blob/v1.1.0/tools/matcher-bench/single-results.tsv) use five patterns on Chromium and six on Linux, each with `-c` and `-n`. The inputs are the same combined text files described below. Each tool returned identical output bytes and exit status on the warm-up. The [benchmark](README.md#one-worker-cli-comparison) rotates the three programs and records median wall and CPU milliseconds over three timed runs. Both gpp builds used one worker and the daemon was disabled. Inputs and outputs were on tmpfs on the Ryzen 7 PRO 4750G with ripgrep 16.0.0. Other workloads were active. Treat small differences as inconclusive, particularly the Chromium `WebContents` count at 600 vs 605 ms.

| Mode | Lower wall median vs 87f038e | Lower wall median vs rg | Median reduction vs 87f038e |
|---|---:|---:|---:|
| Count | 11/11 | 11/11 | 10.1% |
| Numbered output | 10/11 | 11/11 | 15.4% |

The largest reduction was for `[A-Z]{3,}_[0-9]+` on Linux, from 487 to 196 ms for counting and 596 to 335 ms for numbered output. Numbered Unicode matches on Linux went from 332 to 333 ms. This run covers single-file CLI searches. It excludes directory traversal, index lookups and the separate raw matcher suite.

## Earlier Linux run

On December 20, 2026, gpp had a lower median elapsed time than ripgrep on **11/11 multithreaded counts**, **9/11 single-worker counts** and **11/11 single-worker numbered searches**. All counts, numbered output bytes and exit statuses agreed. Small timing differences can change between runs.

These CLI measurements include startup, mapping the file, searching and writing to a regular file on tmpfs. The [raw matcher benchmark](race-results.md) starts with previously split lines in memory. Parallel counting trades CPU time for latency.

## Elapsed time in milliseconds

| Pattern | Lines | rg -c | gpp -c (one) | gpp -c (default, threaded) | rg -n | gpp -n (one) |
|---|---:|---:|---:|---:|---:|---:|
| `EXPORT_SYMBOL` | 11,069 | 83.39 | 96.27 | 39.70 | 111.38 | 103.75 |
| `-i mutex_lock` | 6,429 | 119.18 | 109.54 | 40.82 | 152.58 | 135.39 |
| `spin_lock\|spin_unlock\|mutex_lock` | 23,387 | 118.85 | 94.25 | 39.60 | 146.68 | 128.20 |
| `[A-Z]{3,}_[0-9]+` | 1,185,323 | 1262.87 | 364.89 | 55.19 | 1461.33 | 515.12 |
| `\bstatic\s+inline\b` | 24,183 | 107.42 | 86.45 | 38.59 | 147.37 | 108.71 |
| `\w+_init\(` | 30,801 | 105.08 | 103.17 | 40.72 | 123.73 | 114.52 |
| `^\s*#define\s+\w+\s+0x[0-9a-f]+` | 4,310,795 | 1410.01 | 738.88 | 96.57 | 2118.83 | 1070.57 |
| `(struct\|union)\s+\w+\s*\{` | 27,040 | 170.29 | 144.80 | 41.00 | 210.58 | 179.61 |
| `\p{Lu}\p{Ll}+ \p{Ll}+` | 338,966 | 1213.33 | 187.52 | 38.81 | 1300.86 | 266.75 |
| `[a-z]+\.[a-z]+@[a-z]+\.(com\|org)` | 3,367 | 1197.35 | 112.64 | 39.92 | 1231.06 | 148.46 |
| `for \(.*;.*;.*\)` | 32,511 | 84.63 | 86.87 | 38.29 | 118.49 | 108.92 |

## CPU time summed across threads in milliseconds

| Pattern | Lines | rg -c | gpp -c (one) | gpp -c (default, threaded) | rg -n | gpp -n (one) |
|---|---:|---:|---:|---:|---:|---:|
| `EXPORT_SYMBOL` | 11,069 | 82.50 | 95.02 | 322.20 | 109.58 | 102.66 |
| `-i mutex_lock` | 6,429 | 117.50 | 107.50 | 326.00 | 150.85 | 133.98 |
| `spin_lock\|spin_unlock\|mutex_lock` | 23,387 | 117.55 | 93.35 | 320.35 | 145.24 | 126.88 |
| `[A-Z]{3,}_[0-9]+` | 1,185,323 | 1257.06 | 363.16 | 588.80 | 1454.02 | 506.65 |
| `\bstatic\s+inline\b` | 24,183 | 106.50 | 85.53 | 315.53 | 141.51 | 107.55 |
| `\w+_init\(` | 30,801 | 103.65 | 101.89 | 325.27 | 122.29 | 113.24 |
| `^\s*#define\s+\w+\s+0x[0-9a-f]+` | 4,310,795 | 1403.65 | 733.81 | 1181.30 | 2108.42 | 1061.28 |
| `(struct\|union)\s+\w+\s*\{` | 27,040 | 168.96 | 143.19 | 332.51 | 208.44 | 178.10 |
| `\p{Lu}\p{Ll}+ \p{Ll}+` | 338,966 | 1209.56 | 185.92 | 329.77 | 1294.66 | 264.66 |
| `[a-z]+\.[a-z]+@[a-z]+\.(com\|org)` | 3,367 | 1192.60 | 111.43 | 330.39 | 1225.57 | 147.01 |
| `for \(.*;.*;.*\)` | 32,511 | 83.73 | 85.93 | 323.43 | 116.76 | 107.52 |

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
