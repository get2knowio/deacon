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

# README sections: "Default Output" vs "Include Base Configuration" vs "Include Merged Configuration" vs "Include Both".
run() {
	echo "+ $*" >&2
	"$@"
}

extract_container_id() {
	printf '%s' "$1" | "$PYTHON_BIN" -c 'import json, sys; data = json.load(sys.stdin); print(data.get("containerId", ""))'
}

cleanup_container() {
	if [ -n "$1" ]; then
		docker rm -f "$1" >/dev/null 2>&1 || true
	fi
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
# On any exit, remove every container labelled with this folder and the
# helper-named images (`deacon-build:*`, `deacon-devcontainer-features:*`)
# they ran, so a scenario that fails part-way leaves nothing behind.
sweep_folder() {
	local cid image images=""
	for cid in $(docker ps -aq --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" 2>/dev/null); do
		image="$(docker inspect -f '{{.Config.Image}}' "$cid" 2>/dev/null || true)"
		case "$image" in
		deacon-build:* | deacon-devcontainer-features:*) images="$images $image" ;;
		esac
		docker rm -f "$cid" >/dev/null 2>&1 || true
	done
	for image in $images; do
		docker rmi "$image" >/dev/null 2>&1 || true
	done
}
trap 'sweep_folder; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"

echo "== Default Output (no configuration flags) ==" >&2
out_default="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container "$@")"
cleanup_container "$(extract_container_id "$out_default")"

echo "== Include Base Configuration ==" >&2
out_base="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container \
	--include-configuration \
	"$@")"
cleanup_container "$(extract_container_id "$out_base")"

echo "== Include Merged Configuration ==" >&2
out_merged="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container \
	--include-merged-configuration \
	"$@")"
cleanup_container "$(extract_container_id "$out_merged")"

echo "== Include Both Configurations ==" >&2
out_both="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container \
	--include-configuration \
	--include-merged-configuration \
	"$@")"
cleanup_container "$(extract_container_id "$out_both")"
