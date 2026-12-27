#!/usr/bin/env bash
set -euo pipefail
DIFF=$(git diff HEAD^1 HEAD -- . ':!*.lock' ':!package-lock.json' ':!yarn.lock')
ADDED=$(printf '%s\n' "$DIFF" | grep -n '^+' || true)
B64=$(printf '%s\n' "$ADDED" | grep -iE 'base64\.(b64decode|decodebytes|urlsafe_b64decode)' | grep -iE 'exec\(|eval\(' | head -10 || true)
PROC=$(printf '%s\n' "$ADDED" | grep -E 'subprocess\.(Popen|call|run)\s*\(' | grep -iE 'base64|\\x[0-9a-f]{2}|chr\(' | head -10 || true)
if [ -n "$B64$PROC" ]; then
  [ -z "$B64" ] || printf '::error::base64 decode passed to exec/eval:\n%s\n' "$B64"
  [ -z "$PROC" ] || printf '::error::subprocess with an encoded command:\n%s\n' "$PROC"
  exit 1
fi
echo "No critical supply chain patterns in HEAD^1..HEAD"
