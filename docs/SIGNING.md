# Signing

Current builds are unsigned. Do this before a release is offered to people who are not building it themselves.

## macOS

Signing and notarization are optional. A build with none of the secrets below produces an unsigned disk image.

Set these repository secrets to sign and notarize. `APPLE_CERTIFICATE` is the Developer ID Application certificate, base64-encoded. `APPLE_CERTIFICATE_PASSWORD` unlocks that certificate. `APPLE_SIGNING_IDENTITY` is the certificate's name, such as `Developer ID Application: Example (TEAMID)`. Those three sign the app. `APPLE_ID` is the Apple ID email used for notarization. `APPLE_PASSWORD` is an app-specific password for that Apple ID. `APPLE_TEAM_ID` is the team id. Those three notarize the disk image. If any of them is missing, that step is skipped and the build still finishes.

`src-tauri/tauri.conf.json` sets `bundle.macOS.minimumSystemVersion` and does not set a signing identity, so a local build stays ad-hoc signed by the toolchain.

## Windows

Import the code-signing certificate into the CI machine's certificate store and set `bundle.windows.certificateThumbprint` in `src-tauri/tauri.conf.json`, or pass it with a build config overlay. Do not commit the certificate or its password.

## Updater

The Tauri updater is off. When signing exists, a later change can enable it and sign update artifacts with `TAURI_SIGNING_PRIVATE_KEY`. That key is not part of this tree.

## CI

On a version tag, CI builds the installers and attaches them to that GitHub release under stable names: `Tessera-mac-apple-silicon.dmg`, `Tessera-mac-intel.dmg`, `Tessera-windows-x64-setup.exe`, `Tessera-linux-x86_64.AppImage`, `Tessera-linux-amd64.deb`, and `Tessera-linux-x86_64.rpm`. Each file has a `.sha256` checksum beside it. The macOS images are signed only when the Apple secrets above are set. A manual run of the same workflow uploads those files as artifacts and does not publish a release.

## Updates

Direct builds and GitHub builds ask GitHub for the latest release of `TesseraStorage/tessera-desktop` when the app opens, and again when Check for updates is used. A newer release opens a prompt. The button opens that release page. If nothing newer is published, including when there is no release yet, Check for updates says the app is up to date. If GitHub cannot be reached, or the answer is unexpected, it says to try again later. Opening the app stays quiet when that check fails. The app does not download or install the file itself, so this check does not use a signing key and does not need a repository secret.

## App Store build

`cargo tauri build --manifest-path src-tauri/Cargo.toml --features app-store` builds a copy with no update check and no Check for updates button. That copy still shows the version on the account page.
