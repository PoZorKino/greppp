# C and Rust performance comparison

The reference is the Rust release build from commit `56e3b2b`. This run used a Core Ultra 7 258V with eight logical CPUs on Linux, GCC 16.2.1 and rustc 1.99.0. The installed Gentoo 7.3.9 kernel source tree contained 96,006 searchable files. A separate 53,479,519-byte file combined C sources from three of its directories.

With the native C regex engine, warm commands took 14.4% less time by geometric mean. C recorded lower medians on 28 of the 34 timed commands. Rust was faster on five counts and one numbered search. See the [standalone matcher comparison](engine.md) for separate timings without CLI startup or index access.

The complete cache was 4.9% smaller by logical bytes. The C content segment used 136.1 MiB and the filename segment used 12.5 MiB. This comparison includes both segments and the database. Sizes depend on file contents, paths and the number of pending edits. These measurements cover fresh caches on this source tree.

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
    --cache "$work/cache" --corpus "$work/corpus" --runs 31
du -sh "$work/cache/"*
```

The script disables the daemon and user configuration, assigns each build its own cache, and compares exit status and stdout before timing each command. Directory searches can return files in different orders, so it compares sorted lines for tree commands and ordered lines for the corpus. Timed runs alternate which binary goes first and direct stdout to `/dev/null`. Times include process startup. The script does not flush the OS page cache. Full rebuild timings include index writes and can fluctuate with filesystem activity. The final path comparison checks both complete file lists. Cache bytes sum the logical sizes of regular files in each fresh cache, including the names index and database.

## Results

Each row gives median wall time in milliseconds and the C/Rust ratio. Lower is faster. The full rebuild and fresh filename scan use three timed runs each. The unchanged content refresh uses five. All other commands use 31. The geometric means give each command equal weight. The overall mean covers the 31 warm commands and excludes the three index maintenance measurements.

```text
median wall time (ms)                    reference candidate   ratio    lines
index --full                               1828.52   1162.99   0.64x        0
index                                       101.61     33.47   0.33x        0
find --fresh -c config                       55.83     27.76   0.50x        1
-n kmem_cache_alloc_node                      6.32      4.33   0.69x       48
-n -w EXPORT_SYMBOL_GPL                      12.43     10.28   0.83x    21179
-n spin_lock_irqsave\(&.*->lock              10.62     10.18   0.96x     5241
-n -i drm_atomic_helper_commit                5.40      3.72   0.69x      281
-n copy_from_user|copy_to_user               20.67     17.48   0.85x     7313
-l noSuchIdentifier_01583948                  1.97      1.60   0.81x        0
find -c config                                4.02      2.64   0.66x        1
du -b -d1                                     6.26      1.57   0.25x       44
replace --dry-run kmem_cache_alloc_node KMEM_REPLACED     11.92      7.05   0.59x      150
Indexed search geometric mean 0.797x
corpus -c EXPORT_SYMBOL                       5.68      6.54   1.15x        1
corpus -c -i mutex_lock                       6.23      6.91   1.11x        1
corpus -c spin_lock|spin_unlock|mutex_lock      7.69      5.87   0.76x        1
corpus -c [A-Z]{3,}_[0-9]+                    7.23      6.62   0.91x        1
corpus -c \bstatic\s+inline\b                 7.11      7.20   1.01x        1
corpus -c \w+_init\(                          5.91      7.70   1.30x        1
corpus -c ^\s*#define\s+\w+\s+0x[0-9a-f]+      7.45      6.86   0.92x        1
corpus -c (struct|union)\s+\w+\s*\{           6.84      5.71   0.83x        1
corpus -c \p{Lu}\p{Ll}+ \p{Ll}+               8.67      8.29   0.96x        1
corpus -c [a-z]+\.[a-z]+@[a-z]+\.(com|org)      7.47      6.49   0.87x        1
corpus -c for \(.*;.*;.*\)                    7.09      7.40   1.04x        1
Corpus -c geometric mean 0.978x
corpus -n EXPORT_SYMBOL                       7.68      7.98   1.04x     6473
corpus -n -i mutex_lock                       7.83      6.84   0.87x     1867
corpus -n spin_lock|spin_unlock|mutex_lock      9.24      8.72   0.94x    11015
corpus -n [A-Z]{3,}_[0-9]+                    7.81      6.80   0.87x     3766
corpus -n \bstatic\s+inline\b                 9.25      7.43   0.80x     3368
corpus -n \w+_init\(                          8.96      8.05   0.90x     7071
corpus -n ^\s*#define\s+\w+\s+0x[0-9a-f]+      8.44      7.91   0.94x      414
corpus -n (struct|union)\s+\w+\s*\{          10.55      9.38   0.89x     2069
corpus -n \p{Lu}\p{Ll}+ \p{Ll}+              15.83     15.13   0.96x    88861
corpus -n [a-z]+\.[a-z]+@[a-z]+\.(com|org)      7.19      7.08   0.98x      252
corpus -n for \(.*;.*;.*\)                    9.06      8.83   0.97x     6519
Corpus -n geometric mean 0.922x
All warm commands geometric mean 0.856x
Matched 96,006 indexed paths
Cache bytes including names 163,764,536 reference, 155,799,912 candidate
```

The C executable used the Linux default `FAST_LINK=1`. This is a static PIE, which reduces loader overhead for short-lived commands. See [build requirements](../../README.md#install). The comparison does not cover sustained watcher activity or other architectures.
