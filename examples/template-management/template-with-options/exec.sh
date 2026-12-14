#!/usr/bin/env bash
# Hermetic canary: option metadata plus a local `templates apply` into a temp dir.
# nounset is off on purpose: this directory is a template, and dollar-brace
# syntax in this file is reported as an unknown template variable on apply.
set -eo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
if [ -z "$DEACON_BIN" ]; then
	DEACON_BIN=deacon
fi
if [ -z "$PYTHON_BIN" ]; then
	PYTHON_BIN=python3
fi
if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
	if command -v python >/dev/null 2>&1; then PYTHON_BIN=python; fi
fi

run() {
	echo "+ $*" >&2
	"$@"
}

DEST="$(mktemp -d)"
cleanup() { rm -rf "$DEST"; }
trap cleanup EXIT

cd "$SCRIPT_DIR"

echo "== Scenario 1: options cover boolean, string, and enum ==" >&2
"$PYTHON_BIN" - "$SCRIPT_DIR/devcontainer-template.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    meta = json.load(f)
options = meta.get("options")
assert isinstance(options, dict) and options, "options must be a non-empty object"
types = {name: spec.get("type") for name, spec in options.items()}
assert "boolean" in types.values(), types
assert "string" in types.values(), types
assert any(isinstance(spec, dict) and "enum" in spec for spec in options.values()), options
print(f"  ok: {len(options)} options")
PY

echo "== Scenario 2: apply copies the template files ==" >&2
run "$DEACON_BIN" templates apply "$SCRIPT_DIR" --output "$DEST" \
	--omit-paths '["exec.sh"]' --option customName=canary-name >/dev/null
for path in Dockerfile README.md src/main.py config/app.conf; do
	[ -f "$DEST/$path" ] || { echo "FAIL: $path was not applied" >&2; exit 1; }
	echo "  ok: $path" >&2
done
if [ -e "$DEST/exec.sh" ]; then
	echo "FAIL: canary exec.sh was copied into the applied template" >&2
	exit 1
fi
echo "  ok: exec.sh omitted" >&2

echo "All scenarios run." >&2
