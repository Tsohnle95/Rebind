#!/usr/bin/env bash
# Build a per-user macOS .app bundle for local testing.
#
# Local development signs ad-hoc ("-"), which is enough for the installer-free
# per-user app and for verifying the bundle identity. External distribution
# needs a Developer ID signature, hardened runtime, notarization and stapling;
# that step is pending an Apple developer identity (see evidence/packaging.md).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/dist/Peripheral Configurator.app"
BIN="$ROOT/target/release/periferal-ui"

if [[ ! -x "$BIN" ]]; then
  echo "error: $BIN is missing; run: cargo build --workspace --release --locked" >&2
  exit 1
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/periferal-ui"
cp "$ROOT/LICENSE" "$ROOT/THIRD-PARTY-NOTICES.md" "$APP/Contents/Resources/"
mkdir -p "$APP/Contents/Resources/LICENSES"
cp "$ROOT"/LICENSES/*.txt "$APP/Contents/Resources/LICENSES/"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>Peripheral Configurator</string>
  <key>CFBundleExecutable</key><string>periferal-ui</string>
  <key>CFBundleIdentifier</key><string>dev.periferal.configurator</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Peripheral Configurator</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSHumanReadableCopyright</key><string>GPL-3.0-only. Built with Slint.</string>
</dict>
</plist>
PLIST

SIGN_ARGS=(--force --sign -)
if [[ "${HARDENED:-0}" == "1" ]]; then
  SIGN_ARGS+=(--options runtime)
fi
if [[ "${SIGN:-1}" == "1" ]]; then
  codesign "${SIGN_ARGS[@]}" "$APP"
  codesign --verify --verbose=2 "$APP"
else
  echo "unsigned local bundle (SIGN=0)"
fi
if [[ "${ZIP:-0}" == "1" ]]; then
  ditto -c -k --norsrc --keepParent "$APP" "$ROOT/dist/Peripheral-Configurator-0.1.0-arm64.zip"
fi
echo "packaged: $APP"
