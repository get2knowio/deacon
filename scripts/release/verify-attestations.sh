#!/usr/bin/env bash
# Verify GitHub artifact attestations for every release archive and SHA256SUMS:
# SLSA build provenance for all of them, and for each archive an SPDX SBOM
# attestation whose predicate must equal the SBOM file shipped beside it.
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

command -v jq >/dev/null 2>&1 || {
  echo "ERROR: jq is required to verify SBOM attestations" >&2
  exit 1
}

# The SBOM attestation's predicate type follows the document's own spdxVersion
# (actions/attest maps SPDX-2.3 to https://spdx.dev/Document/v2.3), so read it
# from the shipped file rather than hard-coding a version syft may move past.
# A matching type is not enough: the attested predicate must BE the shipped
# SBOM, or a release could carry an SBOM nobody attested.
verify_sbom() {
  local archive="$1" sbom="$2"
  local version ptype attempt out
  [[ -f "$archive" ]] || {
    echo "ERROR: missing attestation subject: $archive" >&2
    return 1
  }
  [[ -s "$sbom" ]] || {
    echo "ERROR: missing SBOM: $sbom" >&2
    return 1
  }
  version=$(jq -er '.spdxVersion | select(type == "string" and startswith("SPDX-")) | sub("^SPDX-"; "")' "$sbom") || {
    echo "ERROR: $(basename "$sbom") has no SPDX-<n> spdxVersion" >&2
    return 1
  }
  ptype="https://spdx.dev/Document/v${version}"
  for attempt in 1 2 3 4 5 6; do
    if out=$(gh attestation verify "$archive" --repo "$REPO" --signer-workflow "$SIGNER" \
      --predicate-type "$ptype" --format json); then
      if jq -e --slurpfile shipped "$sbom" \
        'any(.[]; .verificationResult.statement.predicate == $shipped[0])' \
        <<<"$out" >/dev/null; then
        return 0
      fi
      echo "ERROR: no SBOM attestation for $(basename "$archive") matches $(basename "$sbom")" >&2
      return 1
    fi
    echo "SBOM attestation verify failed for $(basename "$archive") attempt ${attempt}/6" >&2
    if [[ "$attempt" -lt 6 ]]; then
      sleep 10
    fi
  done
  echo "ERROR: SBOM attestation verification failed for $archive" >&2
  return 1
}

while read -r target ext; do
  [[ -z "${target:-}" ]] && continue
  archive="${DIR}/deacon-${VERSION}-${target}.${ext}"
  verify_file "$archive" || exit 1
  verify_sbom "$archive" "${DIR}/sbom-${VERSION}-${target}.spdx.json" || exit 1
done < <(release_matrix_rows)
verify_file "${DIR}/SHA256SUMS" || exit 1
echo "attestations ok: ${VERSION} (provenance and SBOM, signer ${SIGNER})"
