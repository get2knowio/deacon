# Example inventory

Measured 2026-12-14 on `cursor/024-examples-docs-governance-9556`.
115 `examples/<area>/<name>` directories. An example is advertised when it is in the marketed index and has `exec.sh`.
Unadvertised rows stay on disk with a banner in their README and are omitted from the runnable index in `examples/README.md`.

Missing `exec.sh`: **13** (all `keep-unadvertised`). Advertised without `exec.sh`: **0**.

| Path | README | exec.sh | Advertised | Disposition | Rationale |
|---|---|---|---|---|---|
| `examples/build/basic-dockerfile` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/buildkit-gated-feature` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/compose-missing-service` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/compose-service-target` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/compose-unsupported-flags` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/compose-with-features` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/dockerfile-with-features` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/duplicate-tags` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/image-reference` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/image-reference-with-features` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/invalid-config-name` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/multi-tags-and-labels` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/output-archive` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/platform-and-cache` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/push` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/push-output-conflict` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/secrets-and-ssh` | yes | yes | yes | `complete` | Existing canary. |
| `examples/build/unwritable-output` | yes | yes | yes | `complete` | Existing canary. |
| `examples/cli/custom-container-name` | yes | yes | yes | `complete` | Consumer `up --container-name` demo. exec.sh added. Docker canary NOT-RUN (no daemon). |
| `examples/cli/port-forwarding` | yes | yes | yes | `complete` | Consumer `--forward-port` demo. Image pinned to nginx:1.27-alpine. Docker canary NOT-RUN. |
| `examples/compose/multiple-compose-files` | yes | yes | yes | `complete` | Existing canary. |
| `examples/compose/multiservice-basic` | yes | yes | yes | `complete` | Consumer compose demo. alpine:latest pinned to alpine:3.18. Cleanup uses down --remove because shutdownAction is stopCompose. Docker canary NOT-RUN. |
| `examples/compose/multiservice-down` | yes | yes | yes | `complete` | Existing canary. |
| `examples/compose/port-events` | yes | yes | yes | `complete` | Compose up/down canary. --ports-events streams and is not held open. alpine:latest pinned to alpine:3.18. Docker canary NOT-RUN. |
| `examples/compose/run-services` | yes | yes | yes | `complete` | Existing canary. |
| `examples/configuration/basic` | yes | no | no | `keep-unadvertised` | Unit-style config fixture. Overlaps read-configuration/ and parity. Kept on disk, removed from the marketed index. |
| `examples/configuration/extends-chain` | yes | no | no | `keep-unadvertised` | Extends-chain fixture. The advertised canary is read-configuration/extends-chain. Kept unadvertised. |
| `examples/configuration/extends-chain-cycle` | yes | yes | yes | `complete` | Existing canary. |
| `examples/configuration/nested-variables` | yes | no | no | `keep-unadvertised` | Nested substitution fixture. Overlaps read-configuration and parity. Kept unadvertised. |
| `examples/configuration/secrets-declarative` | yes | yes | yes | `complete` | Existing canary. |
| `examples/configuration/substitute` | yes | yes | yes | `complete` | Existing canary. |
| `examples/configuration/with-variables` | yes | no | no | `keep-unadvertised` | Variable-substitution fixture. Overlaps read-configuration/with-variables. Kept unadvertised. |
| `examples/configuration/workspace-trust` | yes | yes | yes | `complete` | Existing canary. |
| `examples/container-lifecycle/advanced` | yes | no | no | `keep-unadvertised` | Lifecycle fixture. Overlaps up/lifecycle-hooks and parity. Kept unadvertised. |
| `examples/container-lifecycle/basic` | yes | no | no | `keep-unadvertised` | Lifecycle fixture. Overlaps up/ examples. Kept unadvertised. |
| `examples/container-lifecycle/execution-order` | yes | no | no | `keep-unadvertised` | Lifecycle ordering fixture. Overlaps parity lifecycle cases. Kept unadvertised. |
| `examples/container-lifecycle/non-blocking-and-skip` | yes | no | no | `keep-unadvertised` | Skip-flag fixture. Overlaps up/skip-lifecycle. Kept unadvertised. |
| `examples/container-lifecycle/progress-events` | yes | no | no | `keep-unadvertised` | Progress-event fixture. Overlaps parity. Kept unadvertised. |
| `examples/container-lifecycle/redaction` | yes | no | no | `keep-unadvertised` | Redaction fixture. Overlaps secrets redaction tests. Kept unadvertised. |
| `examples/container-lifecycle/with-variables` | yes | no | no | `keep-unadvertised` | Lifecycle variable fixture. Overlaps parity substitution. Kept unadvertised. |
| `examples/doctor/diagnostics` | yes | yes | yes | `complete` | Existing canary. |
| `examples/doctor/gpu-host-requirements` | yes | yes | yes | `complete` | Existing canary. |
| `examples/doctor/host-requirements` | yes | yes | yes | `complete` | Hermetic doctor canary (text, JSON, bundle). Config passed with --config because it is not in a discovery path. |
| `examples/doctor/host-requirements-failure` | yes | yes | yes | `complete` | Existing canary. |
| `examples/down/basic` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/container-id-targeting` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/exit-code-handling` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/id-label-targeting` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/interactive-pty` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/non-interactive-streaming` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/remote-env-variables` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/remote-user-execution` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/user-env-probe-modes` | yes | yes | yes | `complete` | Existing canary. |
| `examples/exec/workspace-folder-discovery` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/cache-reuse-hint` | yes | yes | yes | `complete` | Hermetic read-configuration canary. README cache log lines are illustrative and not asserted. |
| `examples/features/contributed-options` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/dependencies-and-ordering` | yes | yes | yes | `complete` | Hermetic read-configuration canary. features plan is out of scope; install order stays on features/dependency-ordering. |
| `examples/features/dependency-ordering` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/feature-contributed-lifecycle` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/feature-env-injection` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/local-feature` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/lockfile` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/lockfile-demo` | yes | yes | yes | `complete` | Hermetic lockfile-shape plus read-configuration. Does not call the registry. upgrade/outdated are documented, not run. |
| `examples/features/oci-digest-pin` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/option-sanitization` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/override-install-order` | yes | yes | yes | `complete` | Existing canary. |
| `examples/features/parallel-install-demo` | yes | no | no | `keep-unadvertised` | README's only command is `deacon features plan`, which is feature-authoring and not shipped. Not given an exec.sh. |
| `examples/observability/json-logs` | yes | yes | yes | `complete` | Existing canary. |
| `examples/outdated/basic` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/basic` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/compose` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/extends-chain` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/features-additional` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/features-minimal` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/id-labels-and-devcontainerId` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/legacy-normalization` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/named-config-search` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/override-config` | yes | yes | yes | `complete` | Existing canary. |
| `examples/read-configuration/with-variables` | yes | yes | yes | `complete` | Existing canary. |
| `examples/registry/authentication` | yes | no | no | `keep-unadvertised` | Documents registry credentials and features pull. Not a self-contained consumer canary. |
| `examples/run-user-commands/basic` | yes | yes | yes | `complete` | Existing canary. |
| `examples/set-up/basic` | yes | yes | yes | `complete` | Existing canary. |
| `examples/template-management/minimal-template` | yes | yes | yes | `complete` | Hermetic manifest check (id, name, description). The template has no files to apply. |
| `examples/template-management/optional-paths` | yes | yes | yes | `complete` | Existing canary. |
| `examples/template-management/template-with-options` | yes | yes | yes | `complete` | Hermetic option-schema check plus templates apply into a temp directory. |
| `examples/template-management/templates-apply` | yes | yes | yes | `complete` | Hermetic apply/options/second apply/force/dry-run against temp dirs. README log lines are not asserted. |
| `examples/up/additional-mounts` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/auto-forward` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/basic-image` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/compose-basic` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/compose-profiles` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/configuration-output` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/container-user-vs-remote-user` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/dockerfile-build` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/dotfiles-integration` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/gpu-modes` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/host-ca` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/id-labels-reconnect` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/image-metadata-merge` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/initialize-command` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/lifecycle-hooks` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/override-command` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/ports-config` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/prebuild-mode` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/remote-env-secrets` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/remove-existing` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/security-options` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/skip-lifecycle` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/up-exec-down` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/update-remote-user-uid` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/user-env-probe-modes` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/wait-for` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/with-features` | yes | yes | yes | `complete` | Existing canary. |
| `examples/up/workspace-mount` | yes | yes | yes | `complete` | Existing canary. |
| `examples/upgrade/basic` | yes | yes | yes | `complete` | Existing canary. |

## Paul: issue #74

Do not close from the agent token (HTTP 403). Draft for Paul:

> #74 tracked example scripts blocked on product bugs, and it pointed at `examples/CANARY_STATUS.md` as the per-canary record. Spec 024 inventoried all 115 examples. The 13 directories that still have no `exec.sh` are unadvertised fixtures (configuration, container-lifecycle, `features/parallel-install-demo`, `registry/authentication`), not open product bugs. Docker-backed canaries were **not run** in that session because `docker info` failed, so #74 should stay open until someone re-runs the advertised Docker canaries on a daemon and either they pass or a new product bug is filed. Hermetic canaries that did run are noted in `examples/CANARY_STATUS.md`. Please close #74 only after that Docker pass, or retitle it to the remaining daemon gap if the old bug list is stale.
