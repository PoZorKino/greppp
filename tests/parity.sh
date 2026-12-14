#!/bin/sh
G=${GPP:-$(realpath "$(dirname "$0")/../target/release/gpp")}
cd "${1:-$HOME/bench/linux}" || exit 1
fail=0
same() {
  a=$(rg --no-heading --color never "$@" </dev/null 2>/dev/null | LC_ALL=C sort | md5sum | cut -c1-8)
  b=$($G --no-heading --color never "$@" </dev/null 2>/dev/null | LC_ALL=C sort | md5sum | cut -c1-8)
  n=$(rg --no-heading --color never "$@" </dev/null 2>/dev/null | wc -l)
  if [ "$a" = "$b" ]; then echo "ok    $n lines  $*"; else echo "FAIL  $* (rg $a, gpp $b)"; fail=1; fi
}
same -n kmem_cache_alloc_node
same -n -C 2 kmem_cache_alloc_node
same -n -A 3 -B 1 kmem_cache_alloc_node
same -c spin_lock_irqsave
same -n -o 'kmem_cache_alloc_node\w*'
same -n -m 1 EXPORT_SYMBOL_GPL
same -n -g '*.h' kmem_cache_alloc_node
same -n -g '!*.h' kmem_cache_alloc_node
same -n -t rust KBox
same -n -T c kmem_cache_alloc_node
same -n -S -m 1 export_symbol_gpl
same -n -S KMEM_cache_alloc_NODE
same -n -P 'kmem_cache_alloc(?!_node)\w*\(' mm
same -n -P 'struct (\w+) \*\1\b' mm
same -n -U 'kmem_cache_alloc_node\([^)]*\n' mm
same -n -l -v 'a' Documentation/admin-guide
same -n kmem_cache_alloc_node mm include
a=$(cat mm/slub.c | rg -n kmem_cache_alloc_node | md5sum | cut -c1-8); b=$(cat mm/slub.c | $G kmem_cache_alloc_node | md5sum | cut -c1-8)
[ "$a" = "$b" ] && echo "ok    stdin pipe" || { echo "FAIL  stdin pipe"; fail=1; }
a=$(rg --json kmem_cache_alloc_node mm/slub.c | rg -c '"type":"match"'); b=$($G --json kmem_cache_alloc_node mm/slub.c | rg -c '"type":"match"')
[ "$a" = "$b" ] && echo "ok    --json $a matches" || { echo "FAIL  --json rg=$a gpp=$b"; fail=1; }
[ $fail = 0 ] && echo ALL SAME AS RG
exit $fail
