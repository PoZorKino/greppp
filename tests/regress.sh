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
same "replace with empty matches keeps utf-8 whole" "cat u.txt" "printf '_c_a_f_\303\251_ __\n_a_b_\n'"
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

same "TRE backreference" "printf 'abcabc\nabcx\n' | $G '(abc)\\1'" "printf 'abcabc\n'"
same "word boundary after a match" "printf 'foofoo foo\n' | $G -r '<\$1>' '\\b(foo)'" "printf '<foo>foo <foo>\n'"
same "non-boundary after a match" "printf 'afoofoo\n' | $G -o '\\Bfoo'" "printf 'foo\nfoo\n'"
same "anchor after a match" "printf 'aaa\n' | $G -o '^a'" "printf 'a\n'"
same "binary byte matching" "printf '\\377abc\\000abc\n' | $G -a -o 'abc'" "printf 'abc\nabc\n'"
same "fixed alternatives with punctuation" "printf 'a[i]\nai\nx|y\nx\n' | $G -F -e 'a[i]' -e 'x|y'" "printf 'a[i]\nx|y\n'"
same "inline case flag with capture" "printf 'AbC abc\n' | $G -o -r '\$1' '(?i)(abc)'" "printf 'AbC\nabc\n'"
same "bounded class skips short runs" "printf '12345\n67890\nx1234567890\n12345678901' | $G -n -o '[0-9]{10}'" "printf '3:1234567890\n4:1234567890\n'"
same "optional class can match empty lines" "printf 'a\n\nb\n' | $G -c '[0-9]{0,3}'" "echo 3"
same "invert with rejected candidates" "printf 'skip\n12x\n12\nno\n' | $G -v -m2 '^[0-9]{2}$'" "printf 'skip\n12x\n'"
printf 'first\n1234\n\nmiddle\n5678\nlast' > runs.txt
same "replacement retains skipped lines and final byte" "$G replace '[0-9]{4}' X runs.txt >/dev/null && cat runs.txt" "printf 'first\nX\n\nmiddle\nX\nlast'"
same "TRE leftmost longest" "printf 'abc\n' | $G -o 'a|abc'" "printf 'abc\n'"
same "TRE approximate match in index" "$G -c '(pim){~1}' t | cut -d: -f2" "echo 1"
same "numbered captures" "printf 'ab a\n' | $G -r '\$2:\$1' '(a)(b)?'" "printf 'b:a :a\n'"
same "-o empty matches over utf-8" "printf 'é1é\n' | $G -o '[0-9]*'" "printf 'é1é\n' | rg -o '[0-9]*'"

cd /; rm -rf "$W"
[ $fail = 0 ] && echo ALL PASS
exit $fail
