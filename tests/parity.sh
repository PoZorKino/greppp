#!/bin/sh
export GPP_NO_DAEMON=1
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
same -c -i the
same -c -v e
same -n 'copy_from_user|copy_to_user'
same -n '[0-9]{10}'
same -n 'a.*zq'
same -n -r 'KMEM($0)' kmem_cache_alloc_node
same -n -e kmem_cache_alloc_node -e kmem_cache_free_bulk
same -n -F -e 'a->b' -e 'skb->len' net/ipv4
printf 'kmem_cache_alloc_node\nvmalloc_node\n' > /tmp/gpp-parity-patterns.txt
same -n -f /tmp/gpp-parity-patterns.txt mm
same -n -a -l 'PNG'
same -n --pre cat kmem_cache_alloc_node mm
same -n -E latin1 kmem_cache_alloc_node mm
a=$(rg -n --no-heading --color never --sort path kmem_cache_alloc_node </dev/null | md5sum | cut -c1-8); b=$($G -n --no-heading --color never --sort path kmem_cache_alloc_node </dev/null | md5sum | cut -c1-8)
[ "$a" = "$b" ] && echo "ok    --sort path, exact order" || { echo "FAIL  --sort path"; fail=1; }
same -n -o -r '$1' 'kmem_cache_(\w+)_node'
a=$(rg --files </dev/null | LC_ALL=C sort | md5sum | cut -c1-8); b=$($G --files </dev/null | LC_ALL=C sort | md5sum | cut -c1-8)
[ "$a" = "$b" ] && echo "ok    --files $(rg --files </dev/null | wc -l) files" || { echo "FAIL  --files rg=$a gpp=$b"; fail=1; }
a=$(rg --files -t c mm </dev/null | LC_ALL=C sort | md5sum | cut -c1-8); b=$($G --files -t c mm </dev/null | LC_ALL=C sort | md5sum | cut -c1-8)
[ "$a" = "$b" ] && echo "ok    --files -t c mm" || { echo "FAIL  --files -t c mm"; fail=1; }
o=$($G -q kmem_cache_alloc_node </dev/null); e1=$?; $G -q thisStringDoesNotExistAnywhere123 </dev/null; e2=$?
[ -z "$o" ] && [ $e1 = 0 ] && [ $e2 = 1 ] && echo "ok    -q exit codes 0/1, no output" || { echo "FAIL  -q ($e1/$e2 '$o')"; fail=1; }
for f in "" "-n" "-c" "-o"; do
  a=$(cat mm/slub.c | rg $f kmem_cache_alloc_node | md5sum | cut -c1-8); b=$(cat mm/slub.c | $G $f kmem_cache_alloc_node | md5sum | cut -c1-8)
  [ "$a" = "$b" ] && echo "ok    stdin pipe $f" || { echo "FAIL  stdin pipe $f"; fail=1; }
done
for f in "" "-n" "-c" "-H"; do
  a=$(rg $f kmem_cache_alloc_node mm/slub.c </dev/null | md5sum | cut -c1-8); b=$($G $f kmem_cache_alloc_node mm/slub.c </dev/null | md5sum | cut -c1-8)
  [ "$a" = "$b" ] && echo "ok    single file $f" || { echo "FAIL  single file $f"; fail=1; }
done
a=$(rg --json kmem_cache_alloc_node mm/slub.c | rg -c '"type":"match"'); b=$($G --json kmem_cache_alloc_node mm/slub.c | rg -c '"type":"match"')
[ "$a" = "$b" ] && echo "ok    --json $a matches" || { echo "FAIL  --json rg=$a gpp=$b"; fail=1; }
[ $fail = 0 ] && echo ALL SAME AS RG
exit $fail
