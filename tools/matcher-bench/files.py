import argparse
import os
from pathlib import Path
import resource
from statistics import median
import subprocess
import tempfile
import time


def cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def compare(name, root, cache, args):
    env = dict(os.environ, HOME=str(root), GPP_THREADS=str(args.workers), GPP_NO_DAEMON="1",
               GPP_CONFIG_PATH=os.devnull, GPP_INDEX_DIR=str(cache), LC_ALL="C.UTF-8")
    env.pop("GPP_LEGACY_CACHE", None)
    plain = dict(env, GPP_INDEX_DIR=str(cache / "empty"))
    current = str(args.gpp.resolve())
    subprocess.run([current, "index", "--full", "."], cwd=root, env=env,
                   stdin=subprocess.DEVNULL, capture_output=True, check=True)
    commands = [
        ("gpp", [current, "--no-index"], plain),
        ("rg", ["rg", f"-j{args.workers}"], plain),
        ("indexed", [current], env),
    ]
    if args.before:
        before = str(args.before.resolve())
        commands.extend([("previous", [before], plain), ("previous_indexed", [before], env)])
    flags = ["--no-config", "--files"]
    if not args.implicit:
        flags.append(".")
    samples = [[] for _ in commands]
    reference = None
    for turn in range(args.runs + 1):
        for step in range(len(commands)):
            i = (turn + step) % len(commands)
            label, cmd, settings = commands[i]
            with tempfile.TemporaryFile() as out:
                start_cpu = cpu()
                start = time.monotonic()
                subprocess.run(cmd + flags, cwd=root, env=settings, stdin=subprocess.DEVNULL,
                               stdout=out, stderr=subprocess.PIPE, timeout=180, check=True)
                elapsed = time.monotonic() - start
                used = cpu() - start_cpu
                out.seek(0)
                lines = sorted(out.read().split(b"\n"))
            if reference is None:
                reference = lines
            if lines != reference or (cache / "empty").exists():
                raise RuntimeError(f"{name} {label} returned different paths or created an index")
            if turn:
                samples[i].append((elapsed, used))
    for (label, _, _), sample in zip(commands, samples):
        timings = [f"{median(group) * 1000:.2f}" for group in zip(*sample)]
        print(name, label, len(reference) - 1, *timings, sep="\t", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--linux", type=Path, required=True)
    parser.add_argument("--chromium", type=Path, required=True)
    parser.add_argument("--gpp", type=Path, default=Path("target/release/gpp"))
    parser.add_argument("--before", type=Path)
    parser.add_argument("--workers", type=int, default=6)
    parser.add_argument("--runs", type=int, default=10)
    parser.add_argument("--implicit", action="store_true")
    args = parser.parse_args()
    if min(args.workers, args.runs) < 1:
        parser.error("expected positive worker and run counts")
    print("tree\ttool\tfiles\twall_ms\tcpu_ms", flush=True)
    with tempfile.TemporaryDirectory() as tmp:
        for name in ("linux", "chromium"):
            compare(name, getattr(args, name).resolve(), Path(tmp) / name, args)


if __name__ == "__main__":
    main()
