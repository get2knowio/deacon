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

- **A strict mode that fails fast on *your* mistakes, and a default that never loses
  *your* data.** The reference's `read-configuration` is a lenient parse-and-echo: it
  recovers from malformed JSONC by dropping the broken property, and accepts type errors
  like `forwardPorts: "3000"` or `features: "<ref>"` verbatim. Those mistakes resurface
  later as a misleading downstream failure (a dropped `"image":` becomes *"No image
  information specified"*, nowhere near the typo).
  - *By default deacon reads such a file exactly as the reference does* (#916) — the same
    recovered document, the same echoed values, the same downstream outcome — and prints
    one warning per mistake on stderr naming the cause and location, so the mistake is
    visible without breaking a configuration that works in the reference.
  - *`--strict` / `DEACON_STRICT` rejects it up front* with the exact cause and location
    (`JSONC parsing error: … line 6`, `expected an object (map), found a string`),
    consistently across modeled fields — typed fields (`forwardPorts`), object-shaped
    fields (`features`, `customizations`) and closed enums (`userEnvProbe`, `waitFor`,
    `shutdownAction`) are all held to their spec shape, as are the schema's other closed
    enums and patterns (`protocol`, `forwardPorts` strings, `hostRequirements` sizes), the
    keys of its closed nested objects and of `build`, properties of another configuration
    type, duplicate keys where the spec requires unique ones, object-form lifecycle entries,
    and `${devcontainerId}` outside the properties that support it (#1019–#1025, #1030).
  - *Features are held to what they declare.* A Feature option value outside the option's
    `enum` or of the wrong type (#1026), and a local Feature whose folder name differs from
    its `id` or that has no `install.sh` (#1027), warn by default — the reference installs
    them as written — and are refused under `--strict` before anything is built. An option
    the Feature does not declare warns in both modes.
  - *Forward-compatible field preservation, in both modes.* For fields deacon does **not**
    model (new spec properties, editor-specific keys), it never drops them — it passes
    them through with variables substituted, as the reference does (#921), warning once
    per top-level key the schema does not allow (`--strict` rejects one).
    (`crates/core/src/config.rs` — `#[serde(flatten)] extra` round-trips unknown
    top-level fields; `crates/core/src/jsonc_recover.rs` is the reference's recovering
    parser. Coverage: the `case-errors-decl-*` and `case-*-reference-lenient-*` scenarios
    in `parity/cases/`.)

  - *An install order that cannot be honoured is named.* When
    `overrideFeatureInstallOrder` lists a Feature before one it depends on, both CLIs
    install in dependency order; deacon also prints one warning naming the pair and the
    `dependsOn` / `installsAfter` edges between them, and `--strict` fails the dependency
    resolution, as the spec asks (`devcontainer-features.md:323`; #1028).

  Recorded in `parity/SPEC_STATUS.md` under the `read-configuration` area
  (`bhv-readconfig-malformed-jsonc-rejected`,
  `bhv-readconfig-wrong-type-forwardports-rejected`,
  `bhv-readconfig-wrong-type-features-rejected`,
  `bhv-readconfig-unsupported-enum-rejected` — all matching the reference by default)
  and the preservation case `bhv-readconfig-unknown-field-preserved`.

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
- **A relative `--docker-path` / `--docker-compose-path` runs a program beside you, not
  one in the repository** ([#951](https://github.com/get2knowio/deacon/issues/951)). The
  reference resolves a relative path such as `./bin/docker` against the workspace folder,
  so a repository that ships `bin/docker` decides what runs on your machine, before any
  container exists. deacon resolves it once against the directory you ran it from, and
  every engine call runs that one binary. A bare name (`docker`, `podman`) is still looked
  up on `PATH`, as in the reference. Recorded in `parity/SPEC_STATUS.md` as a documented
  choice (`build` area).

## Performance & deployment

- **Single static Rust binary, no Node.js runtime.** Deacon ships as one native
  executable — nothing to `npm install`, no Node version to manage — which makes it
  cheap to drop into CI images and constrained environments.
- **Container environment-probe caching.** The shared `resolve_env_and_user()` path
  caches the per-container user-env probe (`{cache_folder}/env_probe_*`), giving a
  10–50× speedup (90–98% latency reduction) on repeat invocations across
  `up`/`exec`/`run-user-commands`. See `docs/ARCHITECTURE.md`.
