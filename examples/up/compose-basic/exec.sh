#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

# README: "Basic Compose Up" — start app + db services and run postCreateCommand.
run() {
	echo "+ $*" >&2
	"$@"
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
PROJECT=""
# deacon names the Compose project itself (`composeProjectName` in the `up`
# result), so a bare `docker compose down` here would target a different
# project. Tear down the one `up` reported.
teardown() {
	if [ -n "$PROJECT" ]; then
		docker compose -p "$PROJECT" down -v --remove-orphans >/dev/null 2>&1 || true
	fi
}
trap 'teardown; clean_workspace_artifacts' EXIT

cd "$SCRIPT_DIR"
# Run against docker-compose.yml targeting service=app as described in the README.
echo "== Compose Basic: app + db services (README: Basic Compose Up) ==" >&2
out="$(run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container "$@")"
printf '%s\n' "$out"
PROJECT="$(printf '%s' "$out" | python3 -c 'import json,sys; d=json.load(sys.stdin); assert d["outcome"]=="success", d; print(d["composeProjectName"])')"
running="$(docker compose -p "$PROJECT" ps --services --status running | sort | tr '\n' ' ' | sed 's/ $//')"
if [ "$running" != "app db" ]; then
	echo "FAIL: running services '$running', want 'app db'" >&2
	exit 1
fi
echo "  ok: app and db running in project $PROJECT" >&2
teardown
left="$(docker ps -aq --filter "label=com.docker.compose.project=${PROJECT}")$(docker volume ls -q --filter "label=com.docker.compose.project=${PROJECT}")$(docker network ls -q --filter "label=com.docker.compose.project=${PROJECT}")"
if [ -n "$left" ]; then
	echo "FAIL: resources of compose project $PROJECT remain after teardown" >&2
	exit 1
fi
echo "  ok: project torn down, nothing left" >&2
