# Data Model: Release Integrity

## Entities

### ReleaseCandidateBundle

| Field | Description |
|-------|-------------|
| `version` | Tag string (`vX.Y.Z` or `vX.Y.Z-rc.N`) |
| `draft` | Boolean; true until promotion |
| `prerelease` | Boolean; true when version contains `-` |
| `archives[]` | Eight platform archives (`deacon-${version}-${target}.{tar.gz\|zip}`) |
| `perArchiveChecksums[]` | Matching `.sha256` files |
| `aggregateChecksums` | `SHA256SUMS` |
| `sboms[]` | `sbom-${version}-${target}.spdx.json` |
| `toolchainProvenance` | Per-target `RUSTC_VERSION-<triple>.txt` from each builder (not the create-release runner) |
| `attestations` | GitHub Artifact Attestation subjects covering archives + SHA256SUMS |

**Invariant**: Promotion requires every field present and digests self-consistent (`SHA256SUMS` matches archive bytes).

### ExpectedAssetInventory

Canonical list used by `validate-release` (measured against `v0.5.0` asset names):

- 8 archives (targets as in `release.yml` matrix)
- 8 per-archive `.sha256` companions (uploaded today alongside each archive)
- 8 SPDX SBOMs (`sbom-${version}-${target}.spdx.json`)
- `SHA256SUMS`
- 8 `RUSTC_VERSION-<target>.txt` toolchain notes from the builders
- Attestation records for each archive + `SHA256SUMS` (may be missing on historical tags — validate must require them for new promotions)

### PromotionGate

| Field | Description |
|-------|-------------|
| `bundleVersion` | Version under validation |
| `checks` | inventory completeness, digest consistency, attestation presence |
| `result` | pass → allow undraft; fail → leave draft, fail job |

### TrustRoot

| Field | Description |
|-------|-------------|
| `repository` | `get2knowio/deacon` |
| `attestationIssuer` | GitHub Artifact Attestations |
| `verifyTool` | `gh attestation verify` (documented) |

### InstallPolicy

| Field | Description |
|-------|-------------|
| `checksumRequired` | always true |
| `attestationMode` | `optional` \| `required` (env-selected) |
| `atomicReplace` | true |
| `quarantineStrip` | false (forbidden) |
| `preservePriorOnFailure` | true |

### DistributionChannel

| Channel | Artifact | Publish authority |
|---------|----------|-------------------|
| GitHub Release | Bundle | promote job + owner tag |
| Pages | `install.sh` / index | needs promote (release path) |
| Homebrew | `Formula/deacon.rb` | owner merge on tap |
| PowerShell | `install.ps1` | shipped in repo / Pages optional later |
| WinGet/Scoop | evaluation only | owner submission later |

## State transitions

```text
tag push → verify → draft create → build/upload → checksums → attest → validate → promote (undraft)
                                                      ↘ any fail: stay draft, job red, Latest unchanged
```

Published asset names are immutable: divergent digest → fail (patch release required).
