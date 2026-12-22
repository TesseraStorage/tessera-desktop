#!/usr/bin/env bash
# Sign a built Tessera.app inside-out: File Provider extension, helper, then app.
set -euo pipefail
app="${1:?usage: sign-macos-app.sh Tessera.app}"
root="$(cd "$(dirname "$0")/.." && pwd)"
identity="${APPLE_SIGNING_IDENTITY:-}"
sign_id="-"
if [[ -n "$identity" ]]; then
  sign_id="$identity"
fi
# Never replace a Developer ID signature with an ad-hoc signature when a
# signing identity is configured.
if [[ -n "$identity" && "$sign_id" == "-" ]]; then
  echo "A signing identity is set, so the app will not be ad-hoc signed." >&2
  exit 1
fi

appex="$app/Contents/PlugIns/TesseraFileProvider.appex"
helper="$app/Contents/MacOS/tessera-register-domain"
if [[ -d "$appex" ]]; then
  codesign --force --sign "$sign_id" \
    --entitlements "$root/macos/TesseraFileProvider/TesseraFileProvider.entitlements" \
    "$appex"
fi
if [[ -x "$helper" ]]; then
  codesign --force --sign "$sign_id" "$helper"
fi
codesign --force --sign "$sign_id" \
  --entitlements "$root/src-tauri/entitlements.plist" \
  "$app"
