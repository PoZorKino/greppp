"""Run the 228 raw matcher comparisons on prepared corpora."""
import argparse
from pathlib import Path
from statistics import median
import subprocess

REFERENCE = Path(__file__).with_name("race-results.tsv")
RUNS = [(repo, mode, count, 3, 6) for repo in ("FFmpeg", "linux", "chromium")
        for mode, count in (("full", 32), ("vm", 8))]
RUNS.append(("mixed", "wide", 108, 5, 1))


def reference():
    header, *rows = REFERENCE.read_text(encoding="utf-8").splitlines()
    patterns = {}
    for row in rows:
        corpus, suite, _, _, _, _, case, pattern = row.split("\t", 7)
        key = corpus, suite, int(case)
        if key in patterns:
            raise ValueError(f"duplicate reference case {key}")
        patterns[key] = pattern
    if len(patterns) != 228:
        raise ValueError(f"expected 228 reference cases, found {len(patterns)}")
    return header, patterns


def summarize(name, ratios):
    wins = sum(r > 1 for r in ratios)
    print(f"{name}  {wins}/{len(ratios)} wins  median {median(ratios):.3f}x  "
          f"lowest {min(ratios):.3f}x", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bench", type=Path, required=True)
    parser.add_argument("--corpora", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    for corpus, *_ in RUNS:
        if not (args.corpora / corpus).is_file():
            parser.error(f"missing corpus {args.corpora / corpus}")
    header, patterns = reference()
    rows = [header]
    ratios = []
    for corpus, suite, count, passes, jobs in RUNS:
        cmd = [args.bench.resolve(), args.corpora / corpus, suite, str(passes), str(jobs)]
        print(f"Running {corpus} {suite}", flush=True)
        data = subprocess.check_output(cmd, encoding="utf-8").splitlines()[2:]
        if len(data) != count:
            raise ValueError(f"{corpus} {suite} returned {len(data)} of {count} cases")
        for case, row in enumerate(sorted(data, key=lambda s: int(s.split("\t")[4])), 1):
            _, _, speedup, _, ident, pattern = row.split("\t", 5)
            key = corpus, suite, case
            if int(ident) != case or patterns.get(key) != pattern:
                raise ValueError(f"unexpected ID or pattern for {key}: {row}")
            ratio = float(speedup.removesuffix("x"))
            if ratio <= 1:
                print(f"  {speedup}  {corpus} {suite} {case}  {pattern}")
            ratios.append(ratio)
            rows.append(f"{corpus}\t{suite}\t{row}")
        summarize(f"{corpus} {suite}", ratios[-count:])
    args.output.write_text("\n".join(rows) + "\n", encoding="utf-8")
    summarize("Overall", ratios)


if __name__ == "__main__":
    main()
