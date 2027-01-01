from pathlib import Path
import os
import subprocess
import sys
import tempfile
import time

gpp = Path(os.environ.get("GPP", Path(__file__).resolve().parents[1] / "target/release/gpp")).resolve()
if sys.platform != "linux":
    sys.exit(0)

with tempfile.TemporaryDirectory() as tmp:
    parent = Path(tmp)
    tree = parent / "tree"
    cache = parent / "cache"
    env = dict(os.environ, GPP_INDEX_DIR=str(cache), GPP_NO_DAEMON="1", GPP_THREADS="2")

    def run(*args):
        p = subprocess.run([gpp, *args], env=env, cwd=tree, capture_output=True, timeout=15)
        assert p.returncode == 0, (args, p.stderr)
        return p

    def refresh(kind):
        result = run("index", "--compact", ".")
        assert kind in result.stderr, result.stderr

    def check():
        expected = sorted("./" + p.relative_to(tree).as_posix() for p in tree.rglob("*.txt")
                          if not p.is_symlink() and not p.name.startswith("ignored"))
        hits = run("--no-config", "-l", "needle", ".").stdout.decode().splitlines()
        assert sorted(hits) == expected, (sorted(hits), expected)

    for name in ("one", "two/deep", "empty", "move/child"):
        (tree / name).mkdir(parents=True)
    for i in range(100):
        (tree / "one" / f"{i}.txt").write_text(f"needle {i}\n")
    (tree / "two/deep/edit.txt").write_text("needle old")
    (tree / "move/child/a.txt").write_text("needle moved")
    (tree / ".gitignore").write_text("ignored*\n")
    (tree / "ignored.txt").write_text("needle")
    run("index", "--compact", "--full", ".")
    check()
    refresh(b"directory checkpoint")
    (tree / "two/deep/edit.txt").write_text("needle new version")
    (tree / "one/1.txt").unlink()
    (tree / "move").rename(tree / "renamed")
    (tree / "one/sub").mkdir()
    (tree / "one/sub/fresh.txt").write_text("needle")
    (tree / "one/sub/ignored2.txt").write_text("needle")
    (tree / "empty/new.txt").write_text("needle")
    refresh(b"directory checkpoint")
    check()
    assert b"new version" in run("--no-config", "new version", ".").stdout
    local_ignore = tree / "empty/.ignore"
    local_ignore.write_text("new.txt\n")
    refresh(b"full scan")
    assert b"empty/new.txt" not in run("--no-config", "-l", "needle", ".").stdout
    local_ignore.write_text("other.txt\n")
    refresh(b"full scan")
    check()
    local_ignore.unlink()
    refresh(b"full scan")
    check()
    checkpoint = next(cache.glob("*/directories"))
    checkpoint.write_bytes(checkpoint.read_bytes()[:40])
    refresh(b"full scan")
    refresh(b"directory checkpoint")
    (tree / ".gitignore").write_text("ignored2*\n")
    refresh(b"full scan")
    assert run("--no-config", "-l", "needle", ".").stdout.count(b"ignored.txt") == 1
    (tree / ".gitignore").write_text("ignored*\n")
    refresh(b"full scan")
    for i in range(16):
        (tree / "one/2.txt").write_text(f"needle edit {i:03}\n")
        refresh(b"directory checkpoint")
    check()
    for i in range(2):
        (tree / f"offline{i}.txt").write_text("needle")
        log = parent / f"log{i}"
        with log.open("wb") as output:
            p = subprocess.Popen([gpp, "daemon", tree], stderr=output, env=env)
        try:
            deadline = time.monotonic() + 10
            while b"daemon: watching" not in log.read_bytes():
                assert p.poll() is None and time.monotonic() < deadline, log.read_text()
                time.sleep(.03)
            assert b"directory checkpoint" in log.read_bytes(), log.read_text()
            check()
        finally:
            p.terminate()
            p.wait(timeout=5)
    print("restart, ignore changes, damaged checkpoint and compact index passed")
