# C and Rust performance comparison

The reference is the Rust release build from commit `56e3b2b`. This run used a Core Ultra 7 258V with eight logical CPUs on Linux, GCC 16.2.1 and rustc 1.99.0. The installed Gentoo 7.3.9 kernel source tree contained 96,006 searchable files. A separate 53,479,519-byte file combined C sources from three of its directories.

All 34 command medians cleared the 1.10× target in this run. The geometric mean speedup for the 31 warm commands was 1.83× (45.4% less wall time). The smallest speedup was 1.195× for the indexed `copy_from_user|copy_to_user` query. Both CLIs ran with their default worker settings and access to all eight CPUs. See the [standalone matcher comparison](engine.md) for separate timings without CLI startup or index access.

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
    --cache "$work/cache" --corpus "$work/corpus" --runs 41
du -sh "$work/cache/"*
```

The script disables the daemon and user configuration, assigns each build its own cache, and compares exit status and stdout before timing each command. Directory searches can return files in different orders, so it compares sorted lines for tree commands and ordered lines for the corpus. Timed runs alternate which binary goes first and direct stdout to `/dev/null`. Times include process startup. The script does not flush the OS page cache. Full rebuild timings include index writes and can fluctuate with filesystem activity. The final path comparison checks both complete file lists. Cache bytes sum the logical sizes of regular files in each fresh cache, including the names index and database.

## Results

Each row gives median wall time in milliseconds and the C/Rust ratio. Lower is faster. The full rebuild and fresh filename scan use three timed runs each. The unchanged content refresh uses five. All other commands use 41. The geometric means give each command equal weight. The overall mean covers the 31 warm commands and excludes the three index maintenance measurements.

```text
median wall time (ms)                    reference candidate   ratio    lines
index --full                               9685.21   4237.41   0.44x        0
index                                       111.40     32.88   0.30x        0
find --fresh -c config                       42.69     17.14   0.40x        1
-n kmem_cache_alloc_node                      5.78      3.91   0.68x       48
-n -w EXPORT_SYMBOL_GPL                      13.02      8.92   0.68x    21179
-n spin_lock_irqsave\(&.*->lock              11.06      8.82   0.80x     5241
-n -i drm_atomic_helper_commit                5.45      4.27   0.78x      281
-n copy_from_user|copy_to_user               30.87     25.83   0.84x     7313
-l noSuchIdentifier_01583948                  2.95      2.11   0.71x        0
find -c config                                3.95      2.66   0.67x        1
du -b -d1                                     6.25      1.24   0.20x       44
replace --dry-run kmem_cache_alloc_node KMEM_REPLACED     11.69      7.94   0.68x      150
Indexed search geometric mean 0.747x
corpus -c EXPORT_SYMBOL                       6.01      2.97   0.49x        1
corpus -c -i mutex_lock                       7.33      3.21   0.44x        1
corpus -c spin_lock|spin_unlock|mutex_lock      7.44      3.94   0.53x        1
corpus -c [A-Z]{3,}_[0-9]+                    6.32      3.10   0.49x        1
corpus -c \bstatic\s+inline\b                 7.11      3.44   0.48x        1
corpus -c \w+_init\(                          7.02      3.54   0.50x        1
corpus -c ^\s*#define\s+\w+\s+0x[0-9a-f]+      6.09      3.23   0.53x        1
corpus -c (struct|union)\s+\w+\s*\{           7.39      4.56   0.62x        1
corpus -c \p{Lu}\p{Ll}+ \p{Ll}+               7.55      4.46   0.59x        1
corpus -c [a-z]+\.[a-z]+@[a-z]+\.(com|org)      7.79      3.04   0.39x        1
corpus -c for \(.*;.*;.*\)                    7.01      3.68   0.53x        1
Corpus -c geometric mean 0.505x
corpus -n EXPORT_SYMBOL                       8.06      3.64   0.45x     6473
corpus -n -i mutex_lock                       7.92      3.84   0.48x     1867
corpus -n spin_lock|spin_unlock|mutex_lock      7.85      5.23   0.67x    11015
corpus -n [A-Z]{3,}_[0-9]+                    8.43      3.65   0.43x     3766
corpus -n \bstatic\s+inline\b                 7.25      4.01   0.55x     3368
corpus -n \w+_init\(                          7.87      4.45   0.57x     7071
corpus -n ^\s*#define\s+\w+\s+0x[0-9a-f]+      6.75      3.41   0.51x      414
corpus -n (struct|union)\s+\w+\s*\{           9.53      4.83   0.51x     2069
corpus -n \p{Lu}\p{Ll}+ \p{Ll}+              15.26     10.66   0.70x    88861
corpus -n [a-z]+\.[a-z]+@[a-z]+\.(com|org)      7.22      3.23   0.45x      252
corpus -n for \(.*;.*;.*\)                    8.05      4.26   0.53x     6519
Corpus -n geometric mean 0.525x
All warm commands geometric mean 0.546x
Matched 96,006 indexed paths
Cache bytes including names 163,726,629 reference, 155,799,912 candidate
```

A previous paired run before the last regex optimizations measured 1.78× across warm commands, with a 1.14× minimum. Full rebuild times varied much more. Rust and C took 1.95 s and 1.18 s in that run, compared with 9.69 s and 4.24 s here. Treat rebuild timings as sensitive to filesystem activity.

The C executable used the Linux default `FAST_LINK=1`. This is a static PIE, which reduces loader overhead for short-lived commands. See [build requirements](../../README.md#install). The comparison does not cover sustained watcher activity or other architectures.
