#!/usr/bin/env bash
# Verify GitHub artifact attestations for every release archive and SHA256SUMS.
#
# Two predicate types, each fail closed:
#   - SLSA build provenance (gh's default --predicate-type) for every archive
#     and SHA256SUMS;
#   - an SPDX SBOM attestation (SBOM_PREDICATE_TYPE, from inventory.sh) for
#     every archive, made by the sbom-attestation job from the archive's
#     published sbom-<version>-<target>.spdx.json. The attested predicate must
#     equal that published file (compared as parsed JSON): an attestation
#     existing for the archive digest is not enough, because a re-staged or
#     replaced SBOM would still pass against an earlier attestation.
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
  shift
  local attempt label="${*:-provenance}"
  [[ -f "$f" ]] || {
    echo "ERROR: missing attestation subject: $f" >&2
    return 1
  }
  for attempt in 1 2 3 4 5 6; do
    if gh attestation verify "$f" --repo "$REPO" --signer-workflow "$SIGNER" "$@"; then
      return 0
    fi
    echo "attestation verify (${label}) failed for $(basename "$f") attempt ${attempt}/6" >&2
    if [[ "$attempt" -lt 6 ]]; then
      sleep "${ATTESTATION_RETRY_DELAY:-10}"
    fi
  done
  echo "ERROR: attestation verification (${label}) failed for $f" >&2
  return 1
}

# verify_sbom <archive> <sbom>: an SBOM attestation for <archive>, signed by
# the release workflow, whose predicate is exactly the published <sbom>.
verify_sbom() {
  local archive="$1" sbom="$2" attempt out
  [[ -f "$archive" ]] || {
    echo "ERROR: missing attestation subject: $archive" >&2
    return 1
  }
  [[ -f "$sbom" ]] || {
    echo "ERROR: missing published SBOM for $(basename "$archive"): $sbom" >&2
    return 1
  }
  jq -e . "$sbom" >/dev/null || {
    echo "ERROR: published SBOM is not valid JSON: $sbom" >&2
    return 1
  }
  for attempt in 1 2 3 4 5 6; do
    if out=$(gh attestation verify "$archive" --repo "$REPO" --signer-workflow "$SIGNER" \
      --predicate-type "$SBOM_PREDICATE_TYPE" --format json); then
      if printf '%s' "$out" | jq -e --slurpfile shipped "$sbom" \
        'any(.[]; .verificationResult.statement.predicate == $shipped[0])' >/dev/null; then
        return 0
      fi
      echo "SBOM attestation for $(basename "$archive") does not attest the published $(basename "$sbom") (attempt ${attempt}/6)" >&2
    else
      echo "attestation verify (SBOM) failed for $(basename "$archive") attempt ${attempt}/6" >&2
    fi
    if [[ "$attempt" -lt 6 ]]; then
      sleep "${ATTESTATION_RETRY_DELAY:-10}"
    fi
  done
  echo "ERROR: no SBOM attestation for $archive attests the published $sbom" >&2
  return 1
}

while read -r target ext; do
  [[ -z "${target:-}" ]] && continue
  archive="${DIR}/deacon-${VERSION}-${target}.${ext}"
  verify_file "$archive" || exit 1
  verify_sbom "$archive" "${DIR}/sbom-${VERSION}-${target}.spdx.json" || exit 1
done < <(release_matrix_rows)
verify_file "${DIR}/SHA256SUMS" || exit 1
echo "attestations ok: ${VERSION} (provenance + SBOM matching the published files, signer ${SIGNER})"
