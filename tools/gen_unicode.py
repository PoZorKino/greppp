import unicodedata, sys

MAX = 0x110000

def ranges(pred):
    out = []
    start = None
    for c in range(MAX):
        if 0xD800 <= c <= 0xDFFF:
            ok = False
        else:
            ok = pred(c)
        if ok and start is None:
            start = c
        elif not ok and start is not None:
            out.append((start, c - 1))
            start = None
    if start is not None:
        out.append((start, MAX - 1))
    return out

def fmt(name, rs):
    body = ", ".join(f"(0x{a:X}, 0x{b:X})" for a, b in rs)
    return f"pub static {name}: &[(u32, u32)] = &[{body}];\n"

cat = [None] * MAX
for c in range(MAX):
    if 0xD800 <= c <= 0xDFFF:
        continue
    cat[c] = unicodedata.category(chr(c))

out = []
cats = sorted({x for x in cat if x and x != "Cn"})
names = []
for g in cats:
    nm = "CAT_" + g.upper()
    out.append(fmt(nm, ranges(lambda c, g=g: cat[c] == g)))
    names.append((g, nm))
out.append("pub static CATEGORIES: &[(&str, &[(u32, u32)])] = &[" + ", ".join(f'("{g}", {nm})' for g, nm in names) + "];\n")

other_alpha_so = set(range(0x24B6, 0x24EA)) | set(range(0x1F130, 0x1F14A)) | set(range(0x1F150, 0x1F16A)) | set(range(0x1F170, 0x1F18A))
def word(c):
    g = cat[c] or ""
    return g.startswith("L") or g == "Nl" or g.startswith("M") or g == "Nd" or g == "Pc" or c in (0x200C, 0x200D) or c in other_alpha_so
out.append(fmt("WORD", ranges(word)))
out.append(fmt("DIGIT", ranges(lambda c: cat[c] == "Nd")))
out.append(fmt("ALPHABETIC", ranges(lambda c: (cat[c] or "").startswith("L") or cat[c] == "Nl" or c in other_alpha_so)))

parent = {}
def find(x):
    while parent.get(x, x) != x:
        parent[x] = parent.get(parent[x], parent[x])
        x = parent[x]
    return x
def union(a, b):
    ra, rb = find(a), find(b)
    if ra != rb:
        parent[max(ra, rb)] = min(ra, rb)
for c in range(MAX):
    if 0xD800 <= c <= 0xDFFF:
        continue
    ch = chr(c)
    if c == 0x131:
        continue
    for v in (ch.lower(), ch.upper(), ch.title()):
        if len(v) == 1 and ord(v) != c:
            union(c, ord(v))
groups = {}
for c in list(parent.keys()) + [v for v in parent.values()]:
    groups.setdefault(find(c), set()).add(c)
classes = sorted(sorted(g) for g in groups.values() if len(g) > 1)
pairs = []
for g in classes:
    for c in g:
        pairs.append((c, [x for x in g if x != c]))
pairs.sort()
body = ", ".join("(0x%X, &[%s])" % (c, ", ".join("0x%X" % x for x in others)) for c, others in pairs)
out.append(f"pub static FOLD: &[(u32, &[u32])] = &[{body}];\n")
sys.stdout.write("".join(out))
