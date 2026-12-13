#!/usr/bin/env bash
# Undraft a release that has already passed validate-release.
#
# Stable tags use make_latest=legacy so GitHub picks Latest from semver and
# does not let a workflow_dispatch rebuild of an older tag steal Latest.
# Prerelease tags (version contains '-') stay prerelease and make_latest=false,
# so they never become Latest.
#
# make_latest is a string enum (true|false|legacy), measured against the
# GitHub Releases API and gh 2.105.0. gh release edit --draft=false alone
# defaults a newly published release toward Latest; this script does not use
# that default.
#
# Usage: promote-release.sh <version>
set -euo pipefail

VERSION="${1:?version}"
repo="${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"

id=$(gh release view "$VERSION" --repo "$repo" --json databaseId --jq .databaseId)
if [[ -z "$id" || "$id" == "null" ]]; then
  echo "ERROR: release ${VERSION} has no database id" >&2
  exit 1
fi

case "$VERSION" in
  *-*)
    payload='{"draft":false,"prerelease":true,"make_latest":"false"}'
    ;;
  *)
    payload='{"draft":false,"prerelease":false,"make_latest":"legacy"}'
    ;;
esac

printf '%s' "$payload" | gh api --method PATCH "repos/${repo}/releases/${id}" --input - >/dev/null

draft=$(gh release view "$VERSION" --repo "$repo" --json isDraft --jq .isDraft)
pre=$(gh release view "$VERSION" --repo "$repo" --json isPrerelease --jq .isPrerelease)

if [[ "$draft" != "false" ]]; then
  echo "ERROR: ${VERSION} is still draft after promotion" >&2
  exit 1
fi

case "$VERSION" in
  *-*)
    if [[ "$pre" != "true" ]]; then
      echo "ERROR: prerelease ${VERSION} lost its prerelease flag" >&2
      exit 1
    fi
    ;;
  *)
    if [[ "$pre" != "false" ]]; then
      echo "ERROR: stable release ${VERSION} was marked prerelease" >&2
      exit 1
    fi
    ;;
esac

echo "promoted ${VERSION} (draft=false prerelease=${pre})"
