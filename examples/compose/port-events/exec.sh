#!/usr/bin/env bash
# Covers the README: read-configuration, `up --ports-events` (a PORT_EVENT line for 8080
# on stdout, ahead of the JSON result; the command returns), the published port, and
# `down --remove --volumes`. shutdownAction is stopCompose, so a plain `down` only stops.
# Host port 8080 is fixed by docker-compose.yml; the canary exits 2 (NOT-RUN) if it is busy.
# Containers are found by `com.docker.compose.project=<project>` (project name from the
# `up` result), never by name pattern.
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
cfg="$(run "$DEACON_BIN" read-configuration --workspace-folder "$SCRIPT_DIR")"
printf '%s\n' "$cfg" | grep -q '8080' \
	|| { echo "FAIL: forward port 8080 missing from read-configuration" >&2; exit 1; }
echo "  ok: port 8080 in configuration" >&2

if ! docker info >/dev/null 2>&1; then
	clean_workspace_artifacts
	echo "NOT-RUN: docker daemon is not available" >&2
	exit 2
fi
if (exec 3<>/dev/tcp/127.0.0.1/8080) 2>/dev/null; then
	clean_workspace_artifacts
	echo "NOT-RUN: host port 8080 is already in use" >&2
	exit 2
fi

PROJECT=""
project_containers() {
	[ -n "$PROJECT" ] || return 0
	docker ps -a --filter "label=com.docker.compose.project=${PROJECT}" --format '{{.ID}}'
}

cleanup() {
	"$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove --volumes >/dev/null 2>&1 || true
	project_containers | xargs -r docker rm -f >/dev/null 2>&1 || true
	docker ps -a --filter "label=devcontainer.local_folder=${SCRIPT_DIR}" --format '{{.ID}}' \
		| xargs -r docker rm -f >/dev/null 2>&1 || true
}
trap 'cleanup; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"

echo "== up --ports-events ==" >&2
out="$(run "$DEACON_BIN" up \
	--workspace-folder "$SCRIPT_DIR" \
	--remove-existing-container \
	--mount-workspace-git-root false \
	--ports-events)"
event="$(printf '%s\n' "$out" | grep '^PORT_EVENT: ' | head -n 1 || true)"
[ -n "$event" ] || { echo "FAIL: no PORT_EVENT line on stdout" >&2; exit 1; }
printf '%s\n' "${event#PORT_EVENT: }" | python3 -c '
import json, sys
ev = json.load(sys.stdin)
assert ev["port"] == 8080, ev
assert ev["label"] == "Web Server", ev
assert ev["onAutoForward"] == "notify", ev
' || { echo "FAIL: PORT_EVENT payload wrong: $event" >&2; exit 1; }
PROJECT="$(printf '%s\n' "$out" | grep -v '^PORT_EVENT: ' | python3 -c 'import json,sys; print(json.loads(sys.stdin.read()).get("composeProjectName",""))')"
[ -n "$PROJECT" ] || { echo "FAIL: up result has no composeProjectName" >&2; exit 1; }
echo "  ok: PORT_EVENT for 8080 (project $PROJECT)" >&2

echo "== port is published ==" >&2
docker ps --filter "label=com.docker.compose.project=${PROJECT}" --format '{{.Ports}}' | grep -q '8080->8080/tcp' \
	|| { echo "FAIL: 8080 is not published on the web service" >&2; exit 1; }
echo "  ok: 8080->8080/tcp" >&2

echo "== down --remove --volumes ==" >&2
run "$DEACON_BIN" down --workspace-folder "$SCRIPT_DIR" --remove --volumes >/dev/null
left="$(project_containers | wc -l | tr -d ' ')"
[ "$left" -eq 0 ] || { echo "FAIL: $left containers remain in project $PROJECT" >&2; exit 1; }
echo "  ok: removed" >&2

echo "All scenarios run." >&2
