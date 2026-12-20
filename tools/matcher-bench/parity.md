# C and Rust performance comparison

The reference is the Rust release build from commit `56e3b2b`. This run used a Core Ultra 7 258V with eight logical CPUs on Linux, GCC 16.2.1 and rustc 1.99.0. The installed Gentoo 7.3.9 kernel source tree contained 96,006 searchable files. A separate 53,479,519-byte file combined C sources from three of its directories.

The optimized C build took 17.3% less time across the warm workloads by geometric mean. It recorded lower medians on 31 of the 34 timed commands. The three remaining gaps were 0.15 ms for the loop count and 0.34 ms and 0.21 ms for numbered initialization and preprocessor matches. Small differences can change sign between runs.

The complete cache was 4.8% smaller by logical bytes. The C content segment used 136.1 MiB and the filename segment used 12.5 MiB. This comparison includes both segments and the database. Sizes depend on file contents, paths and the number of pending edits. These measurements cover fresh caches on this source tree.

## Reproduce

From the project root, use a local Rust toolchain with the locked dependencies available, a Linux toolchain supporting static PIE and the required static archives, and set `tree` to an installed kernel source tree. Keep the benchmark workspace outside the tree.

```bash
make -B -j8 FAST_LINK=1
work=$(mktemp -d)
tree=/usr/src/linux
git archive 56e3b2b Cargo.toml Cargo.lock src README.md LICENSE | tar -xC "$work"
cargo build --release --offline --locked --manifest-path "$work/Cargo.toml"
find "$tree"/{mm,kernel,net} -name '*.c' -type f -print0 |
    LC_ALL=C sort -z | xargs -0 cat > "$work/corpus"
python3 tools/compare.py "$work/target/release/gpp" "$tree" \
    --cache "$work/cache" --corpus "$work/corpus" --runs 61
du -sh "$work/cache/"*
```

The script disables the daemon and user configuration, assigns each build its own cache, and compares exit status and stdout before timing each command. Directory searches can return files in different orders, so it compares sorted lines for tree commands and ordered lines for the corpus. Timed runs alternate which binary goes first and direct stdout to `/dev/null`. Times include process startup. The script does not flush the OS page cache. Full rebuild timings include index writes and can fluctuate with filesystem activity. The final path comparison checks both complete file lists. Cache bytes sum the logical sizes of regular files in each fresh cache, including the names index and database.

## Results

Each row gives median wall time in milliseconds and the C/Rust ratio. Lower is faster. The full rebuild and fresh filename scan use three timed runs each. The unchanged content refresh uses five. All other commands use 61. The geometric means give each command equal weight. The overall mean covers the 31 warm commands and excludes the three index maintenance measurements.

```text
median wall time (ms)                    reference candidate   ratio    lines
index --full                               8490.46   1954.47   0.23x        0
index                                        86.66     30.84   0.36x        0
find --fresh -c config                       44.73     19.99   0.45x        1
-n kmem_cache_alloc_node                      5.88      3.89   0.66x       48
-n -w EXPORT_SYMBOL_GPL                      12.79     10.47   0.82x    21179
-n spin_lock_irqsave\(&.*->lock               9.78      9.49   0.97x     5241
-n -i drm_atomic_helper_commit                5.00      3.79   0.76x      281
-n copy_from_user|copy_to_user               20.86     17.19   0.82x     7313
-l noSuchIdentifier_01583948                  2.60      1.91   0.73x        0
find -c config                                3.95      2.50   0.63x        1
du -b -d1                                     6.53      1.49   0.23x       44
replace --dry-run kmem_cache_alloc_node KMEM_REPLACED     12.13      8.20   0.68x      150
Indexed search geometric mean 0.789x
corpus -c EXPORT_SYMBOL                       5.78      5.30   0.92x        1
corpus -c -i mutex_lock                       6.44      5.76   0.89x        1
corpus -c spin_lock|spin_unlock|mutex_lock      6.08      4.70   0.77x        1
corpus -c [A-Z]{3,}_[0-9]+                    6.07      5.52   0.91x        1
corpus -c \bstatic\s+inline\b                 6.04      5.65   0.94x        1
corpus -c \w+_init\(                          5.19      4.37   0.84x        1
corpus -c ^\s*#define\s+\w+\s+0x[0-9a-f]+      6.04      5.47   0.91x        1
corpus -c (struct|union)\s+\w+\s*\{           7.19      6.69   0.93x        1
corpus -c \p{Lu}\p{Ll}+ \p{Ll}+               7.51      7.35   0.98x        1
corpus -c [a-z]+\.[a-z]+@[a-z]+\.(com|org)      6.31      5.14   0.81x        1
corpus -c for \(.*;.*;.*\)                    5.72      5.87   1.03x        1
Corpus -c geometric mean 0.900x
corpus -n EXPORT_SYMBOL                       6.66      5.53   0.83x     6473
corpus -n -i mutex_lock                       7.24      5.80   0.80x     1867
corpus -n spin_lock|spin_unlock|mutex_lock      8.04      7.68   0.96x    11015
corpus -n [A-Z]{3,}_[0-9]+                    6.76      5.53   0.82x     3766
corpus -n \bstatic\s+inline\b                 7.26      6.63   0.91x     3368
corpus -n \w+_init\(                          6.94      7.28   1.05x     7071
corpus -n ^\s*#define\s+\w+\s+0x[0-9a-f]+      5.80      6.01   1.04x      414
corpus -n (struct|union)\s+\w+\s*\{           8.61      8.17   0.95x     2069
corpus -n \p{Lu}\p{Ll}+ \p{Ll}+              14.90     13.59   0.91x    88861
corpus -n [a-z]+\.[a-z]+@[a-z]+\.(com|org)      6.62      5.60   0.85x      252
corpus -n for \(.*;.*;.*\)                    7.01      7.00   1.00x     6519
Corpus -n geometric mean 0.915x
All warm commands geometric mean 0.827x
Matched 96,006 indexed paths
Cache bytes including names 163,649,079 reference, 155,799,912 candidate
```

The C executable used the Linux default `FAST_LINK=1`. This is a static PIE, which reduces loader overhead for short-lived commands. See [build requirements](../../README.md#install). In a separate trial with only GLib, PCRE2 and SQLite linked from archives, the warm ratio was 0.939× and the count ratio was 1.032×. Full rebuilds in that trial took 1.83 s for Rust and 1.17 s for C. Filesystem activity varied considerably between trials, so the absolute rebuild times are particularly sensitive to the host. The comparison does not cover sustained watcher activity or other architectures.
