# Mixed workloads, December 15, 2026

The custom engine matched the same lines as grep-regex 0.1.14 for all 108 patterns. Gpp had lower median matching times on 63 and higher times on 45. The median ratio across patterns was 1.32× in gpp's favor. The sum of individual medians was 183.08 ms for gpp and 822.97 ms for grep-regex. A few expensive searches heavily influence that sum. Twenty-one patterns returned no hits.

The [suite](wide.txt) was frozen before tuning and used during development. The results describe this regression suite and may differ on unseen inputs. The generated corpus contains 12,000 lines and 1,903,258 bytes of synthetic JSON, logs and multilingual text. SHA-256 is `8620639da2ef2678c210f9ce8b58d0b5ef30b3afd3cdf7e5a884bca7c02a890f`. Tests ran on an AMD Ryzen 7 PRO 4750G with x86-64 Linux and rustc 1.100.1. [Reproduce the suite](README.md#mixed-workloads-and-stress-checks).

## End-to-end CLI

Times are median milliseconds over nine launches, using one file and a regular temporary file for stdout. All tools produced identical output. The old gpp executable was the locally built release from before this optimization round. Tools were ripgrep 16.0.0 and GNU grep 3.12-modified with extended regexes. Small differences include process startup noise.

| Mode | Pattern | Old gpp | gpp | rg | GNU grep |
|---|---|---:|---:|---:|---:|
| count | `network service` | 1.73 | 1.99 | 2.06 | 2.07 |
| count | `(GET\|POST\|PATCH) /api/` | 1.89 | 2.29 | 2.71 | 2.35 |
| count | `[0-9]{2}:[0-9]{2}:[0-9]{2}` | 3.39 | 4.56 | 3.12 | 2.73 |
| count | `Привіт\|κόσμος\|数据` | 1.80 | 2.15 | 2.46 | 2.54 |
| spans | `([a-z]+)=([0-9]+)` | 8.63 | 3.89 | 3.83 | 45.40 |
| spans | `[0-9]+[.][0-9]+ms` | 9.26 | 4.98 | 3.28 | 35.27 |

## Memory and compilation

For `-o '^(a|aa)+([bz])$'` on one line of 1,100,000 ASCII a characters followed by z and LF, Linux wait4 reported median peak RSS of 115,172 KiB before and 7,984 KiB after the changes, over three processes each. The output matched the original file byte for byte. This measures a single adversarial capture workload. The ordered fallback covers regular programs. Backreferences and lookarounds still use the general interpreter with a step limit.

Gpp compilation took a median of 6.87 µs across the suite, summing to 1.33 ms. The preceding measurement before sharing repeated character classes and adding anchored checks was 8.16 µs and 3.37 ms. Compilation excludes lazy state construction. The CLI measurements include it.

## Raw matching

The timer covers per-line boolean matching and collecting matching line numbers. Each pattern ran on one worker, with a 4,096-line warm-up and five timed passes in alternating engine order. Each compile time is the median of nine warm constructions. Ratios above one favor gpp. The largest remaining relative losses include case-insensitive accented alternatives and non-boundary assertions.

| ID | Pattern | Hits | gpp compile µs | grep-regex ms | gpp ms | Ratio |
|---|---|---:|---:|---:|---:|---:|
| 1 | `^(?:INFO\|WARN\|DEBUG\|ERROR)\s+` | 4000 | 7.61 | 0.55 | 0.43 | 1.260x |
| 2 | `\b(?:GET\|POST\|PUT\|DELETE\|PATCH)\s+/\S+` | 4000 | 12.33 | 0.75 | 1.73 | 0.434x |
| 3 | `\b[45][0-9]{2}\b` | 4887 | 3.00 | 1.30 | 1.79 | 0.727x |
| 4 | `\b(?:\d{1,3}\.){3}\d{1,3}\b` | 4000 | 7.80 | 34.66 | 1.97 | 17.591x |
| 5 | `\d{4}-\d\d-\d\d[T ]\d\d:\d\d` | 4000 | 11.77 | 0.48 | 0.28 | 1.703x |
| 6 | `\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?` | 4000 | 9.83 | 1.35 | 2.75 | 0.491x |
| 7 | `\b[0-9]+(?:\.\d+)?(?:ms\|us\|s)\b` | 4000 | 5.46 | 3.23 | 4.08 | 0.791x |
| 8 | `\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b` | 0 | 12.19 | 1.28 | 1.00 | 1.279x |
| 9 | `\buser(?:name\|_id)?[=:]\w+` | 4000 | 9.25 | 0.79 | 2.19 | 0.358x |
| 10 | `(?i)timeout\|denied\|refused\|failed` | 0 | 10.54 | 0.62 | 0.40 | 1.566x |
| 11 | `[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}` | 0 | 6.94 | 0.26 | 0.15 | 1.698x |
| 12 | `https?://[^\s"]+` | 0 | 2.16 | 0.34 | 0.23 | 1.477x |
| 13 | `\bHTTP/[12](?:\.\d)?` | 4000 | 4.46 | 0.43 | 0.64 | 0.678x |
| 14 | `/(?:api\|v[0-9]+)/[\w/-]+` | 8000 | 17.88 | 0.80 | 0.30 | 2.701x |
| 15 | `\b[a-f0-9]{16,64}\b` | 4000 | 18.86 | 34.45 | 4.26 | 8.090x |
| 16 | `(?:^\|\s)\w+=[^ ]+` | 4000 | 18.29 | 0.50 | 0.72 | 0.698x |
| 17 | `\[[A-Z]+\]\s+\w+` | 0 | 7.58 | 0.38 | 0.86 | 0.442x |
| 18 | `\b(?:pid\|tid)=\d+` | 4000 | 5.09 | 0.59 | 0.97 | 0.607x |
| 19 | `[^ /]+/[^ /]+/[^ /]+` | 8000 | 5.73 | 1.08 | 0.79 | 1.361x |
| 20 | `\b\w+(?:\.\w+){2,}\b` | 4000 | 16.00 | 32.24 | 1.90 | 17.002x |
| 21 | `^\{.*\}$` | 4000 | 2.25 | 1.45 | 0.76 | 1.912x |
| 22 | `"(?:id\|user\|name)"\s*:` | 0 | 6.35 | 0.91 | 2.64 | 0.344x |
| 23 | `"[^"]+"\s*:\s*"[^"]*"` | 4000 | 7.27 | 0.84 | 0.58 | 1.468x |
| 24 | `"[^"]+"\s*:\s*-?\d+` | 4000 | 6.72 | 0.41 | 0.21 | 1.933x |
| 25 | `:\s*(?:true\|false\|null)\b` | 4000 | 7.17 | 0.59 | 0.84 | 0.709x |
| 26 | `\[(?:\d+,\s*)*\d+\]` | 4000 | 7.09 | 0.40 | 0.24 | 1.648x |
| 27 | `"(?:[^"\\]\|\\.)*"` | 4000 | 4.08 | 0.38 | 0.21 | 1.825x |
| 28 | `\{[^{}]{0,180}\}` | 4000 | 7.79 | 1.53 | 2.66 | 0.578x |
| 29 | `"(\w+)":\s*\[` | 4000 | 7.62 | 0.66 | 0.69 | 0.953x |
| 30 | `"\w+_\w+":` | 4000 | 11.25 | 0.39 | 0.25 | 1.589x |
| 31 | `(?:^\|,)\s*"[^"]+":` | 4000 | 6.34 | 0.56 | 0.45 | 1.245x |
| 32 | `"status"\s*:\s*[25]\d\d` | 3182 | 4.00 | 0.45 | 0.47 | 0.952x |
| 33 | `\b(?:ok\|error\|pending)\b` | 4000 | 6.21 | 0.68 | 2.11 | 0.322x |
| 34 | `\b\d+(?:\.\d+)?[Ee][+-]?\d+` | 260 | 6.72 | 37.91 | 4.26 | 8.901x |
| 35 | `"(?:host\|path\|url\|message\|tags)"` | 4000 | 11.71 | 0.51 | 0.38 | 1.348x |
| 36 | `(?:,\s*){1,3}"` | 4000 | 3.62 | 0.36 | 0.19 | 1.897x |
| 37 | `"[^"]{3,32}"\s*:` | 4000 | 26.46 | 0.38 | 0.28 | 1.355x |
| 38 | `[}\]]\s*$` | 4000 | 2.82 | 0.38 | 1.04 | 0.367x |
| 39 | `\b[0-9]{1,3}(?:,[0-9]{3})+\b` | 0 | 6.79 | 5.32 | 2.63 | 2.020x |
| 40 | `\b(?:[0-9A-F]{2}:){5}[0-9A-F]{2}\b` | 0 | 6.59 | 36.05 | 3.29 | 10.970x |
| 41 | `\p{L}+[’']\p{L}+` | 0 | 75.44 | 2.97 | 4.32 | 0.689x |
| 42 | `\b\p{Lu}\p{Ll}{2,}\b` | 5050 | 16.21 | 23.99 | 3.36 | 7.140x |
| 43 | `\p{L}+(?:-\p{L}+)+` | 0 | 75.92 | 0.37 | 1.01 | 0.366x |
| 44 | `\p{L}{6,12}\b` | 12000 | 44.72 | 4.77 | 1.15 | 4.150x |
| 45 | `\b\w{12,}\b` | 6769 | 13.23 | 43.23 | 4.34 | 9.963x |
| 46 | `\b\p{L}+\s+\p{L}+\b` | 10764 | 78.70 | 23.81 | 3.13 | 7.599x |
| 47 | `\p{N}{2,}` | 8900 | 6.68 | 1.16 | 1.21 | 0.959x |
| 48 | `[^\x00-\x7F]+` | 7444 | 1.63 | 2.27 | 2.79 | 0.812x |
| 49 | `[α-ωΑ-Ω]{2,}` | 1386 | 1.73 | 0.38 | 0.29 | 1.313x |
| 50 | `[А-Яа-яЁёІіЇїЄє]+` | 1470 | 2.17 | 0.39 | 0.29 | 1.359x |
| 51 | `[一-鿿]{2,}` | 2769 | 1.49 | 2.73 | 3.83 | 0.712x |
| 52 | `[ぁ-んァ-ヶ]+` | 1451 | 2.14 | 0.67 | 0.78 | 0.860x |
| 53 | `[א-ת]+` | 1420 | 2.03 | 0.61 | 0.53 | 1.147x |
| 54 | `[ء-ي]+` | 1420 | 2.05 | 0.60 | 0.47 | 1.270x |
| 55 | `[٠-٩]+` | 1420 | 2.02 | 0.67 | 0.60 | 1.123x |
| 56 | `[😀-🙏]` | 1478 | 1.72 | 0.59 | 0.58 | 1.024x |
| 57 | `(?i)привіт\|київ\|світ` | 1470 | 8.60 | 0.76 | 0.57 | 1.328x |
| 58 | `(?i)café\|naïve\|résumé` | 1425 | 8.57 | 1.02 | 4.65 | 0.220x |
| 59 | `(?i)συν\|κόσμος` | 1386 | 5.94 | 0.79 | 1.01 | 0.784x |
| 60 | `(?i)straße\|über` | 1478 | 4.26 | 0.48 | 1.12 | 0.430x |
| 61 | `\b\w+\b\s*[!?。]` | 6762 | 11.23 | 31.36 | 3.31 | 9.476x |
| 62 | `^\p{L}.*[.!?]$` | 2004 | 41.61 | 2.99 | 0.78 | 3.832x |
| 63 | `\p{L}+[,:;]\s*` | 4944 | 67.38 | 2.38 | 2.32 | 1.026x |
| 64 | `\b(?:the\|an?\|and\|of\|for\|in)\b` | 1478 | 6.55 | 3.68 | 4.13 | 0.892x |
| 65 | `(?i)\b(?:is\|was\|will\|can\|does)\b` | 1469 | 7.65 | 3.00 | 4.01 | 0.749x |
| 66 | `\b[A-Z][a-z]+(?: [A-Z][a-z]+)+` | 0 | 4.83 | 33.88 | 4.34 | 7.806x |
| 67 | `(?:\w+\s+){3,6}\w+` | 8984 | 19.47 | 2.82 | 3.51 | 0.801x |
| 68 | `[[:alpha:]]+[[:digit:]]+` | 8000 | 2.79 | 1.48 | 1.57 | 0.940x |
| 69 | `\b\w*ing\b` | 1469 | 11.29 | 44.56 | 0.42 | 106.304x |
| 70 | `\b\w*(?:tion\|ment\|ness)\b` | 0 | 19.38 | 48.75 | 0.61 | 80.421x |
| 71 | `[^.!?]{8,}[.!?]` | 10764 | 6.32 | 1.65 | 2.57 | 0.642x |
| 72 | `\b(?:[A-Za-z]\.){2,}` | 0 | 3.48 | 34.97 | 2.53 | 13.846x |
| 73 | `\([^)]+\)` | 0 | 3.15 | 0.31 | 0.15 | 2.052x |
| 74 | `\S+\s+\S+\s+\S+` | 11760 | 6.66 | 1.03 | 0.64 | 1.627x |
| 75 | `\B[aeiou]{2,}\B` | 6757 | 1.26 | 1.06 | 3.74 | 0.285x |
| 76 | `(?i)\bk[a-z]{1,24}s\b` | 0 | 17.35 | 1.30 | 2.88 | 0.453x |
| 77 | `\b\w{2,5}(?:-\w{2,5}){1,3}\b` | 4000 | 19.02 | 0.50 | 0.26 | 1.948x |
| 78 | `\w+\s*[—–-]\s*\w+` | 5425 | 17.34 | 2.31 | 3.78 | 0.611x |
| 79 | `\b\p{L}{2,}\d+\b` | 4000 | 43.07 | 46.05 | 4.45 | 10.360x |
| 80 | `\p{L}*\p{N}+\p{L}+` | 4000 | 80.22 | 2.20 | 3.52 | 0.626x |
| 81 | `^(?:a\|aa)+[bZ]$` | 0 | 3.78 | 1.40 | 0.16 | 8.796x |
| 82 | `^(?:a+)+[bZ]$` | 0 | 2.92 | 1.36 | 0.16 | 8.273x |
| 83 | `(?:[A-Za-z]+[ .]?){2,8}[!?]` | 1469 | 11.27 | 2.92 | 4.12 | 0.709x |
| 84 | `\b(?:\w{1,5}\s+){2,9}\w+\b` | 9957 | 16.96 | 56.93 | 3.07 | 18.558x |
| 85 | `(?:[a-z]\|[a-z][0-9]){4,14}\b` | 10496 | 20.86 | 6.43 | 0.54 | 11.929x |
| 86 | `^[^,]{1,256},[^,]+,` | 4061 | 10.65 | 1.09 | 1.74 | 0.624x |
| 87 | `^.{0,128}[0-9]{3}$` | 0 | 4.04 | 4.11 | 1.28 | 3.210x |
| 88 | `\b\w{5,120}\d{2,}\b` | 3988 | 14.56 | 64.10 | 4.08 | 15.714x |
| 89 | `\d(?:[\s.-]?\d){7,14}` | 4000 | 10.85 | 2.20 | 3.50 | 0.629x |
| 90 | `[[:xdigit:]]{6,10}` | 4000 | 4.56 | 3.02 | 4.26 | 0.709x |
| 91 | `(?:^\|\W)(\w+)(?:$\|\W)` | 12000 | 39.66 | 0.45 | 0.55 | 0.832x |
| 92 | `\b\w+(?:[/.:_-]\w+){1,8}` | 8000 | 18.89 | 25.02 | 1.34 | 18.685x |
| 93 | `(?:^\|\s)\S{10,100}(?:\s\|$)` | 9773 | 7.54 | 1.23 | 1.71 | 0.720x |
| 94 | `\b(\w+)-(\w+)\b` | 4000 | 14.88 | 0.40 | 0.24 | 1.659x |
| 95 | `([A-Z]+)\s+(\d+)` | 4000 | 4.30 | 2.20 | 1.42 | 1.549x |
| 96 | `(.{3,8})=(\S+)` | 4000 | 6.73 | 2.75 | 0.71 | 3.857x |
| 97 | `\b([0-9]+)([a-z]+)\b` | 4000 | 3.31 | 3.79 | 4.15 | 0.914x |
| 98 | `\b\w{3}(?:\w{2}){2,8}\b` | 11448 | 20.35 | 12.99 | 1.42 | 9.176x |
| 99 | `\b[a-z]+(?:[A-Z][a-z]+){1,5}\b` | 0 | 6.76 | 35.95 | 4.45 | 8.073x |
| 100 | `(?:\d+\|[[:alpha:]]+){2,}[.:]` | 9040 | 7.31 | 1.89 | 2.88 | 0.654x |
| 101 | `(?i)network` | 4000 | 1.52 | 0.65 | 0.39 | 1.657x |
| 102 | `(?i)request` | 4000 | 1.80 | 0.65 | 0.42 | 1.533x |
| 103 | `(?i)service` | 5478 | 1.80 | 0.74 | 0.90 | 0.825x |
| 104 | `(?:error\|warning\|critical\|fatal\|panic)` | 0 | 3.60 | 0.33 | 0.76 | 0.429x |
| 105 | `(?:GET\|PUT\|POST\|HEAD\|PATCH\|DELETE)` | 4000 | 3.38 | 0.36 | 0.76 | 0.472x |
| 106 | `[a-z]{9}` | 0 | 0.82 | 2.97 | 0.41 | 7.329x |
| 107 | `[0-9]{3,6}` | 8000 | 0.84 | 0.53 | 0.27 | 1.951x |
| 108 | `[A-Z]+` | 7972 | 0.64 | 1.73 | 0.22 | 8.047x |
