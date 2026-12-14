#!/usr/bin/env bash
# Canary for doctor/host-requirements. Doctor does not need a running daemon;
# a missing Docker daemon is reported and the command still prints diagnostics.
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

WORK="$(mktemp -d)"
BUNDLE="$WORK/doctor-bundle.zip"
cleanup() {
	rm -rf "$WORK"
}
trap cleanup EXIT

cd "$SCRIPT_DIR"

# Root-level devcontainer.json is not a discovery path. Pass it explicitly.
CONFIG=(--workspace-folder "$SCRIPT_DIR" --config "$SCRIPT_DIR/devcontainer.json")

echo "== Scenario 1: text diagnostics ==" >&2
text_out="$(run "$DEACON_BIN" doctor "${CONFIG[@]}" 2>&1)"
echo "$text_out" | sed 's/^/  | /' >&2
for heading in "Deacon Doctor Diagnostics" "CLI Version:" "Host OS:" "Container Runtime"; do
	printf '%s\n' "$text_out" | grep -qF "$heading" \
		|| { echo "FAIL: text doctor output is missing '$heading'" >&2; exit 1; }
done
echo "  ok: text report" >&2

echo "== Scenario 2: JSON document ==" >&2
json_out="$(run "$DEACON_BIN" doctor "${CONFIG[@]}" --json 2>/dev/null)"
printf '%s\n' "$json_out" | "$PYTHON_BIN" -c 'import json,sys; doc=json.load(sys.stdin); 
assert doc["cli_version"], "cli_version"
assert doc["host_os"]["name"] and doc["host_os"]["arch"], "host_os"
assert isinstance(doc["docker_info"]["installed"], bool), "docker_info.installed"
assert doc["disk_space"]["total_bytes"] > 0, "disk_space.total_bytes"
assert doc["resources"]["cpu_count"] >= 1, "resources.cpu_count"
assert doc["config_discovery"]["primary_config"].endswith("devcontainer.json"), "config_discovery.primary_config"
'
echo "  ok: JSON carries version, host, runtime, disk, resources and the discovered config" >&2

echo "== Scenario 3: support bundle is a zip ==" >&2
run "$DEACON_BIN" doctor "${CONFIG[@]}" --bundle "$BUNDLE" >/dev/null
[ -s "$BUNDLE" ] || { echo "FAIL: bundle was not written" >&2; exit 1; }
# ZIP local file header.
head -c 2 "$BUNDLE" | grep -q 'PK' || { echo "FAIL: bundle is not a zip" >&2; exit 1; }
echo "  ok: zip bundle" >&2

echo "All scenarios run." >&2
