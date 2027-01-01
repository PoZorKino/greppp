import argparse
import os
from pathlib import Path
from statistics import median
import subprocess
import sys
import tempfile
import time

CASES = {
    "linux": [
        ["kmem_cache_alloc_node"],
        ["-w", "EXPORT_SYMBOL_GPL"],
        [r"spin_lock_irqsave\(&.*->lock"],
        ["-i", "drm_atomic_helper_commit"],
        ["copy_from_user|copy_to_user"],
        ["[0-9]{17}"],
    ],
    "chromium": [["RenderFrameHostImpl::GetProcess"]],
}


def run(cmd, env, root):
    start = time.monotonic()
    proc = subprocess.run(cmd, cwd=root, env=env, stdin=subprocess.DEVNULL,
                          capture_output=True, timeout=180, check=True)
    elapsed = (time.monotonic() - start) * 1000
    return elapsed, sorted(proc.stdout.split(b"\n"))


def compare(name, root, gpp, cache):
    env = dict(os.environ, GPP_NO_DAEMON="1", GPP_THREADS="6", GPP_INDEX_DIR=str(cache / "index"),
               GPP_CONFIG_PATH=os.devnull, HOME=str(root), LC_ALL="C.UTF-8")
    env.pop("GPP_LEGACY_CACHE", None)
    plain = dict(env, GPP_INDEX_DIR=str(cache / "empty"))
    times = []
    for args in (["--full"], []):
        samples = [run([gpp, "index", *args, "."], env, root)[0] for _ in range(4)]
        times.append(f"{median(samples[1:]):.2f}")
    size = sum(p.stat().st_size for p in (cache / "index").rglob("*") if p.is_file())
    print(name, *times, size, sep="\t", file=sys.stderr, flush=True)
    search = [gpp, "--no-config", "-n", "--no-heading"]
    commands = [(["rg", "-j6", "--no-config", "-n", "--no-heading"], env),
                (search, plain), (search, env)]
    if name == "linux":
        commands.insert(0, (["grep", "-rnIHE", "--exclude-dir=.git"], env))
    for case in CASES[name]:
        samples = [[] for _ in commands]
        reference = None
        for turn in range(4):
            for step in range(len(commands)):
                i = (turn + step) % len(commands)
                cmd, settings = commands[i]
                elapsed, lines = run(cmd + case + ["."], settings, root)
                if reference is None:
                    reference = lines
                elif lines != reference:
                    raise RuntimeError(f"output differs on {name} for {cmd} {case}")
                if turn:
                    samples[i].append(elapsed)
        if (cache / "empty").exists() or not any((cache / "index").glob("*/MANIFEST")):
            raise RuntimeError("unexpected cache state")
        times = [f"{median(group):.2f}" for group in samples]
        if name == "chromium":
            times.insert(0, "-")
        print(name, " ".join(case), len(reference) - 1, *times, sep="\t", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--linux", type=Path, required=True)
    parser.add_argument("--chromium", type=Path, required=True)
    parser.add_argument("--gpp", type=Path, default=Path("target/release/gpp"))
    args = parser.parse_args()
    print("corpus\tpattern\tlines\tgrep_ms\trg_ms\tgpp_plain_ms\tgpp_indexed_ms", flush=True)
    print("corpus\tbuild_ms\trefresh_ms\tindex_bytes", file=sys.stderr, flush=True)
    with tempfile.TemporaryDirectory() as cache:
        for name in CASES:
            compare(name, getattr(args, name).resolve(), args.gpp.resolve(), Path(cache) / name)


if __name__ == "__main__":
    main()
