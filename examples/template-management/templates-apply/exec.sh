#!/usr/bin/env bash
# Covers the five apply examples in the README. Output goes to temp dirs, not /tmp/test-project-*.
# Log lines in the README are illustrative; this script asserts files and exit status.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
TEMPLATE="$SCRIPT_DIR/../template-with-options"
# exec.sh sits in the template directory and is the canary, not template content.
OMIT=(--omit-paths '["exec.sh"]')
assert_no_canary_script() {
	if [ -e "$1/exec.sh" ]; then
		echo "FAIL: canary exec.sh was copied into $1" >&2
		exit 1
	fi
}

run() {
	echo "+ $*" >&2
	"$@"
}

WORK="$(mktemp -d)"
cleanup() { rm -rf "$WORK"; }
trap cleanup EXIT

cd "$SCRIPT_DIR"
ONE="$WORK/project-1"
TWO="$WORK/project-2"
THREE="$WORK/project-3"

echo "== Example 1: apply with defaults ==" >&2
run "$DEACON_BIN" templates apply "$TEMPLATE" "${OMIT[@]}" --output "$ONE" >/dev/null
for path in Dockerfile README.md src/main.py config/app.conf; do
	[ -f "$ONE/$path" ] || { echo "FAIL: $path missing after apply" >&2; exit 1; }
done
assert_no_canary_script "$ONE"
echo "  ok: four files, exec.sh omitted" >&2

echo "== Example 2: apply with options ==" >&2
run "$DEACON_BIN" templates apply "$TEMPLATE" "${OMIT[@]}" \
	--output "$TWO" \
	--option customName=my-awesome-app \
	--option debugMode=true \
	--option version=stable \
	--option enableFeature=false >/dev/null
[ -f "$TWO/README.md" ] || { echo "FAIL: option apply produced no README" >&2; exit 1; }
assert_no_canary_script "$TWO"
echo "  ok: option apply wrote files" >&2

echo "== Example 3: second apply without --force still leaves the files ==" >&2
stamp="$(cksum "$ONE/README.md")"
run "$DEACON_BIN" templates apply "$TEMPLATE" "${OMIT[@]}" --output "$ONE" >/dev/null
[ -f "$ONE/README.md" ] || { echo "FAIL: README disappeared" >&2; exit 1; }
if [ "$(cksum "$ONE/README.md")" != "$stamp" ]; then
	echo "  note: README bytes changed on a second apply without --force" >&2
else
	echo "  ok: README unchanged" >&2
fi
assert_no_canary_script "$ONE"

echo "== Example 4: --force apply exits 0 ==" >&2
run "$DEACON_BIN" templates apply "$TEMPLATE" "${OMIT[@]}" \
	--output "$ONE" \
	--option customName=updated-project \
	--force >/dev/null
[ -f "$ONE/README.md" ] || { echo "FAIL: README missing after --force" >&2; exit 1; }
assert_no_canary_script "$ONE"
echo "  ok: force apply" >&2

echo "== Example 5: --dry-run writes no files ==" >&2
# `templates apply` rejects an output path that does not exist, including
# with --dry-run. The canary creates an empty directory and checks that
# dry-run leaves it empty.
mkdir -p "$THREE"
run "$DEACON_BIN" templates apply "$TEMPLATE" "${OMIT[@]}" \
	--output "$THREE" \
	--option customName=preview-only \
	--dry-run >/dev/null
if find "$THREE" -type f | grep -q .; then
	echo "FAIL: dry-run wrote files into $THREE" >&2
	exit 1
fi
echo "  ok: dry-run wrote nothing" >&2

echo "All scenarios run." >&2
