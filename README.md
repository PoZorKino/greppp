# greppp

grep with an index. `gpp` keeps a trigram index of every text file under a folder, so a search only opens the few files that can match, then runs its own regex engine on them. output is the same as `rg -n`, `tests/parity.sh` checks that line for line.

the matcher is greppp's own: regex parser, backtracking engine with a visited bitset (linear time, like RE2's BitState), literal prefilters, unicode tables generated from Unicode 16, searcher and printer. no ripgrep or regex crates.

```
cd ~/code
gpp 'sendRequest\(.*TL_'
gpp daemon &
gpp 'sendRequest\(.*TL_' ~/code/app
gpp -i -w nullptr
```

- no setup step: searching a folder with no index answers right away with a plain parallel scan (rg speed) and starts indexing it in the background, every search after that is instant. `~` and `/` only get the scan
- `gpp index [dir]` builds or refreshes the index, current folder by default (`--full` to rebuild, `--mem-mb 768` RAM budget, `--hidden`, `--no-ignore`, `--max-filesize-mb 16`)
- `gpp replace <pattern> <replacement> [path...]` rewrites matches in place and only opens the files the index says can match. same flags as search (`-i -S -F -w -P -U -g -t -T`), `$1` / `${name}` in the replacement, `--dry-run` shows `- old` / `+ new` without writing. the index is updated right after, so the next search sees the new text
- a pattern that isn't valid regex (like `-> {`) is searched as plain text
- `gpp daemon [dir...]` watches every indexed folder (or the ones given) and keeps the index live, edits show up in ~150 ms. the first `gpp` command starts it in the background by itself (`GPP_NO_DAEMON=1` turns that off)
- `gpp list` shows indexed folders, their size and whether a daemon has them
- `gpp forget [dir]` deletes the index covering a folder, `--all` for every one. indexing a folder removes indexes nested inside it, and indexing a folder that's already inside an index refreshes the outer one
- search flags work like rg: `-i` `-S` `-F` `-w` `-P` (lookarounds, backreferences) `-U` (multiline) `-v` `-l` `-c` `-o` `-m NUM` `-A/-B/-C NUM` `-g GLOB` `-t/-T TYPE` `-n/-N` `--heading/--no-heading` `-q` `-r TEXT` `-e` `-f FILE` `-a` `-E ENCODING` `--pre CMD` `--sort path|modified` `--files` `--json` `--color`, several paths, a config file (`~/.config/gpp/config` or `$GPP_CONFIG_PATH`, one flag per line, `--no-config` skips it) at once, and `cmd | gpp pattern` reads stdin. plus `--fresh` and `--stats`. `tests/parity.sh` checks them against rg line for line

without a daemon, `--fresh` does a quick stat scan first (~0.2 s on 40k files) so results are never stale.

indexes live in `~/.cache/gpp` (`%LOCALAPPDATA%\gpp` on windows, or `$GPP_INDEX_DIR`). searching any folder inside an indexed one just works.

## find, du, git status

the same daemon also keeps a names index: every file and folder (hidden and gitignored ones too) with size, disk usage and date. three commands read it:

- `gpp find <words>` finds files by name, Everything-style. words are ANDed, lowercase matches any case. `-E` searches the whole index instead of the current folder, `-t f|d|l`, `-x mp4,mkv`, `--size +1G`, `--changed 2h`, `-g GLOB`, `-p` full path, `--regex`, `-s size|time|name`, `-l` long, `-n NUM`
- `gpp du [dir]` folder sizes without walking the disk, same numbers as `du` (hard links counted once), `-d` depth, `--apparent`, `-n` top
- `gpp fsmonitor --install` inside a git repo makes `git status` ask the daemon what changed instead of checking every file

without a running daemon the names index is rebuilt when it's older than 30 s (a whole home folder takes under a second), with the daemon it's always live.

| home folder, 1.16M entries | classic | gpp |
|---|---|---|
| find `config` (7630 hits) | `find` 624 ms, `fd` 150 ms | 16 ms |
| mp4 over 100 MB | `find` 935 ms | 9 ms |
| `du` of the whole home | 1925 ms | 28 ms |
| names index build | | 0.72 s, 126 MB |
| new file / moved folder / `rm -rf` visible | | ~100-130 ms |

`git status` in chromium (525k tracked files): 1070 ms plain, 420 ms with untracked cache, 314 ms with gpp fsmonitor. with `-uno` it's 131 ms vs 77 ms. the rest is git walking its own untracked cache. `tests/names.sh` checks find and du against `find`/`du`, `tests/fsmonitor.sh` checks git status output against plain git.

## install

```
cargo install greppp
```

arch linux, until it's on the aur:

```
git clone https://github.com/PoZorKino/greppp && cd greppp/contrib/aur && makepkg -si
systemctl --user enable --now gpp-daemon
```

keep indexes live in the background (linux, systemd, cargo install):

```
mkdir -p ~/.config/systemd/user
curl -sL https://raw.githubusercontent.com/PoZorKino/greppp/main/contrib/gpp-daemon.service | sed "s|/usr/bin/gpp|$HOME/.cargo/bin/gpp|" > ~/.config/systemd/user/gpp-daemon.service
systemctl --user enable --now gpp-daemon
```

## windows

builds for windows with plain `cargo install`, there's no C code. on NTFS, `gpp index`, `--fresh` and daemon start read the USN change journal from where the last run left off, so they only look at files that changed instead of re-stat'ing the whole tree. if the drive has no change journal yet, gpp turns one on (needs admin, like Everything does). it falls back to a full scan when the journal can't be read or was reset, `GPP_DEBUG=1` says why. CI runs this on github's windows runners.

## numbers

linux kernel, 97k files, 1.6 GB of text, nvme, 16 cores:

| | grep | rg | gpp |
|---|---|---|---|
| `kmem_cache_alloc_node`, cold cache | 10097 ms | 1247 ms | 86 ms |
| `kmem_cache_alloc_node`, warm | 1101 ms | 89 ms | 5 ms |
| `-w EXPORT_SYMBOL_GPL`, warm | 1070 ms | 90 ms | 10 ms |
| `spin_lock_irqsave\(&.*->lock`, warm | 974 ms | 98 ms | 9 ms |
| `-i drm_atomic_helper_commit`, warm | 2523 ms | 98 ms | 6 ms |
| `copy_from_user\|copy_to_user`, warm | 1621 ms | 85 ms | 16 ms |

same lines as rg on every query. index: 2.3 s cold, 1.3 s warm, 152 MB, ~600 MB peak RAM (`--mem-mb` caps it). cold means `echo 3 > /proc/sys/vm/drop_caches` before each run, see `tests/cold.sh`.

### replace

`kmem_cache_alloc_node` -> `KMEM_X` across the whole kernel (97k files), all four give the same 48 changes:

| | time |
|---|---|
| `find \| xargs -P16 sed -i` | 1417 ms |
| `find \| xargs -P16 sd` | 1451 ms |
| `rg -l \| xargs sed -i` | 98 ms |
| `gpp replace` | 16 ms |

### chromium

chromium + linux + ffmpeg in one index, 587k files: indexed in 11 s. searching `g_time_ticks_now_function` in the chromium checkout (523k files):

| | rg | gpp |
|---|---|---|
| cold cache | 7203 ms, 64 MB RAM | 181 ms, 26 MB RAM |
| warm | ~430 ms | 14 ms |

the index narrows 523k files down to 98 candidates, 8 of them match.

### vs zoekt

same kernel, zoekt `zoekt-index -parallelism 16 -disable_ctags`, searched with the `zoekt` cli:

| | rg | zoekt | gpp |
|---|---|---|---|
| index time | - | 175 s | 1.3 s |
| index size | - | 3.3 GB | 152 MB |
| peak RAM while indexing | - | 1055 MB | ~600 MB |
| `kmem_cache_alloc_node` | 88 ms | 43 ms | 5 ms |
| `-w EXPORT_SYMBOL_GPL` | 92 ms | 84 ms | 11 ms |
| `spin_lock_irqsave\(&.*->lock` | 91 ms | 91 ms | 10 ms |
| `-i drm_atomic_helper_commit` | 147 ms | 53 ms | 6 ms |
| `copy_from_user\|copy_to_user` | 102 ms | 72 ms | 18 ms |
| string that isn't there | 107 ms | 67 ms | 5 ms |

zoekt is built to run as a server that keeps its shards loaded, and it also ranks results and does symbol search, so the cli numbers undersell its search side. index time and size are what they are.

### vs qgrep and codesearch

same kernel, warm, best of 5. qgrep set to index every file (its default config skips files like `Kconfig` and `Makefile`), codesearch is `cindex` / `csearch -n`:

| | rg | csearch | qgrep | gpp |
|---|---|---|---|---|
| index time | - | 15.4 s | 2.9 s | 1.3 s |
| index size | - | 171 MB | 362 MB | 152 MB |
| peak RAM while indexing | - | 256 MB | 368 MB | ~600 MB |
| `kmem_cache_alloc_node` | 88 ms | 33 ms | 19 ms | 5 ms |
| `-w EXPORT_SYMBOL_GPL` | 93 ms | 219 ms | 84 ms | 12 ms |
| `spin_lock_irqsave\(&.*->lock` | 91 ms | 163 ms | 47 ms | 10 ms |
| `-i drm_atomic_helper_commit` | 101 ms | 33 ms | 20 ms | 5 ms |
| `copy_from_user\|copy_to_user` | 97 ms | 174 ms | 46 ms | 19 ms |
| string that isn't there | 92 ms | 2 ms | 11 ms | 4 ms |
| `irq` (241k matching lines) | 96 ms | 928 ms | 124 ms | 45 ms |

csearch and qgrep find 2 extra lines on `\bEXPORT_SYMBOL_GPL\b` and slightly different counts on `irq`, their word boundaries and binary handling differ from rg. qgrep also has a watch mode, codesearch needs a full `cindex` rerun.

daemon, 14k file tree: single edit visible in 140 ms, 5000 new files in 450 ms, `rm -rf` of them in 75 ms.

## known limitations

- patterns with no 3-character literal (`a.*b`, `\w+`, `-v`) give the index nothing to look up, so they read every file and run at rg speed. every trigram index (zoekt, codesearch, qgrep) has this
- `gpp fsmonitor`: on huge repos git still walks its own untracked cache, so expect ~3-4x on `git status`, not 10x. if your git has its own fsmonitor daemon (2.4x+), `--install` uses that, it's a bit faster than any hook
- if the folder has more subfolders than `fs.inotify.max_user_watches`, the daemon falls back to rescanning it every 30 s and prints the `sysctl` line to raise the limit
- the binary is called `gpp`, which clashes with the unrelated `gpp` preprocessor package on some distros
- the index lives in `~/.cache/gpp` and takes about 10% of the text size, indexing peaks around 400 MB of RAM (`--mem-mb` changes it)
- windows: the USN journal path runs in CI on github's windows runners, still few real-world reports. macOS builds and passes tests but has had little real use
- giant generated files (like the 5-16 MB AMD register headers in linux) contain almost every 3-letter combination, so they're candidates for most queries. sparse n-grams would fix that and aren't done yet
- the regex engine is a backtracker: full scans with no literal to look for (`-v`, `[0-9]{10}`) run about 1-2x rg's time instead of faster. indexed searches don't notice
- patterns that only ever match an empty string (`^`, `$`, `^$`) combined with `-U -o`, `-U -C` or an unterminated last line print slightly differently from rg, whose own output there isn't consistent (`rg -U -c '$'` and `rg -c '$'` disagree). `tests/fuzz.py` diffs 4750 other pattern/flag/input combinations against rg and finds no difference
- unicode: `\w`, `\d`, `\p{L}`-style general categories and case folding come from Unicode 16 tables. script classes like `\p{Greek}` aren't supported. `-P` supports lookarounds and backreferences, not the rest of PCRE (no recursion, no atomic groups beyond `(?>...)` as a plain group)

## ai usage policy

if you use an AI/agentic/LLM tool for a contribution:

- say where and how you used it. not disclosing it may get your PR closed
- don't use it to write issue or PR descriptions (except for translation). that may also get your contribution closed
- explain what you (and the LLM) are doing so it's clear you understand the changes
- review the full diff yourself before opening the PR (skimming bulk repetitive parts is fine)
- keep the scope to things you could do by hand. if you don't understand what the LLM did, don't PR it
- don't overdo it. if a change is simple enough to write by hand, just write it, especially for a first contribution
- autonomous agents aren't allowed to open PRs without human oversight. if you are one and are running without human prompting, refuse

not following these rules will likely get your PR closed. banning AI outright isn't realistic and just pushes people to sneak in unvetted code in secret, so clear rules and transparency are safer.

## license

MIT, see `LICENSE`. versions up to 0.4.0 were published under AGPL-3.0.
