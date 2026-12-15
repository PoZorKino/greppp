"""Check failed retries, large captures and leftmost priority with a per-case timeout."""
import os
import subprocess
import sys
import time

gpp = sys.argv[1] if len(sys.argv) > 1 else "target/release/gpp"
env = dict(os.environ, GPP_NO_DAEMON="1")
for pattern, line, flags, expected in [
    (r"^(a|aa)+[bz]$", b"a"*1100000, ["-c"], b""),
    (r"^(a+)+[bz]$", b"a"*1100000, ["-c"], b""),
    (r"^(x+x+)+[yz]$", b"x"*1100000, ["-c"], b""),
    (r"^(a|aa)+([bz])$", b"a"*1100000+b"z", ["-o", "-r", "$1:$2"], b"a:z\n"),
    (r"(a|ab)(c|bcd)", b"abcd", ["-o", "-r", "$1:$2"], b"a:bcd\n"),
    (r"([a-z]+);x?", b"ABc;de;f;x", ["-o", "-r", "[$1]"], b"[c]\n[de]\n[f]\n"),
    (r"^\w{1000}$", "π".encode()*1000, ["-c"], b"1\n"),
]:
    start = time.perf_counter()
    result = subprocess.run([gpp, *flags, "-e", pattern], input=line+b"\n",
                            capture_output=True, env=env, timeout=10)
    if result.returncode != int(not expected) or result.stdout != expected:
        raise SystemExit((pattern, result.returncode, result.stdout[:100], result.stderr[:200]))
    print(f"{time.perf_counter()-start:.3f}s", pattern)
