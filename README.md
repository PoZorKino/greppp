<sup>note for future: no, there will not be a cryptocoin that is associated with greppp.</sup>

# greppp

`gpp` searches file contents, finds files by name, and replaces text. It uses a trigram index to skip files that cannot match. `tests/parity.sh` compares search output with `rg`, including line numbers with `-n`.

The first search in an unindexed folder scans files and builds the index in the background. A daemon keeps the index up to date unless you set `GPP_NO_DAEMON=1`. `gpp` never auto-indexes `~` or `/`.

```sh
gpp 'sendRequest\(.*TL_'
gpp -i -w nullptr
gpp replace old_name new_name --dry-run
gpp find invoice pdf
gpp du -d 2
gpp fsmonitor --install
```

## install

Build with a C11 compiler, Make, pkg-config, GLib 2.68+ and SQLite 3.24+. On Debian or Ubuntu, install the dependencies and build from the repository root.

```sh
sudo apt install build-essential pkg-config libglib2.0-dev libsqlite3-dev
make -j
make install PREFIX="$HOME/.local"
```

The executable is `target/release/gpp`. Run `make check` with Python 3 and ripgrep installed. On macOS, install `glib sqlite pkg-config` with Homebrew. On Windows, build under Cygwin with GCC, Make, pkg-config, libglib2.0-devel and libsqlite3-devel. NTFS refreshes can use an existing USN journal when accessible.

On Linux, `make` defaults to `FAST_LINK=1` for lower startup overhead. This builds a static position-independent executable and requires a compiler supporting `-static-pie`, static libc and the archives listed by `pkg-config --static`. Rebuild after updating libraries. Use `make FAST_LINK=0` for shared libraries, the default on other platforms.

**Linux linker warnings.** If the build succeeds and you're running `gpp` on the machine where you built it, you can safely ignore the glibc warnings about static linking for these functions during normal use.

- `dlopen` comes from SQLite's extension loader. `gpp` doesn't load SQLite extensions.
- `getpwnam_r`, `getpwuid` and `getpwuid_r` come from GLib's user account lookups. Depending on the system's Name Service Switch (NSS) configuration, these lookups can load modules that require shared libraries matching the glibc version used at build time.

If you copy the binary to another distribution or a minimal container, missing or incompatible modules can cause account lookups to fail. In that case, rebuild on the target system with `make FAST_LINK=0`.

Arch Linux users can run `makepkg -si` in `contrib/aur`. To run the daemon as a systemd user service after installing to `~/.local`, use

```sh
mkdir -p ~/.config/systemd/user
sed "s|/usr/bin/gpp|$HOME/.local/bin/gpp|" contrib/gpp-daemon.service > ~/.config/systemd/user/gpp-daemon.service
systemctl --user daemon-reload
systemctl --user enable --now gpp-daemon
```

## commands

| command | what it does |
|---|---|
| `gpp <pattern> [path...]` | search (`rg`-style flags, stdin supported, invalid regex falls back to literal; `--fresh`, `--stats`) |
| `gpp replace <pat> <rep> [path...]` | in-place replace on candidate files (`$1`/`${name}`, `--dry-run`) |
| `gpp find <words>` | Everything-style filename search (`-E` whole index, `-t`, `-x`, `--size`, `--changed`, `-g`, `--regex`) |
| `gpp du [dir]` | disk usage from the names index (`-d`, `--apparent`, `-n`) |
| `gpp fsmonitor --install` | hook `git status` into the daemon |
| `gpp index [dir]` | build or refresh index (`--full`, `--mem-mb`, `--hidden`, `--no-ignore`) |
| `gpp daemon [dir...]` | run watcher in foreground |
| `gpp list` / `gpp forget [dir]` | show or delete indexes (`--all`) |

run `gpp --help` for the full flag list. config: `~/.config/gpp/config` (`$GPP_CONFIG_PATH`). indexes: `~/.cache/gpp` (override with `$GPP_INDEX_DIR`).

## Storage and matching

The C implementation stores roots and segment IDs in `index-v3.sqlite3`. Memory-mapped `v3-seg-*.gpi` files hold sorted paths, metadata and trigram postings. Sparse postings store gaps between document IDs in one or two bytes. Dense postings use bitmaps. A refresh writes changed entries and deletions into a new segment. Periodic merges combine those edits while keeping the original base segment.

Stop the previous daemon before switching versions. The new cache builds alongside earlier Rust and C indexes. Run `gpp index DIR` again with any custom settings. `gpp forget --all` removes the current version's indexes. To reclaim space from earlier versions, use the corresponding older binary to forget its indexes.

For supported patterns, gpp intersects file lists for required trigrams and combines candidates from literal alternatives. It scans candidate lines with AVX2 on supported x86-64 CPUs and portable C elsewhere. The parallel single-file scanner can confirm exact literal hits and some ASCII property matches directly. The built-in C regex engine handles regular expressions, Unicode classes, word boundaries, named captures and replacements. For line searches it checks likely positions first, then uses a lazy DFA for ambiguous patterns. An ordered Thompson VM finds match spans and captures in branch priority order. Each search worker has its own matching state.

For unsorted directory searches, workers can start scanning files while gpp looks up the next index block. Plain single-file searches can match batches of lines in parallel. For large files, workers read separate blocks and gpp prints matching lines in file order. Set `GPP_THREADS=1` to run with one worker.

Search, replacement and `find --regex` use the same built-in engine. It supports lookahead, fixed-width lookbehind, numbered and named backreferences, atomic groups and possessive quantifiers. These features use bounded backtracking. If the work limit is exceeded, gpp reports an error and exits with status 2.

Use `-P` or `--strict-regex` to reject invalid or unsupported search expressions. By default, searches warn and retry them as literal text. Replacement and filename regexes always reject invalid patterns. Empty matches advance by Unicode character to keep UTF-8 intact.

Linux uses inotify and periodically reconciles directory contents. If the daemon reaches `fs.inotify.max_user_watches`, it rescans every 30 seconds. Other systems poll for updates.

The names index includes hidden and ignored entries. Content scans inherit `.gitignore` and `.ignore` rules up to the repository root, including its `.git/info/exclude`. A pattern like `src/**/a.txt` covers both `src/a.txt` and deeper paths. Some escaped patterns and nested wildcards can still differ from Git. Run `gpp index DIR` to refresh an older index after changing parent rules.

`gpp replace` resolves all explicit paths before writing. Directory replacements recheck current ignore rules even when the index is stale. Explicitly named files and indexes built with `--no-ignore` bypass these rules.

## Limitations

- Patterns without a required three-character literal, such as `a.*b` and `\w+`, need a full scan. Large generated files can contain most trigrams and turn up as candidates for many searches.
- Unicode script classes such as `\p{Greek}` are unsupported.
- Inverted searches, alternatives without a required prefix, binary files and non-ASCII files may need a full scan. Large files above `--max-filesize-mb` are searched without a trigram filter.
- `--mem-mb` controls the SQLite page cache and indexing batch size. It is not a hard process memory limit. Search and replacement can hold a whole file and its matches in memory. Set `GPP_THREADS` to override the default worker count (1–32).
- Replacement writes a new file in the same directory and renames it over the original. It preserves ordinary permission bits. Hard links, ownership, ACLs and extended attributes may change.
- The binary name `gpp` clashes with the gpp preprocessor package on some distros.

See the [C and Rust comparison](tools/matcher-bench/parity.md) and [regex engine measurements](tools/matcher-bench/engine.md) for reproducible checks.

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
