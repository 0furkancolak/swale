#!/usr/bin/env python3
"""Prints the licences of everything that Swale.app contains: each text once, with the crates it covers."""
import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

TARGET = "aarch64-apple-darwin"
NOTICES = re.compile(r"(licen[sc]e|copying|notice|copyright|unlicense)", re.IGNORECASE)


def run(*command):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout


tree = run("cargo", "tree", "--locked", "-e", "normal", "--target", TARGET, "--prefix", "none", "--format", "{p}")
shipped = {tuple(line.split()[:2]) for line in tree.splitlines() if line}
packages = json.loads(run("cargo", "metadata", "--locked", "--filter-platform", TARGET, "--format-version", "1"))["packages"]
crates_by_text, without_text = defaultdict(set), []
for package in packages:
    if package["name"] == "swale" or (package["name"], "v" + package["version"]) not in shipped:
        continue
    crate = f'{package["name"]} {package["version"]} ({package["license"]})'
    folder = Path(package["manifest_path"]).parent
    files = [file for file in folder.iterdir() if file.is_file() and NOTICES.search(file.name) and file.suffix != ".rs"]
    for file in files:
        crates_by_text[file.read_text(errors="replace").strip()].add(crate)
    if not files:
        without_text.append(f'{crate} by {", ".join(package["authors"]) or "its authors"}, {package["repository"]}')
for file in sorted(Path("brand").rglob("*LICENSE*")):
    crates_by_text[file.read_text().strip()].add(str(file))

print("Swale contains the open source software below. Thank you to everyone who wrote it.")
for text, crates in sorted(crates_by_text.items(), key=lambda item: sorted(item[1])):
    print("\n" + "=" * 80, *sorted(crates), "", text, sep="\n")
print("\n" + "=" * 80, "These name their licence without a text of their own:", *sorted(without_text), sep="\n")
print(f"{len(crates_by_text)} texts, {len(without_text)} crates without one", file=sys.stderr)
