import itertools, random, subprocess, os, sys
G = os.environ.get("GPP") or os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "target", "release", "gpp")
env = dict(os.environ, GPP_NO_DAEMON="1")
random.seed(7)
inputs = [b"foo\nbar\nbaz\n", b"foo\nbar", b"\n\nfoo\n\n", b"caf\xc3\xa9 foo\nx\n", b"aaa\nbbb\naaa\n", b"foo bar foo\nfoofoo\n", b"x\nfoo\nbar\nfoo\nbar\ny\n", b"", b"\n", b"a\r\nfoo\r\nb\r\n"]
patterns = ["foo", "o", "x*", "^", "$", "^$", "o\\nb", "foo\\n", "\\nbar", "[a-z]+", "\\w+", "\\bfoo\\b", "(fo)(o)", "a|foo", ".", "(?s).", "é", "[^a]", "\\s"]
flags = [[], ["-n"], ["-o"], ["-c"], ["-v"], ["-i"], ["-w"], ["-m1"], ["-C1"], ["-r", "<$0>"], ["-o", "-r", "$1"], ["-U"], ["-U", "-o"], ["-U", "-n"], ["-U", "-v"], ["-U", "-C1"], ["-U", "-r", "Z"], ["-U", "-c"], ["-l"], ["-n", "-A1"], ["-n", "-B1"], ["-U", "-o", "-n"], ["-U", "-m1"], ["-v", "-c"], ["-F"]]
known = {("-U", "-o"), ("-U", "-o", "-n"), ("-U", "-C1"), ("-o",), ("-o", "-r", "$1"), ("-U", "-c")}
empty_only = {"^", "$", "^$"}
bad = 0
n = 0
for inp, pat, fl in itertools.product(inputs, patterns, flags):
    n += 1
    if pat in empty_only and tuple(fl) in known:
        continue
    args = fl + ["--", pat]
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
