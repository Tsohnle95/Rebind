#!/usr/bin/env bash
# Reproducible external-distribution path for Rebind.app.
#
# Requires a real "Developer ID Application" identity and Apple notary
# credentials. This is intentionally separate from the ad-hoc local package:
# the local/owner install does not need it.
#
#   NOTARY_PROFILE=rebind-notary ./scripts/notarize-macos.sh
# or
#   APPLE_ID=... APPLE_TEAM_ID=... APPLE_APP_PASSWORD=... ./scripts/notarize-macos.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

IDENTITY="${SIGN_IDENTITY:-}"
if [[ -z "$IDENTITY" ]]; then
  IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null \
    | sed -n 's/.*"\(Developer ID Application[^"]*\)"/\1/p' | head -1)"
fi
if [[ "$IDENTITY" != Developer\ ID\ Application:* ]]; then
  echo "error: no 'Developer ID Application' identity found." >&2
  echo "       local/ad-hoc installs use scripts/package-macos.sh instead." >&2
  exit 1
fi

if [[ -n "${NOTARY_PROFILE:-}" ]]; then
  :
elif [[ -n "${APPLE_ID:-}" && -n "${APPLE_TEAM_ID:-}" && -n "${APPLE_APP_PASSWORD:-}" ]]; then
  :
else
  echo "error: set NOTARY_PROFILE, or APPLE_ID + APPLE_TEAM_ID + APPLE_APP_PASSWORD." >&2
  exit 1
fi

echo "==> developer-id hardened package"
SIGN_IDENTITY="$IDENTITY" HARDENED=1 ZIP=1 ./scripts/package-macos.sh

ZIP="$ROOT/dist/Rebind-0.1.0-arm64.zip"
APP="$ROOT/dist/Rebind.app"
if [[ ! -f "$ZIP" ]]; then
  echo "error: expected zip missing: $ZIP" >&2
  exit 1
fi

echo "==> notarize"
if [[ -n "${NOTARY_PROFILE:-}" ]]; then
  xcrun notarytool submit "$ZIP" --keychain-profile "$NOTARY_PROFILE" --wait
else
  xcrun notarytool submit "$ZIP" \
    --apple-id "$APPLE_ID" \
    --team-id "$APPLE_TEAM_ID" \
    --password "$APPLE_APP_PASSWORD" \
    --wait
fi

echo "==> staple and verify"
xcrun stapler staple "$APP"
xcrun stapler validate "$APP"
codesign --verify --deep --strict --verbose=2 "$APP"
spctl --assess --type execute --verbose=2 "$APP"
echo "notarized: $APP"
