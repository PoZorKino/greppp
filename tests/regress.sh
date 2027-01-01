#!/bin/sh
export GPP_NO_DAEMON=1
G=${GPP:-$(realpath "$(dirname "$0")/../target/release/gpp")}
W=$(mktemp -d)
export GPP_INDEX_DIR=$W/idx
cd "$W" || exit 1
fail=0
same() { name=$1; shift; a=$(eval "$1" 2>/dev/null | md5sum); b=$(eval "$2" 2>/dev/null | md5sum); if [ "$a" = "$b" ]; then echo "ok    $name"; else echo "FAIL  $name"; fail=1; fi; }

printf 'caf\303\251 x\nab\n' > u.txt; cp u.txt u2.txt
$G replace 'x*' _ u.txt >/dev/null 2>&1
same "replace with empty matches keeps utf-8 whole" "cat u.txt" "printf '_c_a_f_\303\251_ _\n_a_b_\n'"
same "replaced file is valid utf-8" "iconv -f UTF-8 -t UTF-8 u.txt >/dev/null && echo valid" "echo valid"

echo keep_me > .foo.gpp-tmp; echo foo > foo
$G replace foo bar foo >/dev/null 2>&1
same "existing temp-like file untouched" "cat .foo.gpp-tmp" "echo keep_me"

mkdir t; echo needle > t/a.txt; echo needle > t/.hidden.txt
$G index t >/dev/null 2>&1
$G replace needle pin t/.hidden.txt >/dev/null 2>&1
echo needle > t/.hidden.txt
$G replace needle pin t >/dev/null 2>&1
same "explicit hidden replace doesn't leak it into the index" "cat t/.hidden.txt" "echo needle"

same "multiline -o" "printf 'foo\nbar\n' | $G -U -o 'foo\nbar'" "printf 'foo\nbar\n' | rg -U -o 'foo\nbar'"
same "multiline -r" "printf 'x foo\nbar y\n' | $G -U -r Z 'foo\nbar'" "printf 'x foo\nbar y\n' | rg -U -r Z 'foo\nbar'"
same "multiline -v -m1" "printf 'foo\nfoo\nb\n' | $G -U -v -m1 foo" "printf 'foo\nfoo\nb\n' | rg -U -v -m1 foo"
same "multiline -v -q exit" "printf 'foo\nfoo\n' | $G -U -v -q foo; echo \$?" "printf 'foo\nfoo\n' | rg -U -v -q foo; echo \$?"

same "-U replace eating the trailing newline" "printf 'foo\nbar\n' | $G -U -r Z 'foo\n'; echo \$?" "printf 'foo\nbar\n' | rg -U -r Z 'foo\n'; echo \$?"
same "-U -o -n numbers every line of a match" "printf 'x\nfoo\nbar\nfoo\nbar\n' | $G -U -o -n 'foo\nbar'" "printf 'x\nfoo\nbar\nfoo\nbar\n' | rg -U -o -n 'foo\nbar'"
same "-U -C1 -r keeps context" "printf 'a\nb\nfoo\nbar\nc\nd\n' | $G -U -C1 -n -r Z 'foo\nbar'" "printf 'a\nb\nfoo\nbar\nc\nd\n' | rg -U -C1 -n -r Z 'foo\nbar'"
same "-U -n -r with captures across lines" "printf 'foo\nbar\nfoo\nbar\n' | $G -U -n -r '<\$0>' 'o\nb'" "printf 'foo\nbar\nfoo\nbar\n' | rg -U -n -r '<\$0>' 'o\nb'"
same "-U -C2 between two matches" "printf '1\n2\nx\ny\n3\n4\n5\nx\ny\n' | $G -U -C2 -n 'x\ny'" "printf '1\n2\nx\ny\n3\n4\n5\nx\ny\n' | rg -U -C2 -n 'x\ny'"
same "-U -o -r across lines" "printf 'foo\nbar\n' | $G -U -o -n -r Q 'oo\nba'" "printf 'foo\nbar\n' | rg -U -o -n -r Q 'oo\nba'"

echo hidden_word > t/.secret
same "explicit hidden file before index" "$G -c hidden_word t/.secret" "echo 1"
$G index --full t >/dev/null 2>&1
same "explicit hidden file after index" "$G -c hidden_word t/.secret" "echo 1"
same "explicit hidden file with --fresh" "$G --fresh -c hidden_word t/.secret" "echo 1"

: > empty.txt
same "empty -f file matches nothing" "printf 'x\ny\n' | $G -f empty.txt; echo \$?" "printf 'x\ny\n' | rg -f empty.txt; echo \$?"
printf 'zz\n\n' > blank.txt
same "-f with an empty line matches all" "printf 'x\ny\n' | $G -f blank.txt" "printf 'x\ny\n' | rg -f blank.txt"

same "lookahead sees earlier group" "printf 'abcabc\nabcx\n' | $G -P '(abc)(?=\\1)'" "printf 'abcabc\nabcx\n' | rg -P '(abc)(?=\\1)'"
same "lookahead capture used after" "printf 'abab\nabcd\n' | $G -P '(?=(ab))\\1\\1'" "printf 'abab\nabcd\n' | rg -P '(?=(ab))\\1\\1'"
same "-o empty matches over utf-8" "printf 'é1é\n' | $G -o '[0-9]*'" "printf 'é1é\n' | rg -o '[0-9]*'"
same "empty highlights preserve utf-8" "printf 'é\n' | $G --color always 'x*'" "printf 'é\n'"
printf 'café\nbar' > spans.txt
for opts in '-on' '-Uon' '-r Z' '-U -r Z'; do
    same "empty spans in file $opts" "$G $opts 'x*' spans.txt" "rg $opts 'x*' spans.txt"
    same "empty spans on stdin $opts" "$G $opts 'x*' < spans.txt" "rg $opts 'x*' < spans.txt"
done
same "end anchor without newline" "$G -r Z '$' spans.txt" "rg -r Z '$' spans.txt"

{ printf 'needle\n'; head -c 8388610 /dev/zero | tr '\000' x; printf '\nneedle\000x\nneedle'; } > late-nul
for workers in 1 16; do
    for opts in '-c' '-vc' '-cm2' '-Uic' '-wc'; do
        same "explicit late NUL $opts ($workers workers)" "GPP_THREADS=$workers $G $opts needle late-nul; echo \$?" "rg $opts needle late-nul; echo \$?"
    done
done

for offset in 65535 65536 65537; do
    { printf 'copy_to\n'; head -c "$((offset - 8))" /dev/zero | tr '\000' x; printf '\000\ncopy_from\n'; } > cutoff
    want=1
    if [ "$offset" = 65535 ]; then want=0; fi
    same "binary cutoff at $offset" "$G 'copy_to|copy_from' cutoff | wc -l" "echo $want"
    same "first hit after cutoff at $offset" "$G 'copy_from|copy_other' cutoff; echo \$?" "echo 1"
    same "text mode at $offset" "$G -ac 'copy_to|copy_from' cutoff" "echo 2"
done

mkdir folded
printf 'Kmem_cache\nſpin_locK\n' > folded/a
printf 'KMEM_CACHE\nspin_lock\n' > folded/b
$G index folded >/dev/null 2>&1 || exit 1
same "indexed folded alternatives" "$G -in 'kmem_cache|spin_lock' folded | sort" "rg -in 'kmem_cache|spin_lock' folded | sort"

mkdir repeats
printf '9ms\n123ms\n0xf012ABcd\n' > repeats/a
printf '9 minutes\nms\n0x\n' > repeats/b
printf 'x\0009ms\n' > repeats/bin
$G index repeats >/dev/null 2>&1 || exit 1
same "repeat suffix uses index" "$G --stats '[0-9]+ms' repeats 2>&1 >/dev/null | awk '/^cands/{print \$2}'" "echo 1"
same "repeat prefix uses index" "$G --stats '0x[0-9A-Fa-f]{8}' repeats 2>&1 >/dev/null | awk '/^cands/{print \$2}'" "echo 1"
same "indexed repeat with binary text" "$G -an '[0-9]+ms' repeats | sort" "rg -an '[0-9]+ms' repeats | sort"
same "indexed repeat replace" "$G replace '[0-9]+ms' time repeats >/dev/null && cat repeats/a" "printf 'time\ntime\n0xf012ABcd\n'"

same "continued word boundary" "printf 'foofoo foo\n' | $G -r '<\$1>' '\\b(foo)'" "printf '<foo>foo <foo>\n'"
same "continued non-boundary" "printf 'afoofoo\n' | $G -o '\\Bfoo'" "printf 'foo\nfoo\n'"
same "continued line anchor" "printf 'aaa\n' | $G -o '^a'" "printf 'a\n'"
same "alternation follows branch order" "printf 'abc\n' | $G -o 'a|abc'" "printf 'a\n'"
same "raw bytes around literal" "printf '\\377abc\\000abc\n' | $G -a -o abc" "printf 'abc\nabc\n'"
printf 'start\n1234\n\nmiddle\n5678\nend' > skipped.txt
same "preserve skipped text and missing newline" "$G replace '[0-9]{4}' X skipped.txt >/dev/null && cat skipped.txt" "printf 'start\nX\n\nmiddle\nX\nend'"

mkdir -p scoped/child scoped/other
printf 'aaa' > scoped/child/a
printf 'xyz' > scoped/other/b
$G find -c --in scoped --fresh >/dev/null 2>&1 || exit 1
touch -t 200001010000 "$GPP_INDEX_DIR"/names/*/base
printf 'z' > scoped/child/z
same "stale scoped count sees new names" "$G find -c --in scoped/child" "echo 2"
same "stale scoped path stays relative to index" "$G find -pc --in scoped/child child/z" "echo 1"
same "stale scoped du sees new size" "$G du -b --apparent scoped/child | tail -1 | awk '{print \$1}'" "echo 4"
same "scoped lookup leaves the parent alone" "find \"\$GPP_INDEX_DIR/names\" -name base -mtime +1 | wc -l" "echo 1"
same "everywhere refresh covers whole root" "$G find -Ec --in scoped/child" "echo 5"
same "limited reverse name sort" "$G find --in scoped -n1 -r -s name" "echo scoped/child/z"
same "count ignores output limit" "$G find -c --in scoped -n1" "echo 5"

printf 'unrelated\n123\n\nfooa\nfoob\nuntouched\nfooc' > preview.txt
same "preview skips unrelated lines and preserves numbering" "$G replace --dry-run 'foo([a-c])' 'prefix-\$1' preview.txt" "printf 'preview.txt\n4: - fooa\n4: + prefix-a\n5: - foob\n5: + prefix-b\n7: - fooc\n7: + prefix-c\n\n'"
same "replacement preserves gaps and final byte" "$G replace 'foo([a-c])' 'prefix-\$1' preview.txt >/dev/null && cat preview.txt" "printf 'unrelated\n123\n\nprefix-a\nprefix-b\nuntouched\nprefix-c'"
printf 'α α\nα β\nx x' > pairs.txt
same "backreferences without replacement captures" "$G replace -P '([a-zαβ]) \\1' same pairs.txt >/dev/null && cat pairs.txt" "printf 'same\nα β\nsame'"

cd /; rm -rf "$W"
[ $fail = 0 ] && echo ALL PASS
exit $fail
