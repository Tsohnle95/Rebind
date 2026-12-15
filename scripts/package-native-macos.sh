#!/usr/bin/env bash
# Build a signed local Rebind Native.app from the Core Animation layer UI.
# This is a preview bundle: it does not replace the Slint Rebind.app.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="Rebind Native"
BIN="$ROOT/target/release/periferal-ui"
APP="$ROOT/dist/$APP_NAME.app"
ICON="$ROOT/assets/branding/Rebind.icns"

if [[ ! -x "$BIN" ]]; then
  echo "error: $BIN is missing; run: cargo build -p configurator --bin periferal-ui --release --locked" >&2
  exit 1
fi
if [[ ! -f "$ICON" ]]; then
  echo "error: $ICON is missing" >&2
  exit 1
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/native"
cp "$BIN" "$APP/Contents/MacOS/$APP_NAME"
cp "$ICON" "$APP/Contents/Resources/Rebind.icns"
cp -R "$ROOT/crates/configurator/ui/native/dlist" "$APP/Contents/Resources/native/"
cp -R "$ROOT/crates/configurator/ui/mouse" "$APP/Contents/Resources/native/"
cp -R "$ROOT/crates/configurator/ui/keyboard" "$APP/Contents/Resources/native/"
cp "$ROOT/LICENSE" "$ROOT/THIRD-PARTY-NOTICES.md" "$APP/Contents/Resources/"
mkdir -p "$APP/Contents/Resources/LICENSES"
cp "$ROOT"/LICENSES/*.txt "$APP/Contents/Resources/LICENSES/"

cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>Rebind Native</string>
  <key>CFBundleExecutable</key><string>Rebind Native</string>
  <key>CFBundleIdentifier</key><string>dev.periferal.configurator.native</string>
  <key>CFBundleIconFile</key><string>Rebind</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Rebind Native</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.utilities</string>
  <key>LSUIElement</key><true/>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSEnvironment</key>
  <dict>
    <key>REBIND_NATIVE_UI</key><string>1</string>
  </dict>
  <key>NSHumanReadableCopyright</key><string>GPL-3.0-only. Native Core Animation preview.</string>
</dict>
</plist>
PLIST

BUNDLE_ID="dev.periferal.configurator.native"
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
SIGN_ARGS=(--force --sign "$SIGN_IDENTITY" --identifier "$BUNDLE_ID")
if [[ "${SIGN:-1}" == "1" ]]; then
  codesign "${SIGN_ARGS[@]}" "$APP"
  codesign --verify --verbose=2 "$APP"
  codesign -dvv "$APP" 2>&1 | grep -E '^(Identifier|Signature)=' | sed 's/^/  /'
else
  echo "unsigned native bundle (SIGN=0)"
fi
echo "packaged: $APP"
