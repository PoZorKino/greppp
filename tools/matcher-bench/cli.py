"""Linux CLI comparison on the generated mixed corpus. Output must agree."""
import argparse
import os
import statistics
import subprocess
import time
import tempfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("corpus")
parser.add_argument("--gpp", default="target/release/gpp")
args = parser.parse_args()
os.environ.update(GPP_NO_DAEMON="1", LC_ALL="C.UTF-8")
cases = [
    ("count", "-c", "network service"),
    ("count", "-c", "(GET|POST|PATCH) /api/"),
    ("count", "-c", "[0-9]{2}:[0-9]{2}:[0-9]{2}"),
    ("count", "-c", "Привіт|κόσμος|数据"),
    ("spans", "-o", "([a-z]+)=([0-9]+)"),
    ("spans", "-o", "[0-9]+[.][0-9]+ms"),
]
tools = {"gpp": [args.gpp], "rg": ["rg", "--no-config"], "grep": ["grep", "-E"]}
sink = tempfile.TemporaryFile()
for mode, flag, pattern in cases:
    commands = {k: [*v, flag, "-e", pattern, args.corpus] for k,v in tools.items()}
    output = [subprocess.check_output(cmd) for cmd in commands.values()]
    assert output[0] == output[1] == output[2], pattern
    timings = {k: [] for k in tools}
    for i in range(9):
        keys = list(tools)
        for key in keys[i%3:] + keys[:i%3]:
            sink.seek(0)
            sink.truncate()
            start = time.perf_counter_ns()
            subprocess.run(commands[key], stdout=sink, check=True)
            timings[key].append((time.perf_counter_ns() - start) / 1e6)
    print(mode, pattern, *(f"{statistics.median(t):.2f}" for t in timings.values()), sep="\t")
