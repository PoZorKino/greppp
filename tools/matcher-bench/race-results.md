# raw matching across 228 comparisons

on january 1, 2027, the engine from [gpp 1.3.0](https://github.com/PoZorKino/greppp/tree/v1.3.0) had a lower median time than grep-regex 0.1.14 in **228/228 cases**. the median speedup was 1.768×. both engines selected identical lines on every pass. the case IDs, patterns, corpus hashes and hit counts matched the [earlier run](https://github.com/PoZorKino/greppp/blob/v1.3.0/tools/matcher-bench/race-results.tsv). [all 228 timings and hit counts](race-results.tsv)

| corpus | suite | faster | median speedup | lowest speedup |
|---|---|---:|---:|---:|
| FFmpeg | full | 32/32 | 1.617× | 1.122× |
| FFmpeg | vm | 8/8 | 2.030× | 1.489× |
| linux | full | 32/32 | 1.654× | 1.222× |
| linux | vm | 8/8 | 2.385× | 1.526× |
| chromium | full | 32/32 | 1.639× | 1.164× |
| chromium | vm | 8/8 | 2.125× | 1.349× |
| mixed | wide | 108/108 | 1.954× | 1.104× |

the ratio divides the median grep-regex time by the median gpp time. only ratios above 1.000× count as faster. each pattern on each corpus counts once, including zero-hit cases. these suites have been used for tuning. small differences can change between runs.

## five lowest ratios

- mixed wide 32 scored 1.104× for `status\s*:\s*[25]\d\d`
- FFmpeg full 7 scored 1.122× for `\d+\.\d+\.\d+`
- chromium full 2 scored 1.164× for `^\s*#\s*include\s*[<"][^>"]+[>"]`
- mixed wide 11 scored 1.167× for `[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}`
- mixed wide 33 scored 1.169× for `\b(?:ok|error|pending)\b`

## method

the [runner](README.md#reproduce-all-228-comparisons) used a ryzen 7 pro 4750g on x86-64 linux with rustc 1.101.0, restricted to cpus 0–5. both engines compiled each pattern before timing and warmed up on up to 4,096 lines. the timer covers boolean matching and collecting line indices. disk access, splitting lines, compilation, the index and cli output are excluded.

[full](README.md#full-repositories) and [VM](README.md#vm-fallback-suite) used the [same tracked text](full-results.md) with 117,004,338 lines in total. each timing is the median of three passes. six workers ran independent patterns concurrently. the VM suite checks that the compact VM is present and that no top-level accelerator bypasses it.

[mixed](README.md#mixed-workloads-and-stress-checks) used the [same 12,000 synthetic lines](wide-results.md) of JSON, logs and multilingual text and [108 fixed patterns](wide.txt). each timing is the median of five passes on one worker.
