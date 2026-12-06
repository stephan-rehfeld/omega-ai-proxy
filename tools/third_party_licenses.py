#!/usr/bin/env python3
"""Sammelt die Lizenztexte aller Crates, die in ein Programm des Workspace eingebaut werden.

Folgt nur den normalen Abhängigkeiten (nicht dev und build) für die Plattform des Rechners und
liest die Lizenzdateien aus den Quellen der Crates, die cargo heruntergeladen hat. Gleiche Texte
stehen nur einmal da, mit allen Crates, die sie mitbringen. build-deb.sh legt das Ergebnis ins
Paket.

    python3 -I tools/third_party_licenses.py omega-proxy target/licenses/omega-proxy.txt
"""

import hashlib
import json
import os
import subprocess
import sys

# Namen der Lizenzdateien in den Crates, verglichen ohne Groß- und Kleinschreibung
PREFIXES = ("license", "licence", "copying", "copyright", "notice", "unlicense")
STANDARD = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "packaging", "licenses")


def license_files(directory):
    found = []
    for root, dirs, files in os.walk(directory):
        # Nur die oberste Ebene und Ordner wie LICENSES/, nicht die Quellen oder Tests
        dirs[:] = [d for d in dirs if root == directory and d.lower().startswith(PREFIXES)]
        for name in files:
            if name.lower().startswith(PREFIXES) and not name.endswith((".rs", ".toml")):
                found.append(os.path.join(root, name))
    return sorted(found)


def main():
    if len(sys.argv) != 3:
        sys.exit("Aufruf: third_party_licenses.py <Paket> <Ausgabedatei>")
    package, output = sys.argv[1:]
    host = next(line.split()[1] for line in subprocess.run(
        ["rustc", "-vV"], capture_output=True, text=True, check=True).stdout.splitlines()
        if line.startswith("host:"))
    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", host],
        capture_output=True, text=True, check=True).stdout)

    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    workspace = set(meta["workspace_members"])
    start = next(i for i in workspace if packages[i]["name"] == package)

    seen, stack = set(), [start]
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    crates = sorted((packages[i] for i in seen - workspace), key=lambda p: (p["name"], p["version"]))

    texts = {}  # Hash -> (Text, [Crates])
    missing = []
    for crate in crates:
        label = f"{crate['name']} {crate['version']}"
        files = license_files(os.path.dirname(crate["manifest_path"]))
        if not files:
            missing.append(crate)
            # Lizenzen, die nur dort ihr einziger Text wären (MPL-2.0), liegen in packaging/licenses
            spdx = (crate["license"] or "").replace("(", " ").replace(")", " ").replace("/", " ").split()
            files = [os.path.join(STANDARD, f"{s}.txt") for s in spdx
                     if os.path.exists(os.path.join(STANDARD, f"{s}.txt"))]
        for path in files:
            with open(path, encoding="utf-8", errors="replace") as f:
                text = f.read().strip()
            key = hashlib.sha256(text.encode()).hexdigest()
            texts.setdefault(key, (text, []))[1].append(f"{label} ({os.path.basename(path)})")

    with open(output, "w", encoding="utf-8") as out:
        out.write(f"Lizenzen der Bibliotheken in {package}\n\n")
        out.write(f"{package} steht unter der MIT-Lizenz (siehe LICENSE). Das Programm enthält die\n"
                  "folgenden Rust-Crates von crates.io, unverändert; ihre Quellen gibt es dort unter\n"
                  "https://crates.io/crates/<Name>/<Version>.\n\n")
        for crate in crates:
            out.write(f"  {crate['name']} {crate['version']}: {crate['license'] or 'siehe Lizenztext'}\n")
        if missing:
            out.write("\nOhne Lizenzdatei im Crate, es gilt die angegebene Lizenz:\n")
            for crate in missing:
                out.write(f"  {crate['name']} {crate['version']}: {crate['license']}\n")
        for text, users in texts.values():
            out.write("\n" + "=" * 78 + "\n")
            out.write("".join(f"{user}\n" for user in users))
            out.write("-" * 78 + "\n\n" + text + "\n")


if __name__ == "__main__":
    main()
