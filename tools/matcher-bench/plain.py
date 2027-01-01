import argparse
import os
from pathlib import Path
import resource
from statistics import median
import subprocess
import tempfile
import time

from indexed import CASES


def cpu():
    r = resource.getrusage(resource.RUSAGE_CHILDREN)
    return r.ru_utime + r.ru_stime


def compare(args, root, name, cache):
    env = dict(os.environ, HOME=str(root), GPP_INDEX_DIR=str(cache), GPP_CONFIG_PATH=os.devnull,
               GPP_NO_DAEMON="1", GPP_THREADS="6", LC_ALL="C.UTF-8")
    commands = [[args.before.resolve()]]
    if args.previous:
        commands.append([args.previous.resolve(), "--no-index"])
    commands.extend([[args.gpp.resolve(), "--no-index"], ["rg", "-j6"]])
    for case in CASES[name]:
        reference = None
        samples = [[] for _ in commands]
        for turn in range(args.runs + 1):
            for step in range(len(commands)):
                i = (turn + step) % len(commands)
                cmd = [*commands[i], "--no-config", "-n", "--no-heading", *case, "."]
                start_cpu = cpu()
                start = time.monotonic()
                result = subprocess.run(cmd, cwd=root, env=env, stdin=subprocess.DEVNULL,
                                        capture_output=True, timeout=180, check=True)
                wall = time.monotonic() - start
                used = cpu() - start_cpu
                lines = sorted(result.stdout.split(b"\n"))
                if reference is None:
                    reference = lines
                if lines != reference or cache.exists():
                    raise RuntimeError(f"output or cache changed for {cmd}")
                if turn:
                    samples[i].append((wall, used))
        values = [f"{median(x) * 1000:.2f}" for sample in samples for x in zip(*sample)]
        print(name, " ".join(case), len(reference) - 1, *values, sep="\t", flush=True)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--linux", type=Path, required=True)
    parser.add_argument("--chromium", type=Path, required=True)
    parser.add_argument("--before", type=Path, required=True)
    parser.add_argument("--previous", type=Path, help="also measure an earlier build with --no-index")
    parser.add_argument("--gpp", type=Path, default=Path("target/release/gpp"))
    parser.add_argument("--runs", type=int, default=5)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("expected a positive number of runs")
    tools = ["before", "previous", "gpp", "rg"] if args.previous else ["before", "gpp", "rg"]
    columns = [f"{tool}_{metric}_ms" for tool in tools for metric in ("wall", "cpu")]
    print("corpus", "pattern", "lines", *columns, sep="\t", flush=True)
    with tempfile.TemporaryDirectory() as tmp:
        for name in CASES:
            compare(args, getattr(args, name).resolve(), name, Path(tmp) / "empty")


if __name__ == "__main__":
    main()
