# Contract: Upstream Fixture Mining Report (#480)

## Purpose

Make the bounded consumer-side harvest reproducible and reviewable.

## Schema

```markdown
# Mining report — oracle tag vX.Y.Z — YYYY-MM-DD

## Included
| Upstream path | Case id | Fixture path | Assertion class (artifact|state|exec|parse) |
|---------------|---------|--------------|-----------------------------------------------|

## Omitted
| Upstream path | Reason (authoring|platform|duplicate|needs-capability|other) |
|---------------|--------------------------------------------------------------|

## Totals
- harvested: N
- included: I
- omitted: O
```

# Mining report — oracle tag v0.92.0 — 2026-12-13

Bounded harvest: the 23 `src/test/**/*.test.ts` files at tag `v0.92.0` whose basename is not already cited in this repository (38 test files total under `src/test`). Already-cited files are prior batches and are not re-imported.

## Included

| Upstream path | Case id | Fixture path | Assertion class (artifact\|state\|exec\|parse) |
|---------------|---------|--------------|-----------------------------------------------|
| `src/test/container-templates/containerTemplatesOCI.test.ts` (`omit-path` / omit nothing) | `case-templates-apply-omit-paths-keeps-the-tree` | `parity/fixtures/fx-upstream-template-omit-paths/` | artifact |
| `src/test/container-templates/containerTemplatesOCI.test.ts` (`omit-path` / omit file, root folder, nested folder) | `case-templates-apply-omit-paths` | `parity/fixtures/fx-upstream-template-omit-paths/` | artifact |

The upstream test fetches `ghcr.io/codspace/templates/mytemplate@sha256:57cbf968…`. The fixture is that test's file list with placeholder bytes and an `ATTRIBUTION.txt`, so the filter is hermetic. It is not a copy of the OCI blob.

## Omitted

| Upstream path | Reason (authoring\|platform\|duplicate\|needs-capability\|other) |
|---------------|--------------------------------------------------------------|
| `src/test/cli.docker-arg.test.ts` | needs-capability — `--docker-arg` (0.91.0) is not implemented ([#813](https://github.com/get2knowio/deacon/issues/813)); the tests need a daemon. Not silently treated as conformant. |
| `src/test/cli.exec.buildKit.1.test.ts` | needs-capability — BuildKit exec e2e; no daemon here |
| `src/test/cli.exec.buildKit.2.test.ts` | needs-capability — same |
| `src/test/cli.exec.nonBuildKit.1.test.ts` | needs-capability — classic-builder exec e2e; no daemon |
| `src/test/cli.exec.nonBuildKit.2.test.ts` | needs-capability — same |
| `src/test/cli.podman.test.ts` | platform — Podman-specific; no podman in this environment |
| `src/test/container-features/containerFeaturesOCIPush.test.ts` | authoring — feature publish/push |
| `src/test/container-features/containerFeaturesOCI.test.ts` | needs-capability — OCI feature fetch against a registry |
| `src/test/container-features/featureAdvisories.test.ts` | other — feature-metadata advisory unit tests, not a consumer scenario |
| `src/test/container-features/featureHelpers.test.ts` | other — reference-internal helper unit tests |
| `src/test/container-features/featuresCLICommands.test.ts` | authoring — `features test` / `package` / publish |
| `src/test/container-features/generateFeaturesConfig.test.ts` | other — feature-config generation unit tests |
| `src/test/container-features/generateLockfile.test.ts` | duplicate — additional-features lockfile exclusion is already covered (`up_lockfile_frozen.rs`, lockfile rows) |
| `src/test/container-features/lifecycleHooks.test.ts` | needs-capability — `up` / `run-user-commands` lifecycle e2e; no daemon. Existing lifecycle tests cover the consumer hooks. |
| `src/test/container-features/registryCompatibilityOCI.test.ts` | needs-capability — registry compatibility |
| `src/test/container-templates/templatesCLICommands.test.ts` | authoring — `packageTemplates` / `generate-docs` / template metadata publish; the apply `it`s overlap the existing templates cases |
| `src/test/dockerUtils.test.ts` | other — reference unit tests (image inspect, argv prefixes). Concurrent removal is #785, covered by the hermetic removal test, not a new scenario |
| `src/test/getEntPasswd.test.ts` | other — reference unit test |
| `src/test/getHomeFolder.test.ts` | other — reference unit test |
| `src/test/httpOCIRegistry.test.ts` | needs-capability — registry HTTP |
| `src/test/updateUID.test.ts` | duplicate — UID remap is #618 and its rows |
| `src/test/utils.test.ts` | other — reference-internal utils |

## Totals

- harvested: 23 unmined test files
- included: 1 file, 2 cases
- omitted: 22 files

## Invariants

1. Harvest MUST come from the tag matching the **active** oracle pin.
2. Included cases are declarative (`parity/cases` + fixtures); no new Rust runner capability for a single fixture.
3. Assertion class prefers `artifact|state|exec` over `parse`.
4. Feature-authoring and unsupported-platform fixtures MUST appear under Omitted with reason, not silently dropped.
5. Batch size targets tens of inclusions, not bulk import of the entire upstream suite.
