from pathlib import Path
import os
import subprocess
import tempfile

gpp = Path(os.environ.get("GPP", Path(__file__).resolve().parents[1] / "target/release/gpp")).resolve()
previous = Path(os.environ.get("GPP_PREVIOUS", gpp)).resolve()

with tempfile.TemporaryDirectory() as tmp:
    base = Path(tmp)
    tree = base / "tree"
    cache = base / "cache"
    tree.mkdir()
    env = dict(os.environ, GPP_NO_DAEMON="1", GPP_THREADS="3", GPP_INDEX_DIR=str(cache))
    env.pop("GPP_LEGACY_CACHE", None)

    def run(*args, exe=gpp, legacy=False):
        settings = dict(env, GPP_LEGACY_CACHE="1") if legacy else env
        p = subprocess.run([exe, *args], cwd=tree, env=settings, capture_output=True, timeout=30)
        if p.returncode not in (0, 1):
            raise RuntimeError((args, p.stderr[:200]))
        return p.returncode, p.stdout

    def results(exe):
        cases = [
            ["find", "-c"], ["find", "-p", "src/part"], ["find", "part-03/row"],
            ["find", "-n", "18", "-s", "name", "-r"], ["find", "-s", "size", "-n", "19"],
            ["find", "--regex", "-p", r"part-\d+/row.*txt"], ["find", "-x", "txt", "--in", "src"],
            ["find", "--size", "+1k", "-l"], ["find", "-g", "src/part-01/*"],
            ["du", "-b", "--apparent", "-d", "1"], ["du", "-d", "2", "-b", "src"],
            ["--sort", "path", "-c", "needle", "src"], ["--sort", "path", "-n", "sparse", "src"],
            ["--sort", "path", "-n", "row-[0-9]+", "src"],
        ]
        return [run(*args, exe=exe) for args in cases]

    for i in range(48):
        parent = tree / "src" / f"part-{i:02}"
        parent.mkdir(parents=True)
        for j in range(40):
            data = "needle row-123 " + ("sparse" if j == 1 else "other")
            (parent / f"row-{j}.txt").write_text(data + "\n")
    (tree / "src.txt").write_bytes(b"binary\0")
    (tree / "src-more").mkdir()
    (tree / "src-more/a").write_bytes(b"x" * 75000)
    (tree / "src/empty").mkdir()
    (tree / "src/é").write_text("needle")
    (tree / "src/link").symlink_to("empty")
    os.link(tree / "src-more/a", tree / "src-more/b")
    assert run("find", "--fresh", "-c", legacy=True)[0] == 0
    assert run("index", "--legacy", ".")[0] == 0
    names = next(cache.glob("names/*/base"))
    manifest = next(cache.glob("*/MANIFEST"))
    assert names.read_bytes()[:8] == b"GPPNAME2"
    expected = results(previous)
    assert results(gpp) == expected
    age = [f.stat().st_mtime_ns for f in (names, manifest)]
    weight = names.stat().st_size
    assert run("index", "--repack", ".")[0] == 0
    assert names.read_bytes()[:8] == b"GPPNAME3" and names.stat().st_size < weight
    assert [f.stat().st_mtime_ns for f in (names, manifest)] == age
    assert results(gpp) == expected
    assert run("index", "--repack", "--legacy", ".")[0] == 0
    assert names.read_bytes()[:8] == b"GPPNAME2"
    assert results(previous) == expected
    assert run("find", "--fresh", "-c")[0] == 0
    assert run("index", "--full", ".")[0] == 0
    assert names.read_bytes()[:8] == b"GPPNAME3"
    assert results(gpp) == expected
    moved = base / "offline"
    tree.rename(moved)
    p = subprocess.run([gpp, "index", "--repack", tree], env=env, capture_output=True)
    assert p.returncode == 0, p.stderr
    moved.rename(tree)
    assert results(gpp) == expected
    print("compact and legacy caches, timestamps, queries and offline repacking passed")
