import argparse
import os
from pathlib import Path
from statistics import median
import subprocess
import tempfile
import time


def measure(exe, args, cwd, env, output, source):
    with source.open("rb") as stdin, output.open("wb") as stdout:
        start = time.perf_counter()
        with subprocess.Popen([exe, *args], cwd=cwd, env=env, stdin=stdin, stdout=stdout,
                              stderr=subprocess.DEVNULL) as proc:
            _, status, usage = os.wait4(proc.pid, 0)
            proc.returncode = os.waitstatus_to_exitcode(status)
            elapsed = time.perf_counter() - start
            if proc.returncode not in (0, 1) or (args[0] == "index" and proc.returncode):
                raise RuntimeError(f"{exe} {args} exited with {proc.returncode}")
    return proc.returncode, (elapsed * 1000, (usage.ru_utime + usage.ru_stime) * 1000, usage.ru_maxrss / 1024)


def compare(work, options):
    exes = [options.before.resolve(), options.gpp.resolve()]
    envs = [dict(os.environ, GPP_NO_DAEMON="1", GPP_INDEX_DIR=str(work / str(i)),
                 GPP_THREADS=str(options.workers), GPP_CONFIG_PATH=os.devnull) for i in range(2)]
    log = work / "log"
    batch = (b"event request id=abc12 status=pending seq=abcde duration=25ms log source=client\n"
             * 60 + b"EVENT RECORDED 1234567890\n") * 64
    with log.open("wb") as f:
        for _ in range(64):
            f.write(batch)
    print("case\tbefore_ms\tafter_ms\tbefore_cpu_ms\tafter_cpu_ms\tbefore_mib\tafter_mib")

    def run(label, args, source=Path(os.devnull), unordered=False):
        samples = [[], []]
        for round_id in range(options.runs + 1):
            for i in ((0, 1) if round_id % 2 == 0 else (1, 0)):
                out = work / f"out-{i}"
                status, stats = measure(exes[i], args, options.tree, envs[i], out, source)
                if round_id:
                    samples[i].append(stats)
                else:
                    data = out.read_bytes()
                    result = (status, sorted(data.split(b"\n")) if unordered else data)
                    if i == 0:
                        reference = result
                    elif result != reference:
                        raise RuntimeError(f"output or exit status differed for {label}")
        values = [median(row[k] for row in sample) for k in range(3) for sample in samples]
        print(label, *(f"{x:.2f}" for x in values), sep="\t", flush=True)

    mode = ["--compact"] if options.compact else []
    run("build", ["index", "--full", *mode, "."])
    run("refresh", ["index", *mode, "."])
    for pattern in ("kmem_cache_alloc_node", r"km(?:em)?_cache", r"0x[0-9a-fA-F]{8}", r"id[a-z]+"):
        run(pattern, ["-c", pattern], unordered=True)
    run("files", ["--files"], unordered=True)
    run("find", ["find", "-n", "5"])
    run("du", ["du", "-b"])
    for pattern in (r"[0-9]{10}", r"\d+", r"\s+", "event", r"abc[0-9]{2}", r"(?s)event.*RECORDED"):
        run(pattern, ["-Uc", pattern], source=log)
    run("replace preview", ["replace", "--dry-run", "RECORDED", "SEEN", str(log)])


parser = argparse.ArgumentParser()
parser.add_argument("--before", type=Path, required=True)
parser.add_argument("--gpp", type=Path, default=Path("target/release/gpp"))
parser.add_argument("--tree", type=Path, required=True)
parser.add_argument("--compact", action="store_true")
parser.add_argument("--runs", type=int, default=3)
parser.add_argument("--workers", type=int, default=3)
args = parser.parse_args()
if min(args.runs, args.workers) < 1 or not args.tree.is_dir():
    parser.error("positive run and worker counts and an existing directory are required")
with tempfile.TemporaryDirectory() as tmp:
    compare(Path(tmp), args)
