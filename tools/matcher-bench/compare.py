"""Measure the Rust and C line matchers with alternating order and repeated baselines."""
import argparse
import csv
import os
from pathlib import Path
import statistics
import subprocess

suite = Path(__file__).resolve().parent
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("reference", type=Path, help="Rust is_match driver from engine.md")
parser.add_argument("corpus", type=Path, nargs="+")
parser.add_argument("--candidate", type=Path, default=Path("target/release/matcher-bench"))
parser.add_argument("--runs", type=int, default=11)
parser.add_argument("--rounds", type=int, default=5)
parser.add_argument("--core", type=int, help="pin both single-thread drivers with taskset")
parser.add_argument("--workers", type=int, help="also measure C batch processing with this many workers")
parser.add_argument("--check", choices=["single", "serial_batch", "batch"],
                    help="require a 1.25x geometric mean and 1.10x minimum for this mode")
parser.add_argument("--output", type=Path, default=Path("target/engine.csv"))
args = parser.parse_args()
if not 1 <= args.runs <= 999 or args.runs % 2 != 1 or args.rounds < 1:
    parser.error("use 1–999 odd passes and at least one round")
if args.workers is not None and not 1 <= args.workers <= 32:
    parser.error("use 1–32 workers")

pin = [] if args.core is None else ["taskset", "-c", str(args.core)]
commands = {
    "rust": [*pin, args.reference],
    "single": [*pin, args.candidate],
    "serial_batch": [*pin, args.candidate, "--batch"],
}
if args.workers and args.workers > 1:
    commands["batch"] = [args.candidate, "--batch"]
if args.check and args.check not in commands:
    parser.error("--check batch needs --workers greater than one")


def measure(name, corpus, patterns):
    argv = [*commands[name], corpus, patterns, str(args.runs)]
    env = dict(os.environ, GPP_THREADS=str(args.workers if name == "batch" else 1))
    output = subprocess.check_output(argv, text=True, env=env)
    rows = []
    for line in output.splitlines():
        if line.startswith("pattern\thits\t"):
            continue
        pattern, count, ms = line.split("\t")
        rows.append((pattern, int(count), float(ms)))
    if [row[0] for row in rows] != patterns.read_text().splitlines():
        raise ValueError(f"{name} returned incomplete or reordered results for {patterns}")
    return rows


def summarize(rows, name):
    ratios = [row["rust"] / row[name] for row in rows]
    average = statistics.geometric_mean(ratios)
    overall = sum(row["rust"] for row in rows) / sum(row[name] for row in rows)
    passed = sum(r >= 1.10 for r in ratios)
    worst = rows[ratios.index(min(ratios))]
    print(f"{name} geometric mean {average:.3f}x, total {overall:.3f}x, "
          f"{passed}/{len(rows)} at least 1.10x, minimum {min(ratios):.3f}x "
          f"on {worst['pattern']}", flush=True)
    return average >= 1.25 and passed == len(rows)


all_rows = []
failed = []
for corpus in args.corpus:
    samples = {}
    for round_index in range(args.rounds):
        for i, patterns in enumerate(sorted(suite.glob("*.txt"))):
            order = list(commands)
            if (round_index + i) % 2:
                order.reverse()
            for name in order:
                for pattern, count, ms in measure(name, corpus, patterns):
                    key = (patterns.stem, pattern)
                    entry = samples.setdefault(key, {"hits": count})
                    if entry["hits"] != count or ms <= 0:
                        raise ValueError(f"inconsistent hits or unresolved timing for {key}")
                    entry.setdefault(name, []).append(ms)
        print(f"{corpus.name} round {round_index + 1}/{args.rounds}", flush=True)
    rows = []
    for (group, pattern), sample in samples.items():
        row = dict(corpus=corpus.name, suite=group, pattern=pattern, hits=sample["hits"])
        for name in commands:
            row[name] = statistics.median(sample[name])
            row[name + "_ms"] = " ".join(map(str, sample[name]))
            if name != "rust":
                row[name + "_speedup"] = round(row["rust"] / row[name], 5)
        rows.append(row)
    for name in list(commands)[1:]:
        if not summarize(rows, name) and name == args.check:
            failed.append(corpus.name)
    all_rows.extend(rows)

if len(args.corpus) > 1:
    print("All corpora")
    for name in list(commands)[1:]:
        summarize(all_rows, name)

args.output.parent.mkdir(parents=True, exist_ok=True)
with args.output.open("w", newline="") as f:
    writer = csv.DictWriter(f, fieldnames=all_rows[0].keys(), lineterminator="\n")
    writer.writeheader()
    writer.writerows(all_rows)

if failed:
    raise SystemExit(f"{args.check} missed the performance target on {', '.join(failed)}")
