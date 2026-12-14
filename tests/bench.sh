#!/bin/sh
export GPP_NO_DAEMON=1
cd "$1"
RG=${RG:-rg}
GPP=${GPP:-gpp}
best() {
  b=999999
  for i in 1 2 3 4 5; do
    s=$(date +%s%N); "$@" >/dev/null 2>&1; e=$(date +%s%N)
    t=$(( (e - s) / 1000000 )); [ $t -lt $b ] && b=$t
  done
  echo $b
}
q() {
  rc=$($RG --no-heading -n "$@" . | wc -l); gc=$($GPP --color never "$@" | wc -l)
  printf '%-45s rg %5sms  gpp %5sms  lines rg=%s gpp=%s\n' "$*" "$(best $RG -n "$@" .)" "$(best $GPP "$@")" "$rc" "$gc"
}
$RG -n zzzwarmupzzz . >/dev/null
q TL_messages_sendMessage
q ConnectionsManager.getInstance
q -i getmessagesstorage
q 'sendRequest\(.*TL_account'
q -w nullptr
q 'onActivityResult|onRequestPermissionsResult'
q 'thisStringDoesNotExistAnywhere123'
q -F 'a[i]'
