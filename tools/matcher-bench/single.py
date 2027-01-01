"""Compare two gpp builds and rg on single files with one worker on Linux."""
import argparse
import os
from pathlib import Path
import resource
from statistics import median
import subprocess
import tempfile
import time

CASES = [
    ("chromium", "WebContents"),
    ("chromium", r"\w+ForTesting\("),
    ("chromium", r"for \(.*;.*;.*\)"),
    ("chromium", r"^\s*class\s+\w+"),
    ("chromium", r"\bstatic\s+inline\b"),
    ("linux", "EXPORT_SYMBOL"),
    ("linux", r"\w+_init\("),
    ("linux", r"for \(.*;.*;.*\)"),
    ("linux", r"^\s*#define\s+\w+\s+0x[0-9a-f]+"),
    ("linux", r"[A-Z]{3,}_[0-9]+"),
    ("linux", r"\p{Lu}\p{Ll}+ \p{Ll}+"),
]


def cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def chunks(f):
    f.seek(0)
    return iter(lambda: f.read(1 << 20), b"")


def measure(tools, path, pattern, mode, runs):
    commands = [[exe, "--no-config", mode, pattern, path] for exe in tools.values()]
    samples = [[] for _ in commands]
    with tempfile.TemporaryFile() as reference, tempfile.TemporaryFile() as output:
        status = subprocess.run(commands[0], stdout=reference).returncode
        if status not in (0, 1):
            raise RuntimeError(f"failed warm-up for {commands[0]}")
        for cmd in commands[1:]:
            output.seek(0)
            output.truncate()
            code = subprocess.run(cmd, stdout=output).returncode
            if code != status or output.tell() != reference.seek(0, 2) or any(
                a != b for a, b in zip(chunks(reference), chunks(output))
            ):
                raise RuntimeError(f"warm-up mismatch for {cmd}")
        reference.seek(0)
        lines = int(reference.read() or 0) if mode == "-c" else sum(b.count(b"\n") for b in chunks(reference))
        for run in range(runs):
            for step in range(len(commands)):
                i = (step + run) % len(commands)
                output.seek(0)
                output.truncate()
                start_cpu = cpu()
                start = time.perf_counter()
                code = subprocess.run(commands[i], stdout=output).returncode
                wall = time.perf_counter() - start
                samples[i].append((wall, cpu() - start_cpu))
                if code != status:
                    raise RuntimeError(f"exit status changed for {commands[i]}")
    return lines, [f"{1000 * median(m):.2f}" for group in samples for m in zip(*group)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--chromium", type=Path, required=True)
    parser.add_argument("--linux", type=Path, required=True)
    parser.add_argument("--before", required=True)
    parser.add_argument("--gpp", default="target/release/gpp")
    parser.add_argument("--runs", type=int, default=3)
    args = parser.parse_args()
    if args.runs < 1:
        parser.error("--runs must be positive")
    for path in (args.chromium, args.linux):
        if not path.is_file():
            parser.error(f"expected a corpus file at {path}")
    os.environ.update(GPP_THREADS="1", RAYON_NUM_THREADS="1", GPP_NO_DAEMON="1", LC_ALL="C.UTF-8")
    tools = {"before": args.before, "gpp": args.gpp, "rg": "rg"}
    columns = [f"{name}_{metric}_ms" for name in tools for metric in ("wall", "cpu")]
    print("id", "corpus", "pattern", "mode", "lines", *columns, sep="\t", flush=True)
    for i, (name, pattern) in enumerate(CASES):
        for mode in ("-c", "-n"):
            lines, values = measure(tools, getattr(args, name).resolve(), pattern, mode, args.runs)
            print(i, name, pattern, mode, lines, *values, sep="\t", flush=True)


if __name__ == "__main__":
    main()
