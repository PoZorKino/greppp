import itertools, random, subprocess, os, sys
G = os.environ.get("GPP") or os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "release", "gpp")
env = dict(os.environ, GPP_NO_DAEMON="1")

# A finite subprocess.run(input=...) cannot tell whether gpp waits for EOF.
def live_pipe(flags, expected, stop, pattern="ERROR|WARN", chunks=(b"ok\nERR", b"OR\nnext\n"), tail=b"WARN", final=b"4:WARN\n"):
    p = subprocess.Popen([G, "--no-config", *flags, pattern], env=env,
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        for chunk in chunks:
            p.stdin.write(chunk)
            p.stdin.flush()
        if stop:
            assert p.wait(timeout=5) == 0
            assert p.stdout.read() == expected
        else:
            import select
            received = b""
            while len(received) < len(expected):
                assert select.select([p.stdout], [], [], 5)[0], (pattern, flags, "no output before EOF", received)
                chunk = os.read(p.stdout.fileno(), 1024)
                assert chunk
                received += chunk
            assert received == expected, (pattern, flags, received)
            assert p.poll() is None
            out, err = p.communicate(tail, timeout=5)
            assert (out, err, p.returncode) == (final, b"", 0)
    finally:
        if p.poll() is None:
            p.kill()
        p.communicate()

if os.name == "posix":
    live_pipe(["-n"], b"2:ERROR\n", False)
    live_pipe(["-q"], b"", True)
    live_pipe(["-m1"], b"ERROR\n", True)
    live_pipe(["-m1", "-C1"], b"ok\nERROR\nnext\n", True)
    live_pipe(["-l"], b"<stdin>\n", True)
    for pattern in ["^", "$", "^.*$", "^(?:ok)?", "^|$"]:
        live_pipe(["-U", "-n"], b"1:ok\n2:ERROR\n3:next\n", False, pattern)
    live_pipe(["-U", "-n", "-C1"], b"1-ok\n2:\n3-next\n", False, "^$", (b"ok\n", b"\nne", b"xt\n"), b"tail", b"")
    live_pipe(["-U", "-n", "-r", "Z"], b"1:okZ\n", False, "$", (b"ok\n",), b"last", b"2:last\n")
    live_pipe(["-U", "-P", "-n"], b"1:foofoo\n", False, r"^([a-z]+)\1$", (b"foof", b"oo\nxy\n"), b"zz", b"3:zz\n")
    live_pipe(["-U", "-q"], b"", True, "^")
    live_pipe(["-U", "-l"], b"<stdin>\n", True, "$")
    live_pipe(["-U", "-c", "-m2"], b"1\n", True, "^")
    live_pipe(["-U", "-c", "-m2"], b"2\n", True, "$")
    live_pipe(["-U", "-m1", "-A1"], b"\nnext\n", True, "^$", (b"a\n\n", b"next\n"))
    live_pipe(["-U", "-o"], b"ok\n", False, "^ok?", (b"o", b"k\n"), b"oops", b"o\n")
    for pattern in [r"foo\nbar", r"foo\s+bar", r"(?s)foo.*?bar", r"(?s)foo.{1,3}bar", r"^(foo|baz)\nbar$"]:
        live_pipe(["-U", "-n"], b"2:foo\n3:bar\n", False, pattern, (b"skip\nfo", b"o\nb", b"ar\n"), b"foo\nbar", b"4:foo\n5:bar\n")
    live_pipe(["-U", "-n"], b"1:foo\n2:bar\n", False, r"(?s)foo.*bar", (b"foo\nbar\n",), b"more\nbar\nend\n", b"3:more\n4:bar\n")
    live_pipe(["-U", "-n"], b"1:foo\n", False, r"\Afoo", (b"fo", b"o\n"), b"foo\n", b"")
    live_pipe(["-U", "-n"], b"1:foo\n", False, r"foo|last\z", (b"foo\n",), b"last", b"2:last\n")
    live_pipe(["-U", "-n"], b"1:foo\n2:bar\n", False, r"\Afoo\nbar", (b"foo\n", b"bar\n"), b"other\n", b"")
    live_pipe(["-U", "-n"], b"1:foo\n", False, r"foo\n", (b"foo\n",), b"more", b"")
    live_pipe(["-U", "-q"], b"", True, r"\Ahello", (b"he", b"llo"))
    live_pipe(["-U", "-l"], b"<stdin>\n", True, r"foo\nbar", (b"foo\nb", b"ar"))
    live_pipe(["-U", "-q"], b"", True, r"(?s)foo.*bar", (b"foo\nbar\n",))
    live_pipe(["-U", "-l"], b"<stdin>\n", True, r"foo\nbar", (b"foo\nbar\n",))
    live_pipe(["-U", "-m1", "-A1"], b"foo\nbar\nnext\n", True, r"foo\nbar", (b"foo\n", b"bar\nnext\n"))
    live_pipe(["-U", "-cm1"], b"1\n", True, r"foo\nbar", (b"foo\nbar\n",))
    live_pipe(["-U", "-o", "-r", "$2:$1"], b"bar:foo\n", False, r"(foo)\n(bar)", (b"foo\nbar\n",), b"", b"")
    live_pipe(["-U", "-P", "-n"], b"1:foo\n2:foo\n", False, r"(foo)\n\1", (b"foo\nfoo\n",), b"", b"")

random.seed(7)
inputs = [b"foo\nbar\nbaz\n", b"foo\nbar", b"\n\nfoo\n\n", b"caf\xc3\xa9 foo\nx\n", b"aaa\nbbb\naaa\n", b"foo bar foo\nfoofoo\n", b"x\nfoo\nbar\nfoo\nbar\ny\n", b"", b"\n", b"a\r\nfoo\r\nb\r\n"]
patterns = ["foo", "o", "x*", "^", "$", "^$", "o\\nb", "foo\\n", "\\nbar", "[a-z]+", "\\w+", "\\bfoo\\b", "(fo)(o)", "a|foo", ".", "(?s).", "é", "[^a]", "\\s"]
flags = [[], ["-n"], ["-o"], ["-c"], ["-v"], ["-i"], ["-w"], ["-m1"], ["-C1"], ["-r", "<$0>"], ["-o", "-r", "$1"], ["-U"], ["-U", "-o"], ["-U", "-n"], ["-U", "-v"], ["-U", "-C1"], ["-U", "-r", "Z"], ["-U", "-c"], ["-l"], ["-n", "-A1"], ["-n", "-B1"], ["-U", "-o", "-n"], ["-U", "-m1"], ["-v", "-c"], ["-F"]]
bad = 0
n = 0
scan_cases = [
    *[(b"foo\n\nbar\n", pat, ["-U", *fl])
      for pat in (r"\s*", r"^\s*$", r"^(?:foo\n)?")
      for fl in (["-c"], ["-r", "Z"], ["-o", "-r", "<$0>"])],
    ("é\néé\n".encode(), r"\A", ["-U", "-m3"]),
    *[(b"ok\nERROR\nnext\n", pat, ["-U", flag])
      for pat in ("^", "$", "^|$", "^.*$", "^E?", "^(ok)?")
      for flag in ("-m2", "-cm2", "-m3")],
    *[(b"aa\n\nbbb\naaa\nccc", pat, ["-U", flag])
      for pat in ("^a*", "a*$", "^|$", "^(a+)?$", "^a|b")
      for flag in ("-n", "-o", "-c", "-v", "-C1", "-m1")],
    (b"foo\nfoo\n", r"\Afoo", ["-U", "-n"]),
    (b"foo\nfoo\nbar\n", r"\Afoo", ["-U", "-v"]),
    (b"foo\nbar\n\n", r"\A", ["-U", "-r", "Z"]),
    (b"foo\nbar\n", r"\z", ["-U", "-m1", "-C1"]),
    (b"foo\nfoo", r"foo\z", ["-U", "-n"]),
    (b"a\nb\nc\n", r"^(?:a|b\nc)$", ["-U", "-n"]),
    (b"abc\n\n" * 16385 + b"end", "^$", ["-U", "-c"]),
    (b"x" * 65536 + b"\nabc\nlast", "$", ["-U", "-c"]),
    (b"foofoo\nxy\nzz\n", r"^([a-z]+)\1$", ["-U", "-P", "-n"]),
    (b"foo\nfoo\nxx\n", r"^(foo\n)\1", ["-U", "-P", "-n"]),
    (b"last", "$", ["-U", "-o", "-n"]),
    (b"last", "$", ["-U", "-c"]),
    (b"a\nb\nc\n", "^$", ["-U", "-B2", "-n"]),
    (b"\na\nb\nc\n", "^$", ["-U", "-C1", "-n"]),
    (b"aac\nax\n", "(a)x|(a)(c)", ["-o", "-r", "[$1|$3]"]),
    (b"abbc\nababc\n", "ab+c", ["-o"]),
    (b"aabbbb\nabb\n", "ab{2,3}", ["-o"]),
    (b"abxabc\n", "ab(?<=b)c", ["-P", "-o"]),
    (b"aaax\nbaa\n", "a+$", []),
    (b"aaax\naaa\n", "a+", ["-w"]),
    (b"xab\nab\n", "^ab", ["-U"]),
    (b"a\nb\n", r"a\z", ["-n"]),
    ("éKabc\n".encode() + b"\xffab\n", "[a-z]+", ["-c"]),
    (b" abc\nint x\nvoid y\nlong\n", r"(?:int|long|void)\s+\w+", ["-n"]),
    (b"xyabc\nabc\n", r"^a.*c$", ["-v"]),
    (b"ababc\nabac\n", r"ab(ab)?c", ["-o", "-r", "[$1]"]),
    (b"copy_copy_from_user copy_to_user\ncopy_other\n", "copy_from_user|copy_to_user", ["-o"]),
    (b"aaaab\n", "aaab|aaac", ["-n"]),
    (b"foobar foobaz foo\n", "foobar|foobaz|foo", ["-o"]),
    (b"fooA fooB\nfooAx\nfooBy\n", "fooA.*x|fooB.*y", ["-c"]),
    (b"foobar foobaz\n", "(foobar)|(foobaz)", ["-r", "$2:$1"]),
    ("Kmem_cache KMEM_CACHE\nkmem_cache\n".encode(), "kmem_cache", ["-io"]),
    ("K unrelated\nKMEM_cache\n".encode(), "kmem_cache", ["-ic"]),
    ("ſpin_locK\nspin_lock\nKſ\n".encode(), "spin_lock", ["-in"]),
    ("sſs Kk\n".encode(), "(?-u)ss", ["-i"]),
    ("Kſ kS ks\n".encode(), "(?i:k)S", ["-o"]),
    (b"foo\nbar\n", "foo|foobaz", ["-v"]),
    (b"xxxxxxx@BCDEFGHxxxxxxx\140bcdefgh", "@bcdefgh", ["-i"]),
    (b"one\n" + b"x"*65532, "one|onetime", ["-c"]),
    (b"copy_to_user\0copy_from_user\n", "copy_to_user|copy_from_user", ["-a"]),
    *[(b"x"*n + b"KMem_Cache", "kmem_cache", ["-i"]) for n in range(33)],
    ("KK\n".encode(), "k", ["-io"]),
    ("Sſ\n".encode(), "s", ["-io"]),
    ("KK\n".encode(), "(?-u)k", ["-io"]),
    (b"foobar\n", "foo|foobar", ["-o"]),
    (b"ab\n", "ab", ["-F", "-o", "-e", "a", "-e"]),
    (b"123456789012\n1234567890\n", "[0-9]{10}", ["-c", "-m1"]),
    (b"ab1234\n", "([0-9]{3})", ["-r", "<$1>"]),
    (b"ab\naba", "a|ab", ["-o"]),
    (b"ab\naba", "ab|a", ["-o"]),
    (b"foobar\nbar\n", "(foo)|(bar)", ["-r", "<$1:$2>"]),
    (b"foofoo bar\nfoox\n", "foo|bar", ["-w"]),
    (b"foo\nfoobar\nxfoo\n", "^foo$|bar", ["-n"]),
    (b"foo\nabc\n\n", "foo|", ["-c"]),
    ("KKſs\n".encode(), "k|s", ["-io"]),
    ("ſsk\n".encode(), "[a-z]{3}", ["-i"]),
    (b"123456789\n123456789012\r\n\xff1234567890", "[0-9]{10}", ["-n"]),
    (b"123456789012\n", "[0-9]{10}", ["-o"]),
    (b"123x\n1234\n", "[0-9]{3}x", []),
    ("é123\n1234\n123\n".encode(), "[0-9]{3}", ["-w"]),
    (b"abcd\n", "[a-z]{2,4}?", ["-o"]),
    (b"abcd\n", "(?U)[a-z]{2,4}", ["-o"]),
    (b"abc\nxyz\n", "[a-z]{0}", ["-c"]),
    ("١٢٣\n".encode(), r"\d{3}", []),
    (b"12\n34\n123\n456", "[0-9]{3}", ["-C1", "-m1"]),
    (b"ab\ncd\n", r"[\x09-\x7e]{3}", []),
]
for inp, pat, fl in itertools.chain(itertools.product(inputs, patterns, flags), scan_cases):
    n += 1
    args = fl + (["--", pat] if fl[-1:] != ["-e"] else [pat])
    r = subprocess.run(["rg", "--no-config"] + args, input=inp, capture_output=True)
    g = subprocess.run([G, "--no-config", "--color", "never"] + args, input=inp, capture_output=True, env=env)
    if b"panicked" in g.stderr or g.returncode == 101:
        bad += 1
        print("PANIC", fl, repr(pat), repr(inp), g.stderr.decode(errors="replace").splitlines()[0])
        continue
    if r.returncode == 2 and g.returncode != 0:
        continue
    if (r.stdout, r.returncode) != (g.stdout, g.returncode):
        bad += 1
        if bad <= 40:
            print("DIFF", fl, repr(pat), repr(inp), "rg", repr(r.stdout[:80]), r.returncode, "gpp", repr(g.stdout[:80]), g.returncode)
print(f"{n} cases, {bad} differences")
sys.exit(1 if bad else 0)
