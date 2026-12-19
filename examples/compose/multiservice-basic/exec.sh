#!/usr/bin/env bash
# Covers the README scenarios: up (app + redis), exec, service connectivity,
# read-configuration, down --remove --volumes.
# shutdownAction is stopCompose, so plain `down` only stops containers; the EXIT
# trap always runs `down --remove --volumes` and then sweeps by Compose project label.
# Containers and volumes are found by `com.docker.compose.project=<project>` (the
# project name comes from the `up` result), never by name pattern, so nothing outside
# this example's own project is touched. Sidecars such as redis carry no
# `devcontainer.local_folder` label, which is why the label filter is not used.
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

PROJECT=""

project_containers() {
	[ -n "$PROJECT" ] || return 0
	docker ps -a --filter "label=com.docker.compose.project=${PROJECT}" --format '{{.ID}}'
}

project_volumes() {
	[ -n "$PROJECT" ] || return 0
	docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT}"
}

cleanup() {
	"$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove --volumes >/dev/null 2>&1 || true
	project_containers | xargs -r docker rm -f >/dev/null 2>&1 || true
	project_volumes | xargs -r docker volume rm >/dev/null 2>&1 || true
	docker ps -a --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" --format '{{.ID}}' \
		| xargs -r docker rm -f >/dev/null 2>&1 || true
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

echo "== read-configuration ==" >&2
run "$DEACON_BIN" read-configuration --workspace-folder "$SCRIPT_DIR" >/dev/null
echo "  ok" >&2

echo "== up (app + redis) ==" >&2
result="$(run "$DEACON_BIN" up \
	--workspace-folder "$SCRIPT_DIR" \
	--remove-existing-container \
	--mount-workspace-git-root false)"
PROJECT="$(printf '%s' "$result" | python3 -c 'import json,sys; print(json.loads(sys.stdin.read()).get("composeProjectName",""))')"
[ -n "$PROJECT" ] || { echo "FAIL: up result has no composeProjectName" >&2; exit 1; }
count="$(project_containers | wc -l | tr -d ' ')"
[ "$count" -ge 2 ] || { echo "FAIL: expected app + redis in project $PROJECT, found $count" >&2; exit 1; }
echo "  ok: $count container(s) in project $PROJECT" >&2

echo "== exec (primary service) ==" >&2
out="$(run "$DEACON_BIN" exec --workspace-folder "$SCRIPT_DIR" sh -lc 'echo ok')"
[ "$out" = "ok" ] || { echo "FAIL: exec printed '$out'" >&2; exit 1; }
echo "  ok" >&2

echo "== service connectivity (ping redis) ==" >&2
run "$DEACON_BIN" exec --workspace-folder "$SCRIPT_DIR" sh -c 'ping -c 1 redis' >/dev/null
out="$(run "$DEACON_BIN" exec --workspace-folder "$SCRIPT_DIR" sh -c 'echo "Redis available at $REDIS_HOST:$REDIS_PORT"')"
[ "$out" = "Redis available at redis:6379" ] || { echo "FAIL: env check printed '$out'" >&2; exit 1; }
echo "  ok" >&2

echo "== down --remove --volumes (stopCompose would only stop) ==" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove --volumes >/dev/null
left="$(project_containers | wc -l | tr -d ' ')"
[ "$left" -eq 0 ] || { echo "FAIL: $left containers (incl. redis) remain in project $PROJECT" >&2; exit 1; }
vleft="$(project_volumes | wc -l | tr -d ' ')"
[ "$vleft" -eq 0 ] || { echo "FAIL: $vleft volumes remain in project $PROJECT" >&2; exit 1; }
echo "  ok: containers and volumes removed" >&2

echo "All scenarios run." >&2
