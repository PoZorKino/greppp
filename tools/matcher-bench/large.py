"""Compare single-file count and numbered output latency on Linux with hyperfine 2."""
import argparse
import filecmp
import hashlib
import json
import os
from pathlib import Path
import shlex
from statistics import median
import subprocess
import tempfile

PATTERNS = [
    "EXPORT_SYMBOL",
    "-i mutex_lock",
    "spin_lock|spin_unlock|mutex_lock",
    "[A-Z]{3,}_[0-9]+",
    r"\bstatic\s+inline\b",
    r"\w+_init\(",
    r"^\s*#define\s+\w+\s+0x[0-9a-f]+",
    r"(struct|union)\s+\w+\s*\{",
    r"\p{Lu}\p{Ll}+ \p{Ll}+",
    r"[a-z]+\.[a-z]+@[a-z]+\.(com|org)",
    r"for \(.*;.*;.*\)",
]


def corpus(root, path):
    names = subprocess.check_output(["git", "ls-files", "-z", "*.c", "*.h"], cwd=root)
    digest = hashlib.sha256()
    with path.open("wb") as f:
        for name in names.split(b"\0"):
            source = root / os.fsdecode(name)
            if source.is_symlink() or not source.is_file():
                continue
            data = source.read_bytes()
            if not data or b"\0" in data:
                continue
            if not data.endswith(b"\n"):
                data += b"\n"
            f.write(data)
            digest.update(data)
            if f.tell() >= 774 * 1024 * 1024:
                break
        print(f"# {f.tell()} bytes, sha256 {digest.hexdigest()}", flush=True)


def run(path, args):
    tools = {"rg": ["rg"], "one": ["env", "GPP_THREADS=1", args.gpp], "default": [args.gpp]}
    if args.print_lines:
        tools = {"rg": ["rg"], "one": ["env", "GPP_THREADS=1", args.gpp]}
    if args.before:
        tools["before"] = ["env", "GPP_THREADS=1", args.before]
    print("pattern", "lines", *tools, *(name + "_cpu_ms" for name in tools), sep="\t")
    for pattern in PATTERNS:
        flags = ["-i", pattern[3:]] if pattern.startswith("-i ") else [pattern]
        mode = "-n" if args.print_lines else "-c"
        commands = [[*tool, "--no-config", mode, *flags, str(path)] for tool in tools.values()]
        reference = path.with_suffix(".reference")
        output = path.with_suffix(".out")
        for i, cmd in enumerate(commands):
            with (output if i else reference).open("wb") as f:
                code = subprocess.run(cmd, stdout=f).returncode
            if i == 0:
                status = code
            if code not in (0, 1) or code != status or i and not filecmp.cmp(reference, output, shallow=False):
                raise RuntimeError(f"output mismatch for {pattern} with {cmd}")
        if args.print_lines:
            with reference.open("rb") as f:
                lines = sum(chunk.count(b"\n") for chunk in iter(lambda: f.read(1 << 20), b""))
        else:
            lines = int(reference.read_bytes() or 0)
        result = path.with_suffix(".json")
        subprocess.run(["hyperfine", "--shell=none", "--warmup", "1", "--runs", "5",
                        "--output", str(output), "--ignore-failure", "--export-json", str(result), *map(shlex.join, commands)],
                       check=True, stdout=subprocess.DEVNULL)
        times = {}
        cpu = {}
        for name, sample in zip(tools, json.loads(result.read_text())["results"], strict=True):
            runs = sample["measurements"]
            if len(runs) != 5 or any(r["exit_code"] != status for r in runs):
                raise RuntimeError(f"timed command failed for {name} on {pattern}")
            times[name] = median(r["time_wall_clock"]["value"] for r in runs) * 1000
            cpu[name] = median(r["time_cpu"]["value"] for r in runs) * 1000
        print(pattern, lines, *(f"{t:.2f}" for t in times.values()),
              *(f"{t:.2f}" for t in cpu.values()), sep="\t", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("linux", type=Path)
    parser.add_argument("--gpp", default="target/release/gpp")
    parser.add_argument("--before", help="optional previous gpp executable")
    parser.add_argument("--print-lines", action="store_true", help="compare numbered output (-n)")
    args = parser.parse_args()
    os.environ.update(GPP_NO_DAEMON="1", LC_ALL="C.UTF-8")
    for name in ("GPP_THREADS", "RAYON_NUM_THREADS"):
        os.environ.pop(name, None)
    with tempfile.TemporaryDirectory() as tmp:
        file = Path(tmp) / "kernel"
        corpus(args.linux, file)
        run(file, args)
