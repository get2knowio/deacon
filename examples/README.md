## Deacon CLI Examples

Each subdirectory under `examples/` is fully self‑contained: copy or `cd` into it and run the shown commands without referencing assets elsewhere in the repo.

### Self-cleaning contract

Every `exec.sh` leaves its directory exactly as committed. Container-backed
examples clean up their containers, images and volumes, and every `up`/`build`
script additionally arms an `EXIT` trap (`clean_workspace_artifacts`) that removes
the runtime artifacts deacon can write into the workspace — `.devcontainer-state/`,
`.devcontainer/build-cache/`, `.deacon/`, `.deacon-temp-build/`, and the generated
`devcontainer-lock.json` (which takes the config's leading dot, so a workspace-root
`.devcontainer.json` yields `.devcontainer-lock.json`). Because it runs from a trap,
a failing scenario cleans up too.

The trap removes only those generated paths — never the committed
`.devcontainer/` config or fixtures. Each script carries its own copy of the
function on purpose: there is deliberately **no** shared sourced helper library,
so a directory stays copy-and-run self-contained.

### Status: which examples pass today

Several of the newer examples are intentionally designed as **canaries** — they exercise spec-mandated behavior that deacon doesn't fully implement yet. If you run them today and they fail, it's by design.

The **single source of truth** for which examples are currently blocked on upstream deacon bugs is the tracking issue:

➡️ **[#74 — Tracking: example scripts blocked on upstream deacon bugs](https://github.com/get2knowio/deacon/issues/74)**

That issue lists each blocked example, the specific deacon bug it surfaces, and ticks them off as the underlying issues land. Each affected example's own `README.md` also links to the specific issue(s) it surfaces, as a breadcrumb back to #74.

**Workaround for running examples today**: most `up`-based examples currently need `--mount-workspace-git-root false` (see [#67](https://github.com/get2knowio/deacon/issues/67)) when run from inside the deacon repo, to avoid silently picking up the repo's own `.devcontainer/`. Once #67 lands, the workaround is no longer needed.

### Index

- Build: Dockerfile builds, platform targeting, build args, secrets & SSH, Compose service targeting, image reference builds, multi-tag + labels, push/export workflows, feature installation across modes, validation & error scenarios (`build/`)
- CLI: CLI-specific features and flags including port forwarding and custom container names (`cli/`)
- Exec: command execution semantics covering working directory, user, TTY, and environment (`exec/`)
- Observability: JSON logs, standardized spans, and structured fields (`observability/`)

- Configuration (`configuration/`) — advertised canaries only
  - `configuration/extends-chain-cycle/` — Cycle detection in extends (two-file + self-extending)
  - `configuration/secrets-declarative/` — Top-level `secrets` property with description + documentationUrl
  - `configuration/substitute/` — Variable substitution preview
  - `configuration/workspace-trust/` — Workspace trust gate

- Docker Compose (`compose/`)
  - `compose/multiservice-basic/` — App + Redis, `shutdownAction: stopCompose`
  - `compose/multiple-compose-files/` — `dockerComposeFile` as an array merging base + override
  - `compose/port-events/` — compose up/down (`--ports-events` streams and is not held open by the canary)

- Doctor (`doctor/`)
  - `doctor/host-requirements/` — `deacon doctor` text, JSON, and support bundle
  - `doctor/host-requirements-failure/` — Unmeetable requirements (text + JSON output)
  - `doctor/gpu-host-requirements/` — `hostRequirements.gpu` in all three spec shapes (`true`, `"optional"`, object)

- Down (`down/`)
  - `down/basic/` — `shutdownAction: stopContainer`, `--remove`, `--volumes`, `--force`, `--all`, idempotency

- Feature System (`features/`)
  - `features/dependencies-and-ordering/` — `dependsOn` / `installsAfter` resolution (`read-configuration`; no `features plan`)
  - `features/cache-reuse-hint/` — Local feature id via `read-configuration`
  - `features/lockfile-demo/` — `devcontainer-lock.json` shape (hermetic; does not contact a registry)
  - `features/override-install-order/` — `overrideFeatureInstallOrder` forces non-default order
  - `features/feature-contributed-lifecycle/` — Feature-declared `postCreate`/`postStart` merge with the user's
  - `features/feature-env-injection/` — Spec-mandated `_REMOTE_USER` / `_REMOTE_USER_HOME` / `_CONTAINER_USER` / `_CONTAINER_USER_HOME` during install
  - `features/option-sanitization/` — Option-name → env-var name sanitization rules
  - `features/oci-digest-pin/` — Feature ref pinned by `@sha256:` for reproducibility (network)

- Read-Configuration (`read-configuration/`)
  - `read-configuration/basic/` — Minimal config discovery and output
  - `read-configuration/with-variables/` — Variable substitution for local env and workspace folder
  - `read-configuration/extends-chain/` — Chained `extends` across base/mid/leaf configs
  - `read-configuration/override-config/` — Overlay a fragment with `--merge-config` (since #285, `--override-config` replaces the base)
  - `read-configuration/features-minimal/` — Local Feature with `--include-features-configuration`
  - `read-configuration/features-additional/` — Inject a Feature via `--additional-features`
  - `read-configuration/compose/` — Config referencing a Docker Compose file
  - `read-configuration/legacy-normalization/` — Legacy `containerEnv` normalized to `remoteEnv`
  - `read-configuration/id-labels-and-devcontainerId/` — `${devcontainerId}` via `--id-label`
  - `read-configuration/named-config-search/` — `.devcontainer/<name>/devcontainer.json` discovery alongside the default

- Run-User-Commands (`run-user-commands/`)
  - `run-user-commands/basic/` — Re-execute lifecycle hooks against an existing container; covers `--prebuild`, `--skip-non-blocking-commands`, `--container-id`

- Set-Up (`set-up/`)
  - `set-up/basic/` — Attach to a vanilla `docker run` container and layer a `devcontainer.json` via `--config`

- Template Management (`template-management/`)
  - `template-management/minimal-template/` — Minimal template metadata + apply
  - `template-management/template-with-options/` — Boolean, string, enum options
  - `template-management/templates-apply/` — Driver script for the apply workflow
  - `template-management/optional-paths/` — Spec-mandatory `optionalPaths` field for opt-in files

- Up (`up/`)
  - `up/basic-image/` — Image-based start
  - `up/dockerfile-build/` — Build from Dockerfile
  - `up/compose-basic/`, `up/compose-profiles/` — Compose with optional profiles
  - `up/with-features/` — Features installed during up
  - `up/lifecycle-hooks/` — All five hooks
  - `up/initialize-command/` — Host-side `initializeCommand` + workspace-trust gate (`--trust-workspace`, `--trust-workspace-persist`, `DEACON_NO_PROMPT`)
  - `up/skip-lifecycle/` — Lifecycle skip flags
  - `up/prebuild-mode/` — `--prebuild`
  - `up/dotfiles-integration/` — Dotfiles flags
  - `up/additional-mounts/`, `up/workspace-mount/` — Extra mounts and custom `workspaceMount`
  - `up/remote-env-secrets/` — `--remote-env`, `--secrets-file`
  - `up/id-labels-reconnect/`, `up/remove-existing/` — Reconnect / replace patterns
  - `up/gpu-modes/` — `--gpu-availability`
  - `up/configuration-output/` — `--include-configuration` / `--include-merged-configuration`
  - `up/user-env-probe-modes/` — `userEnvProbe` four-value matrix on the up side
  - `up/wait-for/` — `waitFor` enum + `--skip-non-blocking-commands` cutoff
  - `up/container-user-vs-remote-user/` — `containerUser` (PID 1) vs `remoteUser` (lifecycle + exec)
  - `up/security-options/` — `init`, `capAdd`, `securityOpt`, `privileged`
  - `up/override-command/` — `overrideCommand: false` runs the image's own CMD
  - `up/update-remote-user-uid/` — UID/GID sync to host user (Linux)
  - `up/ports-config/` — `forwardPorts` string form, `portsAttributes` sub-fields, `otherPortsAttributes`, `appPort`
  - `up/image-metadata-merge/` — Image `devcontainer.metadata` LABEL merged with user config

### Unadvertised fixtures (not canaries)

These directories stay in the tree for developers. They have **no** `exec.sh` on purpose and are not marketed as runnable canaries. Rationales are in [docs/readiness/EXAMPLE_INVENTORY.md](../docs/readiness/EXAMPLE_INVENTORY.md).

- `configuration/basic`, `configuration/extends-chain`, `configuration/nested-variables`, `configuration/with-variables` — overlap `read-configuration/` and the parity cases.
- `container-lifecycle/*` (`advanced`, `basic`, `execution-order`, `non-blocking-and-skip`, `progress-events`, `redaction`, `with-variables`) — overlap `up/lifecycle-hooks` and the parity cases.
- `features/parallel-install-demo` — feature-authoring plan output. That command is not shipped.
- `registry/authentication` — documents registry credentials and `features pull`, not a self-contained consumer canary.

The walkthroughs below only `cd` into directories that have an `exec.sh`. Lifecycle and configuration fixtures without one are listed above; use `up/` and `read-configuration/` for those canaries.

### Quick Start
Build a basic Dockerfile with build args:
```sh
cd examples/build/basic-dockerfile
deacon build --workspace-folder . --build-arg FOO=BAR --output-format json
```

Build with platform targeting and no cache:
```sh
cd examples/build/platform-and-cache
deacon build --workspace-folder . --platform linux/amd64 --no-cache
```

Build with secrets (requires BuildKit):
```sh
cd examples/build/secrets-and-ssh
echo "test-secret" > /tmp/secret.txt
deacon build --workspace-folder . --secret id=foo,src=/tmp/secret.txt
```

Build from a Compose service with custom tags:
```sh
cd examples/build/compose-service-target
deacon build --workspace-folder . --image-name myapp:latest
```

Build from an image reference with labels:
```sh
cd examples/build/image-reference
deacon build --workspace-folder . --image-name myimage:latest --label "version=1.0"
```

Build with multiple tags and push to registry (requires BuildKit):
```sh
cd examples/build/basic-dockerfile
deacon build --workspace-folder . \
  --image-name myrepo/app:latest \
  --image-name myrepo/app:v1.0 \
  --push
```

Build and export to OCI archive (requires BuildKit):
```sh
cd examples/build/basic-dockerfile
deacon build --workspace-folder . --output type=oci,dest=app.tar
```

Start a container with custom name:
```sh
cd examples/cli/custom-container-name
deacon up --container-name my-dev-container --skip-post-create
```

Explore template assets:
```sh
cd examples/template-management/template-with-options
ls -1
cat devcontainer-template.json | jq '.id, .options'
```

Apply a template with custom options:
```sh
cd examples/template-management/templates-apply
mkdir -p /tmp/my-project
deacon templates apply ../template-with-options \
  --omit-paths '["exec.sh"]' \
  --output /tmp/my-project \
  --option customName=my-app \
  --option debugMode=true
```

Run doctor command for system diagnostics:
```sh
cd examples/doctor/host-requirements
deacon doctor --workspace-folder .
# Or for JSON output
deacon doctor --workspace-folder . --json | jq '.disk_space'
```

Start a multi-service compose environment:
```sh
cd examples/compose/multiservice-basic
deacon up
deacon exec sh -lc 'echo ok'
```

Bring the port-events compose project up, then remove it. `--ports-events` streams until the process is interrupted, so the canary does not hold that flag open:
```sh
cd examples/compose/port-events
deacon up --workspace-folder . --mount-workspace-git-root false
deacon down --workspace-folder . --remove
```

Test exec command semantics:
```sh
cd examples/exec/semantics
deacon up
deacon exec sh -lc 'pwd'  # Should output /wsp
deacon exec --env FOO=BAR sh -lc 'echo $FOO'  # Should output BAR
deacon down
```

Examine lockfile structure and path derivation:
```sh
cd examples/features/lockfile-demo
cat devcontainer-lock.json | jq '.features | keys'
cat devcontainer-lock.json | jq '.features["ghcr.io/devcontainers/features/node:1"]'
```

Verify JSON logs with standardized spans:
```sh
cd examples/observability/json-logs
export DEACON_LOG_FORMAT=json
deacon config substitute --workspace-folder . --output-format json 2>&1 \
  | jq 'select(.span.name == "config.resolve")'
```

### Notes
Build examples demonstrate Dockerfile-based container builds with build arguments, platform targeting, cache control, and BuildKit features (secrets, SSH) as specified in the containers.dev spec Container Build section. Additional examples showcase Compose service targeting (`compose-service-target/`), image reference builds (`image-reference/`), multi-tag support with `--image-name`, registry push with `--push`, and OCI archive export with `--output`. See the containers.dev spec for complete build parity documentation.
Specific build capability example directories (under `examples/build/`):

- `basic-dockerfile/` – Minimal Dockerfile build
- `platform-and-cache/` – Platform selection & cache control
- `secrets-and-ssh/` – BuildKit secrets & SSH forwarding
- `compose-service-target/` – Targeted Docker Compose service image
- `image-reference/` – Extending a referenced base image
- `multi-tags-and-labels/` – Multiple `--image-name` tags & custom `--label` injection
- `output-archive/` – Exporting image as OCI archive via `--output`
- `push/` – Publishing tags to a registry with `--push` (BuildKit required)
- `push-output-conflict/` – Demonstrates mutual exclusion of `--push` and `--output`
- `dockerfile-with-features/` – Feature install during Dockerfile build
- `image-reference-with-features/` – Feature install atop base image
- `compose-with-features/` – Feature install with Compose service build
- `compose-unsupported-flags/` – Demonstrates pre-build rejection of unsupported flags
- `compose-missing-service/` – Error when referenced service does not exist
- `buildkit-gated-feature/` – Example of feature requiring BuildKit-only capability
- `invalid-config-name/` – Validation failure for incorrect config filename
- `duplicate-tags/` – Duplicate tag validation error scenario
- `unwritable-output/` – Failing fast on unwritable `--output` destination


`examples/container-lifecycle/` is an unadvertised fixture set (no `exec.sh`). Lifecycle canaries live under `examples/up/`, including `up/lifecycle-hooks`.

Doctor examples demonstrate environment diagnostics including host requirements validation (CPU, memory, storage) and real disk space checking using platform-specific APIs as specified in the containers.dev spec Host Requirements section.

Exec examples demonstrate command execution semantics including working directory, user context, TTY allocation, and environment variable handling as specified in the containers.dev spec Exec Command section.

Feature system canaries demonstrate dependency fields via `read-configuration`, lockfile shape, and Docker-backed install order under `features/dependency-ordering`. `features/parallel-install-demo` is an unadvertised fixture.

Observability examples demonstrate JSON logging, standardized tracing spans, and structured fields as specified in the containers.dev spec Monitoring and Observability section.

`examples/registry/authentication` is an unadvertised credential guide, not a canary.
