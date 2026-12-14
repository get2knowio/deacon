#!/usr/bin/env bash
# Hermetic canary: the README's scenario is the minimal template manifest.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PYTHON_BIN="${PYTHON_BIN:-python3}"
if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
	if command -v python >/dev/null 2>&1; then PYTHON_BIN=python; fi
fi

cd "$SCRIPT_DIR"

echo "== Scenario: manifest has id, name, and description ==" >&2
"$PYTHON_BIN" - "$SCRIPT_DIR/devcontainer-template.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    meta = json.load(f)
for key in ("id", "name", "description"):
    value = meta.get(key)
    if not isinstance(value, str) or not value.strip():
        raise SystemExit(f"FAIL: {key} must be a non-empty string")
print(f"  ok: id={meta['id']}")
PY

echo "All scenarios run." >&2
