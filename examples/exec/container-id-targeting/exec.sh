#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

run() {
	echo "+ $*" >&2
	"$@"
}

container_id() {
	docker ps --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" --format "{{.ID}}" | head -n1
}

cleanup() {
	local cid
	cid="$(container_id)"
	if [ -n "$cid" ]; then
		docker rm -f "$cid" >/dev/null 2>&1 || true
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
trap 'cleanup; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"

echo "== Start dev container (README: step 1) ==" >&2
run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container --mount-workspace-git-root false "$@"

CID="$(container_id)"
if [ -z "$CID" ]; then
	echo "Container not found after up" >&2
	exit 1
fi
echo "Using container: ${CID}" >&2

echo "== Execute simple command via --container-id (README: step 3) ==" >&2
run "$DEACON_BIN" exec --container-id "$CID" echo "Hello from container"

echo "== Run test script via --container-id (README: step 4) ==" >&2
run "$DEACON_BIN" exec --container-id "$CID" bash /workspace/test-script.sh

echo "== Check environment variables (README: step 5) ==" >&2
# `--container-id` names a container, not a workspace, so deacon loads no
# devcontainer.json. It recovers the configuration from the container's own
# `devcontainer.metadata` label instead, which `up` writes (#322) — the same
# source the reference CLI reads. So the config's `remoteEnv` and `remoteUser`
# apply on this path too.
container_env="$(run "$DEACON_BIN" exec --container-id "$CID" env)"
if ! printf '%s' "$container_env" | grep -q '^PATH='; then
	echo "FAIL: expected the container's environment via --container-id" >&2
	exit 1
fi
if ! printf '%s' "$container_env" | grep -q '^CONTAINER_ENV_VAR=set-by-config$'; then
	echo "FAIL: --container-id did not recover remoteEnv from the devcontainer.metadata label" >&2
	exit 1
fi
container_user="$(run "$DEACON_BIN" exec --container-id "$CID" whoami | tr -d '[:space:]')"
if [ "$container_user" != "vscode" ]; then
	echo "FAIL: --container-id ran as '$container_user', want remoteUser 'vscode' from the metadata label" >&2
	exit 1
fi
echo "  ok: remoteEnv and remoteUser recovered from devcontainer.metadata" >&2

echo "== remoteEnv also applies when the config is named (README: step 6) ==" >&2
# Naming the workspace gives deacon the devcontainer.json itself to resolve.
workspace_env="$(run "$DEACON_BIN" exec --workspace-folder "$SCRIPT_DIR" \
	--mount-workspace-git-root false env)"
if ! printf '%s' "$workspace_env" | grep -q '^CONTAINER_ENV_VAR=set-by-config'; then
	echo "FAIL: remoteEnv not applied on the --workspace-folder path" >&2
	exit 1
fi
echo "  ok: remoteEnv applied when the workspace names the config" >&2
