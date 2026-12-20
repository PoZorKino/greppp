"""Exercise indexed, incremental and parallel paths on a deterministic tree."""
import os
from pathlib import Path
import subprocess
import tempfile

binary = Path(os.environ.get("GPP", "target/release/gpp")).resolve()


def run(*args, threads=4, status=0):
    result = subprocess.run([binary, *args], cwd=tree, env=dict(env, GPP_THREADS=str(threads)),
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE)
    assert result.returncode == status, (args, result.returncode)
    return result.stdout


with tempfile.TemporaryDirectory() as tmp:
    tree = Path(tmp) / "tree"
    tree.mkdir()
    alias = tree.parent / "alias"
    alias.symlink_to(tree, target_is_directory=True)
    env = dict(os.environ, GPP_INDEX_DIR=str(tree.parent / "cache"), GPP_NO_DAEMON="1",
               GPP_CONFIG_PATH=os.devnull, PWD=str(alias))
    files = [tree / f"source{i:03d}" for i in range(197)]
    for i, path in enumerate(files):
        path.write_text(f"id_{i} abc abcd\n" + ("needle(a)\n" if i % 2 else "other\n"))
    files[1].write_text("Kelvin ſample\n", encoding="utf-8")
    files[2].write_text("needle(a)\n", encoding="utf-16")
    files[3].write_text("x" * 65534 + "needle(a)\n")
    run("index", "--mem-mb", "1")
    for pattern in ("abc", "abcd", r"needle\(", "needle|other", r"\bid_1", "[a-z]+_[0-9]+",
                    r"abc.*abcd", r"abc.*abcz?", r"abc.*abcd|other"):
        expected = sorted(run("-l", pattern, *files, threads=1).splitlines())
        assert sorted(run("-l", pattern, ".").splitlines()) == expected, pattern
    assert run("-i", "-l", "kelvin|sample", ".") == b"source001\n"
    files[4].unlink()
    for i in range(34):
        files[0].write_text(f"updated_{i}!\n")
        assert run("--fresh", "-l", f"updated_{i}!", ".") == b"source000\n"
    assert len(run("-l", "-F", "abc", ".").splitlines()) == len(files) - 5
    assert run("-l", "updated_", ".") == b"source000\n"
    assert b"source004" not in run("--files", ".").splitlines()

    # Rebuild with full-sized blocks. A sparse key with a gap above 127
    # exercises both bytes of a document delta.
    files[-1].write_text("rare_key 'space here'\n")
    run("index", "--full")
    assert run("-l", "-F", "rare_key 'space here'", ".") == b"source196\n"

    # The new segment and the base segment each supply enough candidates
    # to start workers. A path shadowed by an update must only appear once.
    for path in files[10:90]:
        path.write_text("abcde first abcd\nabcd abcde\nabcde café abcd\n")
    run("index")
    for pattern in ("abc.*abcd", "abcde.*abcd"):
        expected = sorted(run("-n", pattern, *(p for p in files if p.exists()),
                              threads=1).splitlines())
        for threads in (1, 4):
            assert sorted(run("-n", pattern, ".", threads=threads).splitlines()) == expected

    directory = tree / "group"
    directory.mkdir()
    (directory / "Config.ini").write_text("hello")
    (tree / "group.txt").write_text("test")
    assert run("find", "--fresh", "-c", "config") == b"1\n"
    assert run("find", "--fresh", "-c", "config") == b"1\n"
    assert run("find", "-c", "group/Config") == b"1\n"
    usage = run("du", "-b", "--apparent", "-d1")
    assert b"5  group/\n" in usage and b"4  group.txt\n" in usage
    (tree / "config-two").write_text("new file")
    assert run("find", "--fresh", "-c", "config") == b"2\n"
    assert b"8  config-two\n" in run("du", "-b", "--apparent", "-d1")

    # Multiple batches with a short tail and no trailing newline.
    medium = tree / "medium"
    medium.write_bytes(b"abc-99\nskip\n" * 30000 + b"xyz-88")
    expected = b"".join(f"{2*i+1}:abc-99\n".encode() for i in range(30000)) + b"60001:xyz-88\n"
    for threads in (1, 4):
        assert run("-n", r"^\w+-\d+$", medium, threads=threads) == expected
        assert run("-c", r"^\w+-\d+$", medium, threads=threads) == b"30001\n"

    # Vary line boundaries across the chunks and leave the final line unterminated.
    large = tree / "large"
    block = b"irrelevant\n" * 1003
    large.write_bytes((block + "Néedle word\n".encode()) * 513 + b"Needle word")
    expected = b"".join(str(i).encode() + b":" + line + b"\n"
                        for i, line in enumerate(large.read_bytes().splitlines(), 1)
                        if line.startswith(b"N"))
    for threads in (1, 4):
        for pattern in (r"\p{Lu}\p{Ll}+ \p{Ll}+", r"\p{Lu}\p{Ll}+.\p{Ll}+", "word"):
            assert run("-n", pattern, large, threads=threads) == expected
            assert run("-c", pattern, large, threads=threads) == b"514\n"
    large.write_bytes(b"start" + b"x" * (5 << 20) + b" last\nnext\n")
    assert run("-n", "last|next", large).endswith(b" last\n2:next\n")
    assert run("-c", "last|next", large) == b"2\n"

    # A newline exactly at the read boundary, followed by a line which
    # extends past the next block's overlap. Ignore an incomplete binary tail.
    width = 128 * 1024
    first = b"hit" + b"x" * (width - 4) + b"\n"
    second = b"hit" + b"y" * (width + 600) + b"\n"
    tail = b"hit\x00end\nhit\n" + b"skip\n" * 900000
    large.write_bytes(first + second + tail)
    for threads in (1, 4):
        assert run("-n", "hit", large, threads=threads) == b"1:" + first + b"2:" + second
        assert run("-c", "hit", large, threads=threads) == b"4\n"
        assert run("-a", "-n", "hit", large, threads=threads) == (
            b"1:" + first + b"2:" + second + b"3:hit\x00end\n4:hit\n")
    large.write_bytes(b"hit\n" + tail)
    assert run("-n", "hit", large, status=1) == b""

    # Exercise shared eight-byte prefix and suffix checks, including a
    # shorter unrelated occurrence of the shared suffix at the start.
    large.write_bytes(b"tail\n" + block * 513 + b"red_tail\nblue_tail\nred_other\n")
    assert run("-c", "red_tail|blue_tail", large) == b"2\n"
    assert run("-c", "red_tail|red_other", large) == b"2\n"
    assert run("-c", "red_tail|red_other|red_not_here", large) == b"2\n"

with tempfile.TemporaryDirectory() as tmp:
    tree = Path(tmp) / "repo"
    env = dict(os.environ, GPP_INDEX_DIR=str(Path(tmp) / "cache"), GPP_NO_DAEMON="1",
               GPP_CONFIG_PATH=os.devnull, PWD=str(tree))
    (tree / ".git/info").mkdir(parents=True)
    (tree / "src/nested/deeper").mkdir(parents=True)
    (tree / "src/blocked").mkdir()
    (tree / ".git/info/exclude").write_text("/src/excluded.txt\n")
    (tree / ".ignore").write_text("extra.txt\n")
    rules = tree / ".gitignore"
    rules.write_text("/src/parent.txt\nsrc/**/a.txt\nsrc/blocked/\nsrc/**/b*.txt\n")
    (tree / "src/nested/.gitignore").write_text("!back.txt\n")
    protected = ["parent.txt", "excluded.txt", "extra.txt", "a.txt", "nested/a.txt",
                 "nested/deeper/a.txt", "blocked/inside.txt", "nested/bad.txt"]
    visible = ["keep.txt", "nested/back.txt", "nested/deeper/other.txt"]
    for name in protected + visible:
        (tree / "src" / name).write_text("abc\n")

    # Check an unindexed subdirectory without starting a background indexer.
    preview = run("replace", "--dry-run", "abc", "xyz", "src")
    assert preview.count(b"- abc") == len(visible), preview
    assert not run("replace", "--dry-run", "abc", "xyz", "src/blocked", status=1)
    run("index", "src")
    assert sorted(run("--files", "src").decode().splitlines()) == sorted("src/" + p for p in visible)
    run("replace", "abc", "xyz", "src")
    for name in protected:
        assert (tree / "src" / name).read_text() == "abc\n", name
    for name in visible:
        assert (tree / "src" / name).read_text() == "xyz\n", name

    # A newly excluded file can still be present in the existing index.
    rules.write_text(rules.read_text() + "/src/keep.txt\n")
    run("replace", "xyz", "abc", "src")
    assert (tree / "src/keep.txt").read_text() == "xyz\n"
    run("index", "--full", "--no-ignore", "src")
    run("replace", "xyz", "abc", "src")
    assert (tree / "src/keep.txt").read_text() == "abc\n"

    # A bad later argument must prevent writes to all earlier targets.
    run("replace", "abc", "xyz", "src/keep.txt", "missing.txt", status=2)
    assert (tree / "src/keep.txt").read_text() == "abc\n"
    run("replace", "abc", "xyz", "src", "missing.txt", status=2)
    assert all((tree / "src" / p).read_text() == "abc\n" for p in visible + protected)

    subject = tree / "cases"
    subject.write_text("FOO\nBAR\nbar\n")
    assert run("-e", "(?i)foo", "-e", "bar", subject) == b"FOO\nbar\n"
    assert run("-S", r"\Afoo", subject) == b"FOO\n"
    assert run("-S", "Foo", subject, status=1) == b""
    subject.write_text("abc abc\nABC ABC\n")
    for pattern in ("(?i)abc", "(?i:abc)", "(?<name>[a-zA-Z]+)", r"\p{L}+"):
        assert run("-Uc", pattern, subject) == b"2\n", pattern
    assert run("-Uc", r"abc\nABC", subject) == b"1\n"
    assert run("-Uc", r"\Aabc", subject) == b"1\n"
    assert run("-Uc", r"abc|\s", subject) == b"6\n"

    # Rust prints the line after the limit as context even if a later
    # match would cross the newline. ripgrep uses a match prefix here.
    subject.write_text("xfoo\nfoo abc foo\n")
    assert run("-U", "-m1", "-n", "-A1", r"\Dfoo", subject) == b"1:xfoo\n2-foo abc foo\n"

    # Reopen directories at every depth, then allow only header files.
    headers = tree / "headers"
    (headers / "include/arm64").mkdir(parents=True)
    (headers / ".gitignore").write_text("*\n!/**/\n!*.h\n")
    (headers / "include/arm64/timer.h").write_text("abc\n")
    (headers / "include/arm64/timer.c").write_text("abc\n")
    run("index", "headers")
    assert run("--files", "headers") == b"headers/include/arm64/timer.h\n"
    run("replace", "abc", "xyz", "headers")
    assert (headers / "include/arm64/timer.h").read_text() == "xyz\n"
    assert (headers / "include/arm64/timer.c").read_text() == "abc\n"

    # A space escaped at the end of a rule is part of the filename.
    spaces = tree / "spaces"
    spaces.mkdir()
    (spaces / ".gitignore").write_bytes(b"protected\\  \r\nordinary   \n")
    for name in ("protected ", "protected", "ordinary", "ordinary "):
        (spaces / name).write_text("abc\n")
    run("index", "spaces")
    assert sorted(run("--files", "spaces").splitlines()) == [
        b"spaces/ordinary ", b"spaces/protected"]
    run("replace", "abc", "xyz", "spaces")
    assert (spaces / "protected ").read_text() == "abc\n"
    assert (spaces / "ordinary").read_text() == "abc\n"
    assert (spaces / "protected").read_text() == "xyz\n"
    assert (spaces / "ordinary ").read_text() == "xyz\n"

    # Each expanded alternative must remain anchored, including negations
    # that would otherwise make ignored nested files eligible for replacement.
    braces = tree / "braces"
    (braces / "sub").mkdir(parents=True)
    for folder in (braces, braces / "sub"):
        for name in ("a.txt", "b.txt"):
            (folder / name).write_text("abc\n")
    (braces / ".gitignore").write_text("*.txt\n!/{a,b}.txt\n")
    run("index", "braces")
    assert sorted(run("--files", "braces").splitlines()) == [b"braces/a.txt", b"braces/b.txt"]
    run("replace", "abc", "xyz", "braces")
    for name in ("a.txt", "b.txt"):
        assert (braces / name).read_text() == "xyz\n"
        assert (braces / "sub" / name).read_text() == "abc\n"

print("parallel and incremental search passed")
