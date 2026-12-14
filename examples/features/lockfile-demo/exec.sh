#!/usr/bin/env bash
# Hermetic canary for the committed lockfile shape. Does not call the registry.
# `deacon upgrade` resolves features from the network and is not part of this script.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
PYTHON_BIN="${PYTHON_BIN:-python3}"
if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
	if command -v python >/dev/null 2>&1; then PYTHON_BIN=python; fi
fi

run() {
	echo "+ $*" >&2
	"$@"
}

cd "$SCRIPT_DIR"

echo "== Scenario 1: lockfile entries have version, resolved, and integrity ==" >&2
"$PYTHON_BIN" - "$SCRIPT_DIR/devcontainer-lock.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    doc = json.load(f)
features = doc.get("features")
assert isinstance(features, dict) and features, "features must be a non-empty object"
for ref, entry in features.items():
    for key in ("version", "resolved", "integrity"):
        value = entry.get(key)
        if not isinstance(value, str) or not value:
            raise SystemExit(f"FAIL: {ref} missing {key}")
print(f"  ok: {len(features)} locked features")
PY

echo "== Scenario 2: read-configuration accepts the config ==" >&2
run "$DEACON_BIN" read-configuration \
	--workspace-folder "$SCRIPT_DIR" \
	--config "$SCRIPT_DIR/devcontainer.json" >/dev/null
echo "  ok: read-configuration" >&2

echo "All scenarios run." >&2
