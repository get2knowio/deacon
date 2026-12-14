#!/usr/bin/env bash
# The README's runnable command is read-configuration (twice). Cache log lines in
# the README are illustrative; this canary asserts the command succeeds and names
# the local feature. It does not start a container.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

run() {
	echo "+ $*" >&2
	"$@"
}

cd "$SCRIPT_DIR"

read_config() {
	run "$DEACON_BIN" read-configuration \
		--workspace-folder "$SCRIPT_DIR" \
		--config "$SCRIPT_DIR/devcontainer.json"
}

echo "== First read-configuration ==" >&2
out="$(read_config)"
printf '%s\n' "$out" | grep -q 'cached-feature' \
	|| { echo "FAIL: cached-feature missing" >&2; exit 1; }
echo "  ok: feature id present" >&2

echo "== Second read-configuration ==" >&2
out="$(read_config)"
printf '%s\n' "$out" | grep -q 'cached-feature' \
	|| { echo "FAIL: cached-feature missing on second read" >&2; exit 1; }
echo "  ok: second read" >&2

echo "All scenarios run." >&2
