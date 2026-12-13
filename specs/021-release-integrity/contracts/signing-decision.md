# Contract: Signing and Notarization Decision Record

**Status**: Template for implementer to complete with measured facts  
**Date opened**: 2026-12-13  
**Owner approval required** before purchasing certificates or storing secrets in CI.

## Decisions (batch 04)

| Platform | Mechanism | In this batch | Rationale |
|----------|-----------|---------------|-----------|
| macOS | Developer ID Application + notarization | **Not performed** | No Apple Developer credentials in agent/CI secrets for this run |
| macOS | Ad-hoc `codesign -s -` in release matrix | **May remain** | Non-identity; must not be described as notarization |
| macOS | Installer quarantine strip | **Removed** | Spec FR-013; honest Gatekeeper behavior |
| Windows | Authenticode / trusted publisher | **Not performed** | No code-signing cert available |
| All | Checksums + GitHub attestations | **Required path** | Distribution integrity without Apple/Microsoft identity |

## Credential / cost checklist (for owner)

- [ ] Apple Developer Program membership (cost/year) and notarization-capable certificate
- [ ] Secure CI secret storage for Apple API key / certificate (not in git)
- [ ] Windows code signing certificate (OV/EV) and CI integration (e.g. Azure Trusted Signing / hardware token policy)
- [ ] Estimate ongoing renewal + notarization latency impact on release SLA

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
