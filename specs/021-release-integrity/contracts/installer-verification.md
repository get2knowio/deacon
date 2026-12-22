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

| Mode | When | Behavior |
|------|------|----------|
| checksum-only | default when `gh` unavailable | checksum pass sufficient; print note that attestation was not verified |
| attest-optional | `gh` available, `DEACON_REQUIRE_ATTESTATION` unset/false, `DEACON_SKIP_ATTESTATION` unset/false | run `gh attestation verify` on archive; warn on failure but do not install if checksum failed; on attest failure warn and continue **only if** checksum passed |
| attest-skip | `DEACON_SKIP_ATTESTATION=true` and require is not `true` | do not invoke `gh`; checksum still required |
| attest-required | `DEACON_REQUIRE_ATTESTATION=true` | missing `gh` or attest failure → non-zero; no install. Skip is ignored. |

Windows-produced `SHA256SUMS` lines may end in CR (measured on `v0.5.0`). Verifiers strip CR before the exact basename compare. A longer filename that only contains the archive name is not a match. Two lines with the same basename are an error. The digest must be 64 hex characters.

Trust root: repository `get2knowio/deacon` via GitHub Artifact Attestations. Verification passes `--signer-workflow get2knowio/deacon/.github/workflows/release.yml`. `--repo` alone accepts any workflow in the repository; that is not this trust root.

"Attestation" in the table above is two checks, made one after the other under the same mode: the SLSA build provenance (`gh attestation verify`'s default predicate type) and the SPDX SBOM attestation (`--predicate-type https://spdx.dev/Document/v2.3`). A release without `SHA256SUMS.sigstore.json` predates SBOM attestations (the two shipped in the same release-pipeline change; every release through v0.6.0-rc.1 has provenance only), so for it the SBOM check is not made and that is reported, not treated as a failure, even when attestation is required.

Clarification intent: never silently skip **checksums**; attestation knobs allow CI qualification to require provenance without mandating `gh` on every end-user machine.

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
