#!/bin/sh
# The sidecar lives under /usr/lib/Tessera so it does not take /usr/bin/ffmpeg.
# Make sure the packaged file is executable after install and upgrade.
set -e
for binary in /usr/lib/Tessera/binaries/tessera-ffmpeg* /usr/lib/Tessera/tessera-ffmpeg*; do
  if [ -f "$binary" ]; then
    chmod 755 "$binary"
  fi
done
