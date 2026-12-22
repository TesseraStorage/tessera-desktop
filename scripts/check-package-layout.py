#!/usr/bin/env python3
"""Fail if a Tessera package can overwrite a distro binary.

Deb and rpm packages may install only `tessera-desktop` under `/usr/bin`.
No package may contain a file named `ffmpeg` or `ffprobe`.
Linux packages also fail if `tessera-desktop` dynamically links libfuse
or if `ldd` reports a missing shared library.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

FORBIDDEN = {"ffmpeg", "ffmpeg.exe", "ffprobe", "ffprobe.exe"}
ALLOWED_USR_BIN = {"tessera-desktop"}
LIBFUSE_NEEDED = re.compile(r"libfuse(?:3)?\.so", re.IGNORECASE)


def world_executable(mode: str) -> bool:
    return len(mode) >= 10 and mode[9] == "x"


def basename(path: str) -> str:
    return path.rstrip("/").split("/")[-1]


def usr_bin_name(path: str) -> str | None:
    normalized = path.lstrip("./")
    if normalized.startswith("/"):
        normalized = normalized[1:]
    marker = "usr/bin/"
    if marker not in f"/{normalized}" and not normalized.startswith(marker):
        return None
    tail = normalized.split(marker, 1)[1]
    if not tail or "/" in tail:
        return None
    return tail


def check_paths(label: str, paths: list[str], require_sidecar: bool = True) -> list[str]:
    errors: list[str] = []
    saw_sidecar = False
    saw_app = False
    for path in paths:
        name = basename(path)
        if name in FORBIDDEN:
            errors.append(f"{label}: forbidden file name {path}")
        if name.startswith("tessera-ffmpeg"):
            saw_sidecar = True
        installed = usr_bin_name(path)
        if installed is not None:
            saw_app = saw_app or installed == "tessera-desktop"
            if installed not in ALLOWED_USR_BIN:
                errors.append(f"{label}: unexpected /usr/bin file {path}")
    if require_sidecar and not saw_sidecar:
        errors.append(f"{label}: bundled tessera-ffmpeg is missing")
    if any(usr_bin_name(path) is not None for path in paths) and not saw_app:
        errors.append(f"{label}: /usr/bin/tessera-desktop is missing")
    return errors


def deb_paths(deb: Path) -> list[str]:
    text = subprocess.check_output(["dpkg-deb", "-c", str(deb)], text=True)
    paths = []
    for line in text.splitlines():
        parts = line.split()
        if len(parts) < 6:
            continue
        path = parts[-1]
        paths.append(path)
        if "tessera-ffmpeg" in path and not world_executable(parts[0]):
            raise SystemExit(f"{deb}: {path} is not executable by users ({parts[0]})")
    return paths


def rpm_paths(rpm: Path) -> list[str]:
    text = subprocess.check_output(["rpm", "-qplv", str(rpm)], text=True)
    paths = []
    for line in text.splitlines():
        parts = line.split()
        if len(parts) < 9:
            continue
        path = parts[-1]
        paths.append(path)
        if "tessera-ffmpeg" in path and not world_executable(parts[0]):
            raise SystemExit(f"{rpm}: {path} is not executable by users ({parts[0]})")
    return paths


def appimage_extract(image: Path, dest: Path) -> Path:
    image = image.resolve()
    image.chmod(image.stat().st_mode | 0o755)
    subprocess.check_call(
        [str(image), "--appimage-extract"],
        cwd=dest,
        env={**os.environ, "APPIMAGE_EXTRACT_AND_RUN": "1"},
    )
    return dest / "squashfs-root"


def appimage_paths(image: Path) -> list[str]:
    with tempfile.TemporaryDirectory() as tmp:
        root = appimage_extract(image, Path(tmp))
        return [str(path.relative_to(root)) for path in root.rglob("*") if path.is_file()]


def dmg_paths(dmg: Path) -> list[str]:
    mount = subprocess.check_output(
        ["hdiutil", "attach", "-nobrowse", "-readonly", str(dmg)],
        text=True,
    )
    volume = ""
    for line in mount.splitlines():
        if "/Volumes/" in line:
            volume = line[line.index("/Volumes/") :]
    if not volume:
        raise SystemExit(f"{dmg}: could not mount")
    try:
        root = Path(volume)
        return [str(path.relative_to(root)) for path in root.rglob("*") if path.is_file()]
    finally:
        subprocess.call(["hdiutil", "detach", volume])


def nsis_paths(installer: Path) -> list[str] | None:
    """List NSIS payload names with 7z. The installer embeds the sidecar bytes,
    so a raw string search cannot tell an install name from ffmpeg's own help text."""
    import shutil

    seven = shutil.which("7z") or shutil.which("7zz")
    if seven is None:
        print(f"skip listing {installer}: 7z not found")
        return None
    try:
        text = subprocess.check_output([seven, "l", "-ba", str(installer)], text=True, errors="replace")
    except subprocess.CalledProcessError:
        print(f"skip listing {installer}: 7z could not read it")
        return None
    paths = []
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 6:
            paths.append(parts[-1].replace("\\", "/"))
    return paths


def packages(root: Path) -> list[tuple[str, list[str], bool]]:
    found: list[tuple[str, list[str], bool]] = []
    for deb in sorted(root.rglob("*.deb")):
        found.append((str(deb), deb_paths(deb), True))
    for rpm in sorted(root.rglob("*.rpm")):
        found.append((str(rpm), rpm_paths(rpm), True))
    for image in sorted(root.rglob("*.AppImage")):
        # linuxdeploy downloads its own AppImages next to the product image.
        if "tools" in image.parts:
            continue
        found.append((str(image), appimage_paths(image), True))
    for dmg in sorted(root.rglob("*.dmg")):
        found.append((str(dmg), dmg_paths(dmg), True))
    for installer in sorted(root.rglob("*.exe")):
        if "nsis" not in str(installer):
            continue
        # 7z often cannot see NSIS File payloads, so a missing sidecar name
        # here is not proof it was omitted. Forbidden names still fail.
        paths = nsis_paths(installer)
        if paths:
            found.append((str(installer), paths, False))
        else:
            print(f"skip {installer}: NSIS payload names were not listed")
    return found


def find_desktop_binary(root: Path) -> Path | None:
    preferred = [
        root / "usr" / "bin" / "tessera-desktop",
        root / "tessera-desktop",
    ]
    for candidate in preferred:
        if candidate.is_file():
            return candidate
    matches = sorted(path for path in root.rglob("tessera-desktop") if path.is_file())
    return matches[0] if matches else None


def check_linux_elf(label: str, binary: Path, library_path: str | None = None) -> list[str]:
    errors: list[str] = []
    print(f"-- {label}: {binary}")
    try:
        dynamic = subprocess.check_output(["readelf", "-d", str(binary)], text=True)
    except (subprocess.CalledProcessError, FileNotFoundError) as err:
        return [f"{label}: readelf failed for {binary}: {err}"]
    print(dynamic.rstrip())
    needed = [
        line for line in dynamic.splitlines() if "(NEEDED)" in line or "Shared library:" in line
    ]
    if any(LIBFUSE_NEEDED.search(line) for line in needed) or LIBFUSE_NEEDED.search(dynamic):
        errors.append(f"{label}: {binary} dynamically links libfuse")
    env = os.environ.copy()
    if library_path:
        existing = env.get("LD_LIBRARY_PATH", "")
        env["LD_LIBRARY_PATH"] = (
            f"{library_path}:{existing}" if existing else library_path
        )
    try:
        linked = subprocess.check_output(["ldd", str(binary)], text=True, env=env, stderr=subprocess.STDOUT)
    except (subprocess.CalledProcessError, FileNotFoundError) as err:
        errors.append(f"{label}: ldd failed for {binary}: {err}")
        return errors
    print(linked.rstrip())
    if LIBFUSE_NEEDED.search(linked) or "libfuse" in linked.lower():
        errors.append(f"{label}: ldd shows libfuse for {binary}")
    missing = [line.strip() for line in linked.splitlines() if "not found" in line]
    if missing:
        errors.append(f"{label}: missing shared libraries for {binary}: {'; '.join(missing)}")
    return errors


def extract_linux_binary(package: Path) -> tuple[tempfile.TemporaryDirectory[str], Path, str | None]:
    tmp = tempfile.TemporaryDirectory()
    dest = Path(tmp.name)
    library_path = None
    suffix = package.suffix.lower()
    if suffix == ".deb":
        subprocess.check_call(["dpkg-deb", "-x", str(package), str(dest)])
    elif suffix == ".rpm":
        rpm2cpio = subprocess.Popen(
            ["rpm2cpio", str(package.resolve())],
            stdout=subprocess.PIPE,
        )
        try:
            subprocess.check_call(["cpio", "-idm", "--quiet"], stdin=rpm2cpio.stdout, cwd=dest)
        finally:
            if rpm2cpio.stdout is not None:
                rpm2cpio.stdout.close()
            rpm_status = rpm2cpio.wait()
        # Ubuntu rpm2cpio can exit 1 after a complete extract of Tauri RPMs.
        if rpm_status != 0 and find_desktop_binary(dest) is None:
            tmp.cleanup()
            raise SystemExit(f"{package}: rpm2cpio failed")
    elif suffix == ".appimage":
        root = appimage_extract(package, dest)
        lib_dir = root / "usr" / "lib"
        if lib_dir.is_dir():
            library_path = str(lib_dir)
        dest = root
    else:
        tmp.cleanup()
        raise SystemExit(f"{package}: not a Linux package")
    binary = find_desktop_binary(dest)
    if binary is None:
        tmp.cleanup()
        raise SystemExit(f"{package}: tessera-desktop is missing")
    return tmp, binary, library_path


def check_linux_packages(root: Path) -> list[str]:
    errors: list[str] = []
    release_binary = root.parent / "tessera-desktop"
    if release_binary.is_file():
        errors.extend(check_linux_elf(str(release_binary), release_binary))
    linux_packages = [
        *sorted(root.rglob("*.deb")),
        *sorted(root.rglob("*.rpm")),
        *[
            image
            for image in sorted(root.rglob("*.AppImage"))
            if "tools" not in image.parts
        ],
    ]
    for package in linux_packages:
        tmp, binary, library_path = extract_linux_binary(package)
        try:
            errors.extend(check_linux_elf(str(package), binary, library_path))
        finally:
            tmp.cleanup()
    return errors


def main() -> None:
    if len(sys.argv) != 2:
        sys.exit("usage: check-package-layout.py <bundle-dir>")
    root = Path(sys.argv[1])
    listed = packages(root)
    if not listed:
        sys.exit(f"no packages under {root}")
    errors: list[str] = []
    for label, paths, require_sidecar in listed:
        print(f"== {label}")
        for path in paths:
            if "tessera-ffmpeg" in path or usr_bin_name(path) or basename(path) in FORBIDDEN:
                print(path)
        errors.extend(check_paths(label, paths, require_sidecar))
    errors.extend(check_linux_packages(root))
    if errors:
        print("\n".join(errors), file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
