#!/usr/bin/env bash
# BUA Dive Mac verification entrypoint (Tier 1 smoke).
#
# Exact command for a signed/release install on a Mac mini (companion already running):
#
#   ./scripts/verify-mac.sh
#
# Or, from anywhere after packaging:
#
#   BUADIVE_BIN="/Applications/BUA Dive.app/Contents/MacOS/buadive" \
#     ./scripts/verify-mac.sh --out ~/Desktop/buadive-verify-$(date +%Y%m%d-%H%M%S)
#
# Smoke (first 10 commands × 3):
#   ./scripts/verify-mac.sh --limit 10
#
# Offline analyze of an existing commands.log (works on Linux CI too):
#   ./scripts/verify-mac.sh --parse-only --log /path/to/commands.log
#
# After the run, paste back (or attach) verify-out/verify-report.json so the
# agent can cluster-fix and add regression items. See scripts/verify-loop.md.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PY="${ROOT}/scripts/verify/verify_mac.py"
OUT="${VERIFY_OUT:-${ROOT}/verify-out}"

if [[ ! -f "$PY" ]]; then
  echo "missing $PY" >&2
  exit 1
fi

exec python3 "$PY" --out "$OUT" "$@"
