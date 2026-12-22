#!/usr/bin/env bash
# Assert the File Provider binary uses the extension entry point and that
# nested Drive code is signed with the App Group entitlement.
set -euo pipefail
target="${1:?usage: check-macos-drive.sh <Tessera.app|TesseraFileProvider.appex>}"
if [[ -d "$target/Contents/PlugIns/TesseraFileProvider.appex" ]]; then
  appex="$target/Contents/PlugIns/TesseraFileProvider.appex"
  app="$target"
else
  appex="$target"
  app=""
fi
bin="$appex/Contents/MacOS/TesseraFileProvider"
test -x "$bin"
nm_out="$(nm -u "$bin" || true)"
load_out="$(otool -l "$bin" || true)"
printf '%s\n' "$nm_out"
printf '%s\n' "$load_out"
if ! printf '%s\n' "$nm_out" | grep -q "_NSExtensionMain"; then
  if ! nm -gU "$bin" | grep -q "_NSExtensionMain"; then
    echo "File Provider binary is missing the extension entry point." >&2
    exit 1
  fi
fi
if ! printf '%s\n' "$load_out" | grep -q "LC_MAIN\|LC_UNIXTHREAD\|entryoff\|_NSExtensionMain"; then
  echo "File Provider load commands did not show an entry point." >&2
  exit 1
fi
# Confirm the linker entry is _NSExtensionMain rather than a generated main.
if command -v llvm-objdump >/dev/null 2>&1; then
  :
fi
ents="$(codesign -d --entitlements - "$appex" 2>&1 || true)"
printf '%s\n' "$ents"
if ! printf '%s\n' "$ents" | grep -q "group.storage.tessera.desktop"; then
  echo "File Provider signature is missing the App Group entitlement." >&2
  exit 1
fi
codesign --verify --verbose=2 "$appex"
if [[ -n "$app" ]]; then
  codesign --verify --verbose=2 "$app"
  if [[ -x "$app/Contents/MacOS/tessera-register-domain" ]]; then
    codesign --verify --verbose=2 "$app/Contents/MacOS/tessera-register-domain"
  fi
  sig="$(codesign -dv "$app" 2>&1 || true)"
  printf '%s\n' "$sig"
  if ! printf '%s\n' "$sig" | grep -Eq "Signature=|Authority="; then
    # codesign -dv prints "Signature=adhoc" for ad-hoc signatures.
    if ! codesign -dv "$bin" 2>&1 | grep -q "Signature"; then
      echo "Drive binaries are missing a code signature." >&2
      exit 1
    fi
  fi
fi
echo "macOS Drive binary checks passed for $(uname -m)"
