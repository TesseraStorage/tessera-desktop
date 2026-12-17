#!/usr/bin/env python3
"""Download the LGPL ffmpeg sidecar for the current Rust target.

Archives are checked against scripts/ffmpeg-sources.json before extraction.
The binary is written to src-tauri/binaries/ and is gitignored.
"""

from __future__ import annotations

import hashlib
import json
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCES = json.loads((ROOT / "scripts" / "ffmpeg-sources.json").read_text())
OUT_DIR = ROOT / "src-tauri" / "binaries"


def rust_target() -> str:
    if override := os.environ.get("FFMPEG_TARGET"):
        return override
    text = subprocess.check_output(["rustc", "-vV"], text=True)
    for line in text.splitlines():
        if line.startswith("host: "):
            return line.split(":", 1)[1].strip()
    sys.exit("could not read the Rust host target")


def sidecar_name(target: str) -> str:
    ext = ".exe" if "windows" in target else ""
    return f"tessera-ffmpeg-{target}{ext}"


def remove_legacy_sidecars(dest: Path) -> None:
    """Drop binaries named ffmpeg-* so a package cannot install /usr/bin/ffmpeg."""
    if not OUT_DIR.is_dir():
        return
    for old in OUT_DIR.iterdir():
        if old.is_file() and old.name.startswith("ffmpeg-") and old != dest:
            old.unlink()


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def extract_binary(archive: Path, fmt: str, dest: Path) -> None:
    if fmt == "gz":
        import gzip

        with gzip.open(archive, "rb") as src, dest.open("wb") as out:
            shutil.copyfileobj(src, out)
        return
    if fmt != "tar.xz":
        sys.exit(f"unknown archive format {fmt}")
    with tarfile.open(archive, "r:xz") as tar:
        member = next(
            (item for item in tar.getmembers() if item.isfile() and Path(item.name).name == "ffmpeg"),
            None,
        )
        if member is None:
            sys.exit("archive does not contain an ffmpeg binary")
        extracted = tar.extractfile(member)
        if extracted is None:
            sys.exit("could not read ffmpeg from the archive")
        with dest.open("wb") as out:
            shutil.copyfileobj(extracted, out)


def main() -> None:
    target = rust_target()
    spec = SOURCES["targets"].get(target)
    if spec is None:
        sys.exit(f"no ffmpeg source for {target}")
    dest = OUT_DIR / sidecar_name(target)
    remove_legacy_sidecars(dest)
    if dest.exists() and os.environ.get("FFMPEG_FORCE") != "1":
        dest.chmod(0o755)
        print(f"ffmpeg sidecar already present: {dest}")
        return
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    print(f"fetching {spec['publisher']}")
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp) / "ffmpeg-archive"
        urllib.request.urlretrieve(spec["url"], archive)
        digest = sha256(archive)
        if digest != spec["sha256"]:
            sys.exit(f"checksum mismatch for {target}: {digest}")
        extract_binary(archive, spec["format"], dest)
    dest.chmod(0o755)
    notice = OUT_DIR / "FFMPEG-SOURCE.txt"
    notice.write_text(
        f"{spec['publisher']}\n{spec['license']}\n{spec['url']}\nsha256 {spec['sha256']}\n"
    )
    print(f"wrote {dest} ({dest.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
