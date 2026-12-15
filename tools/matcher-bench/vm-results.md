# VM fallback benchmarks

We compared gpp with grep-regex 0.1.14 on December 14, 2026, using [the same full tracked text corpora](full-results.md) and eight additional patterns. The 117,004,338 lines include all file extensions, long lines and invalid UTF-8. Files containing NUL, symlinks, submodules and empty files were excluded.

Every pattern exceeds the existing DFA limits or uses an unsupported assertion or anchor position. No pattern uses a top-level literal precheck, single ASCII range or prefix search. Every line long enough for the pattern enters the boolean VM. Each engine selected identical line numbers in every timed pass.

The optimized VM can execute disjoint class repetitions in one instruction, check candidate bytes in batches on x86-64 and count UTF-8 characters in whole-line dot repetitions. The general interpreter handles ambiguous repetitions and other unsupported inputs. A work budget limits overlapping retries in the compact interpreter. The general interpreter can also skip alternatives that cannot start inside a line.

The initial screen used one pass on the working tree immediately before these changes. Final numbers are paired medians of three passes, alternating engine order across blocks and passes. Six workers ran independent patterns concurrently, so CPU and memory contention can affect timings. Each comparison uses one worker. The timer covers per-line boolean matching and collecting hit indices, excluding compilation, input and output. These results include VM optimizations and do not isolate the cost of the original backtracking interpreter.

The host was an AMD Ryzen 7 PRO 4750G with x86-64 Linux and rustc 1.100.1. See the [reproduction commands](README.md#vm-fallback-suite). Speedup is grep-regex time divided by gpp time. Each pattern has equal weight.

| Repository | Initial wins | Final wins | Median speedup | Lowest speedup | VM calls per pass |
|---|---:|---:|---:|---:|---:|
| Chromium | 1/8 | 8/8 | 1.80× | 1.19× | 404,869,751 |
| FFmpeg | 0/8 | 8/8 | 1.75× | 1.36× | 13,921,150 |
| Linux | 0/8 | 8/8 | 2.09× | 1.40× | 248,455,234 |

## Patterns

| ID | Expression |
|---|---|
| 1 | `^\s*[A-Za-z_]\w{0,80}\s*[(=]` |
| 2 | `^.{100,}$` |
| 3 | `\B[A-Z][a-z]+[0-9]*\b` |
| 4 | `(?:^\|[,;])\s*(\w+)\s*[=:]` |
| 5 | `["'][^"'\r\n]{1,96}["']` |
| 6 | `[0-9a-fA-F]{32,128}\b` |
| 7 | `^\s*(?:[A-Z_][A-Z_0-9]{1,64}\|[a-z_][a-z_0-9]{1,64})\s*[(]` |
| 8 | `(?:^\|\s)[+-]?\d+(?:[.]\d+)?(?:[eE][+-]?\d+)?(?:$\|[,;\s])` |

## Chromium

| ID | VM calls | Hits | Initial gpp ms | Final gpp ms | Final grep-regex ms | Speedup |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 60,351,798 | 8,337,798 | 35853.87 | 3346.54 | 6300.76 | 1.883× |
| 2 | 2,650,700 | 2,196,312 | 7195.54 | 788.75 | 1858.64 | 2.356× |
| 3 | 60,351,798 | 20,255,233 | 12271.91 | 4730.19 | 17708.78 | 3.744× |
| 4 | 60,351,798 | 7,268,163 | 67508.33 | 3513.06 | 6035.48 | 1.718× |
| 5 | 59,971,864 | 14,191,096 | 5539.96 | 2677.59 | 3195.81 | 1.194× |
| 6 | 39,268,437 | 327,752 | 46616.47 | 4121.06 | 12106.94 | 2.938× |
| 7 | 59,971,864 | 4,940,285 | 38459.38 | 2596.45 | 3228.85 | 1.244× |
| 8 | 61,951,492 | 2,761,978 | 26018.17 | 4263.56 | 5996.97 | 1.407× |

## FFmpeg

| ID | VM calls | Hits | Initial gpp ms | Final gpp ms | Final grep-regex ms | Speedup |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 2,091,080 | 428,741 | 1284.65 | 115.10 | 195.39 | 1.698× |
| 2 | 50,450 | 50,310 | 84.42 | 15.39 | 31.05 | 2.018× |
| 3 | 2,091,080 | 161,728 | 235.83 | 89.52 | 177.64 | 1.984× |
| 4 | 2,091,080 | 164,132 | 2468.71 | 109.49 | 197.80 | 1.807× |
| 5 | 2,046,664 | 130,079 | 105.57 | 42.39 | 69.96 | 1.650× |
| 6 | 1,343,755 | 13,746 | 556.83 | 71.08 | 190.90 | 2.686× |
| 7 | 2,046,664 | 303,341 | 1391.21 | 95.91 | 133.27 | 1.390× |
| 8 | 2,160,377 | 461,550 | 920.53 | 116.75 | 158.68 | 1.359× |

## Linux

| ID | VM calls | Hits | Initial gpp ms | Final gpp ms | Final grep-regex ms | Speedup |
|---|---:|---:|---:|---:|---:|---:|
| 1 | 37,417,335 | 7,398,293 | 17674.70 | 1440.84 | 3037.21 | 2.108× |
| 2 | 4,282,996 | 4,270,179 | 4319.09 | 430.81 | 1302.53 | 3.023× |
| 3 | 37,417,335 | 918,024 | 10385.60 | 1628.76 | 3365.07 | 2.066× |
| 4 | 37,417,335 | 2,871,905 | 34667.64 | 1559.14 | 3505.28 | 2.248× |
| 5 | 35,942,239 | 2,614,983 | 2235.64 | 832.61 | 1363.80 | 1.638× |
| 6 | 21,015,164 | 1,497 | 7533.10 | 974.84 | 2835.93 | 2.909× |
| 7 | 35,942,239 | 5,220,192 | 18463.03 | 1399.75 | 1966.15 | 1.405× |
| 8 | 39,020,591 | 3,196,344 | 16484.98 | 2230.34 | 3295.48 | 1.478× |
