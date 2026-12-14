# greppp

grep with an index. `gpp` keeps a trigram index of every text file under a folder, so a search only opens the few files that can match, then runs ripgrep's own engine on them. output is the same as `rg -n`.

```
cd ~/code
gpp 'sendRequest\(.*TL_'
gpp daemon &
gpp 'sendRequest\(.*TL_' ~/code/app
gpp -i -w nullptr
```

- searching a folder with no index indexes it first (not for `~` or `/`), so there's no setup step
- `gpp index [dir]` builds or refreshes the index, current folder by default (`--full` to rebuild, `--mem-mb 768` RAM budget, `--hidden`, `--no-ignore`, `--max-filesize-mb 16`)
- a pattern that isn't valid regex (like `-> {`) is searched as plain text
- `gpp daemon [dir...]` watches every indexed folder (or the ones given) and keeps the index live, edits show up in ~150 ms
- `gpp list` shows indexed folders and whether a daemon has them
- search flags: `-i` `-F` `-w` `-l` `--fresh` `--stats` `--color auto|always|never`

without a daemon, `--fresh` does a quick stat scan first (~0.2 s on 40k files) so results are never stale.

indexes live in `~/.cache/gpp` (`%LOCALAPPDATA%\gpp` on windows, or `$GPP_INDEX_DIR`). searching any folder inside an indexed one just works.

## install

```
cargo install --git https://github.com/PoZorKino/greppp
```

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

daemon, 14k file tree: single edit visible in 140 ms, 5000 new files in 450 ms, `rm -rf` of them in 75 ms.

## not yet

- search while the first index is still building
- windows USN journal, whole-drive mode
- sparse n-grams for better plans on regexes like `\w+Foo`

## license

AGPL-3.0, see `LICENSE`.
