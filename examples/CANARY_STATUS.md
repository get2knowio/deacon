# Canary verification status

Cross-session **memory** of which `examples/*/exec.sh` canaries are known to
pass, so they don't have to be re-evaluated from scratch every session.

**Protocol (read this before/after running canaries):**
- **Before** re-running a canary, check its row here. A `✅` row verified at the
  current `main` rarely needs re-running — spend effort on `❓`/`✗`/changed areas.
- **After** running a canary, update its **Status** and **Verified** (date +
  short commit) so the memory stays current.
- A canary's result can only be trusted for the commit it was verified at; treat
  rows older than the last behavioral change in that area as stale (`❓`).
- Run with the release binary: `cargo build --release -p deacon` then
  `DEACON_BIN=/workspaces/deacon/target/release/deacon bash examples/<area>/<name>/exec.sh`.

**Status legend:**
- `✅ pass` — runs green (includes canaries that intentionally assert an error).
- `✗ fail` — fails because of a **deacon bug** (documented in Notes). This IS a
  regression signal; it should have a tracking issue and a fix, not a row edit.
- `⚠️ fixture` — does **not** pass as-is; the cause is the example/environment,
  **not** a deacon bug (documented in Notes). Not a regression signal.
- `🚫 deferred` — exercises a deacon capability that isn't implemented yet.
- `⚠️ env` — does not pass on the measuring host because of the host itself
  (blocked network, running as root), **not** deacon and **not** the
  fixture. The Notes say what it needs. Unverified for that binary.
- `❓ unverified` / `❓ not-run` — not evaluated this cycle, or the script
  exited 2 because a prerequisite is missing. Not a pass.

Full sweep: **2026-12-14**, every `examples/*/*/exec.sh` (99 scripts), one at a
time with a 15-minute timeout, on `main` @ `30d0579` plus this change's fixture
fixes (the rows say which scripts changed; each changed script was re-run after
its fix and the row shows that re-run).

- **Binary:** `cargo build --release -p deacon` at `30d0579c0c7473552030879de895e5488e826ea1`,
  copied out of the target directory before the sweep so no rebuild could
  change it mid-run. `deacon 0.5.0`, SHA-256
  `64528d1ccf67cdbe49ca81c7376b10f8d3d9a1f5c673aa5626545bb53739736f`. This is a
  release-profile build of `main`, **not** a published archive.
- **Host:** Ubuntu 24.04.5 LTS, Linux 6.18.44 x86_64, running as **root**
  (uid 0). Docker Engine 29.9.3, buildx 0.39.0, Compose v5.7.1. No Podman.
- **Network:** `ghcr.io` manifests reachable; Feature **blob** downloads
  redirect to `pkg-containers.githubusercontent.com`, which this host's proxy
  refuses; `dl-cdn.alpinelinux.org` refused; Docker Hub answered `429 Too Many
  Requests`. Docker Hub images the canaries need (`node:20-alpine`,
  `postgres:15-alpine`, `postgres:13`, `nginx:1.25-alpine`,
  `axllent/mailpit:v1.35.1`) were pulled from `mirror.gcr.io` and tagged
  locally beforehand; `alpine:3.18`, `alpine:3.19`, `debian:bookworm-slim`,
  `ubuntu:22.04`, `redis:7-alpine`, `nginx:1.27-alpine` were already present.
- **Leak check:** a before/after snapshot of `docker ps -a`, `docker image ls -a`,
  `docker volume ls`, `docker network ls` and `git status --ignored` around each
  script. Other sessions share this daemon, so every leftover was attributed
  by its `devcontainer.local_folder` / Compose `working_dir` label or helper
  image name before being counted. Every leak found is a fixture defect and is
  fixed below; the re-runs left **nothing** behind and no script dirtied
  `git status`.
- **Result:** **87 ✅ pass, 10 ⚠️ env, 2 ❓ not-run, 0 ✗ deacon bug, 0 ⚠️
  fixture left open.** 29 scripts had fixture defects, all fixed in this
  change: 25 left Docker resources behind (`build/unwritable-output` and
  `up/update-remote-user-uid` also reported root-only false failures),
  `build/duplicate-tags` deleted `deacon-build:` images it did not create,
  `cli/custom-container-name` did not run its README scenarios,
  `up/compose-profiles` used floating images and a missing `nginx.conf`, and
  `exec/container-id-targeting` asserted behavior #322 removed. Separately, 11
  `exec.sh` files were mode 100644 (now 100755) and 24 configs used floating
  `mcr.microsoft.com/devcontainers/base` tags (now pinned to the versioned tag
  with the same digest: `2.2.7-debian13`, `3.0.14-ubuntu26.04`,
  `4.0.11-alpine3.23`). `features/lockfile-demo` and
  `features/dependencies-and-ordering` still use floating tags; those two
  directories were outside this change.
- `⚠️ env` means the host, not deacon and not the fixture: 7 need Feature blobs
  from `pkg-containers.githubusercontent.com`, 2 need `dl-cdn.alpinelinux.org`,
  1 needs a non-root host user. They stay unverified for this binary until run
  where those are available.
- Packaged `v0.5.0` archive canaries: **❓ not-run** (the packaged archives were
  qualified with `scripts/qualify/run-shapes.sh` instead; see
  `docs/readiness/PLATFORM_MATRIX.md`).

Deacon finding from this sweep (not a canary failure, so no row is `✗`):
`down` followed by `down --remove` on a single-container workspace exits 0 and
leaves the stopped container. Plain `down` (default `shutdownAction:
stopContainer`) stops the container and drops the workspace state, so the
second call finds nothing (`No running containers or compose projects found
for workspace`). `down --all --remove` does remove it. Same on packaged
`v0.5.0`. `up/up-exec-down` therefore uses `down --remove` directly.

| Example | Status | Exit | Notes |
|---|---|---|---|
| `build/basic-dockerfile` | ✅ pass | 0 |  |
| `build/buildkit-gated-feature` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image. Now removes helper tags that point at the image it tagged. |
| `build/compose-missing-service` | ✅ pass | 0 |  |
| `build/compose-service-target` | ⚠️ env | 1 | env: the Dockerfile runs `apk add`, and `dl-cdn.alpinelinux.org` is refused by this host's proxy (403). Not a deacon or fixture defect. |
| `build/compose-unsupported-flags` | ✅ pass | 0 |  |
| `build/compose-with-features` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image and the `deacon_compose_…-app` tag. Now removes helper tags that point at the image it tagged. |
| `build/dockerfile-with-features` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image. Now removes helper tags that point at the image it tagged. |
| `build/duplicate-tags` | ✅ pass | 0 | Fixture fixed: cleanup ran `docker images --filter reference=deacon-build:*` and force-removed **every** `deacon-build:` image on the daemon, including ones it did not create (it removed pre-existing images during this sweep). Now removes only helper tags on the image it tagged. |
| `build/image-reference` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image. Now removes helper tags that point at the image it tagged. |
| `build/image-reference-with-features` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image. Now removes helper tags that point at the image it tagged. |
| `build/invalid-config-name` | ✅ pass | 0 |  |
| `build/multi-tags-and-labels` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image. Now removes helper tags that point at the image it tagged. |
| `build/output-archive` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image. Now removes helper tags that point at the image it tagged. |
| `build/platform-and-cache` | ✅ pass | 0 |  |
| `build/push` | ✅ pass | 0 | Fixture fixed: cleanup removed the `--image-name` tag but left the `deacon-build:<hash>` tag on the same image. Now removes helper tags that point at the image it tagged. |
| `build/push-output-conflict` | ✅ pass | 0 |  |
| `build/secrets-and-ssh` | ✅ pass | 0 |  |
| `build/unwritable-output` | ❓ not-run | 2 | Exit 2 `NOT-RUN`: running as root, where a mode-500 directory is still writable. Fixture fixed: it used to report `Expected failure but command succeeded` as a fail; it now detects uid 0. Earlier the run also left its `deacon-build:` tag. |
| `cli/custom-container-name` | ✅ pass | 0 | Fixture fixed (README/exec.sh lockstep): exec.sh now runs every README scenario: generated `deacon-<8 hex>` name, `--container-name`, reuse without `--remove-existing-container` (same ID), recreate with `--remove-existing-container --skip-post-create` (new ID, same name), `down --remove`, and an invalid name rejected with an `error` outcome and nothing created. |
| `cli/port-forwarding` | ✅ pass | 0 | #824: new scenario asserts `--auto-forward --forward-port HOST:80` binds the requested HOST port (it used to land on 1024). Verified 2026-12-16 with a debug build of the fix branch. |
| `compose/multiple-compose-files` | ✅ pass | 0 |  |
| `compose/multiservice-basic` | ✅ pass | 0 |  |
| `compose/multiservice-down` | ✅ pass | 0 |  |
| `compose/port-events` | ✅ pass | 0 |  |
| `compose/run-services` | ✅ pass | 0 | Fixture fixed: cleanup removed containers but left the Compose project network. Now removes the project's networks too. |
| `configuration/extends-chain-cycle` | ✅ pass | 0 |  |
| `configuration/secrets-declarative` | ✅ pass | 0 |  |
| `configuration/substitute` | ✅ pass | 0 |  |
| `configuration/workspace-trust` | ✅ pass | 0 |  |
| `doctor/diagnostics` | ✅ pass | 0 |  |
| `doctor/gpu-host-requirements` | ✅ pass | 0 |  |
| `doctor/host-requirements` | ✅ pass | 0 |  |
| `doctor/host-requirements-failure` | ✅ pass | 0 |  |
| `down/basic` | ✅ pass | 0 |  |
| `exec/container-id-targeting` | ✅ pass | 0 | Fixture fixed: stale since #322 closed. `up` now writes `devcontainer.metadata`, so `exec --container-id` recovers `remoteEnv` and `remoteUser` (as the reference CLI does). The script asserted the old "config not applied" behavior and failed; it now asserts `CONTAINER_ENV_VAR=set-by-config` and `whoami` = `vscode`. README updated. |
| `exec/exit-code-handling` | ✅ pass | 0 |  |
| `exec/id-label-targeting` | ✅ pass | 0 |  |
| `exec/interactive-pty` | ⚠️ env | 1 | env: Feature blob download from `ghcr.io` redirects to `pkg-containers.githubusercontent.com`, which this host's proxy refuses (403). Not a deacon or fixture defect. Re-run where that host is reachable. (`node` Feature.) |
| `exec/non-interactive-streaming` | ✅ pass | 0 |  |
| `exec/remote-env-variables` | ✅ pass | 0 |  |
| `exec/remote-user-execution` | ⚠️ env | 1 | env: host user is root (uid 0). The bind-mounted workspace is root-owned and the remap to UID 0 is refused on this Debian-based image ("User with UID exists (root=0)"), so `remoteUser` `node` cannot `touch /workspace/shared-workspace/...` (Permission denied). Every earlier step passed. Run as a non-root host user. |
| `exec/user-env-probe-modes` | ✅ pass | 0 |  |
| `exec/workspace-folder-discovery` | ✅ pass | 0 |  |
| `features/contributed-options` | ✅ pass | 0 | Fixture fixed: left the `deacon-devcontainer-features:<hash>` image its container ran. Cleanup now removes that helper image. |
| `features/dependencies-and-ordering` | ✅ pass | 0 |  |
| `features/dependency-ordering` | ✅ pass | 0 | Fixture fixed: left the `deacon-devcontainer-features:<hash>` image its container ran. Cleanup now removes that helper image. |
| `features/feature-contributed-lifecycle` | ✅ pass | 0 | Fixture fixed: left the `deacon-devcontainer-features:<hash>` image its container ran. Cleanup now removes that helper image. |
| `features/feature-env-injection` | ✅ pass | 0 | Fixture fixed: left the `deacon-devcontainer-features:<hash>` image its container ran. Cleanup now removes that helper image. |
| `features/local-feature` | ✅ pass | 0 | Fixture fixed: left the `deacon-devcontainer-features:<hash>` image its container ran. Cleanup now removes that helper image. |
| `features/lockfile` | ⚠️ env | 1 | env: Feature blob download from `ghcr.io` redirects to `pkg-containers.githubusercontent.com`, which this host's proxy refuses (403). Not a deacon or fixture defect. Re-run where that host is reachable. (`git` Feature.) |
| `features/lockfile-demo` | ✅ pass | 0 |  |
| `features/oci-digest-pin` | ✅ pass | 0 | Cleanup hardened: also removes the `deacon-devcontainer-features:` image the container ran. Re-run after the change. |
| `features/option-sanitization` | ✅ pass | 0 | Fixture fixed: left the `deacon-devcontainer-features:<hash>` image its container ran. Cleanup now removes that helper image. |
| `features/override-install-order` | ✅ pass | 0 | Fixture fixed: left the `deacon-devcontainer-features:<hash>` image its container ran. Cleanup now removes that helper image. |
| `observability/json-logs` | ✅ pass | 0 |  |
| `outdated/basic` | ✅ pass | 0 |  |
| `read-configuration/basic` | ✅ pass | 0 |  |
| `read-configuration/compose` | ✅ pass | 0 |  |
| `read-configuration/extends-chain` | ✅ pass | 0 |  |
| `read-configuration/features-additional` | ✅ pass | 0 |  |
| `read-configuration/features-minimal` | ✅ pass | 0 |  |
| `read-configuration/id-labels-and-devcontainerId` | ✅ pass | 0 |  |
| `read-configuration/legacy-normalization` | ✅ pass | 0 |  |
| `read-configuration/named-config-search` | ✅ pass | 0 |  |
| `read-configuration/override-config` | ✅ pass | 0 |  |
| `read-configuration/with-variables` | ✅ pass | 0 |  |
| `run-user-commands/basic` | ✅ pass | 0 | Cleanup hardened: also removes the `deacon-devcontainer-features:` image the container ran. Re-run after the change. |
| `set-up/basic` | ✅ pass | 0 |  |
| `template-management/optional-paths` | ✅ pass | 0 |  |
| `template-management/templates-apply` | ✅ pass | 0 |  |
| `up/additional-mounts` | ✅ pass | 0 |  |
| `up/auto-forward` | ✅ pass | 0 |  |
| `up/basic-image` | ✅ pass | 0 |  |
| `up/compose-basic` | ✅ pass | 0 | Fixture fixed: `docker compose down -v` targeted the directory-named project, not deacon's `composeProjectName`, so both services, the network and the `postgres-data` volume stayed running. Now tears down the reported project, asserts `app` and `db` were running, and asserts nothing remains. Obsolete `version:` key dropped. |
| `up/compose-profiles` | ✅ pass | 0 | Fixture fixed: images pinned (`base:3.0.14-ubuntu26.04`, `axllent/mailpit:v1.35.1` replacing `schickling/mailcatcher:latest`, `nginx:1.27-alpine`), `nginx.conf` committed, project name from top-level `name: myapp` (the README's `.env` never existed), workspace mount `.` not `..`. exec.sh asserts `composeProjectName`, the exact running service set per profile, nginx serving the committed config, and an empty project after each teardown (the old bare `docker compose down` targeted the wrong project). |
| `up/configuration-output` | ⚠️ env | 1 | env: Feature blob download from `ghcr.io` redirects to `pkg-containers.githubusercontent.com`, which this host's proxy refuses (403). Not a deacon or fixture defect. Re-run where that host is reachable. (`git` Feature.) |
| `up/container-user-vs-remote-user` | ✅ pass | 0 |  |
| `up/dockerfile-build` | ⚠️ env | 1 | env: the Dockerfile runs `apk add`, and `dl-cdn.alpinelinux.org` is refused by this host's proxy (403). Not a deacon or fixture defect. |
| `up/dotfiles-integration` | ⚠️ env | 1 | env: Feature blob download from `ghcr.io` redirects to `pkg-containers.githubusercontent.com`, which this host's proxy refuses (403). Not a deacon or fixture defect. Re-run where that host is reachable. (`common-utils` Feature.) |
| `up/gpu-modes` | ✅ pass | 0 | Fixture fixed: `--gpu-mode all` on a host without GPUs left a `Created` container. Exit trap now sweeps by label. |
| `up/host-ca` | ✅ pass | 0 |  |
| `up/id-labels-reconnect` | ✅ pass | 0 |  |
| `up/image-metadata-merge` | ✅ pass | 0 | Fixture fixed: cleanup removed only the first labelled container; scenarios that change the config leave others (2 to 3 exited containers per run, plus `deacon-build:` images). Now removes every labelled container and the helper images they ran. |
| `up/initialize-command` | ✅ pass | 0 |  |
| `up/lifecycle-hooks` | ✅ pass | 0 |  |
| `up/override-command` | ✅ pass | 0 | Fixture fixed: cleanup removed only the first labelled container; scenarios that change the config leave others (2 to 3 exited containers per run, plus `deacon-build:` images). Now removes every labelled container and the helper images they ran. |
| `up/ports-config` | ✅ pass | 0 |  |
| `up/prebuild-mode` | ⚠️ env | 1 | env: Feature blob download from `ghcr.io` redirects to `pkg-containers.githubusercontent.com`, which this host's proxy refuses (403). Not a deacon or fixture defect. Re-run where that host is reachable. (`common-utils` Feature.) Exit trap now sweeps containers and helper images by label. |
| `up/remote-env-secrets` | ✅ pass | 0 |  |
| `up/remove-existing` | ✅ pass | 0 |  |
| `up/security-options` | ✅ pass | 0 |  |
| `up/skip-lifecycle` | ✅ pass | 0 |  |
| `up/up-exec-down` | ✅ pass | 0 | Fixture fixed: finished with plain `down`, which under `shutdownAction: stopContainer` only stops, so one exited container was left every run. Now ends with `down --remove`, asserts no container labelled `devcontainer.local_folder=<dir>` remains, and the exit trap does the same. README re-synced (it still described `--mount-workspace-git-root false`). |
| `up/update-remote-user-uid` | ❓ not-run | 2 | Exit 2 `NOT-RUN`: host user is root. deacon now builds the `-uid` image with `NEW_UID=0`, as the reference CLI does, and on this Alpine base the reference script rewrites `devuser` to uid 0, so a uid match as root would prove nothing (#1044). Fixture fixed: it used to fail with `expected container UID=0, got 5000`. Cleanup now removes every labelled container and its `deacon-build:` image (one leaked before). |
| `up/user-env-probe-modes` | ✅ pass | 0 | Fixture fixed: cleanup removed only the first labelled container; scenarios that change the config leave others (2 to 3 exited containers per run). Now removes every labelled container and the helper images they ran. |
| `up/wait-for` | ✅ pass | 0 | Fixture fixed: cleanup removed only the first labelled container; scenarios that change the config leave others (2 to 3 exited containers per run). Now removes every labelled container and the helper images they ran. |
| `up/with-features` | ⚠️ env | 1 | env: Feature blob download from `ghcr.io` redirects to `pkg-containers.githubusercontent.com`, which this host's proxy refuses (403). Not a deacon or fixture defect. Re-run where that host is reachable. (`common-utils` Feature.) Exit trap now sweeps containers and helper images by label. |
| `up/workspace-mount` | ✅ pass | 0 |  |
| `upgrade/basic` | ⚠️ env | 1 | env: Feature blob download from `ghcr.io` redirects to `pkg-containers.githubusercontent.com`, which this host's proxy refuses (403). Not a deacon or fixture defect. Re-run where that host is reachable. (`upgrade --dry-run` resolves the `git` Feature.) |

Targeted sweep: **2026-08-20** against `main` @ `f716920`, verifying the #179
self-cleaning change (every `up`/`build` `exec.sh` now removes its own workspace
artifacts from an `EXIT` trap). Nine canaries run end to end with the release
binary — `build/basic-dockerfile`, `build/compose-missing-service`,
`build/dockerfile-with-features`, `features/local-feature`, `up/basic-image`,
`up/compose-basic`, `up/dockerfile-build`, `up/host-ca`, `up/up-exec-down` — all
`✅ pass`, each leaving `git status` clean **and** no `.devcontainer-state/`,
`.devcontainer/build-cache/`, `.deacon/` or lockfile on disk. What the baseline
measured, before the change:

- The three directories #179 named no longer appear at all: #280 moved lifecycle
  markers, the build cache and the transient build context to `~/.deacon/`. The
  traps are a durable guard against a regression there, not a live cleanup.
- The one artifact still landing in the workspace is the **feature lockfile**.
  It is written beside the config and takes the config's leading dot, so a
  workspace-root `.devcontainer.json` yields a workspace-root
  `.devcontainer-lock.json` — a spelling #178's `.gitignore` did not match, so a
  bare `deacon build` on `build/dockerfile-with-features` dirtied `git status`.
  Both the traps and the `.gitignore` now cover all four spellings.
- Unrelated pre-existing gap, NOT fixed here: `up/up-exec-down` finishes with a
  plain `deacon down`, which per `shutdownAction: stopContainer` *stops* rather
  than removes, so it leaves one exited container behind. Removed by hand.

Targeted sweep: **2026-08-05** against `main` @ `a496609` + the #493 example
migration. The 13 rows that #488 had turned `⚠️ fixture` are `✅ pass` again. #493
moved each example's local Feature folders under `.devcontainer/` and re-spelled the
ids config-relative (`./.devcontainer/<dir>`) — no product code changed, so the
release binary under test is plain `a496609`. Measured on both CLIs:

- All **16** migrated configs exit 0 under `deacon read-configuration
  --include-features-configuration`, and all 16 exit 0 under the pinned reference
  CLI **0.87.0** on temp copies outside the repo. Before the migration the reference
  exited 1 with `Local file path parse error. Resolved path must be a child of the
  .devcontainer/ folder.` — verified old-vs-new for `features/local-feature`,
  `build/dockerfile-with-features` and `read-configuration/features-minimal`.
- All **13** canaries with an `exec.sh` were run end to end with Docker
  (`--mount-workspace-git-root false` for the `up`-based ones, per the monorepo rule);
  every asserted scenario passed, including the ordering assertions
  (`base,lib,app` and `charlie,alpha,bravo`).
- Two fixture defects surfaced that #488's error had been masking, both fixed here:
  `features/dependencies-and-ordering` and `features/dependency-ordering` named their
  `dependsOn` / `installsAfter` targets by bare metadata `id`. deacon resolves that
  spelling, but the reference rejects it (`Legacy feature 'base' not supported`), so
  both now use the config-relative path form that satisfies both CLIs.
- `features/parallel-install-demo` and `features/cache-reuse-hint` were deleted; `features/dependencies-and-ordering` has its own row above.

Last broad sweep: **2026-07-22** against `main` @ `3db4306` (post-#338/#339/#340/#341,
the merged-config base-image + lifecycle-`containerEnv` parity work) — all 91 canaries
run with the release binary. **87 pass, 3 fixture, 1 deacon-bug** on first pass; after the
fixes below, **all 91 pass**:

- `up/image-metadata-merge` — was **✗ deacon-bug**: a regression from #339. Warm
  `read-configuration --include-merged-configuration` (container already up, resolved by
  `--workspace-folder`) dropped the running container's image `devcontainer.metadata`
  label because #339's cold static FROM-base resolution ran *before* container discovery.
  Fixed in **PR #342** (container-first precedence); scenario 4 passes again. ✅
- `build/duplicate-tags` — was **⚠️ fixture** (stale after #330, `447b2ab`): deacon now
  emits `imageName` as an array to match the reference CLI, but the exec.sh asserted a bare
  string. Updated the assertion to the de-duplicated single-element array. ✅
- `up/up-exec-down` — was **⚠️ fixture**: the exec.sh passed `--mount-workspace-git-root
  false` to `up`/`exec` only. Since #273/#309 that flag governs the in-container workspace
  folder, but `run-user-commands`/`down` don't accept it, so they derived a different cwd →
  `chdir` rc 127. Dropped the flag so all four subcommands git-root-anchor consistently. ✅
  (Latent deacon inconsistency to follow up: `run-user-commands` lacks the
  `--mount-workspace-git-root` flag that `up`/`exec` have; the robust fix is to read the
  resolved container's `remoteWorkspaceFolder` instead of re-deriving cwd host-side.)
- `up/compose-profiles` — still **⚠️ fixture** (missing `nginx.conf`, unchanged baseline).
- `compose/multiple-compose-files`, `compose/multiservice-down` — transient environment
  (Docker address-pool exhaustion from leftover networks); pass cleanly after cleanup.

Prior sweep: **2026-07-20** against `main` @ `de5b045` (post-#318/#319) —
all 91 canaries run with the release binary. **90 pass, 1 fixture**. One was a real deacon bug
(`features/oci-digest-pin`), fixed in PR #321 and re-verified ✅ at `8179744`;
two were unclassified and have since been decided (both fixture-side):

- `features/oci-digest-pin` — was **✗ deacon bug** (a regression of #131), now
  **fixed and re-verified ✅** at `8179744` (PR #321). A digest-pinned ref
  round-tripped lossily: `FeatureRef::reference()` rejoined `name` + `version`
  with `:`, so a `version` of `sha256:<hex>` yielded `…/git:sha256:<hex>`,
  which re-parsed as name `git:sha256` + tag `<hex>` and requested
  `/v2/devcontainers/features/git:sha256/manifests/<hex>` → 404.
  `parse_name_and_tag` was never at fault — the lossy half was the *render*.
  Fixed by joining with `@` for a digest (`TemplateRef` had the same defect).
- `up/compose-profiles` — **⚠️ fixture**: `nginx.conf` is referenced by
  `docker-compose.yml` but was never committed, so Docker auto-creates it as a
  *directory* and the bind mount fails ("not a directory"). Add the file.
- `exec/container-id-targeting` and `up/prebuild-mode` — both were **❓
  unclassified**; semantics have since been decided and both now **✅ pass**.
  Neither was a deacon regression:
  - `exec/container-id-targeting`: `--container-id` names a *container*, not a
    *workspace*, so no config is loaded and `remoteEnv`/`remoteUser` do not
    apply. The example's own README already documented exactly this; the
    `exec.sh` had drifted from it. Script realigned, plus a contrast step
    showing `remoteEnv` applying via `--workspace-folder`. A fuller
    `--container-id` (recovering merged config from `devcontainer.metadata`,
    as `set-up` and `read-configuration` already do) first requires deacon to
    *write* that label — it currently inherits the base image's verbatim and
    emits none of its own. Tracked in issue #322.
  - `up/prebuild-mode`: `vscode` DOES exist (created by the common-utils
    feature, uid 1000) and has passwordless sudo. Lifecycle correctly ran as
    `remoteUser`; the example simply omitted `sudo` on `apt-get`. Same defect
    class as the `up/lifecycle-hooks` fixture fix (#151). Fixed in the example.

Sweep hygiene note: canaries left 9 stray `*devcontainer-lock.json` files and
(via the missing `nginx.conf`) one root-owned directory in the working tree.
Removed by hand; `exec.sh` cleanup is incomplete for those examples.
(The lockfile half of this is resolved as of the 2026-08-20 sweep above — every
`up`/`build` `exec.sh` now removes its own lockfile from its `EXIT` trap, #179.)

Prior sweep: 2026-05-29 (against `main` including PRs #129/#131/#132/#134/#139/
#143/#144/#145 and #147/#148/#149/#150/#151), when every row was ✅. A later
pass added Tier 1–3 **coverage** canaries (compose `down`, feature dependency
ordering, local / contributed-option features, lockfile, `outdated`/`upgrade`,
`config substitute`, `doctor`, `runServices`, workspace-trust) — one of which
surfaced the compose-`stopCompose` fix (#153). The four top-level runners
(`build/`, `exec/`, `read-configuration/`, `up/`) just iterate their children
and aren't listed.

| Canary | Status | Verified | Notes |
|---|---|---|---|
| build/basic-dockerfile | ✅ pass | 2026-12-14 `30d0579` | #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| build/buildkit-gated-feature | ✅ pass | 2026-12-14 `30d0579` | needs debian base + `build.dockerfile` (#129) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| build/compose-missing-service | ✅ pass | 2026-12-14 `30d0579` | asserts error #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| build/compose-service-target | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. |
| build/compose-unsupported-flags | ✅ pass | 2026-12-14 `30d0579` | asserts errors (`--push`/`--output`) |
| build/compose-with-features | ✅ pass | 2026-12-14 `30d0579` | compose+features build (#139) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| build/dockerfile-with-features | ✅ pass | 2026-12-14 `30d0579` | feature layering (#129) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| build/duplicate-tags | ✅ pass | 2026-12-14 `30d0579` | tag de-dup (#129); exec.sh updated to assert `imageName` array form (#330) |
| build/image-reference | ✅ pass | 2026-12-14 `30d0579` |  |
| build/image-reference-with-features | ✅ pass | 2026-12-14 `30d0579` | image-ref+features (#134) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| build/invalid-config-name | ✅ pass | 2026-12-14 `30d0579` | asserts error |
| build/multi-tags-and-labels | ✅ pass | 2026-12-14 `30d0579` |  |
| build/output-archive | ✅ pass | 2026-12-14 `30d0579` |  |
| build/platform-and-cache | ✅ pass | 2026-12-14 `30d0579` |  |
| build/push | ✅ pass | 2026-12-14 `30d0579` | push denial expected w/o registry (allow-fail) |
| build/push-output-conflict | ✅ pass | 2026-12-14 `30d0579` | asserts error |
| build/secrets-and-ssh | ✅ pass | 2026-12-14 `30d0579` | ssh needs `SSH_AUTH_SOCK` (allow-fail) |
| build/unwritable-output | ❓ not-run | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. asserts error |
| compose/multiple-compose-files | ✅ pass | 2026-12-14 `30d0579` |  |
| compose/multiservice-down | ✅ pass | 2026-12-14 `30d0579` | compose `down`/`stopCompose` + `--remove`/`--volumes`; needs the `stop_project` fix (#153). `runServices` dropped — unset now brings up ALL services (#156, PR #157) |
| compose/run-services | ✅ pass | 2026-12-14 `30d0579` | `runServices` selectivity (app+worker up, idle down) (new) |
| configuration/extends-chain-cycle | ✅ pass | 2026-12-14 `30d0579` | asserts cycle errors |
| configuration/secrets-declarative | ✅ pass | 2026-12-14 `30d0579` |  |
| configuration/substitute | ✅ pass | 2026-12-14 `30d0579` | `config substitute`: localEnv/localWorkspaceFolderBasename, `--dry-run` (new) |
| configuration/workspace-trust | ✅ pass | 2026-12-14 `30d0579` | host `initializeCommand` trust gate: `DEACON_NO_PROMPT` denies, `--trust-workspace` allows (new) |
| doctor/diagnostics | ✅ pass | 2026-12-14 `30d0579` | plain `doctor`, `--json`, `--bundle` (new) |
| doctor/gpu-host-requirements | ✅ pass | 2026-12-14 `30d0579` |  |
| doctor/host-requirements-failure | ✅ pass | 2026-12-14 `30d0579` |  |
| down/basic | ✅ pass | 2026-12-14 `30d0579` | `--all` now sweeps by `devcontainer.local_folder` + idempotent down on gone container (#147) |
| exec/container-id-targeting | ✅ pass | 2026-12-14 `30d0579` | 2026-12-14: assertion flipped after #322 (`--container-id` now recovers `remoteEnv`/`remoteUser` from `devcontainer.metadata`); see the full-sweep table. Earlier: **Semantics decided:** `--container-id` names a container, not a workspace — no config is loaded, so `remoteEnv`/`remoteUser` do NOT apply. The example README always said this ("bypasses workspace/config discovery entirely"); `exec.sh` had drifted. Script realigned + contrast step added. Fuller recovery via `devcontainer.metadata` needs deacon to write that label: issue #322. |
| exec/exit-code-handling | ✅ pass | 2026-12-14 `30d0579` | baked `--mount-workspace-git-root false` (#149) |
| exec/id-label-targeting | ✅ pass | 2026-12-14 `30d0579` | non-spec `containerLabels`→`runArgs --label`; git-root mount flag (#149) |
| exec/interactive-pty | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. |
| exec/non-interactive-streaming | ✅ pass | 2026-12-14 `30d0579` | PTY-on-non-tty + JSON stream fixes (#148); `xxd`→`od`, git-root flag (#149) |
| exec/remote-env-variables | ✅ pass | 2026-12-14 `30d0579` | git-root mount flag (#149) |
| exec/remote-user-execution | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. git-root mount flag (#149) |
| exec/user-env-probe-modes | ✅ pass | 2026-12-14 `30d0579` | camelCase `--default-user-env-probe` values (#148); git-root flag (#149) |
| exec/workspace-folder-discovery | ✅ pass | 2026-12-14 `30d0579` | git-root mount flag (#149) |
| features/contributed-options | ✅ pass | 2026-12-14 `30d0579` | feature-contributed mount/entrypoint/init/capAdd reach the container (new) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/dependency-ordering | ✅ pass | 2026-12-14 `30d0579` | auto install order via `installsAfter`+`dependsOn` (no override); now uses local-path `dependsOn` form `./feature-lib` (#155, PR #158) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/feature-contributed-lifecycle | ✅ pass | 2026-12-14 `30d0579` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/feature-env-injection | ✅ pass | 2026-12-14 `30d0579` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/local-feature | ✅ pass | 2026-12-14 `30d0579` | local `./` feature install + option override (new) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| features/lockfile | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. lockfile generate / `--frozen-lockfile` pass + mismatch fail; needs ghcr (new) |
| features/oci-digest-pin | ✅ pass | 2026-12-14 `30d0579` | digest ref round-trip regression of #131, fixed in PR #321 (`reference()` now joins a digest with `@`); re-verified green post-merge. |
| features/option-sanitization | ✅ pass | 2026-12-14 `30d0579` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/override-install-order | ✅ pass | 2026-12-14 `30d0579` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| observability/json-logs | ✅ pass | 2026-12-14 `30d0579` | Output Streams Contract: `--log-format json` stdout=1 JSON doc, stderr=JSON log lines, no log leakage to stdout; hermetic (read-configuration, no Docker) (new) |
| outdated/basic | ✅ pass | 2026-12-14 `30d0579` | `outdated --output json` + `--fail-on-outdated`; needs ghcr (new) |
| read-configuration/basic | ✅ pass | 2026-12-14 `30d0579` |  |
| read-configuration/compose | ✅ pass | 2026-12-14 `30d0579` |  |
| read-configuration/extends-chain | ✅ pass | 2026-12-14 `30d0579` |  |
| read-configuration/features-additional | ✅ pass | 2026-12-14 `30d0579` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| read-configuration/features-minimal | ✅ pass | 2026-12-14 `30d0579` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| read-configuration/id-labels-and-devcontainerId | ✅ pass | 2026-12-14 `30d0579` |  |
| read-configuration/legacy-normalization | ✅ pass | 2026-12-14 `30d0579` |  |
| read-configuration/named-config-search | ✅ pass | 2026-12-14 `30d0579` |  |
| read-configuration/override-config | ✅ pass | 2026-12-14 `30d0579` | switched overlay demo to `--merge-config` (#285: `--override-config` now replaces) |
| read-configuration/with-variables | ✅ pass | 2026-12-14 `30d0579` |  |
| run-user-commands/basic | ✅ pass | 2026-12-14 `30d0579` | prebuild (#130) + feature lifecycle (#140) |
| set-up/basic | ✅ pass | 2026-12-14 `30d0579` |  |
| template-management/optional-paths | ✅ pass | 2026-12-14 `30d0579` |  |
| up/additional-mounts | ✅ pass | 2026-12-14 `30d0579` |  |
| up/auto-forward | ✅ pass | 2026-12-14 `30d0579` | `--auto-forward` loopback reach + multi-container collision-free (015) |
| up/basic-image | ✅ pass | 2026-12-14 `30d0579` | #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/compose-basic | ✅ pass | 2026-12-14 `30d0579` | #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/compose-profiles | ✅ pass | 2026-12-14 `30d0579` | Was ⚠️ fixture (missing `nginx.conf`). Fixed 2026-12-14: `nginx.conf` committed, images pinned, assertions added. |
| up/configuration-output | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. base switched alpine→debian:bookworm-slim (git feature needs bash) (#151) |
| up/container-user-vs-remote-user | ✅ pass | 2026-12-14 `30d0579` |  |
| up/dockerfile-build | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/dotfiles-integration | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. repo URL `codespaces/dotfiles` (404)→`holman/dotfiles` (#151); `~` target-path expansion (#150) |
| up/gpu-modes | ✅ pass | 2026-12-27 PR #971 branch | GPU only when the configuration asks: `none`, `detect` and `all` all create this no-`hostRequirements.gpu` config's container without a GPU (`DeviceRequests` null under `all`), and `detect` prints no GPU message. Run on a no-GPU Docker host. |
| up/host-ca | ✅ pass | 2026-12-14 `30d0579` | `--inject-host-ca` explicit bundle; debian-slim → env-var-only fallback (no `ca-certificates`), canonical bundle + CA env vars present (016) #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/id-labels-reconnect | ✅ pass | 2026-12-14 `30d0579` | full-ID on reconnect (#143) |
| up/image-metadata-merge | ✅ pass | 2026-12-14 `30d0579` | scenario 4 (warm read-config) regressed by #339, fixed in PR #342 (container-first metadata resolution) |
| up/initialize-command | ✅ pass | 2026-12-23 (branch `claude/trust-opt-in`, #892) | new scenario 0: gate off by default runs the hook; 1–4 in `allowlist` mode; 5 `DEACON_NO_PROMPT=1` deny |
| up/lifecycle-hooks | ✅ pass | 2026-12-14 `30d0579` | non-existent `devuser`→root (apt needs root); array hooks→argv `["bash","-c",…]` (#151) |
| up/override-command | ✅ pass | 2026-12-14 `30d0579` |  |
| up/ports-config | ✅ pass | 2026-12-14 `30d0579` |  |
| up/prebuild-mode | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. **Fixture bug, deacon correct.** `vscode` DOES exist (created by common-utils, uid 1000) and has passwordless sudo; lifecycle correctly runs as `remoteUser`, and the example just omitted `sudo` on `apt-get`. Same defect class as the lifecycle-hooks fix (#151). Fixed with `sudo`, keeping `remoteUser: vscode` per the README. |
| up/remote-env-secrets | ✅ pass | 2026-12-14 `30d0579` |  |
| up/remove-existing | ✅ pass | 2026-12-14 `30d0579` | full-ID reuse (#143) |
| up/security-options | ✅ pass | 2026-12-14 `30d0579` |  |
| up/skip-lifecycle | ✅ pass | 2026-12-14 `30d0579` |  |
| up/up-exec-down | ✅ pass | 2026-12-14 `30d0579` | compound-flow up→exec→run-user-commands→down by --workspace-folder (#187 configHash fix); exec.sh drops `--mount-workspace-git-root false` so all four subcommands anchor consistently (run-user-commands/down lack the flag) #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/update-remote-user-uid | ❓ not-run | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. |
| up/user-env-probe-modes | ✅ pass | 2026-12-14 `30d0579` |  |
| up/wait-for | ✅ pass | 2026-12-14 `30d0579` |  |
| up/with-features | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. canary python fix (#144) |
| up/workspace-mount | ✅ pass | 2026-12-14 `30d0579` |  |
| upgrade/basic | ⚠️ env | 2026-12-14 `30d0579` | 2026-12-14: see the full-sweep table above. `upgrade --dry-run` + lockfile write; needs ghcr (new) |
