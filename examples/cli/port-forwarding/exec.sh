#!/usr/bin/env bash
# Needs a Docker daemon. Root devcontainer.json is passed via --config.
# Image tag is pinned in devcontainer.json (nginx:1.27-alpine).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

run() {
	echo "+ $*" >&2
	"$@"
}

if ! docker info >/dev/null 2>&1; then
	echo "NOT-RUN: docker daemon is not available" >&2
	exit 2
fi

container_ids() {
	docker ps -a --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" --format '{{.ID}}'
}

cleanup() {
	"$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --config "$SCRIPT_DIR/devcontainer.json" --remove >/dev/null 2>&1 || true
	container_ids | xargs -r docker rm -f >/dev/null 2>&1 || true
}
clean_workspace_artifacts() {
	rm -rf \
		"${SCRIPT_DIR}/.devcontainer-state" \
		"${SCRIPT_DIR}/.devcontainer/build-cache" \
		"${SCRIPT_DIR}/.deacon" \
		"${SCRIPT_DIR}/.deacon-temp-build"
	rm -f \
		"${SCRIPT_DIR}/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/devcontainer-lock.json" \
		"${SCRIPT_DIR}/.devcontainer/.devcontainer-lock.json"
}
trap 'cleanup; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"

up() {
	run "$DEACON_BIN" up \
		--workspace-folder "$SCRIPT_DIR" \
		--config "$SCRIPT_DIR/devcontainer.json" \
		--remove-existing-container \
		--mount-workspace-git-root false \
		"$@" >/dev/null
}

echo "== Scenario: --forward-port host:container ==" >&2
up --forward-port 8080:80
[ -n "$(container_ids)" ] || { echo "FAIL: no container after up" >&2; exit 1; }
echo "  ok: container created" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --config "$SCRIPT_DIR/devcontainer.json" --remove >/dev/null

echo "== Scenario: repeated --forward-port ==" >&2
up --forward-port 8080 --forward-port 3000
[ -n "$(container_ids)" ] || { echo "FAIL: no container after second up" >&2; exit 1; }
echo "  ok: container created" >&2

echo "All scenarios run." >&2
