# ffmpeg

Tessera Desktop shells out to ffmpeg. It does not link ffmpeg into the Rust binary. MP4, WebM, and MOV play without it. MKV, AVI, and the other formats in `crates/tessera-model/src/media.rs` are remuxed with `-c copy` to a fragmented MP4 (`frag_keyframe+empty_moov+default_base_moof`). A video thumbnail uses the same binary to read one frame.

The binary is an LGPL build. The GPL builds (the ones configured with `--enable-gpl`, including x264 and x265 encoders) are not used. Remuxing does not need those encoders. Hardware encoders on macOS (`h264_videotoolbox`) are part of the LGPL macOS build.

`scripts/fetch-ffmpeg.py` downloads one archive for the Rust host target, checks the SHA-256 in `scripts/ffmpeg-sources.json`, and writes `src-tauri/binaries/tessera-ffmpeg-<target>`. That directory is gitignored. The script also writes `FFMPEG-SOURCE.txt` beside the binary. `licenses/LGPL-2.1.txt` is the LGPL 2.1 text.

The bundled file is named `tessera-ffmpeg-<target>`, never `ffmpeg` or `ffprobe`. This app does not ship ffprobe. Deb and rpm packages install the sidecar under `/usr/lib/Tessera/binaries/` and install only `tessera-desktop` in `/usr/bin`, so the package can sit next to a distro ffmpeg. The app looks there, in the macOS app `Resources` directory, and beside the executable on Windows, before it considers `ffmpeg` on `PATH`.

| Target | Build |
|---|---|
| Linux x64 and arm64 | [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds) `n8.1` LGPL tarball (`--enable-gpl` is not set). The tag is named `latest`; the checksum fails closed if the bytes change. |
| Windows x64 | [mt-mograph/ffmpeg-lgpl](https://github.com/mt-mograph/ffmpeg-lgpl) 8.1.2, built without `--enable-gpl`, `--enable-nonfree`, or `--enable-version3`. |
| Windows ARM | The same x64 binary. It is not a native ARM ffmpeg. |
| macOS arm64 and x64 | mt-mograph/ffmpeg-lgpl 8.1.2 static gzip for that architecture. BtbN does not publish macOS builds. |

Corresponding source for the mt-mograph binaries is the `ffmpeg-8.1.2.tar.xz` asset on that release. BtbN publishes the build configuration in the same release as the tarball.
