#!/usr/bin/env bash
# Upload files to a GitHub release without clobbering divergent published bytes.
#
# Draft releases may replace an asset (same staging cycle).
# Published releases: identical digest is a no-op; a different digest fails
# and tells the operator to cut a patch release.
#
# Usage: upload-immutable.sh <version> <file> [file...]
# Requires: gh, and sha256sum or shasum (powershell.exe is the last resort).
set -euo pipefail

VERSION="${1:?version}"
shift

if [[ "$#" -lt 1 ]]; then
  echo "usage: upload-immutable.sh <version> <file>..." >&2
  exit 2
fi

repo_args=()
if [[ -n "${GITHUB_REPOSITORY:-}" ]]; then
  repo_args=(--repo "$GITHUB_REPOSITORY")
fi

file_sha256() {
  local f="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$f" | awk '{ print tolower($1) }'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$f" | awk '{ print tolower($1) }'
  elif command -v powershell.exe >/dev/null 2>&1; then
    # The path is an environment variable so a quote in the filename cannot
    # break out of the PowerShell command string.
    DEACON_HASH_PATH="$f" powershell.exe -NoProfile -Command '(Get-FileHash -Algorithm SHA256 -LiteralPath $env:DEACON_HASH_PATH).Hash.ToLower()'
  else
    echo "ERROR: no checksum tool available to compare release assets" >&2
    return 1
  fi
}

# Draft state is read again immediately before a replace. A value cached at
# process start stays "true" if promotion lands while this script is uploading,
# and the next file would then --clobber a published asset.
read_draft() {
  local draft
  draft=$(gh release view "$VERSION" "${repo_args[@]}" --json isDraft --jq .isDraft) || return 1
  case "$draft" in
    true | false)
      printf '%s\n' "$draft"
      ;;
    *)
      echo "ERROR: could not read draft state for ${VERSION} (got '${draft}')" >&2
      return 1
      ;;
  esac
}

read_draft >/dev/null

upload_one() {
  local file="$1"
  local name local_hash state remote draft

  [[ -f "$file" ]] || {
    echo "ERROR: file not found: $file" >&2
    return 1
  }
  name=$(basename "$file")
  local_hash=$(file_sha256 "$file")
  draft=$(read_draft) || return 1
  state=$(gh release view "$VERSION" "${repo_args[@]}" --json assets \
    --jq ".assets[] | select(.name==\"${name}\") | if (.digest == null or .digest == \"\") then \"nodigest\" else .digest end")

  if [[ -z "$state" ]]; then
    echo "uploading new asset ${name}"
    gh release upload "$VERSION" "$file" "${repo_args[@]}"
    return 0
  fi

  remote=${state#sha256:}
  remote=$(printf '%s' "$remote" | tr '[:upper:]' '[:lower:]')

  if [[ "$state" != "nodigest" && "$remote" == "$local_hash" ]]; then
    echo "asset ${name} unchanged (${local_hash}); skip"
    return 0
  fi

  if [[ "$draft" == "true" ]]; then
    echo "replacing draft asset ${name}"
    gh release upload "$VERSION" "$file" "${repo_args[@]}" --clobber
    return 0
  fi

  echo "ERROR: published asset ${name} digest differs from the local file." >&2
  echo "Remote: ${state}" >&2
  echo "Local:  sha256:${local_hash}" >&2
  echo "Refusing to overwrite a published release asset. Cut a patch release instead." >&2
  return 1
}

for file in "$@"; do
  upload_one "$file"
done
