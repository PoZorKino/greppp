# Complex regex benchmarks

On December 14, 2026, gpp had lower median times on all 16 patterns in each sample. The median speedup across patterns was 1.52× on both samples. Before this optimization pass, gpp was faster on four Chromium patterns and five FFmpeg patterns.

These are warm, single-threaded, per-line boolean searches on source-code samples. Each result is the median of seven alternating runs after one warm-up. The timer includes collecting matching line numbers. It excludes compilation, file I/O, indexing and printing. Both matchers selected identical lines in every run. Each pattern counts equally, including patterns with few or no matches.

The baseline used the working tree immediately before the complex-pattern optimizations. The grep-regex column and speedup use the final paired run with grep-regex 0.1.14. All times are milliseconds. Hardware was an AMD Ryzen 7 PRO 4750G on x86-64 Linux with rustc 1.100.1. See [reproduction instructions](README.md#complex-patterns-on-chromium-and-ffmpeg).

## Chromium

Checkout `437456114573263c989fa4ca004f6849a62d40df` contributed 3,744 files, 33,554,517 bytes and 868,733 lines.

Sample SHA-256 `3ec12721bb3a7bdef51e0dbe2626a1f81e4f635daf303fd2c20eeb7a96a4e78c`

| Pattern | Matching lines | gpp before | gpp now | grep-regex | Speedup |
|---|---:|---:|---:|---:|---:|
| `\b(?:static\s+)?(?:inline\s+)?\w+\s+\w+\([^)]*\)\s*\{` | 4,356 | 382.80 | 17.67 | 45.37 | 2.57x |
| `^\s*#\s*include\s*[<"][^>"]+[>"]` | 41,452 | 20.07 | 15.58 | 18.43 | 1.18x |
| `\b(?:TODO\|FIXME\|XXX\|HACK)\b` | 1,248 | 39.00 | 17.27 | 22.86 | 1.32x |
| `av_(?:malloc\|free\|log)\w*\(` | 0 | 11.89 | 11.94 | 19.47 | 1.63x |
| `\b(?:std\|base\|absl)::(?:vector\|optional\|string\|span)\b` | 15,200 | 41.07 | 24.57 | 30.18 | 1.23x |
| `0x[0-9a-fA-F]{8,}` | 473 | 13.59 | 14.80 | 24.33 | 1.64x |
| `\d+\.\d+\.\d+` | 453 | 44.63 | 14.32 | 21.90 | 1.53x |
| `[A-Z][a-z]+[A-Z]\w*` | 319,316 | 37.25 | 36.36 | 59.99 | 1.65x |
| `\p{L}{4,}` | 657,281 | 18.86 | 18.95 | 43.11 | 2.28x |
| `(\w+)::(\w+)` | 161,904 | 40.25 | 20.36 | 34.07 | 1.67x |
| `\b(?:if\|while)\s*\([^)]*(?:==\|!=\|<=\|>=)[^)]*\)` | 4,080 | 80.04 | 33.68 | 51.07 | 1.52x |
| `-i (?:error\|warning\|failed\|invalid)[^;]{0,48}(?:code\|data\|format)` | 1,134 | 235.73 | 38.77 | 58.85 | 1.52x |
| `^\s*(?:const\s+)?(?:unsigned\s+)?(?:int\|char\|float\|double)\s+\*?\w+\s*=` | 2,421 | 59.48 | 16.39 | 24.04 | 1.47x |
| `\b[A-Z_]{3,}\s*\([^)]*,[^)]*\)` | 20,062 | 100.02 | 33.63 | 57.01 | 1.70x |
| `-i //.*\b(?:bug\|issue\|fix\|workaround)\b` | 259 | 149.81 | 19.96 | 29.60 | 1.48x |
| `\b(?:return\|throw)\s+[^;]{1,80};` | 19,648 | 97.29 | 24.53 | 28.03 | 1.14x |

## FFmpeg

Checkout `f77f966ed096fac80006be3000222e09369536be` contributed 2,196 files, 33,566,411 bytes and 870,592 lines.

Sample SHA-256 `29e9bb430ab737d158cecd1b965f8ecff4ae38d7d3c46753a78fd64f9af03cd4`

| Pattern | Matching lines | gpp before | gpp now | grep-regex | Speedup |
|---|---:|---:|---:|---:|---:|
| `\b(?:static\s+)?(?:inline\s+)?\w+\s+\w+\([^)]*\)\s*\{` | 414 | 309.50 | 17.08 | 33.78 | 1.98x |
| `^\s*#\s*include\s*[<"][^>"]+[>"]` | 13,455 | 19.34 | 12.62 | 16.04 | 1.27x |
| `\b(?:TODO\|FIXME\|XXX\|HACK)\b` | 474 | 34.68 | 17.22 | 24.58 | 1.43x |
| `av_(?:malloc\|free\|log)\w*\(` | 11,856 | 14.05 | 14.53 | 22.20 | 1.53x |
| `\b(?:std\|base\|absl)::(?:vector\|optional\|string\|span)\b` | 12 | 11.28 | 11.28 | 24.23 | 2.15x |
| `0x[0-9a-fA-F]{8,}` | 2,629 | 13.15 | 15.40 | 25.47 | 1.65x |
| `\d+\.\d+\.\d+` | 389 | 44.31 | 14.38 | 21.63 | 1.50x |
| `[A-Z][a-z]+[A-Z]\w*` | 42,178 | 43.99 | 44.84 | 58.68 | 1.31x |
| `\p{L}{4,}` | 553,653 | 27.92 | 27.92 | 46.62 | 1.67x |
| `(\w+)::(\w+)` | 177 | 44.29 | 11.43 | 16.96 | 1.48x |
| `\b(?:if\|while)\s*\([^)]*(?:==\|!=\|<=\|>=)[^)]*\)` | 14,035 | 93.10 | 30.36 | 44.97 | 1.48x |
| `-i (?:error\|warning\|failed\|invalid)[^;]{0,48}(?:code\|data\|format)` | 4,894 | 174.88 | 29.91 | 41.84 | 1.40x |
| `^\s*(?:const\s+)?(?:unsigned\s+)?(?:int\|char\|float\|double)\s+\*?\w+\s*=` | 14,580 | 167.90 | 17.68 | 29.63 | 1.68x |
| `\b[A-Z_]{3,}\s*\([^)]*,[^)]*\)` | 14,829 | 73.81 | 30.32 | 46.38 | 1.53x |
| `-i //.*\b(?:bug\|issue\|fix\|workaround)\b` | 53 | 24.64 | 12.42 | 21.88 | 1.76x |
| `\b(?:return\|throw)\s+[^;]{1,80};` | 28,530 | 73.60 | 18.93 | 25.04 | 1.32x |
