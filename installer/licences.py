#!/usr/bin/env python3
"""Collects the licences of everything that is part of the program for Windows.

Writes installer/Licences.txt. With --check it only says whether that is still right.
With --mac FILE it writes those of the app for macOS there instead.
"""

import json
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
RESULT = HERE / "Licences.txt"
TARGET = "x86_64-pc-windows-msvc"
MAC = "aarch64-apple-darwin"
# Where there is a choice, one is enough. The first of these that a package has.
CHOICE = ["license-mit", "licence-mit", "mit-license", "license.mit", "license_mit", "license-zlib"]
# For packages that name their licence but come without its text: how the text
# starts that another package has. These have no names of authors in them.
SAME = {"Apache-2.0": "Apache License", "BSL-1.0": "Boost Software License"}
HEAD = """Files Explorer contains the work of others. These are the licences that ask to be
passed on with it. Each is followed by the packages that come under it.
"""


def cargo(*arguments):
    command = ["cargo", *arguments, "--locked"]
    return subprocess.run(command, cwd=HERE.parent, check=True, capture_output=True, text=True).stdout


def texts(folder):
    """The licences in a package: the one to choose, or else all of them."""
    names = ("licen", "copying", "unlicense", "notice", "copyright", "ofl", "ufl", "mit")
    found = [f for f in folder.rglob("*") if f.is_file() and f.name.lower().startswith(names)]
    found = [f for f in found if f.suffix.lower() in ("", ".md", ".txt", ".mit", ".html") or "license" in f.suffix.lower()]
    # A font has its licence beside it, under any name.
    fonts = {f.parent for f in folder.rglob("*.ttf")}
    found += [f for f in folder.rglob("*.txt") if f.parent in fonts and f not in found]
    top = {f.name.lower().removesuffix(".txt").removesuffix(".md"): f for f in found if f.parent == folder}
    for name in CHOICE:
        if name in top:
            # Those further in are of something else, such as a font.
            return [top[name]] + [f for f in found if f.parent != folder]
    return found


def collect(target=TARGET):
    tree = cargo("tree", "-p", "files-explorer", "--target", target, "-e", "normal", "--prefix", "none", "-f", "{p}")
    # "name v1.2.3", and more after that for those of this repository.
    used = {tuple(line.split()[:2]) for line in tree.splitlines() if line and "(/" not in line and ":\\" not in line}
    packages = json.loads(cargo("metadata", "--format-version", "1"))["packages"]
    by_text, without = {}, []
    for package in sorted(packages, key=lambda p: (p["name"], p["version"])):
        if (package["name"], "v" + package["version"]) not in used:
            continue
        name = f"{package['name']} {package['version']}"
        found = texts(pathlib.Path(package["manifest_path"]).parent)
        for file in sorted(found):
            text = "\n".join(line.rstrip() for line in file.read_text("utf-8", "replace").strip().splitlines())
            by_text.setdefault(text, []).append(name)
        if not found:
            without.append((name, package["license"], package["authors"]))
    for name, licence, authors in without:
        if licence == "MIT":
            # That of Files Explorer is the same, but for who it is from.
            who = ", ".join(a.split(" <")[0] for a in authors) or f"the authors of {name.split()[0]}"
            text = (HERE.parent / "LICENSE").read_text("utf-8").strip()
            text = "\n".join(f"Copyright (c) {who}" if l.startswith("Copyright") else l for l in text.splitlines())
            by_text.setdefault(text, []).append(name)
            continue
        start = next((start for key, start in SAME.items() if key in licence), None)
        text = next((t for t in by_text if start and t.lstrip("# ").startswith(start)), None)
        if not text:
            sys.exit(f"{name} comes without the text of its licence, {licence}")
        by_text[text].append(name)
    apache = next(t for t in by_text if t.startswith(SAME["Apache-2.0"]))
    by_text[apache].append("the standard library of Rust")
    parts = [HEAD]
    for text, names in by_text.items():
        parts.append(f"{text}\n\nFor: {', '.join(dict.fromkeys(names))}\n")
    return f"\n{'-' * 80}\n\n".join(parts), len(used), len(without)


def main():
    if "--mac" in sys.argv:
        result, count, _ = collect(MAC)
        pathlib.Path(sys.argv[-1]).write_text(result, "utf-8")
        return print(f"{count} packages")
    result, count, without = collect()
    if "--check" in sys.argv:
        if not RESULT.exists() or RESULT.read_text("utf-8") != result:
            sys.exit("installer/Licences.txt is out of date: run installer/licences.py")
        return print(f"{count} packages, as in the file")
    RESULT.write_text(result, "utf-8")
    print(f"{count} packages, {len(result) // 1000} kB, {without} came without a text")


main()
