#!/usr/bin/env bash
# Sample an already-running installed Rebind and fail when physical footprint
# exceeds the release budget. Does not launch, restart, or interact with input.
set -euo pipefail

LIMIT_KB="${REBIND_MEMORY_LIMIT_KB:-15360}"
DURATION="${1:-300}"
INTERVAL="${2:-30}"
APP="/Users/tdawg/Applications/Rebind.app/Contents/MacOS/Rebind"
PID="$(pgrep -f "$APP" | head -1 || true)"
if [[ -z "$PID" ]]; then
  echo "memory-gate: Rebind is not running" >&2
  exit 2
fi

footprint_kb() {
  local raw
  raw="$(vmmap -summary "$PID" 2>/dev/null | awk '/Physical footprint:/ { print $3; exit }')"
  case "$raw" in
    *G) awk -v v="${raw%G}" 'BEGIN { printf "%.0f\n", v * 1048576 }' ;;
    *M) awk -v v="${raw%M}" 'BEGIN { printf "%.0f\n", v * 1024 }' ;;
    *K) printf '%.0f\n' "${raw%K}" ;;
    "") return 1 ;;
    *) awk -v v="$raw" 'BEGIN { printf "%.0f\n", v }' ;;
  esac
}

deadline=$((SECONDS + DURATION))
max=0
while true; do
  kb="$(footprint_kb)" || { echo "memory-gate: could not sample $PID" >&2; exit 2; }
  (( kb > max )) && max="$kb"
  printf '%s %s KB (%s KB budget)\n' "$(date +%H:%M:%S)" "$kb" "$LIMIT_KB"
  if (( kb > LIMIT_KB )); then
    echo "memory-gate: FAIL — Rebind exceeded the 15 MB ceiling" >&2
    exit 1
  fi
  (( SECONDS >= deadline )) && break
  sleep "$INTERVAL"
done
printf 'memory-gate: PASS — peak %s KB across the sample window\n' "$max"
