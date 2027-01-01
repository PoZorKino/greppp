from pathlib import Path
import os
import random
import subprocess
import sys
import tempfile

gpp = str(Path(os.environ.get("GPP", Path(__file__).resolve().parents[1] / "target/release/gpp")).resolve())
env = dict(os.environ, GPP_NO_DAEMON="1")
rng = random.Random(113)
tokens = [
    "abc", "abxy", "a", "b", "xyz", "xy", "abc abc", "aa", "ab", "aaa", "_x", "_", "x-y",
    "foo", "bar", "baz", "FOO", "Foo", "foo:foo", "GET", "HTTP", "HTTP/2", "http://", "https://",
    "alpha", "beta", "alpha:alpha", "begin", "end", "id", "ms", "0", "9", "013", "739ms",
    "0x1AcB2D34", "abc123", "1234567890", "A_B", "ABC_123", "file.rs", "é", "café", "αβγ",
    "Я", "Жук", "K", "ſ", "東京", "৯", "١٢٣", "🐱", " \t", "\u00a0", "\u2003",
    " ", ".", "/", "--", ":", "[]", "=", "(", ")", "a" * 65, "x" * 127, "a" * 257,
]
lines = dict.fromkeys(["", *tokens])
while len(lines) < 1024:
    sep = rng.choice(["", "", " ", "\t", ":", "/", "=", ".", "_"])
    lines[sep.join(rng.choices(tokens, k=rng.randint(2, 12)))] = None
data = ("\n".join(lines) + "\n").encode()

patterns = [
    r"abc", r"(foo|bar)", r"abx?y", r"abx{0,2}y", r"ab[cd]?", r"ab[a-z]", r"[A-Z]+ms",
    r"^foo", r"bar$", r"^$", r"^a.*b$", r"^.{1,9}$", r"^[a-z]+$", r"^\s*$", r"[^a-z]+",
    r"\bfoo\b", r"\b\w{2,6}\b", r"\b[0-9]+ms\b", r"[0-9]{10}", r"0x[0-9a-fA-F]{8}",
    r"\d+", r"\s+", r"\w+", r"\p{L}+", r"\p{Lu}\p{Ll}+", r"\p{N}{1,3}", r"\S+",
    r"foo.*bar", r"foo.*?bar", r"abc.*abc", r"a.*a", r"a.*?a", r"a.+b", r"a.{0,4}b",
    r"é.*東京", r"αβγ", r"🐱.*?🐱", r"\b(?:abc|xyz)\b", r"(?:abc|a)b+", r"ab(?:x|y)?z",
    r"https?://", r"ABC_[0-9]+", r"[A-Z]{3,}_[0-9]+", r"[a-z]+:[a-z]+", r"\w+\.rs",
    r"(?:foo|bar)\s+\w+", r"foo|foobaz", r"(?:a|aa)+b", r"\w+=\w+", r"[a-zA-Z_]\w*",
    r"[^:/]+/[^:/]+", r"([a-z]+)([0-9]+)", r"[[:digit:]]+", r"(?:abc|xyz){1,3}",
    r"^(?:a|ab|abc|abcde)\s+", r"^(abc|x|π)\w{1,4}", r"^(?:abc|a|bar)\s*=\s+\w+",
]
pcre = [
    r"(?<id>[a-z]+):\k<id>", r"(?P<word>[a-z]+)\h+(?P=word)", r"(?'w'[a-z]+):\k'w'",
    r"(?<w>[a-z]+):\g{w}", r"(?<w>[a-z]+):\k{w}", r"[\h]+", r"\H+", r"\v+", r"\V+",
    r"foo(?=:)", r"(?<=foo):", r"foo(?!bar)", r"(?<!a)bc", r"(foo|bar):\1",
]

def run(tool, flags, pattern):
    result = subprocess.run([tool, "--no-config", "--color", "never", "-n", *flags, "--", pattern],
                            input=data, capture_output=True, env=env, timeout=15)
    if result.returncode not in (0, 1):
        raise RuntimeError((tool, flags, pattern, result.returncode, result.stderr[:180]))
    return result.returncode, result.stdout

total = failed = 0
for group, modes in [(patterns, [[], ["-i"], ["-v"], ["-o"]]), (pcre, [["-P"], ["-P", "-o"]])]:
    for pattern in group:
        for flags in modes:
            want = run("rg", flags, pattern)
            got = run(gpp, flags, pattern)
            total += len(lines)
            if got != want:
                missing = set(want[1].split(b"\n")) ^ set(got[1].split(b"\n"))
                print("DIFF", flags, pattern, sorted(missing)[:2])
                failed += 1
print(f"{total} line comparisons, {failed} differing runs")
if failed:
    sys.exit(1)

ascii_lines = []
for n in range(1, 258):
    ascii_lines.append(b"!" * n + b"1234567890" * (n % 5) + b"!" * (257 - n))
    ascii_lines.append(b"ZZZZZ " + b"A" * n + b" x")
for tail in [b"", b"\n", "٢٣٤٥٦٧٨٩٠١\nΔΕΖ\n".encode()]:
    raw = b"\n".join(ascii_lines) + tail
    for pattern in [r"[0-9]+", r"[0-9]{10}", r"\d{10}", r"[A-Z]{3,6}", r"\p{Lu}+", r"[0-9]{16}"]:
        args = ["--no-config", "-c", pattern]
        ref = subprocess.run(["rg", *args], input=raw, capture_output=True, env=env, timeout=10)
        got = subprocess.run([gpp, *args], input=raw, capture_output=True, env=env, timeout=10)
        if ref.returncode not in (0, 1) or (ref.returncode, ref.stdout) != (got.returncode, got.stdout):
            sys.exit(f"count mismatch for {pattern!r}: {ref.stdout!r} vs {got.stdout!r}")
print("18 range count comparisons passed")

count_cases = 0
for raw in [
    (b"abc abc abc\n" * 6200 + b"\n\n1234 test"),
    (b"x" * 65534 + b" \n\t" + " \u2003 \néψ\n".encode()) * 2,
    (b"abc 123\txyz\r\n" * 5500 + "東京\n".encode() + b" " * 320),
]:
    for pattern in [r"\s+", r"\S+", r"\s", r"\w+", r"\d+", r"(?s).", r"(?s).+", r"[^a]+",
                    r"[abc]", r"[a-zA-Z0-9_]+", "abc", " ", "x", "abc abc", r"abc[0-9]{2}", r"[0-9]{2}abc"]:
        for flags in (["-c"], ["-vc"], ["-Uc"]):
            args = ["--no-config", *flags, "--", pattern]
            want = subprocess.run(["rg", *args], input=raw, capture_output=True, env=env, timeout=10)
            got = subprocess.run([gpp, *args], input=raw, capture_output=True, env=env, timeout=10)
            if want.returncode not in (0, 1) or (want.returncode, want.stdout) != (got.returncode, got.stdout):
                sys.exit(f"stream count mismatch for {pattern!r} {flags}: {want.stdout!r} vs {got.stdout!r}")
            count_cases += 1
print(f"{count_cases} stream count comparisons passed")

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp) / "tree"
    root.mkdir()
    env.update(GPP_INDEX_DIR=str(Path(tmp) / "cache"), GPP_THREADS="2")
    grouped = list(lines)
    for i in range(128):
        (root / f"{i:03}.txt").write_text("\n".join(grouped[i::128]) + "\n", encoding="utf-8")

    def indexed(tool, pattern, flags):
        result = subprocess.run([tool, "--no-config", "--color", "never", "--sort", "path", "-n", *flags,
                                 "--", pattern, "."], cwd=root, capture_output=True, env=env, timeout=15)
        if result.returncode not in (0, 1):
            raise RuntimeError((tool, pattern, result.returncode, result.stderr[:180]))
        return result.returncode, result.stdout

    cases = [(p, f) for p in patterns for f in ([], ["-i"])] + [(p, ["-P"]) for p in pcre]
    expected = [indexed("rg", p, f) for p, f in cases]
    for mode in (["--legacy"], []):
        subprocess.run([gpp, "index", "--full", *mode, "."], cwd=root, env=env, check=True, capture_output=True)
        for (pattern, flags), want in zip(cases, expected):
            got = indexed(gpp, pattern, flags)
            if got != want:
                print("INDEX DIFF", mode, pattern, flags)
                failed += 1
print(f"{2 * len(cases)} indexed comparisons, {failed} differences")
if failed:
    sys.exit(1)

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp) / "tree"
    root.mkdir()
    env.update(GPP_INDEX_DIR=str(Path(tmp) / "cache"), GPP_THREADS="2")
    for i in range(195):
        (root / f"{i:03}").write_bytes(b"needle\n" * (i + 1))
    subprocess.run([gpp, "index", "--compact", "."], cwd=root, env=env, check=True, capture_output=True)
    for i in range(195):
        (root / f"{i:03}").write_bytes(b"other\n" if i % 3 == 0 else b"needle\n" * (400 - i))
    for flags in (["-l"], ["-c"], ["-n"], ["-vc"]):
        def results(tool):
            run = subprocess.run([tool, "--no-config", *flags, "needle", "."], cwd=root,
                                 env=env, capture_output=True, check=True, timeout=15)
            return sorted(run.stdout.splitlines())
        if results("rg") != results(gpp):
            sys.exit(f"stale size mismatch for {flags}")
    print("changed file sizes and batched output passed")

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp) / "tree"
    cache = Path(tmp) / "cache"
    root.mkdir()
    env.update(GPP_INDEX_DIR=str(cache), GPP_THREADS="3")
    for n in (0, 1, 65535, 65536, 65537, 262143, 262144, 262145, 1048575, 1048576, 1048577):
        (root / f"{n}.txt").write_bytes((b"x" * max(n - 8, 0) + b"\nneedle\n")[:n])
    for cut in (1, 3, 5):
        start = 262144 - cut
        (root / f"edge-{cut}").write_bytes(b"x" * (start - 1) + b"\nneedle\n" + b"a" * 1048576)
    (root / "absent").write_bytes(b"other\n" * 180000)
    (root / ".git").mkdir()
    (root / "nested").mkdir()
    (root / "nested" / ".gitignore").write_text("/excluded\n")
    (root / "nested" / "excluded").write_text("needle\n")
    (root / "nested" / "keep").write_text("needle\n" * 12000)
    (root / "bom").write_bytes(b"\xef\xbb\xbfneedle\n")
    (root / "wide").write_bytes(("x\n" * 270000 + "needle\n").encode("utf-16"))
    (root / "data").write_bytes(b"\0needle\n" + b"x\n" * 40000)
    (root / ".rgignore").write_text("ignored\n")
    (root / "ignored").write_text("needle\n")

    def plain(tool, *args):
        flags = ["--no-index"] if tool == gpp else []
        proc = subprocess.run([tool, "--no-config", *flags, *args, "."], cwd=root, env=env,
                              capture_output=True, check=True, timeout=15)
        return sorted(proc.stdout.split(b"\n"))

    for flags in (["-n"], ["-l"], ["-c"], ["-a", "-n"], ["--pre", "cat", "-l"],
                  ["--sort", "path", "-n"], ["-g", "*.txt", "-n"]):
        assert plain(gpp, *flags, "needle") == plain("rg", *flags, "needle"), flags
    for args in (["-n", "needle|needless"], ["-n", r"nee\w+le"], ["-vc", "needle"],
                 ["--files", "-g", "nested/*"], ["-l", "-g", "nested/*", "needle"]):
        assert plain(gpp, *args) == plain("rg", *args), args
    assert not cache.exists()
    subprocess.run([gpp, "index", "."], cwd=root, env=env, capture_output=True, check=True)
    (root / "new").write_text("needle\n")
    before = {p: p.stat().st_mtime_ns for p in cache.rglob("*")}
    for args in (["--files"], ["-n", "needle"]):
        assert plain(gpp, *args) == plain("rg", *args)
    assert before == {p: p.stat().st_mtime_ns for p in cache.rglob("*")}
    print("plain scans, chunk boundaries, encodings and stale index bypass passed")

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp) / "tree"
    sub = root / "sub"
    sub.mkdir(parents=True)
    env.update(GPP_INDEX_DIR=str(Path(tmp) / "cache"), GPP_THREADS="3")
    (root / "alpha").write_text("first")
    (sub / "a.txt").write_text("old")
    (sub / "π.rs").write_text("test")
    (root / "binary").write_bytes(b"\0")
    (root / ".rgignore").write_text("ignored\n")
    (root / "ignored").touch()
    with (sub / "large.txt").open("wb") as f:
        f.write(b"too large\n")
        f.truncate((256 << 20) + 1)

    def listing(tool, cwd, args):
        p = subprocess.run([tool, "--no-config", "--files", *args], cwd=cwd, env=env,
                           capture_output=True, timeout=15)
        assert p.returncode in (0, 1), p.stderr
        return p.returncode, p.stdout if "--sort" in args else sorted(p.stdout.split(b"\n"))

    for stage in ("plain", "indexed", "refreshed"):
        if stage == "refreshed":
            (sub / "a.txt").unlink()
            (sub / "new.txt").write_text("added")
            (root / "alpha").write_text("changed")
        if stage != "plain":
            subprocess.run([gpp, "index", "."], cwd=root, env=env, check=True, capture_output=True)
        for cwd in [root, sub]:
            paths = [[], ["."], ["./"], [str(cwd)], ["-g", "*.txt"], ["-t", "rust"], ["-g", "absent"]]
            if cwd == root:
                paths += [["sub"], ["./sub/"], ["alpha", "sub"], ["sub", "alpha"]]
            for path in paths:
                for sort in ([], ["--sort", "path"]):
                    args = sort + path
                    assert listing(gpp, cwd, args) == listing("rg", cwd, args), (stage, cwd, args)
        if Path("/dev/full").is_char_device():
            with open("/dev/full", "wb") as full:
                p = subprocess.run([gpp, "--no-config", "--files", "."], cwd=root, env=env,
                                   stdout=full, stderr=subprocess.PIPE, timeout=15)
                assert p.returncode == 2 and p.stderr, (stage, p.returncode)
    print("plain, indexed and refreshed file lists matched ripgrep")
