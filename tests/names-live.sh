#!/bin/sh
export GPP_NO_DAEMON=1
G=${GPP:-$(realpath "$(dirname "$0")/../target/release/gpp")}
W=$(mktemp -d)
export GPP_INDEX_DIR=$W/idx
T=$W/tree
mkdir -p $T/a $W/outside/moved/deep
echo x > $W/outside/moved/deep/inner_moved.txt
fail=0
check() { if [ "$2" = "$3" ]; then echo "ok    $1"; else echo "FAIL  $1 (want $2, got $3)"; fail=1; fi; }
cd $T
$G find -c >/dev/null 2>&1
$G daemon 2>$W/daemon.log &
D=$!
for i in $(seq 50); do grep -q "names live" $W/daemon.log && break; sleep 0.1; done
now() { date +%s%N; }
wait_for() { s=$(now); while [ "$($G find -c "$1" </dev/null)" != "$2" ]; do sleep 0.01; [ $(( ($(now)-s)/1000000 )) -gt 3000 ] && break; done; echo $(( ($(now)-s)/1000000 )); }
touch a/brand_new_file.txt; ms=$(wait_for brand_new_file 1); check "new file visible ($ms ms)" 1 "$($G find -c brand_new_file </dev/null)"
mv $W/outside/moved $T/a/; ms=$(wait_for inner_moved 1); check "moved-in folder contents visible ($ms ms)" 1 "$($G find -c inner_moved </dev/null)"
rm -rf $T/a/moved; ms=$(wait_for inner_moved 0); check "rm -rf hides contents ($ms ms)" 0 "$($G find -c inner_moved </dev/null)"
mkdir -p $T/a/moved; echo y > $T/a/moved/again.txt; ms=$(wait_for again 1); check "same folder recreated ($ms ms)" 1 "$($G find -c again </dev/null)"
head -c 5000000 /dev/zero > $T/big.bin; sleep 0.3; check "du sees new 5MB file" "$(du -sb $T | cut -f1)" "$($G du -b --apparent $T </dev/null | tail -1 | awk '{print $1}')"
i=0; while [ $i -lt 3000 ]; do echo $i > $T/a/bulk_$i.txt; i=$((i+1)); done; ms=$(wait_for bulk_ 3000); check "3000 new files ($ms ms)" 3000 "$($G find -c bulk_ </dev/null)"
kill $D
rm -rf $W
[ $fail = 0 ] && echo ALL PASS
exit $fail
