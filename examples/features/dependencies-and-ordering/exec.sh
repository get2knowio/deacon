#!/usr/bin/env bash
# Consumer canary. `deacon features plan` is feature-authoring and is not shipped.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

run() {
	echo "+ $*" >&2
	"$@"
}

cd "$SCRIPT_DIR"

echo "== read-configuration sees the three local features ==" >&2
out="$(run "$DEACON_BIN" read-configuration \
	--workspace-folder "$SCRIPT_DIR" \
	--config "$SCRIPT_DIR/devcontainer.json")"
for id in feature-a feature-b feature-c; do
	printf '%s\n' "$out" | grep -q "$id" || { echo "FAIL: $id missing from read-configuration" >&2; exit 1; }
	echo "  ok: $id" >&2
done

echo "All scenarios run." >&2
