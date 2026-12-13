# Contract: Release Promotion Gate

## Purpose

Define the fail-closed path from tag to public Latest so incomplete or RC releases never become the stable tip.

## Job graph (normative)

1. **verify** — unchanged quality gate on tagged tree (deny, fmt, clippy, lib tests, pinned parity lanes).
2. **create-release** — create release with `--draft`; apply `--prerelease` when version matches `*-*`; upload `RUSTC_VERSION.txt` only to the draft.
3. **build** (matrix) — build eight targets from tag ref; upload archives, per-target checksums, SBOMs to the draft.
4. **checksums** — require expected number of per-target checksum inputs; assemble `SHA256SUMS`; fail if incomplete/empty; upload to draft.
5. **provenance** — download subjects; run `actions/attest-build-provenance`; **fail** if download or attest fails (no warn-and-`exit 0`).
6. **validate-release** — assert ExpectedAssetInventory; optionally re-hash archives vs `SHA256SUMS`.
7. **promote-release** — re-download and re-run inventory plus attestation checks, then undraft in the same step. Draft uploads can still replace bytes after the validate job has finished.
8. **deploy-pages** — `needs: [promote-release]`; same concurrency group `pages`.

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
