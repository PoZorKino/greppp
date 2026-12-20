"""Compare two gpp releases on one tree with isolated caches and checked results."""
import argparse
import os
from pathlib import Path
import runpy
import statistics
import subprocess
import tempfile
import time

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("reference", type=Path)
parser.add_argument("tree", type=Path)
parser.add_argument("--candidate", type=Path, default=Path("target/release/gpp"))
parser.add_argument("--runs", type=int, default=9)
parser.add_argument("--cache", type=Path)
parser.add_argument("--reuse", action="store_true")
parser.add_argument("--corpus", type=Path, help="also test an unindexed file")
args = parser.parse_args()
if args.runs < 1:
    parser.error("--runs must be positive")
if args.corpus:
    args.corpus = args.corpus.resolve(strict=True)
temp = tempfile.TemporaryDirectory()
cache = (args.cache or Path(temp.name)).resolve()
tree = args.tree.resolve()
binaries = [args.reference.resolve(), args.candidate.resolve()]
envs = [dict(os.environ, GPP_INDEX_DIR=str(cache / name),
             GPP_CONFIG_PATH=os.devnull, GPP_NO_DAEMON="1") for name in ("reference", "candidate")]

def run(which, command, capture=False):
    start = time.perf_counter_ns()
    r = subprocess.run([binaries[which], *command], cwd=tree, env=envs[which],
                       stdin=subprocess.DEVNULL, stdout=subprocess.PIPE if capture else subprocess.DEVNULL,
                       stderr=subprocess.PIPE)
    elapsed = (time.perf_counter_ns() - start) / 1e6
    if r.returncode not in (0, 1):
        raise RuntimeError((command, r.stderr))
    if capture:
        lines = r.stdout.splitlines(keepends=True)
        if not args.corpus or command[-1] != str(args.corpus):
            lines.sort()
        return r.returncode, lines
    return elapsed

def compare(command, label=None, runs=None):
    ref, new = (run(i, command, True) for i in range(2))
    if ref != new:
        raise RuntimeError(f"output mismatch for {command}: {len(ref[1])} vs {len(new[1])} lines")
    timings = [[], []]
    for j in range(runs or args.runs):
        for i in (j % 2, 1 - j % 2):
            timings[i].append(run(i, command))
    a, b = map(statistics.median, timings)
    label = label or " ".join(command)
    print(f"{label:40} {a:9.2f} {b:9.2f} {b / a:6.2f}x {len(ref[1]):8}", flush=True)
    return b / a

print(f"{'median wall time (ms)':40} {'reference':>9} {'candidate':>9} {'ratio':>7} {'lines':>8}")
if not args.reuse:
    compare(["index", "--full"], runs=3)
    compare(["index"], runs=5)
    compare(["find", "--fresh", "-c", "config"], runs=3)
else:
    for i in range(2):
        run(i, ["index"])
        run(i, ["find", "--fresh", "-c", "config"])

ratios = []
for command in [
    ["-n", "kmem_cache_alloc_node"],
    ["-n", "-w", "EXPORT_SYMBOL_GPL"],
    ["-n", r"spin_lock_irqsave\(&.*->lock"],
    ["-n", "-i", "drm_atomic_helper_commit"],
    ["-n", "copy_from_user|copy_to_user"],
    ["-l", "noSuchIdentifier_01583948"],
    ["find", "-c", "config"],
    ["du", "-b", "-d1"],
    ["replace", "--dry-run", "kmem_cache_alloc_node", "KMEM_REPLACED"],
]:
    ratios.append(compare(command))
print(f"Indexed search geometric mean {statistics.geometric_mean(ratios[:6]):.3f}x")

if args.corpus:
    suite = Path(__file__).parent / "matcher-bench" / "large.py"
    patterns = runpy.run_path(str(suite))["PATTERNS"]
    for mode in ("-c", "-n"):
        samples = []
        for pattern in patterns:
            options = pattern.split(" ", 1) if pattern.startswith("-i ") else [pattern]
            samples.append(compare([mode, *options, str(args.corpus)],
                                   f"corpus {mode} {pattern}"))
        print(f"Corpus {mode} geometric mean {statistics.geometric_mean(samples):.3f}x")
        ratios.extend(samples)
print(f"All warm commands geometric mean {statistics.geometric_mean(ratios):.3f}x")

reference, candidate = (run(i, ["--files"], True) for i in range(2))
if reference != candidate:
    raise RuntimeError("indexed paths differ")
print(f"Matched {len(reference[1]):,} indexed paths")
sizes = []
for env in envs:
    files = Path(env["GPP_INDEX_DIR"]).rglob("*")
    sizes.append(sum(path.stat().st_size for path in files if path.is_file()))
print(f"Cache bytes including names {sizes[0]:,} reference, {sizes[1]:,} candidate")
