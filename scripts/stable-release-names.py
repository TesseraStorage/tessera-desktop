#!/usr/bin/env python3
"""Copy built installers to the stable release names and write checksums.

The names do not include a version, so
https://github.com/TesseraStorage/tessera-desktop/releases/latest/download/<name>
keeps pointing at the newest build.
"""

from __future__ import annotations

import hashlib
import sys
from pathlib import Path

STABLE = {
    "dmg-arm": "Tessera-mac-apple-silicon.dmg",
    "dmg-intel": "Tessera-mac-intel.dmg",
    "exe": "Tessera-windows-x64-setup.exe",
    "appimage": "Tessera-linux-x86_64.AppImage",
    "deb": "Tessera-linux-amd64.deb",
    "rpm": "Tessera-linux-x86_64.rpm",
}


def kind(path: Path) -> str | None:
    name = path.name.lower()
    suffix = path.suffix.lower()
    if suffix == ".dmg":
        if "aarch64" in name or "arm64" in name:
            return "dmg-arm"
        if "x64" in name or "x86_64" in name or "intel" in name:
            return "dmg-intel"
        return None
    if suffix == ".exe":
        return "exe"
    if suffix == ".appimage":
        return "appimage"
    if suffix == ".deb":
        return "deb"
    if suffix == ".rpm":
        return "rpm"
    return None


def assign(paths: list[Path]) -> dict[str, Path]:
    found: dict[str, Path] = {}
    for path in paths:
        slot = kind(path)
        if slot is None or slot in found:
            continue
        found[slot] = path
    return found


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def publish(source: Path, dest: Path) -> list[Path]:
    dest.mkdir(parents=True, exist_ok=True)
    files = [path for path in source.rglob("*") if path.is_file() and not path.name.endswith(".sha256")]
    chosen = assign(files)
    missing = [name for key, name in STABLE.items() if key not in chosen]
    if missing:
        raise SystemExit("missing installers: " + ", ".join(missing))
    written: list[Path] = []
    for slot, stable_name in STABLE.items():
        target = dest / stable_name
        target.write_bytes(chosen[slot].read_bytes())
        checksum = dest / f"{stable_name}.sha256"
        checksum.write_text(f"{sha256_file(target)}  {stable_name}\n", encoding="utf-8")
        written.extend([target, checksum])
    return written


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print("usage: stable-release-names.py <built-dir> <output-dir>", file=sys.stderr)
        return 2
    written = publish(Path(argv[1]), Path(argv[2]))
    for path in written:
        print(path.name)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
