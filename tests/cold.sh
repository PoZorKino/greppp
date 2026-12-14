#!/bin/sh
export GPP_NO_DAEMON=1
DIR=${1:-$HOME/bench/linux}
Q=${2:-kmem_cache_alloc_node}
G=${GPP:-$(dirname "$0")/../target/release/gpp}
G=$(realpath "$G")
cd "$DIR" || exit 1
drop() { sync; echo 3 | sudo tee /proc/sys/vm/drop_caches >/dev/null; }
run() {
  name=$1; shift
  drop
  s=$(date +%s%N)
  n=$("$@" 2>/dev/null | wc -l)
  printf '%-14s %7s ms  %s lines\n' "$name" $(( ($(date +%s%N) - s) / 1000000 )) "$n"
}
sudo -v || exit 1
echo "cold, full cache drop, $DIR, query: $Q"
run "gpp index" $G index --full .
run "grep -rn" /usr/bin/grep -rn --exclude-dir=.git "$Q" .
run "rg -n" rg -n "$Q" .
run "gpp" $G --color never "$Q"
