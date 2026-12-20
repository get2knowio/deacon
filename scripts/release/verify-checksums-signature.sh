#!/usr/bin/env bash
# Verify the keyless Sigstore bundle for SHA256SUMS (fail closed).
#
# The certificate identity is pinned to this repository's release workflow AT
# the ref that may legitimately run it for VERSION: the tag itself (a tag push)
# or the default branch (a workflow_dispatch rebuild, which runs the workflow
# file from the branch it was dispatched on). A signature made by any other
# workflow, any other branch, or another repository does not verify.
#
# Usage: verify-checksums-signature.sh <version> <asset-dir>
# Env:   GITHUB_REPOSITORY (required), RELEASE_TOOLS_REF (default branch,
#        defaults to main).
# Requires: cosign (v3; reads the protobuf bundle cosign sign-blob --bundle writes)
set -euo pipefail

VERSION="${1:?version}"
DIR="${2:?asset-dir}"
REPO="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
DEFAULT_BRANCH="${RELEASE_TOOLS_REF:-main}"
SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=inventory.sh
source "$SCRIPT_DIR/inventory.sh"

OIDC_ISSUER="https://token.actions.githubusercontent.com"

fail() {
  echo "ERROR: $*" >&2
  exit 1
}

# Escape a literal for use inside an RE2 regular expression.
re_escape() {
  printf '%s' "$1" | sed -e 's/[][\\.^$*+?(){}|]/\\&/g'
}

identity_regexp() {
  printf '^https://github\\.com/%s/\\.github/workflows/release\\.yml@refs/(tags/%s|heads/%s)$' \
    "$(re_escape "$REPO")" "$(re_escape "$VERSION")" "$(re_escape "$DEFAULT_BRANCH")"
}

[[ -s "$DIR/SHA256SUMS" ]] || fail "missing SHA256SUMS in $DIR"
[[ -s "$DIR/$CHECKSUMS_BUNDLE" ]] || fail "missing $CHECKSUMS_BUNDLE in $DIR"
command -v cosign >/dev/null 2>&1 || fail "cosign is required to verify $CHECKSUMS_BUNDLE"

identity=$(identity_regexp)
if ! cosign verify-blob \
  --bundle "$DIR/$CHECKSUMS_BUNDLE" \
  --certificate-identity-regexp "$identity" \
  --certificate-oidc-issuer "$OIDC_ISSUER" \
  "$DIR/SHA256SUMS"; then
  fail "Sigstore signature on SHA256SUMS did not verify (identity ${identity})"
fi
echo "signature ok: ${VERSION} SHA256SUMS (identity ${identity})"
