#!/bin/sh
export GPP_NO_DAEMON=1
G=${GPP:-$(realpath "$(dirname "$0")/../target/release/gpp")}
SRC=${1:-$HOME/bench/linux}
W=$(mktemp -d)
export GPP_INDEX_DIR=$W/idx
fail=0
check() { if [ "$2" = "$3" ]; then echo "ok    $1 ($2)"; else echo "FAIL  $1 (want $2, got $3)"; fail=1; fi; }
cd "$SRC" || exit 1
$G find -c --fresh >/dev/null 2>&1

check "every entry" "$(find . -mindepth 1 | wc -l)" "$($G find -c </dev/null)"
check "name word, any case" "$(find . -iname '*slab*' | wc -l)" "$($G find -c slab </dev/null)"
check "two words ANDed" "$(find . -iname '*kmem*' -iname '*cache*' | wc -l)" "$($G find -c kmem cache </dev/null)"
check "uppercase = exact case" "$(find . -name '*Kconfig*' | wc -l)" "$($G find -c Kconfig </dev/null)"
check "-x c,h" "$(find . -type f \( -iname '*.c' -o -iname '*.h' \) | wc -l)" "$($G find -c -t f -x c,h </dev/null)"
check "-t d" "$(find . -mindepth 1 -type d | wc -l)" "$($G find -c -t d </dev/null)"
check "-g glob" "$(find . -name 'Makefile*' | wc -l)" "$($G find -c -g 'Makefile*' </dev/null)"
check "--size +100k" "$(find . -type f -size +102400c | wc -l)" "$($G find -c -t f --size +100k </dev/null)"
check "-p full path" "$(find . -ipath '*drivers/gpu*' | wc -l)" "$($G find -c -p drivers/gpu </dev/null)"
check "--regex" "$(find . -regextype posix-extended -iregex '.*/[^/]*_test\.c' | wc -l)" "$($G find -c --regex '_test\.c$' </dev/null)"
check "scoped to subdir" "$(cd mm && find . -iname '*slab*' | wc -l)" "$(cd mm && $G find -c slab </dev/null)"
check "du total, disk usage" "$(du -sB1 . | cut -f1)" "$($G du -b . </dev/null | tail -1 | awk '{print $1}')"
check "du per child" "$(du -B1 --max-depth=1 . | grep -v '\s\.$' | sort | md5sum | cut -c1-8)" "$($G du -b -d1 . </dev/null | grep -v total | awk '{sub(/\/$/,"",$2); print $1"\t./"$2}' | grep -v '\./[^/]*$' >/dev/null; $G du -b -d1 . </dev/null | grep -v total | awk '$2 ~ /\/$/ {sub(/\/$/,"",$2); print $1"\t./"$2}' | sort | md5sum | cut -c1-8)"
check "du mm, apparent" "$(du -sb mm | cut -f1)" "$($G du -b --apparent mm </dev/null | tail -1 | awk '{print $1}')"
for key in path name time size; do
  check "top results by $key" "$($G find -s "$key" -r | head -n 23 | md5sum)" "$($G find -s "$key" -r -n 23 | md5sum)"
done
check "largest children" "$($G du -b . | head -n 5 | md5sum)" "$($G du -b -n5 . | sed '$d' | md5sum)"

rm -rf "$W"
[ $fail = 0 ] && echo ALL SAME AS find/du
exit $fail
