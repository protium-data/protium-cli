#!/usr/bin/env python3
"""Pack target/release/protium for a release, with the README and all licenses.

Usage:
  scripts/pack_release.py <target>

Writes target/protium-<target>.tar.gz, and next to it a file with its SHA-256 checksum.
The target is the name that Rust has for the system, such as x86_64-unknown-linux-gnu.
"""
import hashlib
import io
import json
import re
import subprocess
import sys
import tarfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RULE = "\n\n" + "=" * 80 + "\n"


def packages(target):
    """The packages that are compiled into the program. Others are only for building and tests."""
    command = ["cargo", "metadata", "--locked", "--format-version=1",
               f"--filter-platform={target}"]
    output = subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE).stdout
    metadata = json.loads(output)
    nodes = {node["id"]: node for node in metadata["resolve"]["nodes"]}
    protium = metadata["resolve"]["root"]
    found, left = set(), [protium]
    while left:
        for dependency in nodes[left.pop()]["deps"]:
            compiled_in = any(kind["kind"] is None for kind in dependency["dep_kinds"])
            if compiled_in and dependency["pkg"] not in found:
                found.add(dependency["pkg"])
                left.append(dependency["pkg"])
    return [package for package in metadata["packages"] if package["id"] in found]


def licenses(target):
    """The licenses of the packages. They ask to pass on their texts and the names of the authors.
    Every text is there once, below the files that have it."""
    lines, texts = [], {}
    for package in sorted(packages(target), key=lambda p: (p["name"], p["version"])):
        name = f"{package['name']} {package['version']}"
        lines.append(f"{name}: {package['license']}, {package['repository']}")
        folder, complete = Path(package["manifest_path"]).parent, False
        for file in sorted(folder.rglob("*")):
            path = file.relative_to(folder).as_posix()
            is_license = re.match("(un)?licen[cs]e|copying|copyright|notice", file.name, re.I)
            # Protium uses zstd under its other license, not under the GPL.
            if not is_license or file.suffix in (".rs", ".c", ".h") or path == "zstd/COPYING":
                continue
            text = file.read_text(errors="replace").strip("\n")
            texts.setdefault(" ".join(text.split()), (text, []))[1].append(f"{name}: {path}")
            complete = True
        if not complete and "Apache-2.0" not in package["license"]:
            sys.exit(f"{name} has no text of its license")
    return "\n".join([
        "The program protium contains the standard library of Rust (MIT OR Apache-2.0,",
        "https://github.com/rust-lang/rust) and these packages. The texts of their licenses are",
        "below. The Apache License 2.0 is also for those that have no text of their own.\n",
        *lines,
    ]) + "".join(RULE + "\n".join(files) + "\n\n" + text for text, files in texts.values()) + "\n"


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    target = sys.argv[1]
    name = f"protium-{target}"
    archive = ROOT / "target" / f"{name}.tar.gz"

    def without_user(entry):
        entry.uid = entry.gid = 0
        entry.uname = entry.gname = ""
        return entry

    with tarfile.open(archive, "w:gz") as tar:
        for file in ["target/release/protium", "README.md", "LICENSE"]:
            tar.add(ROOT / file, f"{name}/{Path(file).name}", filter=without_user)
        text = licenses(target).encode()
        entry = tar.gettarinfo(ROOT / "LICENSE", f"{name}/LICENSES-OF-DEPENDENCIES")
        entry.size = len(text)
        tar.addfile(without_user(entry), io.BytesIO(text))
    checksum = hashlib.sha256(archive.read_bytes()).hexdigest()
    Path(f"{archive}.sha256").write_text(f"{checksum}  {archive.name}\n")
    print(archive.relative_to(ROOT))


if __name__ == "__main__":
    main()
