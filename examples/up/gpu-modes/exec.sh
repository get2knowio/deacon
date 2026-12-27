#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
PYTHON_BIN="${PYTHON_BIN:-python3}"

if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
	if command -v python >/dev/null 2>&1; then
		PYTHON_BIN="python"
	else
		echo "python3 (or python) is required to parse JSON output" >&2
		exit 1
	fi
fi

# README: GPU Modes — demonstrates all, detect, none modes for GPU handling.
run() {
	echo "+ $*" >&2
	"$@"
}

extract_container_id() {
	printf '%s' "$1" | "$PYTHON_BIN" -c 'import json, sys; data = json.load(sys.stdin); print(data.get("containerId", ""))'
}

# Runtime artifacts `deacon up` / `deacon build` may write into this example's
# workspace. Removing only these generated paths leaves the directory exactly as
# committed (#179); the committed `.devcontainer/` config is never touched.
clean_workspace_artifacts() {
	rm -rf \
		"${SCRIPT_DIR}/.devcontainer-state" \
		"${SCRIPT_DIR}/.devcontainer/build-cache" \
		"${SCRIPT_DIR}/.deacon" \
		"${SCRIPT_DIR}/.deacon-temp-build"
	# The lockfile sits beside the config and gains a leading dot when the
	# config basename has one (`.devcontainer.json` -> `.devcontainer-lock.json`).
	rm -f \
		"${SCRIPT_DIR}/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/.devcontainer-lock.json"
}
# `--gpu-mode all` on a host without GPUs fails after the container is
# created, and each scenario's own `docker rm` only covers the container ID
# that `up` printed. Sweep everything labelled with this folder on exit.
cleanup() {
	docker ps -aq --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" 2>/dev/null |
		xargs -r docker rm -f >/dev/null 2>&1 || true
}
trap 'cleanup; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"

# README: "Explicit CPU-Only Runs (Mode: none)" — no probe, no GPU requests
echo "== GPU Mode: none — no GPU probe or requests ==" >&2
output_none="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --gpu-mode none --remove-existing-container "$@")"
container_id_none="$(extract_container_id "$output_none")"
echo "Container (none): ${container_id_none}" >&2

if [ -n "$container_id_none" ]; then
	docker rm -f "$container_id_none" >/dev/null 2>&1 || true
fi

# README: "Default Detection (Mode: detect)" — this configuration has no
# hostRequirements.gpu, so detect probes nothing and says nothing about GPUs.
echo "== GPU Mode: detect — configuration does not ask, so no probe ==" >&2
# Stderr goes to a temp log so we can grep it without polluting the JSON
# capture on stdout (per the streams contract in CLAUDE.md).
stderr_log="$(mktemp)"
output_detect="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --gpu-mode detect --remove-existing-container "$@" 2> "$stderr_log")"
container_id_detect="$(extract_container_id "$output_detect")"
echo "Container (detect): ${container_id_detect}" >&2
if grep -qi "gpu" "$stderr_log"; then
	echo "  unexpected: GPU output from a configuration that does not ask for a GPU" >&2
	cat "$stderr_log" >&2
	rm -f "$stderr_log"
	exit 1
fi
echo "  ok: no GPU output (expected)" >&2
rm -f "$stderr_log"

if [ -n "$container_id_detect" ]; then
	docker rm -f "$container_id_detect" >/dev/null 2>&1 || true
fi

# README: "Always Request a GPU (Mode: all)" — requires GPU-capable host
# Note: This may fail on non-GPU hosts with a Docker runtime error
echo "== GPU Mode: all — request GPU resources (may fail on non-GPU hosts) ==" >&2
stderr_log="$(mktemp)"
if output_all="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --gpu-mode all --remove-existing-container "$@" 2> "$stderr_log")"; then
	container_id_all="$(extract_container_id "$output_all")"
	echo "Container (all): ${container_id_all}" >&2

	if [ -n "$container_id_all" ]; then
		docker rm -f "$container_id_all" >/dev/null 2>&1 || true
	fi
else
	echo "GPU mode 'all' failed (expected on non-GPU hosts)" >&2
	# This is acceptable behavior — mode 'all' should fail if GPUs unavailable
fi
rm -f "$stderr_log"

echo "== GPU modes example completed successfully ==" >&2
