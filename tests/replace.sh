#!/bin/sh
export GPP_NO_DAEMON=1
G=${GPP:-$(realpath "$(dirname "$0")/../target/release/gpp")}
SRC=${1:-$HOME/bench/linux/mm}
W=$(mktemp -d)
export GPP_INDEX_DIR=$W/idx
fail=0
check() { if [ "$1" = ok ]; then echo "ok    $2"; else echo "FAIL  $2"; fail=1; fi; }
fresh() { rm -rf "$W/a" "$W/b"; cp -r "$SRC" "$W/a"; cp -r "$SRC" "$W/b"; $G index "$W/a" >/dev/null 2>&1; }

fresh
$G replace kmem_cache_alloc_node KMEM_X "$W/a" </dev/null >/dev/null 2>&1
find "$W/b" -type f -exec sed -i 's/kmem_cache_alloc_node/KMEM_X/g' {} +
diff -r "$W/a" "$W/b" >/dev/null && check ok "literal, same as sed" || check bad "literal, same as sed"
[ "$($G -c KMEM_X "$W/a" </dev/null | wc -l)" -gt 0 ] && check ok "index updated without --fresh" || check bad "index updated without --fresh"
[ "$($G -l kmem_cache_alloc_node "$W/a" </dev/null | wc -l)" = 0 ] && check ok "old text gone from results" || check bad "old text gone from results"

fresh
$G replace 'spin_lock\((&?\w+)\)' 'spin_lock_X($1)' "$W/a" </dev/null >/dev/null 2>&1
find "$W/b" -type f -exec perl -pi -e 's/spin_lock\((&?\w+)\)/spin_lock_X($1)/g' {} +
diff -r "$W/a" "$W/b" >/dev/null && check ok "capture groups, same as perl" || check bad "capture groups, same as perl"

fresh
$G replace -F 'a->b[0]' '$1 \n literal' "$W/a" </dev/null >/dev/null 2>&1
find "$W/b" -type f -exec perl -pi -e 's/\Qa->b[0]\E/\$1 \\n literal/g' {} +
diff -r "$W/a" "$W/b" >/dev/null && check ok "-F literal both sides" || check bad "-F literal both sides"

fresh
$G replace -w -i 'page' 'PAGE' "$W/a" </dev/null >/dev/null 2>&1
find "$W/b" -type f -exec perl -pi -e 's/\bpage\b/PAGE/gi' {} +
diff -r "$W/a" "$W/b" >/dev/null && check ok "-w -i, same as perl" || check bad "-w -i, same as perl"

fresh
$G replace -U 'kmem_cache_alloc_node\(([^,]*),\n' 'KMEM_X($1,\n' "$W/a" </dev/null >/dev/null 2>&1
find "$W/b" -type f -exec perl -0pi -e 's/kmem_cache_alloc_node\(([^,]*),\n/KMEM_X($1,\n/g' {} +
diff -r "$W/a" "$W/b" >/dev/null && check ok "-U multiline, same as perl -0" || check bad "-U multiline, same as perl -0"

fresh
before=$(cd "$W/a" && find . -type f -exec md5sum {} + | sort | md5sum)
$G replace --dry-run kmem_cache_alloc_node KMEM_X "$W/a" </dev/null >/dev/null 2>&1
after=$(cd "$W/a" && find . -type f -exec md5sum {} + | sort | md5sum)
[ "$before" = "$after" ] && check ok "--dry-run writes nothing" || check bad "--dry-run writes nothing"

fresh
f=$(cd "$W/a" && $G -l kmem_cache_alloc_node . </dev/null | head -1)
chmod 751 "$W/a/$f"
$G replace kmem_cache_alloc_node KMEM_X "$W/a" </dev/null >/dev/null 2>&1
[ "$(stat -c %a "$W/a/$f")" = 751 ] && check ok "permissions kept" || check bad "permissions kept"
[ -z "$(find "$W/a" -name '*.gpp-tmp')" ] && check ok "no temp files left" || check bad "no temp files left"

rm -rf "$W"
[ $fail = 0 ] && echo ALL PASS
exit $fail
