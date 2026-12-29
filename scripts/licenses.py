#!/usr/bin/env python3
"""
scripts/licenses.py — the licenses of the Rust packages that are in muxel.

Their notices have to come with every copy of muxel, so this writes them to
crates/muxel/assets/licenses.txt, which is built into the program: Settings links to
it, and `muxel --licenses` prints it. (The web panel's page has a list of its own, from
crates/muxel-web/ui/licenses.ts.)

Usage:
  python3 scripts/licenses.py           # after a change to Cargo.lock
  python3 scripts/licenses.py --check   # CI: exit 1 if the file is out of date

It stops at a package whose license isn't in ACCEPTED: muxel is also sold under a
commercial license, which can't lift the terms of somebody else's GPL code.
stdlib-only; no pip dependencies.
"""

import json
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "crates/muxel/assets/licenses.txt"
TEXTS = ROOT / "scripts/licenses"

# What .github/workflows/release.yml builds.
TARGETS = [
    f"{arch}-{system}"
    for system in ("unknown-linux-gnu", "apple-darwin", "pc-windows-msvc")
    for arch in ("x86_64", "aarch64")
]

ACCEPTED = {
    "0BSD",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "BSL-1.0",
    "bzip2-1.0.6",
    "CC0-1.0",
    "CDLA-Permissive-2.0",
    "ISC",
    "MIT",
    "MPL-2.0",  # of its files only, whose source the list points to
    "NCSA",
    "Unicode-3.0",
    "Unlicense",
    "Zlib",
}

# Packages that name no license but have its text.
UNNAMED = {
    "gpui_shared_string": "Apache-2.0",
    "gpui_util": "Apache-2.0",
    "tree-sitter-graphql": "MIT",
}

# In a package's folder but not in muxel.
NOT_BUILT = {
    *("assets", "benches", "docs", "examples", "node_modules", "scripts", "target"),
    *("testing-tools", "tests", "html5lib-tests", "xml5lib-tests"),
    *("dbus", "freetype2"),  # the system's are used
}

LICENSE_FILE = re.compile(r"(licen[cs]es?|unlicense|copying|copyright|notice|third[-_]?party[-_]?notices)\b", re.I)

LINE = "\n" + "-" * 80 + "\n\n"


def packages() -> list[dict]:
    """Every package that ends up in muxel, on any system."""

    def cargo(*what: str) -> str:
        said = subprocess.run(["cargo", *what, "--quiet", "--locked"], cwd=ROOT, check=True, stdout=subprocess.PIPE)
        return said.stdout.decode()

    def on(target: str) -> set[str]:
        # Not what only builds or tests it, which are edges of other kinds.
        tree = ["tree", "--package", "muxel", "--edges", "normal", "--prefix", "none", "--target", target]
        return {" ".join(line.split()[:2]) for line in cargo(*tree).splitlines()}

    with ThreadPoolExecutor() as pool:
        told = pool.submit(cargo, "metadata", "--format-version", "1")
        used = set().union(*pool.map(on, TARGETS))
    ours = ROOT / "crates"
    return [
        package
        for package in json.loads(told.result())["packages"]
        if f"{package['name']} v{package['version']}" in used
        and ours not in Path(package["manifest_path"]).parents
    ]


def allows(license: str, accepted: set[str]) -> bool:
    """Whether an SPDX expression can be met with these licenses alone."""
    words = re.findall(r"[()]|[\w.+-]+(?: WITH [\w.+-]+)?", license.replace("/", " OR "))
    joins = {"(": "(", ")": ")", "OR": "or", "AND": "and"}
    said = [joins.get(word.upper()) or str(word in accepted) for word in words]
    return eval(" ".join(said))  # Only brackets, `or`, `and`, `True` and `False` by now.


def notices(package: dict, license: str) -> list[str]:
    """The license files that a package comes with, word for word."""
    folder = Path(package["manifest_path"]).parent
    files = []
    for at, folders, names in os.walk(folder):
        folders[:] = sorted(set(folders) - NOT_BUILT - {".git"})
        files += [Path(at, name) for name in sorted(names) if LICENSE_FILE.match(name) and not name.endswith(".rs")]
    # In a git repository of many packages it can be at the top.
    while not files and (package["source"] or "").startswith("git+") and not (folder / ".git").exists():
        folder = folder.parent
        files = sorted(file for file in folder.iterdir() if file.is_file() and LICENSE_FILE.match(file.name))
    found = [file.read_text("utf-8", errors="replace").replace("\r", "").strip("\n") for file in files]
    # Some were a link in the package's repository, and are now the path it had.
    found = [text for text in found if not re.fullmatch(r"[./]+[\w./-]+", text)]
    # Of a choice of licenses, the one that muxel takes.
    if "GPL" in license:
        found = [text for text in found if "GENERAL PUBLIC LICENSE" not in text[:400]]
    if allows(license, {"MIT"}) and any("Permission is hereby granted" in text for text in found):
        found = [text for text in found if not ("Apache License" in text[:400] and len(text) > 5000)]
    # A few lines only say who made it and what the license is called.
    if all(len(text) < 400 for text in found):
        found.append(usual_text(package, license))
    return found


def usual_text(package: dict, license: str) -> str:
    """For a package that names a license but comes without its text."""
    for name in ("MIT", "Apache-2.0", "MPL-2.0", "BSL-1.0", "CC0-1.0"):
        if allows(license, {name}):
            people = [re.sub(r"\s*<.*?>", "", person) for person in package["authors"]]
            holders = ", ".join(filter(None, people)) or f"the {package['name']} authors"
            return (TEXTS / f"{name}.txt").read_text("utf-8").strip("\n").replace("{holders}", holders)
    sys.exit(f"{package['name']} has no license file, and there is no {license} in {TEXTS}")


def label(package: dict) -> str:
    source = package["source"] or ""
    where = f" ({source[4:].split('?')[0].split('#')[0]})" if source.startswith("git+") else ""
    return f"{package['name']} {package['version']}{where}"


def build() -> str:
    refused, parts = [], {}
    for package in packages():
        license = package["license"] or UNNAMED.get(package["name"], "none")
        if not allows(license, ACCEPTED):
            refused.append(f"  {label(package)}: {license}")
            continue
        for text in notices(package, license):
            # The same words, however they are laid out.
            _, names = parts.setdefault(" ".join(text.split()), (text, set()))
            names.add(label(package))
    if refused:
        sys.exit("These licenses don't go with selling muxel under one of its own:\n" + "\n".join(sorted(refused)))
    lucide = (TEXTS / "lucide.txt").read_text("utf-8").strip("\n")
    parts[lucide] = (lucide, {"Lucide icons (https://lucide.dev)"})
    listed = sorted("\n".join(sorted(names)) + f"\n\n{text}\n" for text, names in parts.values())
    head = (
        "muxel contains this software, with the license of each below its name. The source of a\n"
        "package is at https://crates.io/crates/NAME/VERSION, or at the address beside it.\n"
    )
    return LINE.join([head, *listed])


def main() -> None:
    text = build()
    if sys.argv[1:] == ["--check"]:
        if not OUT.exists() or OUT.read_text("utf-8") != text:
            sys.exit(f"{OUT.relative_to(ROOT)} is out of date: run python3 scripts/licenses.py")
        return
    if sys.argv[1:]:
        sys.exit(__doc__)
    OUT.write_text(text, "utf-8", newline="\n")
    print(f"{OUT.relative_to(ROOT)}: {len(text) // 1024} KiB")


if __name__ == "__main__":
    main()
