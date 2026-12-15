# Raw matching across 228 comparisons

On December 15, 2026, gpp won **228/228 (100.0%)** against grep-regex 0.1.14. Both engines returned identical matching line IDs in every timed pass. The earlier [repository](full-results.md), [VM](vm-results.md) and [mixed](wide-results.md) runs totaled 183 wins. The immediately preceding combined run won 222, including 102 mixed patterns. Each pattern on each corpus counts once, including zero-hit cases. [All 228 timings and hit counts](race-results.tsv) are available as TSV.

| Corpus | Suite | Wins | Median speedup | Lowest speedup |
|---|---|---:|---:|---:|
| FFmpeg | full | 32/32 | 1.607× | 1.017× |
| FFmpeg | vm | 8/8 | 1.691× | 1.198× |
| linux | full | 32/32 | 1.626× | 1.028× |
| linux | vm | 8/8 | 1.907× | 1.233× |
| chromium | full | 32/32 | 1.591× | 1.037× |
| chromium | vm | 8/8 | 1.647× | 1.136× |
| mixed | wide | 108/108 | 1.941× | 1.093× |

Speedup is grep-regex median time divided by gpp median time. Ratios above 1 favor gpp. The sum of gpp's 108 mixed medians changed from 100.30 ms to 96.61 ms. These suites were used for tuning. Small differences can change sign across runs.

## Closest wins

* FFmpeg full 17 — 1.017× for `kmem_cache_alloc_node`
* linux full 17 — 1.028× for `kmem_cache_alloc_node`
* chromium full 17 — 1.037× for `kmem_cache_alloc_node`
* mixed wide 104 — 1.093× for `(?:error|warning|critical|fatal|panic)`
* mixed wide 33 — 1.106× for `\b(?:ok|error|pending)\b`

## Method

An AMD Ryzen 7 PRO 4750G ran x86-64 Linux with rustc 1.100.1. Each engine compiled its pattern before timing. Paired passes alternated order by block and pass after warming up on up to 4,096 lines. Timings include boolean matching and collecting line indices. They exclude disk access, splitting lines, compilation, the index and CLI output.

* [Full](README.md#full-repositories) and [VM](README.md#vm-fallback-suite) used the [same tracked text](full-results.md) with 117,004,338 lines in total. Each timing is the median of three passes. Six workers ran independent patterns concurrently. The VM suite asserts that the compact VM is present and that no top-level accelerator bypasses it.
* [Mixed](README.md#mixed-workloads-and-stress-checks) used the [same 12,000 synthetic lines](wide-results.md) of JSON, logs and multilingual text and [108 fixed patterns](wide.txt). Each timing is the median of five passes on one worker.

The matcher verifies candidate word prefixes and small literal alternatives directly. AVX2 systems can check several Unicode case-fold spellings in one scan. Runs of disjoint classes can be counted by transitions, and whole tokens with complementary delimiters are measured in Unicode scalars. Captures and spans still use the ordered matcher. The Unicode fold table now keeps dotless ı separate from ASCII i, consistent with grep-regex.
