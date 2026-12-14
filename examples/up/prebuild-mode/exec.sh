#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
PYTHON_BIN="${PYTHON_BIN:-python3}"
IMAGE_TAG="prebuild-mode:prebuild"

if ! command -v "$PYTHON_BIN" >/dev/null 2>&1; then
	if command -v python >/dev/null 2>&1; then
		PYTHON_BIN="python"
	else
		echo "python3 (or python) is required to parse JSON output" >&2
		exit 1
	fi
fi

# README mapping:
# - "Step 1: Create Prebuild Image" -> --prebuild run (stops after onCreate/updateContent)
# - "Step 2: Commit Prebuild Image" -> manual docker commit (left to user)
# - "Step 3: Use Prebuild Image"    -> normal up run (optional here)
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

# Step 1: prebuild (README).
echo "Running prebuild to stop after onCreate/updateContent..." >&2
prebuild_output="$( run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container --prebuild "$@" )"
container_id="$(extract_container_id "$prebuild_output")"
echo "Prebuild container: ${container_id}" >&2

# Step 2: commit prebuild image (local only, mirrors README "Commit Prebuild Image").
if [ -n "$container_id" ]; then
	echo "Committing prebuild container to image ${IMAGE_TAG} ..." >&2
	docker commit "$container_id" "$IMAGE_TAG" >/dev/null
else
	echo "Skipping commit; no container ID produced" >&2
fi

if [ "${RUN_NORMAL_AFTER_PREBUILD:-true}" = "true" ]; then
	# Step 3: normal run to complete postCreate/postStart/postAttach (README).
	echo "Running normal up to finish lifecycle hooks..." >&2
	normal_output="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container "$@")"
	normal_container="$(extract_container_id "$normal_output")"
	if [ -n "$normal_container" ]; then
		docker rm -f "$normal_container" >/dev/null 2>&1 || true
	fi
fi

# Cleanup containers and image.
if [ -n "$container_id" ]; then
	docker rm -f "$container_id" >/dev/null 2>&1 || true
fi
docker rmi "$IMAGE_TAG" >/dev/null 2>&1 || true
