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
#
# Reinstalling over a running copy stops the old instance first: `open` on a
# registered bundle only re-activates an existing process, so without that the
# previously started build keeps running (and keeps being tested) while the new
# bundle sits unopened on disk.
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
DEST_BIN="$DEST/Contents/MacOS/periferal-ui"
BUNDLE_ID="dev.periferal.configurator"
# The app's own executable inside the bundle. Matches the installed copy, a
# dist/ copy, or any other copy of this app, but nothing else.
APP_EXE="/Peripheral Configurator.app/Contents/MacOS/periferal-ui"

# --- stop the running instance before the bundle is replaced -----------------
# `open` on a registered bundle whose app is already running does not start the
# newly installed binary: it activates the existing process. The stale process
# then serves the old code while the new bundle sits on disk, which looks
# exactly like "the fix was not applied". Stop the old instance and wait for it
# to exit, and only then replace the bundle and open it.

# Escape a literal path for pgrep/pkill's extended regex, so ".app" is not a
# wildcard and the pattern can only match this exact path.
ere_escape() {
  printf '%s' "$1" | sed 's/[][\.^$*+?(){}|]/\\&/g'
}

# PIDs of processes running this app's own executable. `pgrep -x` limits the
# candidates to processes executed from a binary named periferal-ui, then the
# command line is checked for this app's bundle path as argv[0], so a shell or
# tool that merely mentions the path is never a candidate (and never signalled).
app_pids() {
  local pid cmd
  for pid in $(pgrep -x periferal-ui 2>/dev/null || true); do
    cmd="$(ps -p "$pid" -o command= 2>/dev/null || true)"
    case "$cmd" in
      /*"$APP_EXE"|/*"$APP_EXE "*) printf '%s\n' "$pid" ;;
    esac
  done
}

# Wait up to $1 seconds (default 5) for every copy of the app to exit.
wait_for_app_exit() {
  local deadline=$((SECONDS + ${1:-5}))
  while [[ -n "$(app_pids)" ]]; do
    if (( SECONDS >= deadline )); then
      return 1
    fi
    sleep 0.2
  done
  return 0
}

# Signal the running copy. The pkill pattern is the installed binary's exact
# path at argv[0], so it cannot match a shell or tool that merely mentions the
# path; the pid loop covers a copy launched from elsewhere (dist/) and is
# itself restricted to this app's executable path by app_pids().
signal_instance() {
  local sig="$1" pid
  pkill "-$sig" -f "^$(ere_escape "$DEST_BIN")($| )" 2>/dev/null || true
  for pid in $(app_pids); do
    kill "-$sig" "$pid" 2>/dev/null || true
  done
}

# Quit the running instance gracefully, then escalate if it will not go.
stop_running_instance() {
  local pids
  pids="$(app_pids)"
  if [[ -z "$pids" ]]; then
    echo "previous instance: none was running"
    return 0
  fi
  echo "==> stopping the running instance (pid ${pids//$'\n'/, })"
  # Ask LaunchServices to quit by bundle id. osascript exits non-zero when the
  # app is not AppleScript-controllable or Automation access is denied; neither
  # may abort the install, so the signals below are the safety net.
  osascript -e "tell application id \"$BUNDLE_ID\" to quit" >/dev/null 2>&1 || true
  if ! wait_for_app_exit 5; then
    echo "==> still running after 5 s; sending SIGTERM to the old binary"
    signal_instance TERM
    if ! wait_for_app_exit 5; then
      echo "==> still running after another 5 s; sending SIGKILL to the old binary"
      signal_instance KILL
      if ! wait_for_app_exit 3; then
        echo "error: pid ${pids//$'\n'/, } survived SIGKILL" >&2
        echo "       refusing to replace the bundle under a live process" >&2
        exit 1
      fi
    fi
  fi
  echo "previous instance: stopped (pid ${pids//$'\n'/, })"
}

stop_running_instance

mkdir -p "$HOME/Applications"
rm -rf "$DEST"
cp -R "$ROOT/dist/Peripheral Configurator.app" "$DEST"

# Re-register so LaunchServices does not keep a stale window record.
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$DEST" >/dev/null 2>&1 || true

# Evidence the owner can check: a stale process and a stale binary look the
# same in the UI, so print what was actually installed and when. Newer macOS
# prints CDHash only at -dvvv (which is -dvv plus the candidate hashes), so ask
# for that and keep the first CDHash line.
MTIME="$(stat -f '%Sm' -t '%Y-%m-%d %H:%M:%S' "$DEST_BIN" 2>/dev/null || echo unknown)"
CDHASH="$(codesign -dvvv "$DEST_BIN" 2>&1 | sed -n 's/^CDHash=//p')" || true
CDHASH="${CDHASH%%$'\n'*}"

echo
echo "build output : $ROOT/dist/Peripheral Configurator.app"
echo "installed app: $DEST"
echo "launch       : open \"$DEST\""
echo
echo "If G-key remap asks for Accessibility after an update, enable the app in"
echo "System Settings > Privacy & Security > Accessibility."
echo
echo "installed $DEST_BIN (mtime $MTIME, cdhash ${CDHASH:-unknown})"
echo
if [[ "${PLACE_ON_AOC:-0}" == "1" ]]; then
  open -n "$DEST" --args --place-on-aoc
else
  open "$DEST"
fi
