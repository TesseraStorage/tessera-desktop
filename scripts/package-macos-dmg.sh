#!/usr/bin/env bash
# Build a disk image from an already signed Tessera.app.
set -euo pipefail
app="${1:?usage: package-macos-dmg.sh Tessera.app dest.dmg}"
dest="${2:?usage: package-macos-dmg.sh Tessera.app dest.dmg}"
stage="$(mktemp -d)"
cleanup() { rm -rf "$stage"; }
trap cleanup EXIT
cp -R "$app" "$stage/"
ln -s /Applications "$stage/Applications"
mkdir -p "$(dirname "$dest")"
rm -f "$dest"
hdiutil create -volname Tessera -srcfolder "$stage" -ov -format UDZO "$dest"
