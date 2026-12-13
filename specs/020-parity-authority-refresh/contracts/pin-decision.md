# Contract: Pin Decision Record

## Purpose

Record the explicit oracle/spec pin choice for readiness task 06 / gate G02 so drift issue #791 can be closed or updated with rationale — never an implicit float to npm latest.

## Required fields

```yaml
oracle_package: "@devcontainers/cli"
oracle_from: "0.89.0"
oracle_to: "0.92.0"
spec_commit_from: "c95ffeed"
spec_commit_to: "c95ffeed"
decision: bump
rationale: |
  Changelog v0.89.0...v0.92.0 (measured 2026-12-13, npm latest 0.92.0, no newer release):
  0.90.0 fixes registry inspection of tag@digest refs and an install-script symlink,
  plus dependency bumps. 0.91.0 adds --docker-arg (additive) and includes OCI auth
  diagnostics on failed up results, plus authLookupBlockedKinds/Reasons arrays on
  ociAuthDiagnostics. 0.92.0 requires Node.js 22 (parity.yml now selects Node 22;
  this environment has v22.24.0) and dependency bumps. None of that is a
  release-blocking unknown surface. Spec pin c95ffeed is still upstream HEAD;
  check-pinned-authorities.sh reported no spec-document drift. Live differential
  on CI after the pin (run 49064555333) reported 75 divergences, all the same two
  missing array fields — fixed in-product so the empty/populated shape matches
  oracle 0.92.0. New cases added here are spec-expectation omit-paths scenarios,
  not a rebaseline of prior expectations.
compare_url: "https://github.com/devcontainers/cli/compare/v0.89.0...v0.92.0"
spec_document_drift: none
measured_npm_latest: "0.92.0"
measured_at: "2026-12-13"
deacon_commit: "f9a728f5c58a5b3fdeac0836ffbc13be2252f7f7"
live_cert_run: "https://github.com/get2knowio/deacon/actions/runs/49064555333/job/150923692661"
```

## Adjudication

### Hermetic / local (pre-daemon)

Hermetic lanes that do not need the oracle were run after the pin file changed
(`make test-nextest-fast` baseline before the edit: 3824 passed, 28 skipped;
targeted reruns of the pin test and `hermetic_group_fs_heavy` after the edit
passed). No previously measured expectation was hand-edited.

### Live differential (CI, commit `03e0cd8`)

`parity / live-certification` on
[run 49064555333](https://github.com/get2knowio/deacon/actions/runs/49064555333/job/150923692661)
installed `@devcontainers/cli@0.92.0` and reported **75 distinct case IDs**
diverging across `differential_group_none` (74) and
`differential_group_docker_shared` (1). Every diverge named the same two paths:

- `chan-structured-output.ociAuthDiagnostics.authLookupBlockedKinds`
- `chan-structured-output.ociAuthDiagnostics.authLookupBlockedReasons`

Upstream initializes both to `[]` even with no registry activity
(`createOCIAuthDiagnostics` at v0.92.0). Deacon emitted only the three booleans.

**Disposition (all 75): follow-spec / fixed in product.** Emit the empty arrays
on every `ociAuthDiagnostics` snapshot, and populate kinds/reasons when a blocked
realm is observed (Feature/Template lookup kinds; httpRealm / differentPort /
parentDomain / differentHost reasons). No case expectation was edited; the
rebaseline is the product shape matching the oracle.

Case IDs (CI-measured):

```
case-errors-decl-duplicate-keys
case-errors-decl-unknown-field-preserved
case-merged-decl-bare-base-node-feature
case-merged-decl-build-args-subst
case-merged-decl-compose-array
case-merged-decl-compose-postgres
case-merged-decl-containerenv-subst
case-merged-decl-dependson-autoinstall
case-merged-decl-dockerfile-build
case-merged-decl-dotnet-mounts
case-merged-decl-feature-order
case-merged-decl-go-minimal
case-merged-decl-init-privileged
case-merged-decl-lifecycle-arrays
case-merged-decl-lifecycle-mixed
case-merged-decl-mounts-bind-localenv
case-merged-decl-name-subst
case-merged-decl-node-ts
case-merged-decl-object-form-metadata
case-merged-decl-ports-mixed
case-merged-decl-python-features
case-merged-decl-ruby-node-feature
case-merged-decl-universal-jsonc
case-merged-decl-user-mapping
case-merged-decl-workspacefolder-custom
case-readconfig-boundary-empty-collections
case-readconfig-decl-basic
case-readconfig-decl-with-variables
case-readconfig-duplicate-feature-install-order-differential
case-readconfig-duplicate-feature-one-document-differential
case-readconfig-merged-computed-empties
case-readconfig-null-empty-omitted-differential
case-readconfig-upstream-containerenv-dollar-escape
case-readconfig-upstream-containerenv-escaping
case-readconfig-upstream-containerenv-resolved-against-container
case-readconfig-upstream-cwd-default-workspace-differential
case-readconfig-upstream-dependson-and-installsafter
case-readconfig-upstream-dependson-local-with-options
case-readconfig-upstream-env-default-multi-colon-differential
case-readconfig-upstream-feature-no-version-tag
case-readconfig-upstream-feature-v1-shorthand-ids
case-readconfig-upstream-initialize-command-object
case-readconfig-upstream-legacy-vscode-properties
case-readconfig-upstream-local-feature-config-at-workspace-root
case-readconfig-upstream-local-feature-inside-devcontainer
case-readconfig-upstream-mount-object-anonymous-volume
case-readconfig-upstream-override-order-intermediate
case-readconfig-upstream-override-order-round-priority
case-readconfig-upstream-runargs-env-subst
case-readconfig-upstream-subfolder-config
case-readconfig-upstream-templated-workspace-folder-differential
case-tier1-decl-bare-base-node-feature
case-tier1-decl-build-args-subst
case-tier1-decl-compose-array
case-tier1-decl-compose-postgres
case-tier1-decl-containerenv-subst
case-tier1-decl-dependson-autoinstall
case-tier1-decl-dockerfile-build
case-tier1-decl-dotnet-mounts
case-tier1-decl-extends-child
case-tier1-decl-feature-order
case-tier1-decl-go-minimal
case-tier1-decl-init-privileged
case-tier1-decl-lifecycle-arrays
case-tier1-decl-lifecycle-mixed
case-tier1-decl-mounts-bind-localenv
case-tier1-decl-name-subst
case-tier1-decl-node-ts
case-tier1-decl-object-form-metadata
case-tier1-decl-ports-mixed
case-tier1-decl-python-features
case-tier1-decl-ruby-node-feature
case-tier1-decl-universal-jsonc
case-tier1-decl-user-mapping
case-tier1-decl-workspacefolder-custom
```

Related: #791 stays open until a post-fix live-certification run confirms zero
`ociAuthDiagnostics` divergences on this pin. Workflow Node is 22 so the oracle
installs without `EBADENGINE`.

## Invariants

1. `parity/oracle.json` MUST equal `oracle_to` after the decision lands.
2. `parity/SPEC_STATUS.md` comparison header MUST name `oracle_to` (not a stale older version).
3. A `bump` decision MUST be accompanied by case-by-case adjudication notes (or links) for every newly diverging live-differential case.
4. A `hold` decision MUST leave #791 open (or update in place) with the rationale; do not close drift as "fixed" if pins were not re-examined to latest.
5. Spec pin changes require per-document sha256 awareness (`scripts/parity/check-pinned-authorities.sh`); non-normative-only drift is not automatic behavioral authority change.
