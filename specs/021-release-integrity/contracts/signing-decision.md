# Contract: Signing and Notarization Decision Record

**Status**: Decided for now: releases ship **unsigned** (checksums plus GitHub build
attestations). Developer ID notarization and Windows Authenticode are **not configured**
and stay that way until the owner makes the decisions in [Owner decisions](#owner-decisions).
Vendor costs were **not measured** (see [Costs](#costs)).
**Date opened**: 2026-12-13. **Last reviewed**: 2026-12-20 (owner decision 3: no GPG
signature; SBOM attestations added).
Earlier review: 2026-12-14 (readiness audit,
[#829](https://github.com/get2knowio/deacon/issues/829)).
**Owner approval required** before purchasing certificates or storing secrets in CI.

## Current decision (batch 04)

| Platform | Mechanism | State | Rationale |
|----------|-----------|-------|-----------|
| macOS | Developer ID Application + notarization | **Not configured** | No Apple Developer credentials exist in repository or CI secrets. Owner decision pending. |
| macOS | Ad-hoc `codesign --sign -` in the release matrix | **Kept** (`release.yml`, step "Ad-hoc codesign (macOS)") | Non-identity. It keeps the stripped arm64 binary executable under AMFI. It is not notarization and must not be described as such. |
| macOS | Installer quarantine strip | **Removed** | Spec FR-013. Gatekeeper behaves as designed. |
| Windows | Authenticode | **Not configured** | No code-signing certificate or signing service. Owner decision pending. |
| All | `SHA256SUMS` signature (GPG) | **Declined** (owner, 2026-12-20) | The `SIGNING_ENABLED=false` placeholder and the `SHA256SUMS.asc` upload branch were removed from `release.yml`. The Sigstore-signed build attestation already binds `SHA256SUMS` to this repository and workflow; a GPG key would add a second root that needs custody and rotation for no gain. |
| All | Per-archive `.sha256`, aggregate `SHA256SUMS`, SPDX SBOMs, GitHub build attestations (SLSA provenance) | **Shipped** | The verification path users have today. See Evidence. |
| All | SPDX SBOM attestation per archive | **Shipped** (2026-12-20) | Job `sbom-attestations` attests each target's SBOM against its archive digest; `validate-release` and `promote-release` refuse a release whose attested SBOM differs from the shipped file. Not yet exercised by a real tag. |

## Options and what each needs

Facts below come from the release workflow and the platform vendors' published
requirements as understood at writing. Anything priced or time-bound is in [Costs](#costs),
not here.

### macOS: Developer ID signing and notarization

- **Credentials**: Apple Developer Program membership (the account holder chooses individual
  or organization enrollment); a *Developer ID Application* certificate exported with its
  private key (`.p12` plus password); notarization credentials, either an App Store Connect API
  key (key ID, issuer ID, `.p8`) or an Apple ID with an app-specific password and the team ID.
- **Storage**: GitHub Actions secrets scoped to the release environment. Nothing in git.
- **Workflow change**: on the two `macos-latest` matrix legs, import the certificate into a
  temporary keychain, replace `codesign --sign - --force` with an identity signature that uses
  the hardened runtime and a secure timestamp, submit the signed binary to `notarytool` and wait
  for acceptance, then package. Signing must happen **before** the archive, its `.sha256`, the
  SBOM and the attestation are produced (today's ad-hoc step is already in that position), or
  the published digests describe a different binary.
- **Limit to confirm**: Deacon ships a bare Mach-O inside a `.tar.gz`. A notarization ticket
  cannot be stapled to that file, so Gatekeeper must look the ticket up online. Owner to
  confirm whether that is acceptable or whether a `.pkg`/`.dmg` channel is wanted.

### Windows: Authenticode

- **Credentials**: a code-signing certificate from a public CA (OV or EV) whose private key
  lives on a hardware token or HSM, **or** a managed cloud signing service (for example
  Microsoft's Azure-hosted signing service). Eligibility and identity validation for either
  route are the owner's to confirm.
- **Storage**: a hardware token cannot sit on a GitHub-hosted runner; the practical routes are
  a cloud HSM / signing service reached with CI secrets, or a self-hosted runner. Owner to
  choose.
- **Workflow change**: on the two `windows-latest` legs (`x86_64-pc-windows-msvc` and the
  cross-built `aarch64-pc-windows-msvc`), sign `deacon.exe` with a timestamp **before** the
  `7z a` packaging step, so the `.zip`, `.sha256`, SBOM and attestation describe the signed
  file.
- **Effect to expect**: a signature does not by itself suppress SmartScreen; reputation builds
  per certificate. WinGet does not require Authenticode for a community manifest
  ([distribution-channels.md](distribution-channels.md)).

### `SHA256SUMS` GPG signature (declined 2026-12-20)

- **Decision**: no. GitHub build attestations already bind `SHA256SUMS` and every archive to
  this repository and `release.yml`, signed through Sigstore with no long-lived key. A GPG
  signature would add a second, key-based root that the project would have to hold, publish
  and rotate.
- **What it would take if revisited**: a release GPG key (private key plus passphrase as CI
  secrets), a published public key, and a `checksums` step that produces and uploads
  `SHA256SUMS.asc`. The placeholder for this was removed rather than left dormant.

### Unsigned distribution (current)

- **Credentials**: none.
- **Workflow change**: none.
- **User cost**: Gatekeeper and SmartScreen warnings; users verify with `SHA256SUMS` and
  optionally `gh attestation verify`. `SECURITY.md` "Release artifacts and platform trust" and
  the README say so.

## Costs

**Owner to confirm — not measured.** This environment has no network access to vendor
pricing, and no price is recorded here. Items to price before deciding:

- Apple Developer Program annual membership.
- Windows code-signing certificate (OV vs EV) and its token/HSM, or the managed signing
  service's subscription.
- Maintainer time: renewals, secret rotation, and notarization latency added to each release.

## Owner decisions

1. **macOS**: enroll in the Apple Developer Program and sign + notarize, yes or no. If yes,
   under which account (individual or organization) and who holds the certificate.
2. **Windows**: buy a certificate (and choose its key-storage route) or use a managed signing
   service, yes or no.
3. **`SHA256SUMS`**: add a GPG signature in addition to attestations — **answered no**,
   2026-12-20 (see above).

Until each answer is yes **and** the credentials exist in CI, the unsigned policy below stays
in force and no document may describe a release as notarized or Authenticode-signed.

## User-facing honesty requirements

Documentation MUST state:

1. Current releases are **not** Apple-notarized and **not** Windows Authenticode-signed unless/until this record is updated after owner-enabled signing.
2. Users verify with `SHA256SUMS` and optionally `gh attestation verify`.
3. Gatekeeper / SmartScreen may warn; the project will not ship an automatic quarantine bypass.

## Evidence

Measured 2026-12-13 on Linux x86_64 with `gh` 2.105.0. No Apple or Microsoft signing secrets were available, and none were purchased or stored.

| Check | Result | Notes |
|-------|--------|-------|
| Quarantine strip removed from installers | pass | `scripts/install.sh` has no `strip_quarantine`, `xattr`, or `com.apple.quarantine`. `scripts/install.ps1` does not call `Unblock-File`. Hermetic harness asserts both. |
| SECURITY/README updated | pass | `SECURITY.md` section "Release artifacts and platform trust"; README installer options describe checksum failure and attestation knobs. Unsigned policy is explicit. |
| Live notarization | NOT RUN | No Apple Developer ID credentials in this environment. Not a pass. |
| Live Authenticode | NOT RUN | No Windows code-signing certificate. Not a pass. |
| Native Gatekeeper / SmartScreen UX | NOT RUN | No macOS or Windows desktop session. |
| Attestation verify on artifact | pass | `gh attestation verify deacon-v0.5.0-x86_64-unknown-linux-gnu.tar.gz --repo get2knowio/deacon` exited 0. Subject `sha256:5c43a38dbf8a11bc3fc05ce48623f1fdec756e2cf7714a6e3d18f50d92ff56f2` matches `SHA256SUMS`. The bundle covers all 8 archives plus `SHA256SUMS`. Workflow `.github/workflows/release.yml` at `refs/tags/v0.5.0`, repository `https://github.com/get2knowio/deacon`, builder `https://github.com/get2knowio/deacon/.github/workflows/release.yml@refs/tags/v0.5.0`, run `https://github.com/get2knowio/deacon/actions/runs/46181859838/attempts/1`. `gh` 2.105.0 has no `attestation list` subcommand; the attestations API returned one bundle for that digest. |

## Ad-hoc codesign still in the release matrix

`release.yml` still runs `codesign --sign - --force` on macOS runners after `strip = true` invalidates the linker's ad-hoc signature. That keeps an arm64 binary executable under AMFI. It is not a Developer ID identity and not notarization. The workflow comment says so. Do not describe those archives as notarized.
