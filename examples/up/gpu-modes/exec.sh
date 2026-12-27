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
# A scenario that fails part-way leaves its container behind, and each
# scenario's own `docker rm` only covers the container ID that `up` printed.
# Sweep everything labelled with this folder on exit.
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
# Match the GPU messages themselves: the log also carries the echoed command
# (`--gpu-mode detect`) and the postCreateCommand's "GPU mode demonstration".
if grep -Eqi "gpu support|gpu was required|--gpus" "$stderr_log"; then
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

# README: "Always Request a GPU (Mode: all)" — `all` only says a GPU is there.
# This configuration does not ask for one, so the container is created without a
# GPU on any host, as in the reference CLI.
echo "== GPU Mode: all — configuration does not ask, so no GPU requested ==" >&2
output_all="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --gpu-mode all --remove-existing-container "$@")"
container_id_all="$(extract_container_id "$output_all")"
echo "Container (all): ${container_id_all}" >&2
device_requests="$(docker inspect -f '{{json .HostConfig.DeviceRequests}}' "$container_id_all")"
if [ "$device_requests" != "null" ] && [ "$device_requests" != "[]" ]; then
	echo "  unexpected: GPU requested for a configuration that does not ask: ${device_requests}" >&2
	exit 1
fi
echo "  ok: no GPU requested (expected)" >&2

if [ -n "$container_id_all" ]; then
	docker rm -f "$container_id_all" >/dev/null 2>&1 || true
fi

echo "== GPU modes example completed successfully ==" >&2
