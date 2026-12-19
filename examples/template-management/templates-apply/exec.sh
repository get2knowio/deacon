#!/usr/bin/env bash
# Covers the README's apply examples for `template-with-options`, plus the
# `minimal-template` manifest and apply. Hermetic: output goes to temp dirs.
# The template directories carry no exec.sh of their own (apply would copy it into
# users' projects), so this canary is the one that covers them.
# Log lines in the README are illustrative; this script asserts files and exit status.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
PYTHON_BIN="${PYTHON_BIN:-python3}"
if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
	if command -v python >/dev/null 2>&1; then PYTHON_BIN=python; fi
fi
TEMPLATE="$SCRIPT_DIR/../template-with-options"
MINIMAL="$SCRIPT_DIR/../minimal-template"

run() {
	echo "+ $*" >&2
	"$@"
}

fail() {
	echo "FAIL: $*" >&2
	exit 1
}

WORK="$(mktemp -d)"
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

cd "$SCRIPT_DIR"
ONE="$WORK/project-1"
TWO="$WORK/project-2"
THREE="$WORK/project-3"
BAD="$WORK/project-bad"
MIN="$WORK/project-minimal"
mkdir -p "$ONE" "$TWO" "$THREE" "$BAD" "$MIN"

echo "== Manifests: options cover boolean, string and enum; minimal has id/name/description ==" >&2
"$PYTHON_BIN" - "$TEMPLATE/devcontainer-template.json" "$MINIMAL/devcontainer-template.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    options = json.load(f).get("options")
assert isinstance(options, dict) and options, "options must be a non-empty object"
types = {spec.get("type") for spec in options.values()}
assert {"boolean", "string"} <= types, types
assert any("enum" in spec for spec in options.values()), options
with open(sys.argv[2]) as f:
    meta = json.load(f)
for key in ("id", "name", "description"):
    value = meta.get(key)
    assert isinstance(value, str) and value.strip(), f"{key} must be a non-empty string"
PY
echo "  ok" >&2

echo "== Example 1: apply with defaults ==" >&2
run "$DEACON_BIN" templates apply "$TEMPLATE" --output "$ONE" >/dev/null
for path in Dockerfile README.md src/main.py config/app.conf; do
	[ -f "$ONE/$path" ] || fail "$path missing after apply"
done
grep -q '^name=my-project$' "$ONE/config/app.conf" || fail "default customName not substituted"
grep -q '^debug=false$' "$ONE/config/app.conf" || fail "default debugMode not substituted"
grep -q 'templateOption' "$ONE/config/app.conf" && fail "placeholder left in config/app.conf"
[ ! -e "$ONE/devcontainer-template.json" ] || fail "manifest was copied into the project"
echo "  ok: four files, defaults substituted" >&2

echo "== Example 2: apply with options ==" >&2
run "$DEACON_BIN" templates apply "$TEMPLATE" \
	--output "$TWO" \
	--option customName=my-awesome-app \
	--option debugMode=true \
	--option version=stable \
	--option enableFeature=false >/dev/null
grep -q '^name=my-awesome-app$' "$TWO/config/app.conf" || fail "customName option not substituted"
grep -q '^debug=true$' "$TWO/config/app.conf" || fail "debugMode option not substituted"
echo "  ok: options substituted" >&2

echo "== Example 3: second apply without --force leaves a modified file alone ==" >&2
echo "# local edit" >> "$ONE/config/app.conf"
before="$(cksum < "$ONE/config/app.conf")"
run "$DEACON_BIN" templates apply "$TEMPLATE" --output "$ONE" --option customName=should-not-land >/dev/null
[ "$(cksum < "$ONE/config/app.conf")" = "$before" ] || fail "existing file was overwritten without --force"
grep -q 'should-not-land' "$ONE/config/app.conf" && fail "new option leaked into an existing file"
echo "  ok: existing file untouched" >&2

echo "== Example 4: --force overwrites ==" >&2
run "$DEACON_BIN" templates apply "$TEMPLATE" \
	--output "$ONE" \
	--option customName=updated-project \
	--force >/dev/null
grep -q '^name=updated-project$' "$ONE/config/app.conf" || fail "--force did not substitute updated-project"
grep -q '# local edit' "$ONE/config/app.conf" && fail "--force left the local edit in place"
echo "  ok: force apply replaced the file" >&2

echo "== Example 5: --dry-run writes no files ==" >&2
# `templates apply` rejects an output path that does not exist, including
# with --dry-run, so the directory exists and must stay empty.
run "$DEACON_BIN" templates apply "$TEMPLATE" \
	--output "$THREE" \
	--option customName=preview-only \
	--dry-run >/dev/null
if find "$THREE" -type f | grep -q .; then
	fail "dry-run wrote files into $THREE"
fi
echo "  ok: dry-run wrote nothing" >&2

echo "== Example 6: invalid options are rejected ==" >&2
if run "$DEACON_BIN" templates apply "$TEMPLATE" --output "$BAD" --option version=invalid-version >/dev/null 2>&1; then
	fail "invalid enum value was accepted"
fi
if run "$DEACON_BIN" templates apply "$TEMPLATE" --output "$BAD" --option debugMode=maybe >/dev/null 2>&1; then
	fail "invalid boolean value was accepted"
fi
find "$BAD" -type f | grep -q . && fail "a rejected apply still wrote files"
echo "  ok: both rejected, nothing written" >&2

echo "== minimal-template: apply copies its files, not the manifest ==" >&2
run "$DEACON_BIN" templates apply "$MINIMAL" --output "$MIN" >/dev/null
[ -f "$MIN/README.md" ] || fail "minimal-template README.md missing after apply"
[ ! -e "$MIN/devcontainer-template.json" ] || fail "manifest was copied into the project"
echo "  ok" >&2

echo "All scenarios run." >&2
