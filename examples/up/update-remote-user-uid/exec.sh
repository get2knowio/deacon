#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

if [ "$(uname -s)" != "Linux" ]; then
	echo "SKIP: updateRemoteUserUID is Linux-only" >&2
	exit 0
fi

run() {
	echo "+ $*" >&2
	"$@"
}

container_id() {
	docker ps -a --filter "label=devcontainer.source=deacon" --filter "label=devcontainer.name=updateRemoteUserUID: true" --format '{{.ID}}' | head -n1
}

cleanup() {
	# A scenario that changes the configuration gets its own container, so
	# remove every container labelled with this folder, not only the first,
	# plus the helper-named images (`deacon-build:*`,
	# `deacon-devcontainer-features:*`) those containers ran.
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

host_uid="$(id -u)"
host_gid="$(id -g)"

cd "$SCRIPT_DIR"

# As root the remap target is UID 0. deacon then builds the -uid image with
# NEW_UID=0, as the reference CLI does, and on this Alpine base the reference
# script's UID lookup misfires and rewrites devuser to UID 0 — so a "match" with
# the host UID would come from that script bug, not from a sync. Report NOT-RUN
# instead of a result that proves nothing.
if [ "$host_uid" = "0" ]; then
	echo "NOT-RUN: host user is root (UID 0); a sync to UID 0 cannot be told apart from the reference script's Alpine UID-0 rewrite" >&2
	exit 2
fi

echo "== Scenario 1: updateRemoteUserUID: true (sync to host UID ${host_uid}) ==" >&2
run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container "$@" >/dev/null
cid="$(container_id)"
container_uid="$(docker exec "$cid" cat /tmp/uid | tr -d '\n')"
container_gid="$(docker exec "$cid" cat /tmp/gid | tr -d '\n')"
echo "  host UID/GID: ${host_uid}/${host_gid}" >&2
echo "  container UID/GID: ${container_uid}/${container_gid}" >&2
[ "$container_uid" = "$host_uid" ] \
	|| { echo "FAIL: expected container UID=${host_uid}, got ${container_uid}" >&2; exit 1; }
echo "  ok: container UID matches host" >&2

echo "== Scenario 2: updateRemoteUserUID: false (keeps image UID 5000) ==" >&2
run "$DEACON_BIN" up --workspace-folder "$SCRIPT_DIR" --remove-existing-container \
	--merge-config ./override.disable.json "$@" >/dev/null
cid="$(container_id)"
container_uid="$(docker exec "$cid" cat /tmp/uid | tr -d '\n')"
echo "  container UID (no sync): ${container_uid}" >&2
[ "$container_uid" = "5000" ] \
	|| { echo "FAIL: expected container UID=5000, got ${container_uid}" >&2; exit 1; }
echo "  ok: UID preserved from image" >&2

echo "All scenarios passed." >&2
