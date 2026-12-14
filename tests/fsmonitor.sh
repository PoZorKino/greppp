#!/bin/sh
export GPP_NO_DAEMON=1
G=${GPP:-$(realpath "$(dirname "$0")/../target/release/gpp")}
REPO=${1:-$HOME/bench/linux}
W=$(mktemp -d)
export GPP_INDEX_DIR=$W/idx
fail=0
cd "$REPO" || exit 1
had=$(git config core.fsmonitor)
plain() { git -c core.fsmonitor=false status --porcelain=v1 -uall | LC_ALL=C sort; }
fsm() { git status --porcelain=v1 -uall | LC_ALL=C sort; }
same() { a=$(plain | md5sum); b=$(fsm | md5sum); if [ "$a" = "$b" ]; then echo "ok    $1 ($(plain | wc -l) lines)"; else echo "FAIL  $1"; diff <(plain) <(fsm) | head -5; fail=1; fi; }
ms() { s=$(date +%s%N); "$@" >/dev/null 2>&1; echo $(( ($(date +%s%N)-s)/1000000 )); }

$G fsmonitor --install --hook 2>&1 | head -1
$G daemon 2>$W/daemon.log &
D=$!
for i in $(seq 100); do grep -q "names live" $W/daemon.log && break; sleep 0.1; done
git status >/dev/null 2>&1; git status >/dev/null 2>&1
same "clean tree"
f=$(git ls-files '*.c' | head -1); g=$(git ls-files '*.h' | head -1); h=$(git ls-files 'Documentation/*' | head -1)
echo "// gpp fsmonitor test" >> "$f"; same "edited tracked file"
echo new > gpp_untracked_test.txt; mkdir -p gpp_newdir/sub; echo x > gpp_newdir/sub/deep.txt; same "new untracked files and dirs"
rm "$g"; same "deleted tracked file"
git mv -f "$h" "$h.gpp-moved" 2>/dev/null; same "renamed file"
rm -rf gpp_newdir; same "removed untracked dir"
git checkout -q -- . ; git reset -q; git checkout -q -- . ; rm -f gpp_untracked_test.txt "$h.gpp-moved"; same "back to clean"
echo "plain:   $(ms git -c core.fsmonitor=false status) $(ms git -c core.fsmonitor=false status) $(ms git -c core.fsmonitor=false status) ms"
echo "gpp:     $(ms git status) $(ms git status) $(ms git status) ms"
kill $D
if [ -n "$had" ]; then git config core.fsmonitor "$had"; else git config --unset core.fsmonitor; fi
git config --unset core.untrackedCache
rm -rf "$W"
[ $fail = 0 ] && echo ALL SAME AS PLAIN GIT
exit $fail
