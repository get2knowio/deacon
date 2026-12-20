#!/usr/bin/env bash
# Produce DIR/SHA256SUMS.sigstore.json, a keyless Sigstore bundle for
# DIR/SHA256SUMS, signed with the workflow's GitHub OIDC identity.
#
# A Sigstore signature is never byte-identical twice (new certificate, new
# transparency-log entry), and upload-immutable.sh refuses to replace a
# PUBLISHED asset whose bytes differ. So a workflow_dispatch rebuild whose
# SHA256SUMS is byte-identical to the one already on the release reuses the
# bundle already there, after verifying it against the local SHA256SUMS, and
# its upload is then a no-op. Anything else is signed afresh. Either way the
# result is verified before this script succeeds.
#
# Usage: sign-checksums.sh <version> <dir>
# Requires: cosign, gh (with GH_TOKEN), an OIDC token (id-token: write).
set -euo pipefail

VERSION="${1:?version}"
DIR="${2:?dir}"
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=inventory.sh
source "$SCRIPT_DIR/inventory.sh"

[[ -s "$DIR/SHA256SUMS" ]] || {
  echo "ERROR: missing SHA256SUMS in $DIR" >&2
  exit 1
}

repo_args=()
if [[ -n "${GITHUB_REPOSITORY:-}" ]]; then
  repo_args=(--repo "$GITHUB_REPOSITORY")
fi

existing=$(mktemp -d)
trap 'rm -rf "$existing"' EXIT

reused=false
if gh release download "$VERSION" "${repo_args[@]}" --dir "$existing" \
  --pattern SHA256SUMS --pattern "$CHECKSUMS_BUNDLE" >/dev/null 2>&1 &&
  [[ -s "$existing/$CHECKSUMS_BUNDLE" ]] &&
  cmp -s "$existing/SHA256SUMS" "$DIR/SHA256SUMS"; then
  cp "$existing/$CHECKSUMS_BUNDLE" "$DIR/$CHECKSUMS_BUNDLE"
  if bash "$SCRIPT_DIR/verify-checksums-signature.sh" "$VERSION" "$DIR" >/dev/null; then
    echo "SHA256SUMS unchanged on ${VERSION}; reusing its verified ${CHECKSUMS_BUNDLE}"
    reused=true
  else
    echo "existing ${CHECKSUMS_BUNDLE} on ${VERSION} does not verify; signing afresh" >&2
    rm -f "$DIR/$CHECKSUMS_BUNDLE"
  fi
fi

if [[ "$reused" != "true" ]]; then
  cosign sign-blob --yes --bundle "$DIR/$CHECKSUMS_BUNDLE" "$DIR/SHA256SUMS"
fi

bash "$SCRIPT_DIR/verify-checksums-signature.sh" "$VERSION" "$DIR"
