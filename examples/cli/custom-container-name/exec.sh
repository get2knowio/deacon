#!/usr/bin/env bash
# Needs a Docker daemon. Exits 2 when Docker is absent so a missing daemon is not a pass.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
NAME="deacon-canary-custom-name"

run() {
	echo "+ $*" >&2
	"$@"
}

if ! docker info >/dev/null 2>&1; then
	echo "NOT-RUN: docker daemon is not available" >&2
	exit 2
fi

cleanup() {
	"$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove >/dev/null 2>&1 || true
	docker rm -f "$NAME" >/dev/null 2>&1 || true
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

echo "== up with --container-name ==" >&2
run "$DEACON_BIN" up \
	--workspace-folder "$SCRIPT_DIR" \
	--remove-existing-container \
	--mount-workspace-git-root false \
	--container-name "$NAME" >/dev/null
docker inspect "$NAME" >/dev/null || { echo "FAIL: container $NAME was not created" >&2; exit 1; }
echo "  ok: named container exists" >&2

echo "== down --remove ==" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove >/dev/null
if docker inspect "$NAME" >/dev/null 2>&1; then
	echo "FAIL: $NAME still present after down --remove" >&2
	exit 1
fi
echo "  ok: removed" >&2

echo "All scenarios run." >&2
