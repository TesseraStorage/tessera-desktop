# Tessera Desktop

Tessera Desktop is the app for [Tessera](https://tessera.storage). It keeps the files in your account on this computer: you can browse them, upload and download them, and play a video by fetching only the part you are watching.

The same account works in the [Tessera command-line tool](https://github.com/TesseraStorage/tessera-cli). A file you store here is the same file that tool lists.

## Features

- Create an account or sign in with a 12-word recovery phrase. The phrase is shown once when you create the account, and you type it back to confirm.
- Upload files and folders, and pause, cancel, retry, or dismiss a transfer. Several transfers run at once.
- Browse folders in a grid or a list, search, and sort. Create an empty folder.
- Download a file or a folder to a directory you choose.
- Move files to Trash, restore them, or delete them permanently. Trash does not empty itself.
- Move a file into another folder without uploading the bytes again.
- Open earlier copies of a file and restore one. Uploading the same path keeps the previous copy.
- View pictures, and play MP4, WebM, and MOV directly. Other video formats are prepared for playback on this computer.
- See the account balance, how much is stored, and how long the balance lasts. Top up opens the account page on the Tessera website.
- Keep a folder on this computer in sync with Tessera, including backup-only and download-only folders.
- Thumbnails for pictures and videos. By default they are stored with your files, and this app does not list them as files.
- Tessera Drive shows the same files in Finder, File Explorer, or Files. Files download when you open them. A Drive screen turns the drive on or off, opens it, and frees space used by downloaded copies.

During technical validation, one upload can be up to 40 MB and one download. After that, uploads and downloads wait until you top up.

Open Sync to keep a folder on this computer in step with a folder on Tessera. You can pause a folder, sync it now, and choose two-way sync, backup only, or download only.

## Download

Installers are published on this repository’s [GitHub Releases](https://github.com/TesseraStorage/tessera-desktop/releases) page when a version is tagged. There is no release there yet. These names stay the same, so the latest release always serves the newest build:

| System | File |
| --- | --- |
| macOS Apple Silicon | `Tessera-mac-apple-silicon.dmg` |
| macOS Intel | `Tessera-mac-intel.dmg` |
| Windows | `Tessera-windows-x64-setup.exe` |
| Linux AppImage | `Tessera-linux-x86_64.AppImage` |
| Debian and Ubuntu | `Tessera-linux-amd64.deb` |
| Fedora and RHEL | `Tessera-linux-x86_64.rpm` |

Each installer has a `.sha256` file next to it. macOS disk images are unsigned until the signing secrets described in [docs/SIGNING.md](docs/SIGNING.md) are added.

## Build from source

You need Rust (stable), Node.js 22, Python 3, and a C compiler. On Linux, install the WebKitGTK libraries from the [Tauri Linux prerequisites](https://tauri.app/start/prerequisites/), plus `pkg-config` and `libdbus-1-dev`. Playing video on Linux also needs GStreamer’s H.264 decoder (`gstreamer1.0-libav`) and the MP4 demuxer (`gstreamer1.0-plugins-good`). The Debian package depends on both.

```bash
python3 scripts/fetch-ffmpeg.py
npm --prefix ui install
npm --prefix ui run build
cargo tauri build --manifest-path src-tauri/Cargo.toml
```

`scripts/fetch-ffmpeg.py` downloads an LGPL ffmpeg build for this machine, checks its checksum, and stores it next to the app as `tessera-ffmpeg`. That file is not named `ffmpeg`, and it is not committed. See [docs/FFMPEG.md](docs/FFMPEG.md).

To run the app while you work on it:

```bash
npm --prefix ui install
cargo tauri dev --manifest-path src-tauri/Cargo.toml
```

Tests:

```bash
cargo test -p tessera-model -p tessera-billing -p tessera-vfs
cargo test -p tessera-client --lib
cargo test --manifest-path third_party/tessera-sdk/Cargo.toml --lib
npm --prefix ui run typecheck
npm --prefix ui test
npm --prefix ui run lint
```

The streaming test generates a short video with ffmpeg and does not commit it.

## More detail

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) describes playback, thumbnails, sign-in, and the local catalog. [docs/STATUS.md](docs/STATUS.md) lists what the app does and what it does not. [docs/SIGNING.md](docs/SIGNING.md) is how a later build would be signed. Current builds are unsigned.

## License

This app is released under the MIT License. See [LICENSE](LICENSE).

The storage client in `third_party/tessera-sdk` is also MIT. It is a Tessera Storage fork of the Sia Foundation’s sia-sdk-rs. Its copyright notice and permission text stay in [third_party/tessera-sdk/LICENSE](third_party/tessera-sdk/LICENSE).

The ffmpeg program downloaded at build time is licensed under the GNU LGPL 2.1. The license text is [licenses/LGPL-2.1.txt](licenses/LGPL-2.1.txt). The program itself is not part of this repository. The Inter and JetBrains Mono fonts ship under the SIL Open Font License; those notices are in `ui/src/brand/`.
