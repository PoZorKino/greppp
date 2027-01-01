#!/bin/sh
export GPP_NO_DAEMON=1
GPP=${GPP:-$(pwd)/target/release/gpp}
W=$(mktemp -d)
export GPP_INDEX_DIR=$W/idx
T=$W/tree
mkdir -p $T/src $T/ignored $W/outside/moved
fail=0
check() {
  want=$1; shift
  got=$($GPP --color never "$@" $T 2>/dev/null | wc -l)
  if [ "$got" = "$want" ]; then echo "ok    $* -> $got"; else echo "FAIL  $* -> $got, want $want"; fail=1; fi
}
settle() { sleep 0.6; }

echo "hello world" > $T/a.txt
printf '\377\376u\000t\000f\000_\0001\0006\000_\000w\000o\000r\000d\000\n\000' > $T/wide.txt
echo "fn alpha_beta() {}" > $T/src/b.rs
echo "ignored/" > $T/.gitignore
echo "secret_token" > $T/ignored/c.txt
printf 'binary_marker\0\0\0' > $T/blob.bin
$GPP index $T 2>/dev/null

check 1 hello
check 1 alpha_beta
check 0 secret_token
check 0 binary_marker
check 1 utf_16_word
check 1 -a binary_marker
printf -- '-i\n' > $W/config
check 0 HELLO
export GPP_CONFIG_PATH=$W/config
check 1 HELLO
check 0 --no-config HELLO
unset GPP_CONFIG_PATH

echo "fresh_word" >> $T/a.txt
check 0 fresh_word
check 1 --fresh fresh_word

$GPP daemon $T 2>$W/daemon.log &
D=$!
sleep 1

echo "live_edit_one" >> $T/src/b.rs; settle
check 1 live_edit_one
rm $T/a.txt; settle
check 0 hello
echo "moved_in_word" > $W/outside/moved/m.txt
mv $W/outside/moved $T/src/moved; settle
check 1 moved_in_word
mv $T/src/moved $T/renamed; settle
check 1 moved_in_word
check 1 -l moved_in_word
rm -rf $T/renamed; settle
check 0 moved_in_word
echo "still_secret" > $T/ignored/d.txt; settle
check 0 still_secret
echo "" > $T/.gitignore; settle
check 1 still_secret
check 1 secret_token
echo "ignored/" > $T/.gitignore; settle
check 0 secret_token
echo "!ignored/" > $T/.rgignore; settle
check 1 secret_token
rm $T/.rgignore; settle
check 0 secret_token
mkdir $T/bulk
i=0; while [ $i -lt 2500 ]; do echo "bulk_file_$i common_bulk" > $T/bulk/f$i.txt; i=$((i+1)); done
sleep 2
check 2500 common_bulk
check 1 bulk_file_1234
$GPP list
kill $D
echo "--- daemon log"; cat $W/daemon.log
rm -rf $W
[ $fail = 0 ] && echo ALL PASS
exit $fail
