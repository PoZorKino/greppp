# raw matching across 228 comparisons

on january 1, 2027, a development build of 1.3.0 had a lower median time than grep-regex 0.1.14 in **228/228 cases**. the median speedup was 1.760×. both engines selected identical lines on every pass. all case IDs, patterns and hit counts matched [the 1.2.0 run](https://github.com/PoZorKino/greppp/blob/v1.2.0/tools/matcher-bench/race-results.tsv). [current timings](race-results.tsv)

the one loss in 1.2.0 was `^(?:INFO|WARN|DEBUG|ERROR)\s+`. the engine now checks each literal prefix at the anchor before testing the rest of the pattern. the same 4,000 matches took 0.40 ms, down from 0.93 ms. grep-regex took 0.56 ms in this run.

| corpus | suite | faster | median speedup | lowest speedup |
|---|---|---:|---:|---:|
| FFmpeg | full | 32/32 | 1.700× | 1.163× |
| FFmpeg | vm | 8/8 | 2.026× | 1.514× |
| linux | full | 32/32 | 1.678× | 1.237× |
| linux | vm | 8/8 | 2.364× | 1.538× |
| chromium | full | 32/32 | 1.643× | 1.177× |
| chromium | vm | 8/8 | 2.114× | 1.351× |
| mixed | wide | 108/108 | 1.895× | 1.124× |

the ratio divides the median grep-regex time by the median gpp time. only ratios above 1.000× count as faster. each pattern on each corpus counts once, including zero-hit cases. these suites have been used for tuning. small differences can change between runs.

## five lowest ratios

- mixed wide 11 scored 1.124× for `[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}`
- mixed wide 32 scored 1.152× for `status\s*:\s*[25]\d\d`
- mixed wide 9 scored 1.161× for `\buser(?:name|_id)?[=:]\w+`
- FFmpeg full 7 scored 1.163× for `\d+\.\d+\.\d+`
- chromium full 2 scored 1.177× for `^\s*#\s*include\s*[<"][^>"]+[>"]`

## method

the [runner](README.md#reproduce-all-228-comparisons) used a ryzen 7 pro 4750g on x86-64 linux with rustc 1.101.0, restricted to cpus 0–5. both engines compiled each pattern before timing and warmed up on up to 4,096 lines. the timer covers boolean matching and collecting line indices. disk access, splitting lines, compilation, the index and cli output are excluded.

[full](README.md#full-repositories) and [VM](README.md#vm-fallback-suite) used the [same tracked text](full-results.md) with 117,004,338 lines in total. each timing is the median of three passes. six workers ran independent patterns concurrently. the VM suite checks that the compact VM is present and that no top-level accelerator bypasses it.

[mixed](README.md#mixed-workloads-and-stress-checks) used the [same 12,000 synthetic lines](wide-results.md) of JSON, logs and multilingual text and [108 fixed patterns](wide.txt). each timing is the median of five passes on one worker.
