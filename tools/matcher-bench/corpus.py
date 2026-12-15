"""Write a deterministic C/C++ sample or all tracked text to stdout."""
import argparse
import hashlib
from pathlib import Path
import subprocess
import sys

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("repo", type=Path)
mode = parser.add_mutually_exclusive_group()
mode.add_argument("--all-text", action="store_true", help="all extensions, no size limit")
mode.add_argument("--mib", type=int, default=32, help="target MiB, 0 for all")
args = parser.parse_args()
globs = [] if args.all_text else ["*.c", "*.cc", "*.cpp", "*.h", "*.hpp"]
files = subprocess.check_output(
    ["git", "ls-files", "-z", "--", *globs], cwd=args.repo
).split(b"\0")
total = count = 0
nonregular = empty = binary = 0
files = filter(None, files)
if not args.all_text:
    files = sorted(files, key=lambda path: hashlib.sha256(path).digest())
for name in files:
    path = args.repo / name.decode("utf-8", "surrogateescape")
    if path.is_symlink() or not path.is_file():
        nonregular += 1
        continue
    data = path.read_bytes()
    if not data:
        empty += 1
        continue
    if b"\0" in data:
        binary += 1
        continue
    if not data.endswith(b"\n"):
        data += b"\n"
    sys.stdout.buffer.write(data)
    total += len(data)
    count += 1
    if not args.all_text and args.mib and total >= args.mib * 1024 * 1024:
        break
print(f"{count} files, {total} bytes", file=sys.stderr)
if args.all_text:
    print(f"skipped {nonregular} nonregular, {empty} empty, {binary} NUL", file=sys.stderr)
