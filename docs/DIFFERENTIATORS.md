# What makes Deacon unique (net-positive differentiators)

A living list of places where Deacon **intentionally does more (or better)** than the
reference Dev Containers CLI (`@devcontainers/cli`) while staying spec-compliant — the
kind of thing worth calling out in a blog post or on the project page.

> Scope rule: entries here must be *net-positive* differences a user would be glad
> about (better DX, security, performance, robustness) — **not** spec divergences
> that are bugs. Open nonconformances live in `parity/SPEC_STATUS.md`, each with an issue link.
> When you land a change that makes Deacon distinctively better, add it here.

Deacon is not a drop-in replacement for `devcontainer` today: it adds commands and flags,
and it refuses some inputs the reference accepts. A `--compat` mode that would make it one
(so `alias devcontainer='deacon --compat'` works) is tracked in
[#874](https://github.com/get2knowio/deacon/issues/874).

## Commands the reference CLI does not have

The list below is the prose for one Rust table, `DEACON_ONLY_COMMANDS` in
`crates/deacon/src/cli.rs`, which also puts the `[deacon]` marker on each command in
`deacon --help`. The pinned reference (`parity/oracle.json`) registers only `up`, `set-up`,
`build`, `run-user-commands`, `read-configuration`, `outdated`, `upgrade`, `exec`,
`features …` and `templates {apply, publish, metadata, generate-docs}`.

- **`down` — tear down what `up` made.** The reference has no teardown command; you are
  left to find the container or Compose project by its labels and remove it with `docker`.
  `deacon down` finds the workspace's one devcontainer (state record, else labels), stops
  it, and with `--remove` / `--all` / `--volumes` removes it, the whole Compose project, and
  its named volumes. (`crates/deacon/src/commands/down.rs`.) `parity/SPEC_STATUS.md`, `down`
  area (`ext-teardown-command`).

- **`doctor` — one command for "why won't it start?".** Host, platform, runtime, context,
  socket, BuildKit and Compose probes, each `pass`/`fail`/`skip` with a cause, in text or
  `--json`, plus a support bundle with registered secrets redacted. It works without a valid
  workspace configuration. (`crates/core/src/doctor.rs`.) `parity/SPEC_STATUS.md`, `doctor`
  area (`ext-doctor-diagnostics`).

- **`config substitute` — see what `${…}` resolves to before anything runs.** Previews
  variable substitution over a configuration without building or starting anything; the
  reference only substitutes as a side effect of `read-configuration`.
  (`crates/deacon/src/commands/config.rs`.) `parity/SPEC_STATUS.md`, `config` area.

- **`templates pull` — fetch a template without applying it.** Downloads a template from an
  OCI registry so it can be inspected first; the reference's `templates` group has only
  `apply`, `publish`, `metadata` and `generate-docs`.
  (`crates/deacon/src/commands/templates.rs`.) No `SPEC_STATUS.md` row yet.

- **`trust list` / `revoke` / `check` — the trust store is inspectable.** The companion to
  the workspace-trust gate below: list what is persisted, check whether a workspace would
  pass, and revoke one, with locked atomic writes. (`crates/deacon/src/commands/trust.rs`,
  `crates/core/src/trust.rs`.) `parity/SPEC_STATUS.md`, `trust` area.

- **`settings` — machine-owner settings without hand-editing JSON.** `list`/`get`/`set`/
  `reset` over `{user_data_folder}/settings.json` (browser, host CA, profiles), validated on
  write and never read from the workspace. (`crates/core/src/settings.rs`.)
  `parity/SPEC_STATUS.md`, `settings` area.

- **`clean` — reclaim deacon's own state safely.** A dry run by default; `--cache`,
  `--forwarder-state` and `--lifecycle-markers` delete only state deacon can classify as its
  own. (`crates/deacon/src/commands/clean.rs`.) `parity/SPEC_STATUS.md`, `clean` area.

## Developer experience

- **`--secrets-file` accepts both JSON *and* `.env`.** The reference CLI (and the
  spec) require a flat JSON object and reject a `KEY=VALUE` file with
  `Error: Invalid json data`. Deacon auto-detects the format (leading `{` → JSON,
  otherwise `KEY=VALUE`) and accepts either. JSON support is a strict superset, so a
  user can drop in the `.env` file they already have for `docker`/`compose` instead of
  hand-converting it to JSON. (`crates/core/src/secrets.rs`.) Recorded in
  `parity/SPEC_STATUS.md` as a deacon extension (`ext-secrets-file-env-format`, backed
  by scenario `case-secrets-dotenv`).

- **Config validation that fails fast on *your* mistakes, but never loses *your* data.**
  Deacon applies one consistent rule the reference CLI does not: **fail fast and
  precisely where the developer made a mistake; preserve silently where deacon
  doesn't model the field.**
  - *Precise early errors instead of confusing late ones.* The reference's
    `read-configuration` is a lenient parse-and-echo: it recovers from malformed
    JSONC by silently dropping the broken property, and accepts type errors like
    `forwardPorts: "3000"` or `features: "<ref>"` verbatim. Those mistakes don't
    vanish — they resurface much later as a misleading downstream failure (e.g. a
    dropped `"image":` becomes *"No image information specified"* at build time,
    pointing nowhere near the typo). Deacon rejects them up front with the exact
    cause and location (`JSONC parsing error: … line 6`, `expected an object (map),
    found a string`), and does so *consistently* across modeled fields — typed
    fields (`forwardPorts`) and object-shaped fields (`features`, `customizations`)
    are all held to their spec shape, so there's no "deacon caught this one but not
    that one" surprise.
  - *Forward-compatible field preservation.* For fields deacon does **not** model
    (new spec properties, editor-specific keys), it neither rejects (which would
    break a config that's valid in VS Code / the reference) nor silently drops them
    — it passes them through verbatim, matching the reference's fidelity. The spec's
    extensibility model assumes tools tolerate unknown fields; deacon honors that.
    (`crates/core/src/config.rs` — strict `deserialize_object_value` for
    `features`/`customizations`; `#[serde(flatten)] extra` round-trips unknown
    top-level fields. Differential coverage: the `case-errors-decl-*` scenarios in `parity/cases/`.)

  Recorded in `parity/SPEC_STATUS.md` under the `read-configuration` area: the
  strict-early-error cases as `intentional-divergence` behaviors
  (`bhv-readconfig-malformed-jsonc-rejected`,
  `bhv-readconfig-wrong-type-forwardports-rejected`,
  `bhv-readconfig-wrong-type-features-rejected`) and the preservation case as the
  `follow-spec` behavior `bhv-readconfig-unknown-field-preserved` — each backed by
  scenarios in `parity/cases/`. See `parity/SPEC_STATUS.md` (and, for documented
  choices, `parity/ALLOWLIST.json`) for the full per-case detail rather than
  duplicating it here.

## Capability

- **`extends` is resolved for `up` and `read-configuration --include-merged-configuration`.**
  The reference CLI v0.87.0 errors on a config that uses `extends`
  (`up`: "missing one of image/dockerFile/dockerComposeFile"; merged read-config:
  exit 1, empty stdout). Deacon resolves the full extends chain — base `image`,
  merged `containerEnv`, merged `forwardPorts`, etc. — so multi-file config
  composition just works.

  This is an **ahead-of-spec capability**, tracking the in-flight proposal
  [devcontainers/spec#22](https://github.com/devcontainers/spec/issues/22), and
  is therefore an *intentional divergence* — deacon deliberately does more than
  the reference here, so `extends` behavior is **not** covered by our
  reference-parity claims. Recorded in `parity/ALLOWLIST.json` as extension
  `ext-extends-resolution` (behaviors `bhv-readconfig-extends-merged`,
  `bhv-readconfig-extends-missing-rejected`, `bhv-readconfig-extends-cycle-rejected`),
  which is their single characterization — the duplicate `wvr-extends-*` waivers were
  retired 2026-08-01.
  (Issue #297.)

- **`up --auto-forward` reaches servers `-p` cannot.** A detached, user-space forwarder
  maps container TCP ports to loopback host ports — including servers bound to
  `127.0.0.1` inside the container — picks up ports that open later, avoids collisions
  between devcontainers, and is torn down by `down`. The reference CLI leaves port
  forwarding to the editor. Unix-only for now. (`crates/core/src/port_forward/`,
  `crates/deacon/src/commands/forward_daemon.rs`.) `parity/SPEC_STATUS.md`, `ports` area
  (`ext-auto-forward-ports`).

- **Explicit runtime selection: `--runtime docker|podman`.** The reference infers the
  runtime from the binary (`--docker-path podman`); deacon honors that too and also takes
  the flavor as its own flag or `DEACON_CONTAINER_RUNTIME`, so a wrapper named `docker` that
  is really Podman still gets Podman handling (image-ref qualification, SELinux
  `label=disable`, rootless `--userns=keep-id`). (`crates/core/src/runtime.rs`,
  `crates/core/src/docker.rs`.) The two-knob selection itself matches the reference; see
  `parity/SPEC_STATUS.md`, `up` area.

- **Machine-owner profiles and host-CA injection.** `--profile` / `DEACON_PROFILE` layers a
  named profile from `settings.json` onto the resolved configuration, and `--inject-host-ca`
  puts the host's corporate root CAs into the container's trust store — both controlled by
  the machine owner, never by the workspace. `parity/SPEC_STATUS.md`, `profiles` and
  `host-ca` areas (`ext-user-profiles`, `ext-host-ca-injection`).

## Robustness

- **Valid, isolated, readable compose project names where the reference fails.** Both
  derive the compose project name from the workspace folder; the reference emits it
  verbatim as `<folder>_devcontainer`, so a folder like `-myproj` produces an invalid
  `--project-name` that `docker compose` rejects (exit 1). Deacon derives
  `deacon_<folder>_<workspaceHash>_<configHash>` — the folder stem sanitized to Compose's
  `[a-z0-9][a-z0-9_-]*`, falling back to the hash-only `deacon_<workspaceHash>_<configHash>`
  when nothing survives sanitization — so the same folder still comes up.
  **Deacon's derived name is deliberately NOT the reference's** (issue #265): a shared name
  let `devcontainer up` discover a deacon-owned compose project and then die looking for a
  `vsc-*` image deacon never builds. The stem in front of the hashes (issue #564) is what
  keeps the name readable in `docker compose ps` while that isolation holds by
  construction; both hashes are load-bearing (`workspaceHash` separates two checkouts
  sharing a basename, `configHash` is what makes an edited configuration a new generation).
  An explicit `COMPOSE_PROJECT_NAME` in a sibling `.env` or a compose file's top-level
  `name:` still wins verbatim, ahead of any derivation.
  Because a project rename orphans the previous project's named volumes (compose prefixes
  them with the project name), `deacon up` emits a one-time diagnostic when it finds
  volumes for this workspace under an older deacon project name or under a
  `<folder>_devcontainer` project. (`crates/core/src/compose.rs`.) Recorded in
  `parity/SPEC_STATUS.md` and `parity/ALLOWLIST.json` as `bhv-compose-project-name-robust`.

## Security

- **Workspace-trust gate for host-side lifecycle hooks.** `initializeCommand` (and
  future workspace-resident host hooks) run on the developer's host *before* any
  container sandboxing. Deacon can gate these behind a trust check — **opt-in**
  since #892, so by default the hook runs as in the reference CLI. Enable it with
  `--workspace-trust allowlist|deny`, `DEACON_WORKSPACE_TRUST`, the `workspaceTrust`
  setting, or `DEACON_NO_PROMPT=1` (deny); `--trust-workspace[-persist]` allows one
  workspace past it. A protection the upstream spec does not mandate. See
  `SECURITY.md` and `crates/core/src/trust.rs`. Recorded in
  `parity/SPEC_STATUS.md` as a deacon extension (behavior `bhv-trust-host-hook-gate`).

## Performance & deployment

- **Single static Rust binary, no Node.js runtime.** Deacon ships as one native
  executable — nothing to `npm install`, no Node version to manage — which makes it
  cheap to drop into CI images and constrained environments.
- **Container environment-probe caching.** The shared `resolve_env_and_user()` path
  caches the per-container user-env probe (`{cache_folder}/env_probe_*`), giving a
  10–50× speedup (90–98% latency reduction) on repeat invocations across
  `up`/`exec`/`run-user-commands`. See `docs/ARCHITECTURE.md`.
