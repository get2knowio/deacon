#!/usr/bin/env bash
# shutdownAction is stopCompose: plain `down` stops containers and leaves them.
# The EXIT trap always `down --remove` and deletes leftover stopped containers.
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
	"$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --config "$SCRIPT_DIR/devcontainer.json" --remove --volumes >/dev/null 2>&1 || true
	container_ids | xargs -r docker rm -f >/dev/null 2>&1 || true
	docker volume ls -q | grep -i redis-data | xargs -r docker volume rm >/dev/null 2>&1 || true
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

echo "== up (app + redis) ==" >&2
run "$DEACON_BIN" up \
	--workspace-folder "$SCRIPT_DIR" \
	--config "$SCRIPT_DIR/devcontainer.json" \
	--remove-existing-container \
	--mount-workspace-git-root false >/dev/null
count="$(container_ids | wc -l | tr -d ' ')"
[ "$count" -ge 1 ] || { echo "FAIL: no compose containers after up" >&2; exit 1; }
echo "  ok: $count container(s)" >&2

echo "== down --remove (stopCompose would only stop) ==" >&2
run "$DEACON_BIN" down \
	--workspace-folder "$SCRIPT_DIR" \
	--config "$SCRIPT_DIR/devcontainer.json" \
	--remove --volumes >/dev/null
left="$(container_ids | wc -l | tr -d ' ')"
[ "$left" -eq 0 ] || { echo "FAIL: $left containers remain after down --remove" >&2; exit 1; }
echo "  ok: removed" >&2

echo "All scenarios run." >&2
