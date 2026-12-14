#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
PYTHON_BIN="${PYTHON_BIN:-python3}"

# README mapping:
# - "Basic Up with Features" -> default run
run() {
	echo "+ $*" >&2
	"$@"
}

extract_container_id() {
	local json_out=""
	if command -v "$PYTHON_BIN" >/dev/null 2>&1; then
		# `deacon up` prints a single (pretty-printed) JSON document on stdout;
		# parse it whole and read containerId. On any parse error python exits
		# non-zero and the `|| json_out=""` below falls back to docker discovery.
		json_out="$(printf '%s' "$1" | "$PYTHON_BIN" -c 'import json, sys; print(json.load(sys.stdin).get("containerId", ""))')" || json_out=""
		if [ -n "$json_out" ]; then
			printf '%s' "$json_out"
			return 0
		fi
	fi

	local fallback=""
	fallback="$(docker ps -aq --filter "label=devcontainer.local_folder=$SCRIPT_DIR" --latest 2>/dev/null || true)"
	printf '%s' "$fallback" | head -n1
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

echo "== Basic Up with Features ==" >&2
out_basic="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container --skip-post-create "$@")"
basic_container="$(extract_container_id "$out_basic")"

echo "== With Additional Features ==" >&2
out_additional="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container --skip-post-create \
	--additional-features '{
		"ghcr.io/devcontainers/features/docker-in-docker:2": {
			"version": "latest"
		}
	}' \
	"$@")"
additional_container="$(extract_container_id "$out_additional")"

echo "== Ignore Command-Line Features ==" >&2
out_skip_map="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container --skip-post-create \
	--ignore-additional-features \
	"$@")"
skip_map_container="$(extract_container_id "$out_skip_map")"

# Cleanup containers.
for cid in "$basic_container" "$additional_container" "$skip_map_container"; do
	if [ -n "$cid" ]; then
		docker rm -f "$cid" >/dev/null 2>&1 || true
	fi
done
