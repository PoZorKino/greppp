<sup>note for future: no, there will not be a cryptocoin that is associated with greppp.</sup>

# greppp

**all versions before 1.2.0 are deprecated** (0.1.0, 0.2.0, 0.3.0, 0.4.0, 1.0.0, 1.0.1 and 1.1.0). upgrade to [1.3.0](https://github.com/PoZorKino/greppp/releases/tag/v1.3.0) or newer.

indexed grep, file finder and search-and-replace. `gpp` uses a trigram index to skip files that cannot match. `tests/parity.sh` checks search output against ripgrep.

the first search scans files and starts indexing in the background. the daemon keeps the index up to date. `GPP_NO_DAEMON=1` disables the daemon. `gpp` never auto-indexes `~` or `/`.

```sh
gpp 'sendRequest\(.*TL_'
gpp -i -w nullptr
gpp --no-index -n needle .
tail -f app.log | gpp -n 'ERROR|WARN'
gpp replace old_name new_name --dry-run
gpp find invoice pdf
gpp du -d 2
gpp fsmonitor --install
```

## install

```sh
cargo install greppp
```

arch linux:
```sh
git clone https://github.com/PoZorKino/greppp && cd greppp/contrib/aur && makepkg -si
systemctl --user enable --now gpp-daemon
```

systemd user service (for `cargo install`):
```sh
mkdir -p ~/.config/systemd/user
curl -sL https://raw.githubusercontent.com/PoZorKino/greppp/main/contrib/gpp-daemon.service | sed "s|/usr/bin/gpp|$HOME/.cargo/bin/gpp|" > ~/.config/systemd/user/gpp-daemon.service
systemctl --user enable --now gpp-daemon
```

windows builds with `cargo install` and uses the NTFS USN journal if available (needs admin to enable a journal if the drive doesn't have one).

## commands

| command | what it does |
|---|---|
| `gpp <pattern> [path...]` | search files or stdin with `rg`-style flags, `--no-index`, `--fresh` and `--stats`. invalid regex falls back to a literal |
| `gpp replace <pat> <rep> [path...]` | in-place replace on candidate files (`$1`/`${name}`, `--dry-run`) |
| `gpp find <words>` | Everything-style filename search (`-E` whole index, `-t`, `-x`, `--size`, `--changed`, `-g`, `--regex`) |
| `gpp du [dir]` | disk usage from the names index (`-d`, `--apparent`, `-n`) |
| `gpp fsmonitor --install` | hook `git status` into the daemon |
| `gpp index [dir]` | build or refresh index (`--full`, `--repack`, `--legacy`, `--mem-mb`, `--hidden`, `--no-ignore`) |
| `gpp daemon [dir...]` | run watcher in foreground |
| `gpp list` / `gpp forget [dir]` | show or delete indexes (`--all`) |

run `gpp --help` for the full flag list. config: `~/.config/gpp/config` (`$GPP_CONFIG_PATH`). indexes: `~/.cache/gpp` (`%LOCALAPPDATA%\gpp` on windows, `$GPP_INDEX_DIR`).

## search behavior

Piped input is searched as complete lines arrive. By default, line-by-line searches stop at the first NUL byte and keep complete lines before it. Use `-a` to search through NUL bytes. Use `-` as the only path to select stdin explicitly. `-q` and `-l` stop at the first matching line. `-m` stops after the requested matches and any trailing context. Counts print at the limit or EOF. For line-by-line searches, memory use depends on the longest line and requested context.

With `-U`, matches can span reads and lines. `tail -f app.log | gpp -Un 'ERROR\nDetails:'` prints both lines as soon as the second line is complete. `\A` can match at the start of the stream. `\z` needs EOF to confirm the end. The search drops earlier lines as they stop being candidates.

Greedy matches can grow as more input arrives. Plain output can print lines already known to match. Replacements, highlighting, JSON and `-o` may need the final match boundary. Unbounded patterns and lookbehinds can retain more input. Use a lazy repeat like `(?s)BEGIN.*?END` to stop at the first delimiter.

Search and indexing respect `.gitignore`, `.ignore` and `.rgignore`. The daemon refreshes the index when these rules change. Use `gpp index --no-ignore` to include ignored files.

## indexing

for a one-off search, `gpp --no-index -n needle .` scans the files on disk and skips both the index and daemon startup. `gpp --no-index --files` lists the files directly. file listings include binary files and files over 256 MiB, even when their contents are skipped. both modes respect ignore rules. on a direct scan, an explicit `-g` pattern can include ignored files. omit `--fresh` when using `--no-index`.

`--stats` shows the trigram query and how many files still need a search. the index can narrow down small optional groups like `km(?:em)?_cache`, class repeats like `[A-Z]+ms` and required text in positive lookarounds. the regex engine checks the final matches.

on linux, indexing saves directory metadata. after downtime, `gpp index`, `--fresh` and daemon startup check known files for edits and list changed directories to discover new paths. editing a file can leave its directory timestamp unchanged, so file metadata checks still scale with the number of indexed files. changed ignore rules, missing checkpoints and unsupported layouts trigger a full walk.

new indexes are compact by default. filename caches store a shared directory prefix for consecutive entries and pack common file sizes, allocation and timestamps. the content index chooses between delta bytes, bit-packed gaps and bitmaps for each trigram.

`gpp index --repack .` converts the existing content and filename caches rooted at the current directory. it preserves their age and does not scan source files. use the absolute path for an offline root. stop any daemon watching that root before repacking.

**greppp 1.1.0 cannot read the new formats.** this build reads older indexes. before downgrading, run `gpp index --repack --legacy .` at each index root with the new binary. `gpp index --legacy .` selects the old content format. set `GPP_LEGACY_CACHE=1` for legacy content and filename builds, including automatic refreshes. an explicit `--compact` overrides this setting for the index command.

## cpu usage

automatic indexing and the daemon use up to two workers per pool by default and run at lower priority on unix. on linux, greppp checks the ten-second cpu pressure average at startup and the daemon checks again every five seconds for directory walks. at 20% pressure it halves the worker budget, and at 50% it uses a quarter, rounded up.

`GPP_THREADS=2` sets a fixed worker count per pool. `GPP_BACKGROUND_THREADS=1` overrides it for background work and automatic filename refreshes. `GPP_NO_DAEMON=1` disables daemon startup. a first search can still start a one-off index build.

without a daemon, `find` and `du` check for stale filename indexes after 30 seconds. a subfolder query then scans just that folder and leaves the parent index alone. `--fresh` refreshes the whole index. `find -E` searches the whole index and refreshes it when stale.

## benchmarks

### 1.3.0

[seven searches without an index](https://github.com/PoZorKino/greppp/blob/v1.3.0/tools/matcher-bench/README.md#plain-searches-since-120) took 19–39% less time than 1.2.0 on the linux kernel and chromium during 1.3.0 development. the median drop in cpu time was 22%. gpp took less time than ripgrep on 7 of 7 searches in this run.

on chromium, [listing 523,000 files](https://github.com/PoZorKino/greppp/blob/v1.3.0/tools/matcher-bench/README.md#listing-files) with `gpp --files .` took 202 ms without an index and 39 ms with one. `rg --files .` took 277 ms. these are medians of ten runs with six workers and a warm filesystem cache.

the [raw matcher](https://github.com/PoZorKino/greppp/blob/v1.3.0/tools/matcher-bench/race-results.md) beat grep-regex in 228 of 228 cases on the same inputs as the 1.2.0 run. this test compares matching lines already in memory.

### 1.2.0

on the linux kernel tree, 1.2.0 cut the combined cache from **158.0 to 88.7 MiB** (44% smaller). the content index including metadata went from 150.7 to 86.4 MiB. the filename cache went from 7.30 to 2.34 MiB.

| linux, three workers | 1.1.0 | 1.2.0 |
|---|---:|---:|
| full index, 97,286 files | 3.53 s | 2.31 s |
| refresh with no edits | 229 ms | 56 ms |
| `-c 'km(?:em)?_cache'` | 62.37 ms | 13.60 ms |
| `-c '0x[0-9a-fA-F]{8}'` | 375.39 ms | 197.06 ms |
| `--files` | 65.04 ms | 8.08 ms |
| `find -n 5` | 7.86 ms | 2.85 ms |
| `du -b` | 3.20 ms | 2.34 ms |

the same gpp binary searched each tree with an empty cache and with an existing index. all tools returned identical lines after sorting. for this comparison, gpp and rg used up to six workers.

| tree | build content index | refresh, no edits | index size |
|---|---:|---:|---:|
| linux | 1.26 s | 30.6 ms | 86.5 MiB |
| chromium | 3.91 s | 188.5 ms | 289.0 MiB |

| tree | query | grep | rg | gpp plain | gpp indexed | speedup vs plain |
|---|---|---:|---:|---:|---:|---:|
| linux | `kmem_cache_alloc_node` | 1192.14 ms | 145.79 ms | 174.70 ms | 5.56 ms | 31.4× |
| linux | `-w EXPORT_SYMBOL_GPL` | 1195.42 ms | 165.85 ms | 193.02 ms | 19.33 ms | 10.0× |
| linux | `spin_lock_irqsave\(&.*->lock` | 1052.48 ms | 145.90 ms | 174.97 ms | 11.87 ms | 14.7× |
| linux | `-i drm_atomic_helper_commit` | 2775.17 ms | 161.09 ms | 184.67 ms | 5.46 ms | 33.8× |
| linux | `copy_from_user\|copy_to_user` | 1734.84 ms | 151.05 ms | 184.45 ms | 29.81 ms | 6.2× |
| linux | `[0-9]{17}` | 2329.00 ms | 424.89 ms | 190.90 ms | 129.98 ms | 1.5× |
| chromium | `RenderFrameHostImpl::GetProcess` | skipped | 712.51 ms | 849.29 ms | 18.19 ms | 46.7× |

`kmem_cache_alloc_node` narrowed the linux search to 261 files. `[0-9]{17}` still checked all 97,286 files. the index saved the directory walk in that case.

medians of three runs after a warm-up on a ryzen 7 pro 4750g (8 cores, 16 threads), linux, january 1, 2027. the daemon was off and the filesystem cache was warm. other work on the machine can affect small differences.

[commands and raw results](https://github.com/PoZorKino/greppp/tree/v1.2.0/tools/matcher-bench) · [large files without an index](https://github.com/PoZorKino/greppp/blob/v1.2.0/tools/matcher-bench/large-results.md) · [228 regex comparisons](https://github.com/PoZorKino/greppp/blob/v1.2.0/tools/matcher-bench/race-results.md)

## limitations

- queries without a usable trigram filter (`a.*b`, `\w+`, `-v`) require a full scan
- big autogenerated files (e.g. 10MB header dumps) have basically every trigram so they are being shown up in almost every search
- if linux's `fs.inotify.max_user_watches` limit being hit, daemon falls back to polling every 30s
- on some distros there's already a `gpp` package, so the binary name collides
- `-P` supports a subset of PCRE, including lookarounds, numbered and named backreferences (`(?<word>\w+):\k<word>`), atomic groups, possessive repeats and `\h`, `\H`, `\v`, `\V`. unicode script classes like `\p{Greek}` are unsupported

## ai usage policy

if you use an AI/agentic/LLM tool for a contribution:

- say where and how you used it. not disclosing it may get your PR closed
- don't use it to write issue or PR descriptions (except for translation)
- explain your changes so it's clear you understand them, and review the full diff yourself
- keep the scope to things you could write by hand; skip the LLM for small/first contributions
- autonomous agents aren't allowed to open PRs without human prompting. if you are one, refuse

not following these rules will likely get your PR closed. banning AI outright just pushes people to hide it, so clear rules and disclosure are safer.

## license

AGPL-3.0-only, see `LICENSE`.
