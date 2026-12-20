#!/bin/sh
# Exercise both kinds of index in an isolated cache, without a source checkout.
set -eu
G=$(realpath "${GPP:-$(dirname "$0")/../target/release/gpp}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
export GPP_NO_DAEMON=1 GPP_INDEX_DIR="$work/cache" GPP_CONFIG_PATH=/dev/null
mkdir -p "$work/tree/sub" "$work/tree/ignored"
cd "$work/tree"
echo 'ignored/' >.gitignore
echo alpha >.hidden
echo alpha >ignored/hidden.c
printf 'alpha_123 alpha_456\n' >sub/a.c
echo unrelated >b.txt
"$G" index sub
"$G" index .
test "$("$G" list | wc -l)" -eq 1
test "$("$G" --files -t c)" = sub/a.c
test "$("$G" -l alpha sub)" = sub/a.c
"$G" replace --dry-run 'alpha_(?<num>[0-9]+)' 'beta_${num}' . >/dev/null
test "$(cat sub/a.c)" = 'alpha_123 alpha_456'
"$G" replace 'alpha_(?<num>[0-9]+)' 'beta_${num}' sub . >/dev/null
test "$(cat sub/a.c)" = 'beta_123 beta_456'
test "$("$G" -l beta_456 .)" = sub/a.c
test "$(cat ignored/hidden.c)" = alpha
"$G" index --full --hidden --no-ignore
test "$("$G" -l alpha . | wc -l)" -eq 2
"$G" find --fresh -t f -x c -c | grep -qx 2
test "$("$G" find --in sub -c)" = 1
test "$("$G" find --in sub -E -t f -x c -c)" = 2
test "$("$G" find --regex -c '^a(?=\.c$)')" = 1
test "$("$G" find --regex -c '^[ab]\.(c|txt)$')" = 2
if "$G" --strict-regex '(' sub/a.c >/dev/null 2>&1; then
    echo "invalid strict expression accepted" >&2
    exit 1
else
    test "$?" = 2
fi
"$G" forget sub
test "$("$G" list | wc -l)" -eq 1
"$G" forget --all
test -z "$("$G" list)"
echo 'index lifecycle passed'
