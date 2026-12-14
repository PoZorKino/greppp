#!/bin/sh
export GPP_NO_DAEMON=1
GPP=${GPP:-$(pwd)/target/release/gpp}
SRC=$1
W=/tmp/gpp-live
rm -rf $W; mkdir -p $W
export GPP_INDEX_DIR=$W/idx
cp -r $SRC $W/tree
echo "tree: $(find $W/tree -type f | wc -l) files, $(du -sh $W/tree | cut -f1)"
$GPP index $W/tree 2>&1 | head -1
$GPP daemon $W/tree 2>$W/daemon.log &
D=$!
sleep 2
now() { date +%s%N; }
lat() {
  word=$1; shift
  s=$(now); "$@"
  while ! $GPP --color never -l $word $W/tree >/dev/null 2>&1; do sleep 0.02; done
  echo "$word visible after $(( ($(now) - s) / 1000000 )) ms"
}
f=$(find $W/tree -name '*.java' | head -1)
lat edit_latency_probe sh -c "echo '// edit_latency_probe' >> $f"
lat new_file_probe sh -c "echo new_file_probe > $W/tree/newfile.txt"
s=$(now); for i in 1 2 3 4 5 6 7 8 9 10; do echo "burst_probe_$i" >> $f; sleep 0.25; done
while ! $GPP -l burst_probe_10 $W/tree >/dev/null 2>&1; do sleep 0.02; done
echo "10 edits 250ms apart, last one visible $(( ($(now) - s) / 1000000 - 2500 )) ms after it"
s=$(now); mkdir $W/tree/churn; i=0; while [ $i -lt 5000 ]; do echo "churn_probe $i" > $W/tree/churn/c$i.java; i=$((i+1)); done
while [ "$($GPP -l churn_probe $W/tree 2>/dev/null | wc -l)" -lt 5000 ]; do sleep 0.05; done
echo "5000 new files all visible $(( ($(now) - s) / 1000000 )) ms after starting to write them"
s=$(now); rm -rf $W/tree/churn
while $GPP -l churn_probe $W/tree >/dev/null 2>&1; do sleep 0.05; done
echo "rm -rf of those 5000 gone after $(( ($(now) - s) / 1000000 )) ms"
$GPP --stats -l ConnectionsManager $W/tree 2>&1 >/dev/null | grep -E "segs|total"
kill $D
echo "--- daemon log"; tail -n 8 $W/daemon.log
rm -rf $W
