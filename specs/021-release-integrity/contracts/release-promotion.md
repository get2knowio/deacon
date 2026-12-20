# Contract: Release Promotion Gate

## Purpose

Define the fail-closed path from tag to public Latest so incomplete or RC releases never become the stable tip.

## Job graph (normative)

Workflow-level `concurrency.group: release-<normalized-tag>` with `cancel-in-progress: false` serializes tag push and `workflow_dispatch` for the same version.

Release helpers (`scripts/release/*`) are always checked out from the repository **default branch** (`RELEASE_TOOLS_REF`), not the tagged tree, so historical tag rebuilds cannot run missing helpers after a draft has already been created.

1. **verify** — unchanged quality gate on tagged tree (deny, fmt, clippy, lib tests, pinned parity lanes).
2. **create-release** — require trusted helpers present; create release with `--draft`; apply `--prerelease` when version matches `*-*`. Per-target toolchain notes are **not** written here.
3. **build** (matrix) — build eight targets from tag ref with `cargo auditable` (native) / `cross` (musl) **`--locked`**; generate the SPDX SBOM from the binary (native) or from `Cargo.lock` for the target (musl) and **fail** unless `check-sbom.sh` finds the dependency graph; upload archives, per-target checksums, SBOMs, and `RUSTC_VERSION-<target>.txt` to the draft. No OIDC token in this job.
4. **checksums** — require expected number of per-target checksum inputs; assemble `SHA256SUMS`; fail if incomplete/empty; sign it keylessly (`cosign sign-blob`, `id-token: write`; a rerun with byte-identical `SHA256SUMS` reuses the verified bundle already on the release); upload `SHA256SUMS` and `SHA256SUMS.sigstore.json` to draft.
5. **provenance** — download the full draft inventory (`contents: write` so drafts are visible); validate inventory; attest; upload a `release-bundle` workflow artifact; **fail** if download/validate/attest fails (no warn-and-`exit 0`).
5b. **sbom-attestation** (matrix, parallel to provenance) — download one staged archive, its SBOM and `SHA256SUMS`; require the archive digest to match `SHA256SUMS` and the SBOM to pass `check-sbom.sh`; attest the SBOM against the archive (`actions/attest`, `sbom-path`).
6. **validate-release** — download `release-bundle` artifact only (`contents: read`); assert ExpectedAssetInventory + attestations (provenance and SBOM) + the `SHA256SUMS` signature (no draft `gh release download` dependency).
7. **promote-release** — independently `gh release download` the draft (`contents: write`), re-validate inventory + attestations + signature, then undraft in the same step.
8. **deploy-pages** — `needs: [promote-release]`; publish install scripts from the default branch; concurrency group `pages`.

## Immutability

- **Draft**: uploads may replace assets produced in the same staging cycle.
- **Published**: before upload, if asset name exists, compare SHA-256; equal → no-op success; unequal → fail with message to cut a patch release. Do not `--clobber` divergent published bytes.

## Latest isolation

- Drafts never Latest.
- Prerelease undrafted releases never Latest.
- Simulated missing SBOM/checksum/archive/attestation ⇒ validate or earlier job red; promote not reached.

## API subtleties (measured, gh 2.105.0)

- Create with `--draft --latest=false`. A draft is not Latest. `--prerelease` is set only when the tag contains `-`. An existing release is left as-is (a rerun must not undraft early and must not force a published release back to draft).
- `make_latest` on the REST API is the string enum `true` | `false` | `legacy`. `v0.5.0` reports `make_latest: null` while it is the stable tip.
- `gh release edit --draft=false` publishes a draft. The API's default for a newly published release is to treat it as Latest. `scripts/release/promote-release.sh` does not use that default. Stable tags PATCH `{"draft":false,"prerelease":false,"make_latest":"legacy"}` so GitHub picks Latest by semver and a `workflow_dispatch` rebuild of an older tag does not steal Latest. Tags containing `-` PATCH `{"draft":false,"prerelease":true,"make_latest":"false"}`.
- Asset uploads go through `scripts/release/upload-immutable.sh`. Draft releases may replace bytes. Published releases skip an identical `sha256:` digest and fail, with a patch-release message, when the digest differs or the published asset has no digest. The workflow does not call `gh release upload --clobber`. `gh release download --clobber` only overwrites files in the job workspace.
- `deploy-pages` `needs: [promote-release]`. `pages.yml` on `main` may still publish installer edits and must not advertise a version whose assets are not public.

## Out of scope

- Creating tags from the workflow.
- Changing the eight-target matrix without ledger update.
- Publishing without owner-pushed tag.
