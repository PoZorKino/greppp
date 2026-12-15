# Full-repository raw matching

On December 14, 2026, we ran 32 regular expressions over 117,004,338 lines. Both engines selected the same lines on every measured pass. The table gives equal weight to each pattern, including patterns with zero hits. Speedup is grep-regex time divided by gpp time. Higher than 1 favors gpp.

The comparison uses the public boolean matching paths, including each engine’s internal literal filters, DFA and fallbacks. It excludes regex compilation, line splitting, disk access, the gpp index and output formatting. The timer includes collecting line numbers. These measurements describe this pattern suite and corpus, and cannot isolate VM instruction speed.

Hardware was an AMD Ryzen 7 PRO 4750G running x86-64 Linux with rustc 1.100.1 and grep-regex 0.1.14. Six workers ran independent patterns concurrently. A single worker compared both engines for each pattern. The timings below are medians of three passes, alternating order by block and pass after a 4,096-line warm-up. Contention can affect absolute times and small differences. See [reproduction instructions](README.md#full-repositories).

| Checkout | Text files | Lines | gpp wins | Median speedup | Smallest speedup | Zero-hit patterns |
|---|---|---|---|---|---|---|
| Chromium | 479,367 | 69,971,784 | 32/32 | 1.53× | 1.06× | 5 |
| FFmpeg | 11,836 | 2,435,594 | 32/32 | 1.58× | 1.19× | 5 |
| Linux | 97,246 | 44,596,960 | 32/32 | 1.59× | 1.26× | 0 |

## Changes and isolated check

The initial single-pass screen flagged case-insensitive `struct` on Chromium and FFmpeg. The x86-64 scanner now checks the last 16 candidate positions together when possible. It retains the Unicode fallback for long s and Kelvin sign. For patterns such as `[A-Z][a-z]+[A-Z]\w*`, the DFA can skip directly to the first possible starting byte when all starts form one ASCII range.

The screen used one pass and six workers, so treat its ratios as directional. The last column reruns just `-i struct` with three passes and one worker to check the result without competing patterns.

| Checkout | Initial screen | Final suite | Isolated final |
|---|---|---|---|
| Chromium | 0.964× | 1.442× | 1.461× |
| FFmpeg | 0.989× | 1.466× | 1.495× |
| Linux | 1.195× | 1.634× | 1.601× |

## Chromium

Checkout `437456114573263c989fa4ca004f6849a62d40df` contributed 3,289,483,371 bytes from 479,367 files. The scan skipped 287 nonregular entries, 937 empty files and 44,574 files containing NUL.

Corpus SHA-256 `1aa95fba09e934993995e807e607abbd50dc5e4bea07b690bb29c01ad197afb5`

| ID | Pattern | Matching lines | grep-regex ms | gpp ms | Speedup |
|---|---|---|---|---|---|
| 1 | `\b(?:static\s+)?(?:inline\s+)?\w+\s+\w+\([^)]*\)\s*\{` | 488,892 | 3502.74 | 2717.61 | 1.289× |
| 2 | `^\s*#\s*include\s*[<"][^>"]+[>"]` | 1,531,745 | 1523.87 | 1266.57 | 1.203× |
| 3 | `\b(?:TODO\|FIXME\|XXX\|HACK)\b` | 73,269 | 2167.60 | 1603.10 | 1.352× |
| 4 | `av_(?:malloc\|free\|log)\w*\(` | 12 | 1859.69 | 1186.68 | 1.567× |
| 5 | `\b(?:std\|base\|absl)::(?:vector\|optional\|string\|span)\b` | 616,050 | 2447.38 | 1880.06 | 1.302× |
| 6 | `0x[0-9a-fA-F]{8,}` | 132,342 | 1927.56 | 1205.07 | 1.600× |
| 7 | `\d+\.\d+\.\d+` | 136,819 | 2440.63 | 2134.28 | 1.144× |
| 8 | `[A-Z][a-z]+[A-Z]\w*` | 18,156,424 | 5620.25 | 2681.00 | 2.096× |
| 9 | `\p{L}{4,}` | 52,410,399 | 3238.84 | 1488.41 | 2.176× |
| 10 | `(\w+)::(\w+)` | 6,998,699 | 2365.17 | 1695.48 | 1.395× |
| 11 | `\b(?:if\|while)\s*\([^)]*(?:==\|!=\|<=\|>=)[^)]*\)` | 260,474 | 3821.28 | 2897.21 | 1.319× |
| 12 | `-i (?:error\|warning\|failed\|invalid)[^;]{0,48}(?:code\|data\|format)` | 73,622 | 5258.03 | 3506.03 | 1.500× |
| 13 | `^\s*(?:const\s+)?(?:unsigned\s+)?(?:int\|char\|float\|double)\s+\*?\w+\s*=` | 123,065 | 2151.06 | 1325.39 | 1.623× |
| 14 | `\b[A-Z_]{3,}\s*\([^)]*,[^)]*\)` | 928,255 | 5326.50 | 3044.94 | 1.749× |
| 15 | `-i //.*\b(?:bug\|issue\|fix\|workaround)\b` | 13,557 | 2991.09 | 1916.72 | 1.561× |
| 16 | `\b(?:return\|throw)\s+[^;]{1,80};` | 1,060,799 | 2395.03 | 2239.93 | 1.069× |
| 17 | `kmem_cache_alloc_node` | 0 | 1338.92 | 1071.77 | 1.249× |
| 18 | `copy_from_user\|copy_to_user` | 0 | 1923.54 | 1152.83 | 1.669× |
| 19 | `copy_from_user\|copy_to_user\|copy_from_iter\|copy_to_iter` | 0 | 1898.11 | 1141.83 | 1.662× |
| 20 | `-i kmem_cache` | 0 | 2251.48 | 1585.97 | 1.420× |
| 21 | `-i struct` | 340,881 | 2456.28 | 1703.57 | 1.442× |
| 22 | `[0-9]{10}` | 3,069,106 | 3888.91 | 901.59 | 4.313× |
| 23 | `spin_lock_irqsave\(&.*->lock` | 0 | 1720.13 | 1091.76 | 1.576× |
| 24 | `struct [a-z_]+` | 42,087 | 1947.79 | 1211.20 | 1.608× |
| 25 | `[a-zA-Z_][a-zA-Z_0-9]*` | 54,376,644 | 3820.78 | 1131.14 | 3.378× |
| 26 | `\bstruct\b` | 131,221 | 1904.52 | 1218.88 | 1.563× |
| 27 | `^\s*#\s*include` | 1,532,251 | 1693.44 | 1192.44 | 1.420× |
| 28 | `[0-9]+` | 14,194,866 | 2862.05 | 1104.16 | 2.592× |
| 29 | `\w+\(` | 17,207,085 | 3321.95 | 2827.54 | 1.175× |
| 30 | `(?:int\|long\|void)\s+\w+` | 1,544,176 | 2605.01 | 2449.45 | 1.064× |
| 31 | `^\s*$` | 8,131,877 | 2847.74 | 1774.74 | 1.605× |
| 32 | `[A-Z]{2,}_[A-Z]+` | 4,931,817 | 2980.56 | 2110.21 | 1.412× |

## FFmpeg

Checkout `f77f966ed096fac80006be3000222e09369536be` contributed 95,819,711 bytes from 11,836 files. The scan skipped 0 nonregular entries, 3 empty files and 1 files containing NUL.

Corpus SHA-256 `753faa3d27535ae0f2168e65548459bb38c1b4d642a90a430d994ae34efa16e9`

| ID | Pattern | Matching lines | grep-regex ms | gpp ms | Speedup |
|---|---|---|---|---|---|
| 1 | `\b(?:static\s+)?(?:inline\s+)?\w+\s+\w+\([^)]*\)\s*\{` | 1,082 | 132.46 | 68.01 | 1.948× |
| 2 | `^\s*#\s*include\s*[<"][^>"]+[>"]` | 30,341 | 48.67 | 39.20 | 1.242× |
| 3 | `\b(?:TODO\|FIXME\|XXX\|HACK)\b` | 1,215 | 108.79 | 72.94 | 1.491× |
| 4 | `av_(?:malloc\|free\|log)\w*\(` | 26,209 | 61.57 | 42.14 | 1.461× |
| 5 | `\b(?:std\|base\|absl)::(?:vector\|optional\|string\|span)\b` | 15 | 110.68 | 52.71 | 2.100× |
| 6 | `0x[0-9a-fA-F]{8,}` | 97,597 | 102.92 | 72.26 | 1.424× |
| 7 | `\d+\.\d+\.\d+` | 2,391 | 66.16 | 46.55 | 1.421× |
| 8 | `[A-Z][a-z]+[A-Z]\w*` | 99,605 | 171.51 | 70.84 | 2.421× |
| 9 | `\p{L}{4,}` | 1,538,328 | 148.21 | 87.83 | 1.687× |
| 10 | `(\w+)::(\w+)` | 319 | 80.34 | 54.13 | 1.484× |
| 11 | `\b(?:if\|while)\s*\([^)]*(?:==\|!=\|<=\|>=)[^)]*\)` | 31,207 | 163.83 | 106.51 | 1.538× |
| 12 | `-i (?:error\|warning\|failed\|invalid)[^;]{0,48}(?:code\|data\|format)` | 10,475 | 125.57 | 81.21 | 1.546× |
| 13 | `^\s*(?:const\s+)?(?:unsigned\s+)?(?:int\|char\|float\|double)\s+\*?\w+\s*=` | 32,996 | 83.77 | 53.27 | 1.573× |
| 14 | `\b[A-Z_]{3,}\s*\([^)]*,[^)]*\)` | 33,194 | 168.74 | 105.91 | 1.593× |
| 15 | `-i //.*\b(?:bug\|issue\|fix\|workaround)\b` | 87 | 64.94 | 39.14 | 1.659× |
| 16 | `\b(?:return\|throw)\s+[^;]{1,80};` | 62,137 | 72.61 | 53.48 | 1.358× |
| 17 | `kmem_cache_alloc_node` | 0 | 42.91 | 35.92 | 1.195× |
| 18 | `copy_from_user\|copy_to_user` | 0 | 62.65 | 36.99 | 1.694× |
| 19 | `copy_from_user\|copy_to_user\|copy_from_iter\|copy_to_iter` | 0 | 60.80 | 36.75 | 1.654× |
| 20 | `-i kmem_cache` | 0 | 110.40 | 67.84 | 1.627× |
| 21 | `-i struct` | 13,323 | 79.91 | 54.50 | 1.466× |
| 22 | `[0-9]{10}` | 11,356 | 238.20 | 35.34 | 6.740× |
| 23 | `spin_lock_irqsave\(&.*->lock` | 0 | 58.02 | 37.24 | 1.558× |
| 24 | `struct [a-z_]+` | 2,450 | 72.08 | 44.79 | 1.609× |
| 25 | `[a-zA-Z_][a-zA-Z_0-9]*` | 1,823,342 | 153.36 | 58.34 | 2.629× |
| 26 | `\bstruct\b` | 8,777 | 79.68 | 47.07 | 1.693× |
| 27 | `^\s*#\s*include` | 30,354 | 83.85 | 57.98 | 1.446× |
| 28 | `[0-9]+` | 1,093,111 | 118.27 | 36.70 | 3.223× |
| 29 | `\w+\(` | 386,712 | 116.77 | 84.96 | 1.374× |
| 30 | `(?:int\|long\|void)\s+\w+` | 130,589 | 85.27 | 58.72 | 1.452× |
| 31 | `^\s*$` | 275,217 | 104.16 | 61.72 | 1.688× |
| 32 | `[A-Z]{2,}_[A-Z]+` | 263,503 | 111.33 | 60.13 | 1.851× |

## Linux

Checkout `0c2bc7e77f8a46125d6da37a048612fe7dd4be24` contributed 1,677,770,742 bytes from 97,246 files. The scan skipped 106 nonregular entries, 41 empty files and 5 files containing NUL.

Corpus SHA-256 `ce354065c6a9e7b2f6aa521a6928083be7843780ebe77eaafe0654686e410f17`

| ID | Pattern | Matching lines | grep-regex ms | gpp ms | Speedup |
|---|---|---|---|---|---|
| 1 | `\b(?:static\s+)?(?:inline\s+)?\w+\s+\w+\([^)]*\)\s*\{` | 11,689 | 1729.13 | 798.37 | 2.166× |
| 2 | `^\s*#\s*include\s*[<"][^>"]+[>"]` | 446,220 | 1162.74 | 746.42 | 1.558× |
| 3 | `\b(?:TODO\|FIXME\|XXX\|HACK)\b` | 13,303 | 1383.99 | 880.36 | 1.572× |
| 4 | `av_(?:malloc\|free\|log)\w*\(` | 7 | 1181.55 | 739.39 | 1.598× |
| 5 | `\b(?:std\|base\|absl)::(?:vector\|optional\|string\|span)\b` | 1 | 1387.90 | 678.32 | 2.046× |
| 6 | `0x[0-9a-fA-F]{8,}` | 2,177,537 | 1349.03 | 1008.57 | 1.338× |
| 7 | `\d+\.\d+\.\d+` | 19,913 | 1128.44 | 756.12 | 1.492× |
| 8 | `[A-Z][a-z]+[A-Z]\w*` | 697,830 | 3057.75 | 1819.36 | 1.681× |
| 9 | `\p{L}{4,}` | 31,649,593 | 1805.33 | 901.10 | 2.003× |
| 10 | `(\w+)::(\w+)` | 35,589 | 1003.81 | 699.88 | 1.434× |
| 11 | `\b(?:if\|while)\s*\([^)]*(?:==\|!=\|<=\|>=)[^)]*\)` | 330,265 | 1860.18 | 1273.63 | 1.461× |
| 12 | `-i (?:error\|warning\|failed\|invalid)[^;]{0,48}(?:code\|data\|format)` | 22,108 | 2487.23 | 1173.11 | 2.120× |
| 13 | `^\s*(?:const\s+)?(?:unsigned\s+)?(?:int\|char\|float\|double)\s+\*?\w+\s*=` | 117,669 | 1234.98 | 802.76 | 1.538× |
| 14 | `\b[A-Z_]{3,}\s*\([^)]*,[^)]*\)` | 647,796 | 1878.51 | 1255.38 | 1.496× |
| 15 | `-i //.*\b(?:bug\|issue\|fix\|workaround)\b` | 262 | 1159.88 | 699.23 | 1.659× |
| 16 | `\b(?:return\|throw)\s+[^;]{1,80};` | 1,111,393 | 1331.63 | 966.45 | 1.378× |
| 17 | `kmem_cache_alloc_node` | 48 | 711.53 | 565.53 | 1.258× |
| 18 | `copy_from_user\|copy_to_user` | 7,341 | 1068.72 | 642.66 | 1.663× |
| 19 | `copy_from_user\|copy_to_user\|copy_from_iter\|copy_to_iter` | 7,751 | 1093.50 | 657.60 | 1.663× |
| 20 | `-i kmem_cache` | 5,373 | 1295.25 | 915.75 | 1.414× |
| 21 | `-i struct` | 2,552,741 | 1685.97 | 1031.84 | 1.634× |
| 22 | `[0-9]{10}` | 66,956 | 2797.06 | 518.43 | 5.395× |
| 23 | `spin_lock_irqsave\(&.*->lock` | 5,244 | 997.45 | 642.46 | 1.553× |
| 24 | `struct [a-z_]+` | 2,417,889 | 1300.88 | 778.27 | 1.672× |
| 25 | `[a-zA-Z_][a-zA-Z_0-9]*` | 33,956,772 | 1969.11 | 523.39 | 3.762× |
| 26 | `\bstruct\b` | 2,454,450 | 1229.04 | 806.11 | 1.525× |
| 27 | `^\s*#\s*include` | 446,332 | 973.01 | 699.68 | 1.391× |
| 28 | `[0-9]+` | 18,169,789 | 1928.09 | 613.76 | 3.141× |
| 29 | `\w+\(` | 7,234,202 | 1710.63 | 1185.32 | 1.443× |
| 30 | `(?:int\|long\|void)\s+\w+` | 1,486,977 | 1486.39 | 1046.47 | 1.420× |
| 31 | `^\s*$` | 5,580,285 | 1501.14 | 875.45 | 1.715× |
| 32 | `[A-Z]{2,}_[A-Z]+` | 11,904,068 | 2554.94 | 1037.41 | 2.463× |
