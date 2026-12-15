#!/usr/bin/env bash
# Build a per-user macOS .app bundle for local testing.
#
# Local development signs ad-hoc ("-"), which is enough for the installer-free
# per-user app and for verifying the bundle identity. External distribution
# needs a Developer ID signature, hardened runtime, notarization and stapling;
# that step is pending an Apple developer identity (see evidence/packaging.md).
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_NAME="Rebind"
APP="$ROOT/dist/$APP_NAME.app"
BIN="$ROOT/target/release/periferal-ui"
ICON="$ROOT/assets/branding/$APP_NAME.icns"

if [[ ! -x "$BIN" ]]; then
  echo "error: $BIN is missing; run: cargo build --workspace --release --locked" >&2
  exit 1
fi
if [[ ! -f "$ICON" ]]; then
  echo "error: $ICON is missing; the committed app icon is required" >&2
  exit 1
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/$APP_NAME"
cp "$ICON" "$APP/Contents/Resources/$APP_NAME.icns"
mkdir -p "$APP/Contents/Resources/native"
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
  <key>CFBundleDisplayName</key><string>Rebind</string>
  <key>CFBundleExecutable</key><string>Rebind</string>
  <key>CFBundleIdentifier</key><string>dev.periferal.configurator</string>
  <key>CFBundleIconFile</key><string>Rebind</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>Rebind</string>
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
  <key>NSHumanReadableCopyright</key><string>GPL-3.0-only. Built with Slint.</string>
</dict>
</plist>
PLIST

# Always sign: an unsigned arm64 bundle gets an ad-hoc signature applied by
# the OS on first launch, with an identifier derived from the binary
# (periferal_ui-<hash>). macOS Accessibility grants key on the code identity,
# so that silently produces a *different* app on every rebuild and the toggle
# in System Settings keeps pointing at the previous build. Signing with the
# bundle identifier, and with a stable identity when one is available, keeps
# the identity fixed so a permission survives updates.
BUNDLE_ID="dev.periferal.configurator"
SIGN_IDENTITY="${SIGN_IDENTITY:--}"
SIGN_ARGS=(--force --sign "$SIGN_IDENTITY" --identifier "$BUNDLE_ID")
if [[ "${HARDENED:-0}" == "1" ]]; then
  SIGN_ARGS+=(--options runtime)
fi
if [[ "${SIGN:-1}" == "1" ]]; then
  codesign "${SIGN_ARGS[@]}" "$APP"
  codesign --verify --verbose=2 "$APP"
  codesign -dvv "$APP" 2>&1 | grep -E '^(Identifier|Signature)=' | sed 's/^/  /'
else
  echo "unsigned local bundle (SIGN=0); macOS will invent an identity at launch"
fi
if [[ "${ZIP:-0}" == "1" ]]; then
  ditto -c -k --norsrc --keepParent "$APP" "$ROOT/dist/${APP_NAME}-0.1.0-arm64.zip"
fi
echo "packaged: $APP"
