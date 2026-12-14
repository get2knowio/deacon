#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEACON_BIN="${DEACON_BIN:-deacon}"
IMAGE_TAG="${IMAGE_TAG:-myorg/compose-feature:latest}"

run() {
	echo "+ $*" >&2
	"$@"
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
	remove_image_and_helper_tags "$IMAGE_TAG"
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

echo "== Compose service build with feature (README: Usage) ==" >&2
run "$DEACON_BIN" build --workspace-folder "$SCRIPT_DIR" --image-name "$IMAGE_TAG" --output-format json "$@"

echo "== Verify feature artifact in the named image (README: Verify) ==" >&2
# The --image-name must resolve to the feature-extended image, so /hello.txt
# (written by the local feature's install.sh) must be present.
run docker run --rm "$IMAGE_TAG" cat /hello.txt
