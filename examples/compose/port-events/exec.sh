#!/usr/bin/env bash
# `--ports-events` streams until the process is interrupted, so this canary does
# not hold that flag open. It brings the compose project up and removes it.
# shutdownAction is stopCompose; cleanup uses `down --remove`.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

run() {
	echo "+ $*" >&2
	"$@"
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

echo "== read-configuration (no daemon) ==" >&2
cfg="$(run "$DEACON_BIN" read-configuration \
	--workspace-folder "$SCRIPT_DIR" \
	--config "$SCRIPT_DIR/devcontainer.json")"
printf '%s\n' "$cfg" | grep -q '8080' \
	|| { echo "FAIL: forward port 8080 missing from read-configuration" >&2; exit 1; }
echo "  ok: port 8080 in configuration" >&2

if ! docker info >/dev/null 2>&1; then
	clean_workspace_artifacts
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
trap 'cleanup; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"

echo "== up (compose web service) ==" >&2
run "$DEACON_BIN" up \
	--workspace-folder "$SCRIPT_DIR" \
	--config "$SCRIPT_DIR/devcontainer.json" \
	--remove-existing-container \
	--mount-workspace-git-root false >/dev/null
[ -n "$(container_ids)" ] || { echo "FAIL: no container after up" >&2; exit 1; }
echo "  ok: container created" >&2

echo "== down --remove ==" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --config "$SCRIPT_DIR/devcontainer.json" --remove >/dev/null
[ -z "$(container_ids)" ] || { echo "FAIL: containers remain" >&2; exit 1; }
echo "  ok: removed" >&2

echo "All scenarios run." >&2
