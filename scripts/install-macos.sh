#!/usr/bin/env bash
# Build, package and install the configurator for the current user.
#
#   ./scripts/install-macos.sh
#
# The installed app is copied to ~/Applications/Peripheral Configurator.app.
# Pass SIGN_IDENTITY="<a local signing identity>" to keep one stable code
# identity across updates, so an Accessibility grant survives a reinstall:
#
#   SIGN_IDENTITY="SnapNote Local Signing" ./scripts/install-macos.sh
#
# Without it the bundle is ad-hoc signed with a fixed identifier, which macOS
# may still treat as new after a rebuild.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck disable=SC1091
source scripts/env.sh

echo "==> building release"
cargo build --workspace --release --locked

echo "==> packaging app (unsigned local build)"
# Sign here, not on first launch: an unsigned bundle makes macOS derive a
# new identity per build, which silently revokes Accessibility on every update.
SIGN=1 ./scripts/package-macos.sh

DEST="$HOME/Applications/Peripheral Configurator.app"
mkdir -p "$HOME/Applications"
rm -rf "$DEST"
cp -R "$ROOT/dist/Peripheral Configurator.app" "$DEST"

# Re-register so LaunchServices does not keep a stale window record.
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$DEST" >/dev/null 2>&1 || true

echo
echo "build output : $ROOT/dist/Peripheral Configurator.app"
echo "installed app: $DEST"
echo "launch       : open \"$DEST\""
echo
echo "If G-key remap asks for Accessibility after an update, enable the app in"
echo "System Settings > Privacy & Security > Accessibility."
echo
open "$DEST"
