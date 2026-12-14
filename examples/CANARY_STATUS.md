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
- `❓ unverified` — not evaluated this cycle.

Targeted sweep: **2026-12-14** on `cursor/024-examples-docs-governance-9556` @ `b43f3f3` plus the spec 024 working tree. Candidate binary `target/release/deacon` (`deacon 0.5.0`), not a release archive. `docker info` failed (no daemon), so every Docker-backed canary is **❓ not-run**. Hermetic scripts that were executed:

| Example | Status | Notes |
|---|---|---|
| `doctor/host-requirements` | ✅ pass | 2026-12-14 `123771d`+review fixes, release binary, run twice. Text headings, JSON fields (`cli_version`, `host_os`, `docker_info`, `disk_space`, `resources`, `config_discovery`) and zip bundle. |
| `template-management/minimal-template` | ✅ pass | Covered by `templates-apply/exec.sh` (manifest check plus apply). The directory holds no `exec.sh` so apply copies only template content. |
| `template-management/template-with-options` | ✅ pass | Covered by `templates-apply/exec.sh` (option schema, substitution, apply). No `exec.sh` of its own. |
| `template-management/templates-apply` | ✅ pass | 2026-12-14 `123771d`+review fixes, run twice. Asserts substituted values (defaults, `my-awesome-app`, `updated-project`), no overwrite without `--force`, `--dry-run` writes nothing, invalid enum/boolean exit non-zero, minimal-template apply. |
| `features/lockfile-demo` | ✅ pass | Lockfile shape plus `read-configuration`. No registry. |
| `features/dependencies-and-ordering` | ✅ pass | `read-configuration` names feature-a/b/c. `features plan` is not a deacon command. |
| `read-configuration/basic` | ✅ pass | Representative existing hermetic canary. |
| `cli/custom-container-name` | ❓ not-run | `exec.sh` exits 2 when Docker is absent. Not a product result. |
| `cli/port-forwarding` | ✅ pass | 2026-12-14 `123771d`+review fixes, Docker 29.9.3, run twice. Merged `forwardPorts` for `--forward-port`; `--auto-forward` forwarder answers HTTP 200 on a host port and is gone after `down`. |
| `compose/multiservice-basic` | ✅ pass | 2026-12-14 same run, twice. Compose-project-scoped cleanup; `down --remove --volumes` leaves no app/redis container or volume; `exec` ping and env check to redis. |
| `compose/port-events` | ✅ pass | 2026-12-14 same run, twice. `up --ports-events` returns and prints `PORT_EVENT:` for 8080; port published; `down` leaves nothing. |
| Remaining advertised Docker canaries | ❓ not-run | Not re-run. Older ✅ rows below are for their recorded commits, not for this binary. |

Packaged `v0.5.0` archive canaries: **❓ not-run**.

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
| build/basic-dockerfile | ✅ pass | 2026-08-20 `f716920` | #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| build/buildkit-gated-feature | ✅ pass | 2026-08-05 `a496609` | needs debian base + `build.dockerfile` (#129) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| build/compose-missing-service | ✅ pass | 2026-08-20 `f716920` | asserts error #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| build/compose-service-target | ✅ pass | 2026-07-20 `de5b045` |  |
| build/compose-unsupported-flags | ✅ pass | 2026-07-20 `de5b045` | asserts errors (`--push`/`--output`) |
| build/compose-with-features | ✅ pass | 2026-08-05 `a496609` | compose+features build (#139) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| build/dockerfile-with-features | ✅ pass | 2026-08-20 `f716920` | feature layering (#129) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| build/duplicate-tags | ✅ pass | 2026-07-22 `3db4306` | tag de-dup (#129); exec.sh updated to assert `imageName` array form (#330) |
| build/image-reference | ✅ pass | 2026-07-20 `de5b045` |  |
| build/image-reference-with-features | ✅ pass | 2026-08-05 `a496609` | image-ref+features (#134) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| build/invalid-config-name | ✅ pass | 2026-07-20 `de5b045` | asserts error |
| build/multi-tags-and-labels | ✅ pass | 2026-07-20 `de5b045` |  |
| build/output-archive | ✅ pass | 2026-07-20 `de5b045` |  |
| build/platform-and-cache | ✅ pass | 2026-07-20 `de5b045` |  |
| build/push | ✅ pass | 2026-07-20 `de5b045` | push denial expected w/o registry (allow-fail) |
| build/push-output-conflict | ✅ pass | 2026-07-20 `de5b045` | asserts error |
| build/secrets-and-ssh | ✅ pass | 2026-07-20 `de5b045` | ssh needs `SSH_AUTH_SOCK` (allow-fail) |
| build/unwritable-output | ✅ pass | 2026-07-20 `de5b045` | asserts error |
| compose/multiple-compose-files | ✅ pass | 2026-07-20 `de5b045` |  |
| compose/multiservice-down | ✅ pass | 2026-07-20 `de5b045` | compose `down`/`stopCompose` + `--remove`/`--volumes`; needs the `stop_project` fix (#153). `runServices` dropped — unset now brings up ALL services (#156, PR #157) |
| compose/run-services | ✅ pass | 2026-07-20 `de5b045` | `runServices` selectivity (app+worker up, idle down) (new) |
| configuration/extends-chain-cycle | ✅ pass | 2026-07-20 `de5b045` | asserts cycle errors |
| configuration/secrets-declarative | ✅ pass | 2026-07-20 `de5b045` |  |
| configuration/substitute | ✅ pass | 2026-07-20 `de5b045` | `config substitute`: localEnv/localWorkspaceFolderBasename, `--dry-run` (new) |
| configuration/workspace-trust | ✅ pass | 2026-07-20 `de5b045` | host `initializeCommand` trust gate: `DEACON_NO_PROMPT` denies, `--trust-workspace` allows (new) |
| doctor/diagnostics | ✅ pass | 2026-07-20 `de5b045` | plain `doctor`, `--json`, `--bundle` (new) |
| doctor/gpu-host-requirements | ✅ pass | 2026-07-20 `de5b045` |  |
| doctor/host-requirements-failure | ✅ pass | 2026-07-20 `de5b045` |  |
| down/basic | ✅ pass | 2026-07-20 `de5b045` | `--all` now sweeps by `devcontainer.local_folder` + idempotent down on gone container (#147) |
| exec/container-id-targeting | ✅ pass | 2026-07-20 `8179744` | **Semantics decided:** `--container-id` names a container, not a workspace — no config is loaded, so `remoteEnv`/`remoteUser` do NOT apply. The example README always said this ("bypasses workspace/config discovery entirely"); `exec.sh` had drifted. Script realigned + contrast step added. Fuller recovery via `devcontainer.metadata` needs deacon to write that label: issue #322. |
| exec/exit-code-handling | ✅ pass | 2026-07-20 `de5b045` | baked `--mount-workspace-git-root false` (#149) |
| exec/id-label-targeting | ✅ pass | 2026-07-20 `de5b045` | non-spec `containerLabels`→`runArgs --label`; git-root mount flag (#149) |
| exec/interactive-pty | ✅ pass | 2026-07-20 `de5b045` |  |
| exec/non-interactive-streaming | ✅ pass | 2026-07-20 `de5b045` | PTY-on-non-tty + JSON stream fixes (#148); `xxd`→`od`, git-root flag (#149) |
| exec/remote-env-variables | ✅ pass | 2026-07-20 `de5b045` | git-root mount flag (#149) |
| exec/remote-user-execution | ✅ pass | 2026-07-20 `de5b045` | git-root mount flag (#149) |
| exec/user-env-probe-modes | ✅ pass | 2026-07-20 `de5b045` | camelCase `--default-user-env-probe` values (#148); git-root flag (#149) |
| exec/workspace-folder-discovery | ✅ pass | 2026-07-20 `de5b045` | git-root mount flag (#149) |
| features/contributed-options | ✅ pass | 2026-08-05 `a496609` | feature-contributed mount/entrypoint/init/capAdd reach the container (new) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/dependency-ordering | ✅ pass | 2026-08-05 `a496609` | auto install order via `installsAfter`+`dependsOn` (no override); now uses local-path `dependsOn` form `./feature-lib` (#155, PR #158) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/feature-contributed-lifecycle | ✅ pass | 2026-08-05 `a496609` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/feature-env-injection | ✅ pass | 2026-08-05 `a496609` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/local-feature | ✅ pass | 2026-08-20 `f716920` | local `./` feature install + option override (new) #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| features/lockfile | ✅ pass | 2026-07-20 `de5b045` | lockfile generate / `--frozen-lockfile` pass + mismatch fail; needs ghcr (new) |
| features/oci-digest-pin | ✅ pass | 2026-07-20 `8179744` | digest ref round-trip regression of #131, fixed in PR #321 (`reference()` now joins a digest with `@`); re-verified green post-merge. |
| features/option-sanitization | ✅ pass | 2026-08-05 `a496609` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| features/override-install-order | ✅ pass | 2026-08-05 `a496609` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| observability/json-logs | ✅ pass | 2026-07-20 `de5b045` | Output Streams Contract: `--log-format json` stdout=1 JSON doc, stderr=JSON log lines, no log leakage to stdout; hermetic (read-configuration, no Docker) (new) |
| outdated/basic | ✅ pass | 2026-07-20 `de5b045` | `outdated --output json` + `--fail-on-outdated`; needs ghcr (new) |
| read-configuration/basic | ✅ pass | 2026-07-20 `de5b045` |  |
| read-configuration/compose | ✅ pass | 2026-07-20 `de5b045` |  |
| read-configuration/extends-chain | ✅ pass | 2026-07-20 `de5b045` |  |
| read-configuration/features-additional | ✅ pass | 2026-08-05 `a496609` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| read-configuration/features-minimal | ✅ pass | 2026-08-05 `a496609` | #493 moved the local Features under `.devcontainer/` and re-spelled the ids config-relative; deacon **and** the reference CLI 0.87.0 both accept the new layout (both exited 1 before). |
| read-configuration/id-labels-and-devcontainerId | ✅ pass | 2026-07-20 `de5b045` |  |
| read-configuration/legacy-normalization | ✅ pass | 2026-07-20 `de5b045` |  |
| read-configuration/named-config-search | ✅ pass | 2026-07-20 `de5b045` |  |
| read-configuration/override-config | ✅ pass | 2026-07-20 `de5b045` | switched overlay demo to `--merge-config` (#285: `--override-config` now replaces) |
| read-configuration/with-variables | ✅ pass | 2026-07-20 `de5b045` |  |
| run-user-commands/basic | ✅ pass | 2026-07-20 `de5b045` | prebuild (#130) + feature lifecycle (#140) |
| set-up/basic | ✅ pass | 2026-07-20 `de5b045` |  |
| template-management/optional-paths | ✅ pass | 2026-07-20 `de5b045` |  |
| up/additional-mounts | ✅ pass | 2026-07-20 `de5b045` |  |
| up/auto-forward | ✅ pass | 2026-07-20 `de5b045` | `--auto-forward` loopback reach + multi-container collision-free (015) |
| up/basic-image | ✅ pass | 2026-08-20 `f716920` | #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/compose-basic | ✅ pass | 2026-08-20 `f716920` | #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/compose-profiles | ⚠️ fixture | 2026-07-20 `de5b045` | `nginx.conf` referenced by docker-compose.yml but never committed → docker makes a dir, bind mount fails. Not a deacon bug. |
| up/configuration-output | ✅ pass | 2026-07-20 `de5b045` | base switched alpine→debian:bookworm-slim (git feature needs bash) (#151) |
| up/container-user-vs-remote-user | ✅ pass | 2026-07-20 `de5b045` |  |
| up/dockerfile-build | ✅ pass | 2026-08-20 `f716920` | #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/dotfiles-integration | ✅ pass | 2026-07-20 `de5b045` | repo URL `codespaces/dotfiles` (404)→`holman/dotfiles` (#151); `~` target-path expansion (#150) |
| up/gpu-modes | ✅ pass | 2026-07-20 `de5b045` | GPU `all` failure expected on non-GPU hosts (tolerated) |
| up/host-ca | ✅ pass | 2026-08-20 `f716920` | `--inject-host-ca` explicit bundle; debian-slim → env-var-only fallback (no `ca-certificates`), canonical bundle + CA env vars present (016) #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/id-labels-reconnect | ✅ pass | 2026-07-20 `de5b045` | full-ID on reconnect (#143) |
| up/image-metadata-merge | ✅ pass | 2026-07-22 `3db4306` | scenario 4 (warm read-config) regressed by #339, fixed in PR #342 (container-first metadata resolution) |
| up/initialize-command | ✅ pass | 2026-07-20 `de5b045` |  |
| up/lifecycle-hooks | ✅ pass | 2026-07-20 `de5b045` | non-existent `devuser`→root (apt needs root); array hooks→argv `["bash","-c",…]` (#151) |
| up/override-command | ✅ pass | 2026-07-20 `de5b045` |  |
| up/ports-config | ✅ pass | 2026-07-20 `de5b045` |  |
| up/prebuild-mode | ✅ pass | 2026-07-20 `8179744` | **Fixture bug, deacon correct.** `vscode` DOES exist (created by common-utils, uid 1000) and has passwordless sudo; lifecycle correctly runs as `remoteUser`, and the example just omitted `sudo` on `apt-get`. Same defect class as the lifecycle-hooks fix (#151). Fixed with `sudo`, keeping `remoteUser: vscode` per the README. |
| up/remote-env-secrets | ✅ pass | 2026-07-20 `de5b045` |  |
| up/remove-existing | ✅ pass | 2026-07-20 `de5b045` | full-ID reuse (#143) |
| up/security-options | ✅ pass | 2026-07-20 `de5b045` |  |
| up/skip-lifecycle | ✅ pass | 2026-07-20 `de5b045` |  |
| up/up-exec-down | ✅ pass | 2026-08-20 `f716920` | compound-flow up→exec→run-user-commands→down by --workspace-folder (#187 configHash fix); exec.sh drops `--mount-workspace-git-root false` so all four subcommands anchor consistently (run-user-commands/down lack the flag) #179 self-clean verified: no `.devcontainer-state/` / `.devcontainer/build-cache/` / `.deacon/` / lockfile residue after the run. |
| up/update-remote-user-uid | ✅ pass | 2026-07-20 `de5b045` |  |
| up/user-env-probe-modes | ✅ pass | 2026-07-20 `de5b045` |  |
| up/wait-for | ✅ pass | 2026-07-20 `de5b045` |  |
| up/with-features | ✅ pass | 2026-07-20 `de5b045` | canary python fix (#144) |
| up/workspace-mount | ✅ pass | 2026-07-20 `de5b045` |  |
| upgrade/basic | ✅ pass | 2026-07-20 `de5b045` | `upgrade --dry-run` + lockfile write; needs ghcr (new) |
