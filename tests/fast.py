"""Exercise indexed, incremental and parallel paths on a deterministic tree."""
import os
from pathlib import Path
import subprocess
import tempfile

binary = Path(os.environ.get("GPP", "target/release/gpp")).resolve()


def run(*args, threads=4):
    result = subprocess.run([binary, *args], cwd=tree, env=dict(env, GPP_THREADS=str(threads)),
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, check=True)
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

    # Exercise shared eight-byte prefix and suffix checks, including a
    # shorter unrelated occurrence of the shared suffix at the start.
    large.write_bytes(b"tail\n" + block * 513 + b"red_tail\nblue_tail\nred_other\n")
    assert run("-c", "red_tail|blue_tail", large) == b"2\n"
    assert run("-c", "red_tail|red_other", large) == b"2\n"
    assert run("-c", "red_tail|red_other|red_not_here", large) == b"2\n"

print("parallel and incremental search passed")
