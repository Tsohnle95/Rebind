#!/usr/bin/env bash
# Build, package and install the configurator for the current user.
#
#   ./scripts/install-macos.sh
#
# The installed app is copied to ~/Applications/Peripheral Configurator.app.
# Replacing an existing copy changes the ad-hoc code signature; macOS may ask
# for Accessibility again on the next G-key remap. That is expected.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# shellcheck disable=SC1091
source scripts/env.sh

echo "==> building release"
cargo build --workspace --release --locked

echo "==> packaging app (unsigned local build)"
SIGN=0 ./scripts/package-macos.sh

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
