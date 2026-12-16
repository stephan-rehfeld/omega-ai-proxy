"""Wertet die lcov-Dateien von tools/coverage.sh aus: Tabelle je Datei für Unit, System und beides,
dazu die nicht abgedeckten Zeilen je Datei als Bereiche in uncovered-<art>.txt."""

import os
import sys

out, root = sys.argv[1], sys.argv[2].rstrip("/") + "/"


def parse(path):
    """{Datei: {Zeile: Anzahl}}; Zeilen aus mehreren Binaries (Proxy, Test-Binary) zusammengeführt."""
    files, current = {}, None
    for line in open(path):
        line = line.strip()
        if line.startswith("SF:"):
            name = line[3:]
            current = files.setdefault(name[len(root):] if name.startswith(root) else name, {})
        elif line.startswith("DA:") and current is not None:
            n, count = line[3:].split(",")[:2]
            current[int(n)] = max(current.get(int(n), 0), int(count))
    return files


def ranges(lines):
    result, start, prev = [], None, None
    for n in sorted(lines):
        if start is None:
            start = prev = n
        elif n == prev + 1:
            prev = n
        else:
            result.append((start, prev))
            start = prev = n
    if start is not None:
        result.append((start, prev))
    return ", ".join(str(a) if a == b else f"{a}-{b}" for a, b in result)


kinds = [k for k in ("unit", "system", "all") if os.path.exists(f"{out}/{k}.lcov")]
data = {k: parse(f"{out}/{k}.lcov") for k in kinds}
names = sorted(set().union(*data.values()))
label = {"unit": "Unit", "system": "System", "all": "Beide"}

print(f"\n{'Datei':28}{'Zeilen':>7}" + "".join(f"{label[k]:>9}" for k in kinds))
totals = {k: [0, 0] for k in kinds}
for name in names:
    total = len(data["all"].get(name, {}))
    row = f"{name:28}{total:7}"
    for k in kinds:
        lines = data[k].get(name, {})
        hit = sum(1 for c in lines.values() if c > 0)
        totals[k][0] += hit
        totals[k][1] += len(lines)
        row += f"{100 * hit / len(lines):8.1f}%" if lines else f"{'-':>9}"
    print(row)
print(f"{'GESAMT':28}{totals['all'][1]:7}" + "".join(
    f"{100 * h / n:8.1f}%" if n else f"{'-':>9}" for h, n in totals.values()))

for k in kinds:
    with open(f"{out}/uncovered-{k}.txt", "w") as f:
        for name in names:
            missed = [n for n, c in data[k].get(name, {}).items() if c == 0]
            if missed:
                f.write(f"{name} ({len(missed)}): {ranges(missed)}\n")
print(f"\nNicht abgedeckte Zeilen: {out}/uncovered-*.txt, HTML: {out}/html/index.html")
