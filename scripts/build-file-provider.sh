#!/usr/bin/env bash
# Build the macOS File Provider extension. Safe to run unsigned: the
# desktop app explains when Finder still needs to approve the extension.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
src="$root/macos/TesseraFileProvider"
out="${1:-$root/target/fileprovider/TesseraFileProvider.appex}"
if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "File Provider builds only on macOS."
  exit 0
fi
mkdir -p "$out/Contents/MacOS"
cp "$src/Info.plist" "$out/Contents/Info.plist"
sdk="$(xcrun --sdk macosx --show-sdk-path)"
xcrun swiftc \
  -sdk "$sdk" \
  -target "$(uname -m)-apple-macosx13.0" \
  -module-name TesseraFileProvider \
  -emit-executable \
  -framework FileProvider \
  -framework Foundation \
  -framework UniformTypeIdentifiers \
  -application-extension \
  -Xlinker -e -Xlinker _NSExtensionMain \
  -o "$out/Contents/MacOS/TesseraFileProvider" \
  "$src/FileProviderExtension.swift"
mkdir -p "$root/target/release" "$root/target/debug"
xcrun swiftc \
  -sdk "$sdk" \
  -target "$(uname -m)-apple-macosx13.0" \
  -framework FileProvider \
  -framework Foundation \
  -o "$root/target/release/tessera-register-domain" \
  "$src/RegisterDomain.swift"
cp "$root/target/release/tessera-register-domain" "$root/target/debug/tessera-register-domain"

identity="${APPLE_SIGNING_IDENTITY:-}"
sign_id="-"
if [[ -n "$identity" ]]; then
  sign_id="$identity"
fi
# Sign nested Drive code inside-out: extension first, then the helper.
codesign --force --sign "$sign_id" \
  --entitlements "$src/TesseraFileProvider.entitlements" \
  "$out"
codesign --force --sign "$sign_id" \
  "$root/target/release/tessera-register-domain"
codesign --force --sign "$sign_id" \
  "$root/target/debug/tessera-register-domain"
echo "built $out"
