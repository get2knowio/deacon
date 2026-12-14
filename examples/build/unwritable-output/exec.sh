#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"

run_expect_fail() {
	echo "+ $*" >&2
	set +e
	"$@"
	code=$?
	set -e
	if [ $code -eq 0 ]; then
		echo "Expected failure but command succeeded" >&2
		exit 1
	fi
	echo "Received expected failure (exit $code)" >&2
}

# `deacon build` also tags its result with a helper name (`deacon-build:<hash>`,
# and for Compose `deacon_compose_<...>-<service>`). Remove those tags too, but
# only where they point at an image this script tagged, so images this script
# did not create are never touched.
remove_image_and_helper_tags() {
	local ref id
	for ref in "$@"; do
		id="$(docker image inspect -f '{{.Id}}' "$ref" 2>/dev/null)" || continue
		docker image ls --no-trunc --format '{{.Repository}}:{{.Tag}} {{.ID}}' |
			awk -v id="$id" '$2 == id && ($1 ~ /^deacon-build:/ || $1 ~ /^deacon_compose/) {print $1}' |
			xargs -r docker rmi >/dev/null 2>&1 || true
		docker rmi -f "$ref" >/dev/null 2>&1 || true
	done
}

cleanup() {
	chmod 700 "$SCRIPT_DIR/readonly" >/dev/null 2>&1 || true
	rm -rf "$SCRIPT_DIR/readonly"
	remove_image_and_helper_tags myorg/unwritable:latest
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

# `chmod 500` does not stop root from writing, so as uid 0 the destination is
# writable and there is nothing to assert. Report that instead of a false fail.
if [ "$(id -u)" -eq 0 ]; then
	echo "NOT-RUN: running as root; a mode-500 directory is still writable, so the unwritable-destination case cannot be produced" >&2
	exit 2
fi

mkdir -p readonly
chmod 500 readonly

echo "== Unwritable output destination (README: expect error) ==" >&2
run_expect_fail "$DEACON_BIN" build --workspace-folder "$SCRIPT_DIR" --image-name myorg/unwritable:latest \
	--output type=oci,dest=readonly/image.tar "$@"
