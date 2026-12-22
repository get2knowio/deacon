# Contract: Installer Verification

## Applies to

- `scripts/install.sh` (POSIX / Git Bash)
- `scripts/install.ps1` (native Windows PowerShell)

## Mandatory checks (always)

1. Detect platform; unsupported → non-zero before download.
2. Resolve version: `DEACON_VERSION` / pin, else latest stable, else `--prerelease` / `DEACON_PRERELEASE` channel.
3. Download archive + `SHA256SUMS`.
4. Select checksum line by **exact basename** match of the archive file name.
5. Require a checksum tool (`sha256sum` or `shasum -a 256`; PowerShell `Get-FileHash -Algorithm SHA256`). Missing tool → **error exit**, never skip.
6. Mismatch / missing line / malformed → **error exit**.
7. Extract only into a temp directory; reject `..` / absolute member paths.
8. Replace binary atomically; on failure restore prior binary if backup exists.
9. Noninteractive: no hang on missing TTY; `DEACON_FORCE=true` for overwrite; else fail with guidance.

## Attestation policy

Attestations are **required by default** ([#871](https://github.com/get2knowio/deacon/issues/871)): a checksum fetched from the same release proves the download is intact, not that the release workflow built it. A failed verify is never followed by an install unless the user opted out explicitly.

| Mode | When | Behavior |
|------|------|----------|
| attest-required | default (no attestation variable set), or `DEACON_REQUIRE_ATTESTATION=true` | missing `gh` or attest failure → non-zero; no install. The error names `DEACON_SKIP_ATTESTATION=true` as the opt-out. `DEACON_REQUIRE_ATTESTATION=true` wins over skip. |
| attest-skip | `DEACON_SKIP_ATTESTATION=true` and require is not `true` | do not invoke `gh`; checksum still required; warn that attestations were not verified |
| attest-best-effort | `DEACON_REQUIRE_ATTESTATION=false` and skip is not `true` | run `gh attestation verify` when `gh` is present; on a missing `gh` or a failed verify, warn and install **only if** the checksum passed |

Windows-produced `SHA256SUMS` lines may end in CR (measured on `v0.5.0`). Verifiers strip CR before the exact basename compare. A longer filename that only contains the archive name is not a match. Two lines with the same basename are an error. The digest must be 64 hex characters.

Trust root: repository `get2knowio/deacon` via GitHub Artifact Attestations. Verification passes `--signer-workflow get2knowio/deacon/.github/workflows/release.yml`. `--repo` alone accepts any workflow in the repository; that is not this trust root.

"Attestation" in the table above is two checks, made one after the other under the same mode: the SLSA build provenance (`gh attestation verify`'s default predicate type) and the SPDX SBOM attestation (`--predicate-type https://spdx.dev/Document/v2.3`). A release without `SHA256SUMS.sigstore.json` predates SBOM attestations (the two shipped in the same release-pipeline change; every release through v0.6.0-rc.1 has provenance only), so for it the SBOM check is not made and that is reported, not treated as a failure, even when attestation is required.

Clarification intent: never silently skip **checksums**. Attestations were optional by default until #871 made them required; a machine without `gh` now has to opt out explicitly.

## Forbidden

- Automatic `com.apple.quarantine` removal / Gatekeeper bypass.
- Installing when checksum verification did not run successfully.
- Writing extracted files outside the temp extract directory.

## Channels under test

- latest stable
- `--prerelease`
- pinned `DEACON_VERSION`
- unsupported arch/OS
- rollback: failed upgrade leaves previous binary working
