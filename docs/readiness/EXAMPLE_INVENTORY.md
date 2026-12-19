# Example inventory

Measured 2026-12-14 on `cursor/024-examples-docs-governance-9556`. The
"Canary 2026-12-14" column is the full Docker sweep of every `exec.sh` on
`main` @ `30d0579` (release-profile build, SHA-256 `64528d1c…`, Docker Engine
29.9.3), detailed per row in [CANARY_STATUS.md](../../examples/CANARY_STATUS.md):
**87 pass, 10 env (blocked network or root host), 2 not-run, 0 deacon bug.**
Fixture defects found by that sweep were fixed in the same change.
115 `examples/<area>/<name>` directories were inventoried; 101 remain after the removals below. An example is advertised when it is in the marketed index and has `exec.sh`.
Directories with no honest `exec.sh` are deleted, not demoted: constitution IX has no unadvertised tier.

Removed in the review follow-up: **14** (13 fixtures without `exec.sh`, plus `features/cache-reuse-hint`). Directories without `exec.sh`: **0**, except the two template directories (those holding `devcontainer-template.json`), which are covered by the sibling `template-management/templates-apply` canary.

| Path | README | exec.sh | Advertised | Disposition | Canary 2026-12-14 | Rationale |
|---|---|---|---|---|---|---|
| `examples/build/basic-dockerfile` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/buildkit-gated-feature` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/compose-missing-service` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/compose-service-target` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/build/compose-unsupported-flags` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/compose-with-features` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/dockerfile-with-features` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/duplicate-tags` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/image-reference` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/image-reference-with-features` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/invalid-config-name` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/multi-tags-and-labels` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/output-archive` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/platform-and-cache` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/push` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/push-output-conflict` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/secrets-and-ssh` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/build/unwritable-output` | yes | yes | yes | `complete` | NOT-RUN | Existing canary. |
| `examples/cli/custom-container-name` | yes | yes | yes | `complete` | pass | Consumer `up --container-name` demo. exec.sh runs every README scenario (generated name, custom name, reuse, recreate, `down --remove`, invalid name). |
| `examples/cli/port-forwarding` | yes | yes | yes | `complete` | pass | Consumer `--forward-port` demo. Image pinned to nginx:1.27-alpine. |
| `examples/compose/multiple-compose-files` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/compose/multiservice-basic` | yes | yes | yes | `complete` | pass | Consumer compose demo. alpine:latest pinned to alpine:3.18. Cleanup uses down --remove because shutdownAction is stopCompose. |
| `examples/compose/multiservice-down` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/compose/port-events` | yes | yes | yes | `complete` | pass | Compose up/down canary. --ports-events streams and is not held open. alpine:latest pinned to alpine:3.18. |
| `examples/compose/run-services` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/configuration/basic` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Covered by the `read-configuration/basic` canary. |
| `examples/configuration/extends-chain` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Covered by the `read-configuration/extends-chain` canary. |
| `examples/configuration/extends-chain-cycle` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/configuration/nested-variables` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Covered by the parity substitution scenarios (`parity/cases/read-configuration.json`) and the `configuration/substitute` canary. |
| `examples/configuration/secrets-declarative` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/configuration/substitute` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/configuration/with-variables` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Covered by the `read-configuration/with-variables` canary. |
| `examples/configuration/workspace-trust` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/container-lifecycle/advanced` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Lifecycle order is covered by the parity behavior "Lifecycle hooks run in spec order" (6 scenarios in `parity/SPEC_STATUS.md`). |
| `examples/container-lifecycle/basic` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Lifecycle order is covered by the parity behavior "Lifecycle hooks run in spec order" (6 scenarios). |
| `examples/container-lifecycle/execution-order` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Lifecycle order is covered by the parity behavior "Lifecycle hooks run in spec order" (6 scenarios). |
| `examples/container-lifecycle/non-blocking-and-skip` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). `--skip-non-blocking-commands` and `waitFor` are covered by `parity/cases/up.json` and `parity/cases/run-user-commands.json`, plus the `up/skip-lifecycle` and `up/wait-for` canaries. |
| `examples/container-lifecycle/progress-events` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Covered by `crates/deacon/tests/integration_progress.rs`. |
| `examples/container-lifecycle/redaction` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Covered by `crates/deacon/tests/integration_up_secrets_redaction.rs`. |
| `examples/container-lifecycle/with-variables` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Lifecycle order is covered by the parity behavior "Lifecycle hooks run in spec order" (6 scenarios); substitution by the parity substitution scenarios. |
| `examples/doctor/diagnostics` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/doctor/gpu-host-requirements` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/doctor/host-requirements` | yes | yes | yes | `complete` | pass | Hermetic doctor canary (text, JSON, bundle). Config passed with --config because it is not in a discovery path. |
| `examples/doctor/host-requirements-failure` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/down/basic` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/exec/container-id-targeting` | yes | yes | yes | `complete` | pass | Existing canary. Assertion updated for #322 (`--container-id` recovers config from `devcontainer.metadata`). |
| `examples/exec/exit-code-handling` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/exec/id-label-targeting` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/exec/interactive-pty` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/exec/non-interactive-streaming` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/exec/remote-env-variables` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/exec/remote-user-execution` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/exec/user-env-probe-modes` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/exec/workspace-folder-discovery` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/cache-reuse-hint` | no | no | no | `remove` | — | Deleted. Its subject (cache reuse) was no longer exercised; it was two `read-configuration` calls. |
| `examples/features/contributed-options` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/dependencies-and-ordering` | yes | yes | yes | `complete` | pass | Hermetic read-configuration canary. features plan is out of scope; install order stays on features/dependency-ordering. |
| `examples/features/dependency-ordering` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/feature-contributed-lifecycle` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/feature-env-injection` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/local-feature` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/lockfile` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/features/lockfile-demo` | yes | yes | yes | `complete` | pass | Hermetic lockfile-shape plus read-configuration. Does not call the registry. upgrade/outdated are documented, not run. |
| `examples/features/oci-digest-pin` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/option-sanitization` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/override-install-order` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/features/parallel-install-demo` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Obsolete: its only command was `deacon features plan`, which is not a deacon command. |
| `examples/observability/json-logs` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/outdated/basic` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/basic` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/compose` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/extends-chain` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/features-additional` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/features-minimal` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/id-labels-and-devcontainerId` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/legacy-normalization` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/named-config-search` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/override-config` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/read-configuration/with-variables` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/registry/authentication` | no | no | no | `remove` | — | Deleted (constitution IX: complete or delete). Obsolete: it documented registry flows (`features pull`/`publish`) that are not deacon commands. Registry credentials for consumer pulls are now documented in [docs/REGISTRY_AUTH.md](../REGISTRY_AUTH.md). |
| `examples/run-user-commands/basic` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/set-up/basic` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/template-management/minimal-template` | yes | no | no | `complete` | no exec.sh (covered by `templates-apply`) | Template directory: no `exec.sh` (it would be copied into users' projects). Covered by the `templates-apply` canary (manifest check plus apply). |
| `examples/template-management/optional-paths` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/template-management/template-with-options` | yes | no | no | `complete` | no exec.sh (covered by `templates-apply`) | Template directory: no `exec.sh`. Covered by the `templates-apply` canary (option schema plus apply). |
| `examples/template-management/templates-apply` | yes | yes | yes | `complete` | pass | Hermetic apply/options/second apply/force/dry-run against temp dirs. README log lines are not asserted. |
| `examples/up/additional-mounts` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/auto-forward` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/basic-image` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/compose-basic` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/compose-profiles` | yes | yes | yes | `complete` | pass | Completed 2026-12-14: `nginx.conf` committed, images pinned (no `:latest`), per-profile service assertions and teardown checks. |
| `examples/up/configuration-output` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/up/container-user-vs-remote-user` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/dockerfile-build` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/up/dotfiles-integration` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/up/gpu-modes` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/host-ca` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/id-labels-reconnect` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/image-metadata-merge` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/initialize-command` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/lifecycle-hooks` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/override-command` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/ports-config` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/prebuild-mode` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/up/remote-env-secrets` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/remove-existing` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/security-options` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/skip-lifecycle` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/up-exec-down` | yes | yes | yes | `complete` | pass | Existing canary. Ends with `down --remove` and asserts no labelled container remains (plain `down` left a stopped container). |
| `examples/up/update-remote-user-uid` | yes | yes | yes | `complete` | NOT-RUN | Existing canary. |
| `examples/up/user-env-probe-modes` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/wait-for` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/up/with-features` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
| `examples/up/workspace-mount` | yes | yes | yes | `complete` | pass | Existing canary. |
| `examples/upgrade/basic` | yes | yes | yes | `complete` | env (fail) | Existing canary. |
