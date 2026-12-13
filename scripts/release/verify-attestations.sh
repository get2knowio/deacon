#!/usr/bin/env bash
# Verify GitHub artifact attestations for every release archive and SHA256SUMS.
#
# --repo alone accepts an attestation from any workflow in the repository.
# The signer is pinned to this repo's release workflow. Measured with gh
# 2.105.0 against deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz: this workflow
# path verifies, and .github/workflows/ci.yml does not.
#
# Usage: verify-attestations.sh <version> <asset-dir>
set -euo pipefail

VERSION="${1:?version}"
DIR="${2:?asset-dir}"
REPO="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
SIGNER="${REPO}/.github/workflows/release.yml"
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=inventory.sh
source "$SCRIPT_DIR/inventory.sh"

[[ -d "$DIR" ]] || {
  echo "ERROR: asset directory not found: $DIR" >&2
  exit 1
}

verify_file() {
  local f="$1"
  local attempt
  [[ -f "$f" ]] || {
    echo "ERROR: missing attestation subject: $f" >&2
    return 1
  }
  for attempt in 1 2 3 4 5 6; do
    if gh attestation verify "$f" --repo "$REPO" --signer-workflow "$SIGNER"; then
      return 0
    fi
    echo "attestation verify failed for $(basename "$f") attempt ${attempt}/6" >&2
    if [[ "$attempt" -lt 6 ]]; then
      sleep 10
    fi
  done
  echo "ERROR: attestation verification failed for $f" >&2
  return 1
}

while read -r target ext; do
  [[ -z "${target:-}" ]] && continue
  verify_file "${DIR}/deacon-${VERSION}-${target}.${ext}" || exit 1
done < <(release_matrix_rows)
verify_file "${DIR}/SHA256SUMS" || exit 1
echo "attestations ok: ${VERSION} (signer ${SIGNER})"
