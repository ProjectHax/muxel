"""Verify that each packaged binary has the update channel selected for this build."""

import os
import struct
import sys
import tarfile
import zipfile
from pathlib import Path


def check_channel(name, binary, expected):
    # These are the --update-channel labels, selected by the updater's own cfg.
    found = [
        channel for channel in ("official", "source")
        if f"muxel update channel: {channel}".encode("ascii") in binary
    ]
    if found != [expected]:
        raise ValueError(f"{name}: expected {expected}, found {', '.join(found) or 'no channel'}")
    print(f"{name}: {expected}")


def check_macos(binary, expected):
    # Apple's universal header describes each Mach-O slice independently. One
    # official slice must never mask an unmarked slice for the other CPU.
    magic, count = struct.unpack_from(">II", binary)
    formats = {0xCAFEBABE: ">IIIII", 0xCAFEBABF: ">IIQQII"}
    if magic not in formats:
        raise ValueError("expected a universal macOS executable")
    entry = struct.Struct(formats[magic])
    architectures = {0x01000007: "x86_64", 0x0100000C: "arm64"}
    seen = set()
    for i in range(count):
        cpu, _, offset, size, *_ = entry.unpack_from(binary, 8 + i * entry.size)
        if offset < 8 + count * entry.size or offset + size > len(binary):
            raise ValueError("invalid macOS slice bounds")
        name = f"macOS {architectures.get(cpu, hex(cpu))}"
        check_channel(name, binary[offset : offset + size], expected)
        seen.add(cpu)
    if not architectures.keys() <= seen:
        raise ValueError("expected both x86_64 and arm64 macOS slices")


def check_release(artifacts, expected):
    # The package job probes AppImage, deb and rpm with --update-channel. The dmg and installers carry the checked binaries.
    unchecked = {
        path
        for pattern in ("muxel-*.tar.gz", "muxel-*.zip")
        for path in artifacts.rglob(pattern)
        if path.is_file()
    }
    for arch in ("x86_64", "aarch64"):
        name = f"muxel-linux-{arch}"
        path = artifacts / f"{name}.tar.gz"
        with tarfile.open(path, "r:gz") as archive:
            check_channel(name, archive.extractfile(f"{name}/muxel").read(), expected)
        unchecked.remove(path)
    for arch in ("x86_64", "arm64"):
        name = f"muxel-windows-{arch}"
        path = artifacts / f"{name}.zip"
        with zipfile.ZipFile(path) as archive:
            check_channel(name, archive.read("muxel.exe"), expected)
        unchecked.remove(path)
    path = artifacts / "muxel-macos-universal.zip"
    with zipfile.ZipFile(path) as archive:
        check_macos(archive.read("muxel.app/Contents/MacOS/muxel"), expected)
    unchecked.remove(path)
    if unchecked:
        names = ", ".join(str(path.relative_to(artifacts)) for path in sorted(unchecked))
        raise ValueError(f"unchecked portable archives: {names}")


if __name__ == "__main__":
    expected = "official" if os.environ.get("MUXEL_OFFICIAL_RELEASE") == "1" else "source"
    check_release(Path(sys.argv[1]), expected)
