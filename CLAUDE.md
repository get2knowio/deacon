# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What is Deacon?

Deacon is a Rust implementation of the Development Containers CLI, following the [containers.dev specification](https://containers.dev). It provides DevContainer lifecycle management including configuration resolution, feature installation, template scaffolding, and container orchestration.

## Core Architecture

**Workspace Structure:**
- `crates/deacon/` - CLI binary crate (argument parsing, command orchestration, UI)
- `crates/core/` - Core library with domain logic (config parsing, container runtime, OCI registry, features/templates)
- upstream [devcontainers/spec](https://github.com/devcontainers/spec) (pinned commit `c95ffeed`) - authoritative CLI behavior; `parity/` holds the scenarios, fixtures and allowlist that record deacon's conformance against it (see the Differential Parity Suite section)
- `.specify/memory/constitution.md` - Development constitution defining principles and constraints
- `examples/` - Executable examples with `exec.sh` scripts demonstrating features

**Key Abstractions:**
- `ContainerRuntime` trait - Docker/Podman abstraction for container operations
- `HttpClient` trait - OCI registry communication (reqwest-based, consumer-side: HEAD/GET for pulls, POST for auth)
- `ConfigLoader` - DevContainer configuration resolution with extends chains
- `FeatureInstaller` - OCI feature installation and dependency resolution
- `ContainerLifecycle` - Lifecycle command execution (onCreate, postCreate, postStart, etc.)
- Container environment probe with caching - 50%+ latency improvement via `probe_container_environment()`

## Critical Development Principles

**1. Spec-Parity as Source of Truth**
- ALL behavior MUST align with the upstream [devcontainers/spec](https://github.com/devcontainers/spec) repository (commit `c95ffeed`, **2026-03-20**; re-pinned from `113500f4` (2025-08-01), whose only delta was the non-normative `supporting-tools.md` editor listing) — the single source of truth. Deacon's conformance against it, including every characterized divergence, is recorded in the repository-owned `parity/` data root (see the Differential Parity Suite section), not in prose.
- Data structures MUST match spec shapes exactly (map vs vec, field ordering, null handling)
- Configuration resolution MUST use full extends chains via `ConfigLoader::load_with_extends`
- Never implement shortcuts that deviate from spec-defined algorithms

**2. Keep the Build Green (Non-Negotiable)**
Run after EVERY code change:
```bash
cargo fmt --all && cargo fmt --all -- --check  # Format immediately
cargo clippy --all-targets -- -D warnings      # Zero tolerance
```

Development loop options:
- Fast loop (default): `make test-nextest-fast` - unit/bins/examples + doctests, excludes docker/smoke
- Targeted: `make test-nextest-unit` (unit only), `make test-nextest-docker` (docker integration)
- Full gate (before PR): `make test-nextest` - complete parallel test suite

**Fix All Failures - Even Unrelated Ones:**
If you encounter build or test failures during CI or local testing, fix them even if they're unrelated to your current work. A broken build blocks everyone. Never defer failures to "fix later" - address them before completing your current task. This includes:
- Pre-existing test failures discovered during your work
- Flaky tests that fail intermittently
- Lint or format issues in files you didn't modify
- Documentation or doctest compilation errors

**3. Consumer-Only Scope**
- Deacon implements only the consumer surface of the DevContainer spec
- In-scope commands: `up`, `down`, `exec`, `build`, `read-configuration`, `run-user-commands`, `templates apply`, `doctor`, `features resolve-dependencies`
- `features resolve-dependencies` (#1000) is the one `features` subcommand deacon ships: it inspects a consumer's configuration (graph + install order, never a lockfile write), like `read-configuration`, and reuses `feature_resolver::resolve_features_ordered`
- Feature AUTHORING (`features test`, `info`, `plan`, `package`, `publish`, `generate-docs`) is permanently out of scope
- The feature *installer* (fetching/installing OCI features during `up`) is consumer functionality and stays

**4. No Silent Fallbacks - Fail Fast** *(amended by #916, constitution 2.0.0 — pending maintainer sign-off)*
- **Reference by default, strict on request.** The default observable behaviour — stdout, exit
  code and files written — matches the reference CLI. Where the reference tolerates an authoring
  mistake (drops it, recovers from it, accepts it), deacon tolerates it too and warns ONCE on
  stderr; `--strict` / `DEACON_STRICT` / the `strict` setting turns that warning into an error.
  Route every such site through `deacon_core::strict::Strictness::tolerate(message)?` (one
  `tracing::warn!` in default mode, a `StrictViolation` in strict mode) — never hand-roll a
  warn-or-bail branch. Get the mode from `Cli::strictness()` / the `strictness` local in
  `Cli::dispatch` (`let strictness = strictness?;`) and thread it down; never read it from the
  workspace. A warning is not silent, so "no silent fallbacks" still holds; tolerating a mistake
  WITHOUT the warning is still a defect.
- **The floor:** whatever the reference's own test suite asserts passes against deacon in default
  mode (#480). Beyond it the default follows what the reference measurably does (measure against
  the pinned oracle before changing a site).
- **The only exceptions are security checks**, each written down as one (e.g. a control-manifest
  source that cannot be fetched, read or parsed fails the run in both modes). Do NOT route a
  security check through `tolerate`.
- Production code MUST emit clear errors when capabilities are unavailable
- Mocks/fakes are ONLY for tests, never in runtime code paths
- Filter invalid inputs at ingress per spec (e.g., only OCI refs, only semver tags)
- Never swallow errors with unwraps or sentinel values - always propagate with `Result` and `.context()`

**5. Panic-Free, Async-Safe Implementations**
- Runtime code MUST NOT panic on expected failures: replace `unwrap`/unchecked `expect` with fallible paths and
  contextual errors.
- Async code MUST avoid blocking calls (`std::process::Command::output`, blocking file IO). Use `tokio` async
  equivalents with streamed output or offload to bounded blocking tasks.
- Prefer modular boundaries over monoliths: split large commands/clients into focused modules (e.g.,
  `up` `{args,compose,lifecycle,merged_config}`, `oci` `{auth,client,fetcher}`,
  `shared` `{config_loader,env_user,remote_env,terminal}`) and reuse shared helpers.

**6. Subcommand Consistency & Shared Abstractions**
When multiple subcommands share behavior (terminal sizing, config resolution, container targeting, env probing), use shared helpers:
- `resolve_env_and_user()` - Container environment probing with cache support
- `ConfigLoader::load_with_extends()` - Full configuration resolution
- Terminal/remote-env helpers in `commands/shared/`
- See `docs/ARCHITECTURE.md` for cross-cutting patterns (env probe caching, etc.)

## Common Development Tasks

**Build & Run:**
```bash
cargo build --release              # Production build
cargo run -- --help                # Run CLI
cargo run -- up                    # Start a devcontainer
cargo run -- read-configuration    # Parse devcontainer.json
```

**Testing Strategy:**
```bash
# Fast feedback loop (default during development)
make test-nextest-fast            # Unit/bins/examples + doctests (excludes docker/smoke)

# Targeted testing by area
make test-nextest-unit            # Super fast unit tests only
make test-nextest-docker          # Docker integration tests
make test-nextest-smoke           # High-level smoke tests

# Full validation (before PR)
make test-nextest                 # Complete parallel suite with all tests
```

**Test Groups** (configured in `.config/nextest.toml`):
- `docker-exclusive` (serial) - Exclusive Docker daemon access required
- `docker-shared` (parallel-4) - Safe concurrent Docker usage
- `fs-heavy` (parallel-4) - Significant filesystem operations
- `long-running` (serial) - Heavy end-to-end tests
- `smoke` (serial) - High-level integration tests
- `parity` (serial) - Upstream CLI comparison

**When adding new integration tests:**
1. Identify resource requirements (docker exclusive vs shared, filesystem heavy, etc.)
2. Add override rules to ALL profiles in `.config/nextest.toml`. A new docker-exclusive
   test BINARY must be added in 3 spots (mirror `run_user_commands_prebuild`): the
   `[profile.default]` override filter, the `[profile.dev-fast]` `default-filter`
   exclusion, and the `[profile.dev-fast]` override filter. When two in-flight PRs add
   binaries to the same filter line, expect a `nextest.toml` conflict — resolve to the
   UNION of both `binary(=…)` clauses.
3. Prefer most permissive group that ensures correctness (docker-shared over docker-exclusive when safe)
4. Verify with `make test-nextest` to ensure no race conditions. Tip: `cargo nextest run <substr>`
   filters by TEST NAME; to target a binary use a filterset: `cargo nextest run -E 'binary(=NAME)'`.
   Docker-gated tests that build feature images should assert the artifact is in the produced
   image (`docker run <tag> cat <marker>`), not just the JSON `outcome`.

**Code Quality:**
```bash
cargo fmt --all                   # Format code (run after EVERY change)
cargo clippy --all-targets -- -D warnings  # Lint with zero tolerance
make dev-fast                     # Fast loop: fmt + clippy + fast tests
make release-check                # Full quality gate
```
Before pushing, run the FULL workspace gate — `cargo fmt --all -- --check` and
`cargo clippy --all-targets --all-features -- -D warnings`. Running clippy with only
`-p deacon` (or skipping `--all-features`) misses fmt drift in new test files and lints in
`deacon-core`, which then fail the CI `Lint (fmt + clippy)` job.

**Running Single Tests:**
```bash
# With cargo-nextest (faster, parallel)
cargo nextest run test_name
cargo nextest run 'test(integration_)*'

# Traditional cargo test (serial)
cargo test test_name -- --test-threads=1
```

**Cross-Cutting Audits:**

After fixing N concrete bugs that share a pattern, dispatch parallel `Explore` agents
(one per pattern axis) to find more instances. The agents return precise file:line
pointers without polluting the main context. PRs #125 (substitution gaps) and #127
(local-feature dispatch) were direct outputs of this approach.

Pattern axes worth re-running periodically:
- Variable substitution coverage (any new `String` field on `DevContainerConfig` /
  `FeatureMetadata` should be checked against `apply_variable_substitution`).
- Workspace-folder resolution (any subcommand reading `--workspace-folder` should match
  `up`'s pattern: keep user path for config + identity, walk git-root only for mount source).
- Identity-label spelling (any site that BUILDS a `devcontainer.local_folder` /
  `devcontainer.config_file` value from a path must call `label_path::for_path`, never
  `workspace::absolutize` directly; any site that COMPARES two of them must call
  `label_path::normalize(Platform::HOST, …)` on **both** sides — the candidate's is a
  foreign string, and the local one is only normalized if it was set through
  `with_config_file` rather than field-by-field). Off Windows every one of these is the
  identity, so a missed site — or a comparison normalized on one side only — is invisible
  on Linux CI and shows up as a container the reference or the VS Code extension cannot find
  (#682; the one-sided compare was caught by the Windows lane, and the regression test for it
  takes the platform as a parameter so it runs everywhere). `--id-label` values are exempt —
  the reference never normalizes those either.
- Lifecycle completion (any new skip decision must key on the CONTAINER — its
  in-container markers — never on a workspace-scoped host record; #944).
- Stdio contract (any `silent: false` `ExecConfig` on the `up` flow should set
  `stdout_to_stderr: true`).
- Local-feature dispatch (any code iterating feature IDs should handle `./`, `../`,
  `/abs/path` prefixes before falling through to OCI parsing). An absolute path is
  classified LOCAL on purpose but is then REJECTED, not resolved (#495 reversed the #126
  capability on spec authority): keeping the classification is what routes it to
  `resolve_local_feature_dir`'s accurate diagnostic instead of a misleading registry 404.
- Feature resolution (any subcommand that needs resolved features should reuse
  `commands/shared/feature_resolver::resolve_features_ordered` rather than re-implementing
  the local/OCI + dependency-order loop; `read-configuration` keeps its own richer variant
  for `--additional-features`/auto-mapping/registry grouping).
- Config-relative vs workspace-relative paths: BOTH `dockerComposeFile` and local feature
  paths (`./…`) resolve against the **config dir** (`config_path.parent()` or
  `<workspace>/.devcontainer`) — the spec says `dockerComposeFile` is "relative to the
  `devcontainer.json` file" (`parity/spec/c95ffeed/devcontainerjson-reference.md:56`), so
  for the standard layout it is the `.devcontainer` dir, NOT the workspace folder
  (`ComposeManager::create_project`, which cites the spec). What IS workspace-relative on
  that same path: the compose project name and working dir, both derived from `base_path`.
  A plain `devcontainer.json` at the workspace root is NOT a discovery location.

VERIFY agent claims empirically before filing — the workspace-folder audit produced two
false positives this session (see "Verified Non-Bugs" below). Auditing also surfaces the
opposite: several tracked deferrals (005 T022–T026, read-config container reading #268, the
mergedConfiguration `inspect_image` labels) were already implemented — confirm against
current code before "implementing" a deferral.

## Code Patterns & Style

**Error Handling:**
- `thiserror` for domain errors in core
- `anyhow` only at binary boundaries with `.context()` for diagnostics
- Never use `unwrap()`/unchecked `expect` in runtime paths; propagate with `Result` and context
- Avoid blocking calls inside async functions; prefer `tokio` async IO or spawn bounded blocking tasks

**Misc durable patterns:**
- Files that can be written by concurrent processes/threads (e.g. the disk-cache
  `index.json`) MUST be written atomically: serialize to a unique temp file then
  `fs::rename` into place. A plain `fs::write` truncates-then-streams and a shorter
  payload over a longer file leaves trailing bytes → flaky "trailing characters" JSON
  parse errors. See `cache/disk.rs::save_index`.
- **No `println!`/`print!` in the product crates** (#867): they panic (exit 101) when
  stdout is a closed pipe (`deacon doctor | head -0`), because Rust ignores SIGPIPE.
  Write a single document/line with `commands/shared/stdout_document::write_stdout_document`
  (or `write_stdout_text` for pre-terminated text), or render into `&mut impl Write` handed
  `io::stdout().lock()`, and propagate with `.context(...)` so a closed stdout exits 1. On a
  path that is already returning an error (JSON failure documents), `warn!` the write error
  and keep the original one. `deacon-core` takes a writer instead of printing
  (`doctor::run_doctor(.., out)`). Enforced by clippy `disallowed_macros` (`clippy.toml`),
  allowed workspace-wide and denied at the two product crate roots, so tests may print — and
  NOT by `clippy::print_stdout`, which silently skips every `#[instrument]` function.
  Guarded by `crates/deacon/tests/closed_stdout.rs`. **Same for `eprintln!`/`eprint!`**
  (#869) on a closed stderr (`deacon build 2>&1 | head -1`): use the best-effort
  `deacon_core::io::write_stderr_line`/`write_stderr_text`, which drop the message on a
  failed write (nowhere left to report it) and never change the exit code or error. tracing's
  fmt layer already ignores write errors (`log_internal_errors` is off). Banned by the same
  lint; guarded by `crates/deacon/tests/closed_stderr.rs`.
- `exec`'s positional `command: Vec<String>` uses `#[arg(trailing_var_arg, allow_hyphen_values)]`
  so `deacon exec node --version` passes `--version` to the command, not clap. Any new
  subcommand that runs an arbitrary user command should do the same.
- To extend a trait used by many impls/runtimes with a new method, give it a default impl
  that delegates to an existing method (e.g. `Docker::exec_with_line_prefix` defaults to
  `exec`). Mocks and delegating runtimes then need no change; only override where the new
  behavior matters (and in the enum/wrapper runtimes that must forward it).
- **A dependency that gates `unsafe` behind a DEFAULT-ON feature must be taken with
  `default-features = false`.** The workspace `unsafe_code = "deny"` governs our code and
  says nothing about a dependency's, and most dependencies carry `unsafe` unremarkably. The
  narrow case worth guarding is a crate that is unsafe-free with a feature OFF, ships it ON
  by default, and so compiles `unsafe` into the graph as a side effect of a version bump
  with no diff to review beyond a version string — base64 0.23.0's `simd-unsafe` (#456).
  Enforced by `crates/core/tests/dependency_unsafe_features.rs`, whose `UNSAFE_BY_DEFAULT`
  table is the list; adding one is a data edit. "The crate contains unsafe" does NOT
  qualify — the entry has to be a default-on feature whose absence makes the crate
  unsafe-free, checked against that crate's own manifest.
- **Flag-backed env vars use clap's native `env=`, never a hand-rolled `std::env::var`
  read.** A CLI flag that is also settable via the environment MUST declare it on the
  `#[arg(...)]` (`env = "DEACON_<SCREAMING_FLAG>"`), so clap owns the precedence
  (flag > env > default) and `--help` advertises `[env: …]` for free. Do NOT read the same
  var by hand below the CLI layer — resolve at the `Cli` struct and thread the value down
  (see `--runtime`/`DEACON_CONTAINER_RUNTIME`, `--log-level`, `--no-redact`,
  `--override-config`; #180). `doctor`'s env snapshot in `core::doctor` is a *diagnostic*
  read (it reports which vars are set) and is the one legitimate exception — keep its list
  in sync with the canonical names actually consumed. Env-only knobs with **no** backing
  flag (`DEACON_NO_PROMPT`, `DEACON_CACHE_DIR`, `DEACON_LOG`/`RUST_LOG`, …) stay manual.

**Logging:**
- Use `tracing` spans for workflows: `config.resolve`, `feature.install`, `lifecycle.run`
- Structured fields over string concatenation
- Respect `DEACON_LOG` / `RUST_LOG` environment variables
- JSON logging mode: `--log-format json` (all logs to stderr, results to stdout)

**Imports Organization** (rustfmt enforces):
1. Standard library (`use std::...`)
2. External crates (`use serde::...`)
3. Local modules (`use crate::...`, `use super::...`)

**Testing Requirements:**
- ALL spec-mandated tests MUST be implemented (output formats, exit codes, edge cases)
- Unit tests for pure logic, integration tests for runtime boundaries
- Deterministic and hermetic (no network) - use fixtures and mocks
- Doctests MUST compile with proper trait imports and Default implementations

**Examples Hygiene:**
- Every `examples/*/` directory MUST have `exec.sh` that runs all README scenarios
- Scripts MUST clean up all resources (containers, images, volumes)
- Pin images to specific versions (e.g., `alpine:3.18` not `latest`)
- Keep README and `exec.sh` in lockstep

**Canary Patterns (`examples/*/exec.sh`):**
- **Cross-session memory: `examples/CANARY_STATUS.md`.** Before re-running canaries, check it — `✅` rows verified at the current `main` rarely need re-running; focus on `❓`/changed/`✗` areas. After running any canary, update its row (status + date + short commit). It also records which canaries are known `⚠️ fixture` (won't pass as-is, not a deacon bug) or `🚫 deferred`, so they aren't re-investigated each session.
- Config file MUST be at `.devcontainer.json` (root) or `.devcontainer/devcontainer.json`. Plain `devcontainer.json` at workspace root is NOT a spec discovery location and will fail config load.
- When parsing `deacon up` stdout as JSON, use `python3 -c '...'`, NOT `python3 - <<'PY'`. The heredoc collides with the printf pipe for stdin and python ends up parsing its own script as JSON.
- Don't `2>&1` inside `$( ... )` if you need to parse stdout — the result JSON is on stdout only; capturing stderr alongside breaks the parse.
- When wrapping a command with env vars (e.g. `COMPOSE_PROFILES`), use `env VAR=value cmd`, not `wrapper VAR=value cmd` — the wrapper function sees `VAR=value` as a positional arg.
- A feature's `install.sh` with `#!/usr/bin/env bash` fails on `alpine` bases (no bash, exit 127). Feature canaries should use a bash-capable base (`debian:bookworm-slim`); this is an example-fixture fix, not a deacon bug.
- Running canaries INSIDE this monorepo: `up` mounts the **git root** (`/workspaces/deacon`) to the container `workspaceFolder` (intended `--mount-workspace-git-root` default), so files the example keeps next to its config land under `/workspace/examples/<area>/<name>/…`, not `/workspace/…`. Pass `--mount-workspace-git-root false` on the example's `up` to mount the workspace folder directly. Not a deacon bug.

## Code Search & Refactoring with ast-grep

Use ast-grep (command: `sg`) for searching and rewriting code instead of `find`, `grep`, or regex-based tools.
ast-grep operates on Abstract Syntax Trees (AST), enabling precise pattern matching that respects language syntax.

**When to use ast-grep:**
- Searching for specific code patterns (function calls, struct definitions, trait implementations)
- Refactoring code at scale (renaming, restructuring, migrating APIs)
- Finding usages that regex would miss or over-match
- Enforcing code conventions or detecting anti-patterns

**Basic usage:**
```bash
# Search for a pattern in Rust files
sg --pattern 'unwrap()' --lang rust

# Search for function definitions
sg --pattern 'fn $NAME($$$ARGS) -> $RET { $$$BODY }' --lang rust

# Rewrite code (dry-run by default)
sg --pattern 'println!($$$ARGS)' --rewrite 'tracing::info!($$$ARGS)' --lang rust

# Apply rewrites
sg --pattern 'old_fn($ARG)' --rewrite 'new_fn($ARG)' --lang rust --update-all
```

**Pattern syntax:**
- `$NAME` - Single metavariable (matches one AST node)
- `$$$ARGS` - Variadic metavariable (matches zero or more nodes)
- Patterns match AST structure, not text—whitespace and formatting are irrelevant

**Best practices:**
- Always specify `--lang rust` for Rust codebases
- Test patterns with search before applying rewrites
- Use `--interactive` for selective rewrites
- Prefer ast-grep over regex for any structural code transformation
- For complex refactors, write YAML rules in `sgconfig.yml`

## OCI Registry Implementation (Consumer-Side)

**HTTP Client Trait Pattern:**
- Use HEAD requests to check blob/manifest existence (not GET - avoids downloading)
- Use GET for downloading blobs and manifests during feature installation
- When modifying `HttpClient` trait, update ALL implementations: `ReqwestClient`, `MockHttpClient`, `AuthMockHttpClient`, etc.

**Common Pitfalls to Avoid:**
- Don't use GET to check blob existence (wastes bandwidth)
- Don't forget to update test mocks when changing trait methods
- Do test with realistic mock responses matching OCI distribution spec

## Workspace-Trust Gate (Host-Side Lifecycle Hooks)

`initializeCommand` runs **on the developer's host** before any container
sandboxing. Any code path that wants to exec host shell from a
workspace-resident source (e.g. `devcontainer.json`, a future dotfiles
config in the workspace) MUST go through `crates/core/src/trust.rs`.

**The gate is OPT-IN (#892).** With nothing configured the policy is `Off`
and `initializeCommand` runs, as in the reference CLI, after one stderr line
saying so. On by default it failed every config that uses the hook — the first
difference a migrating user hit — while protecting little: `SECURITY.md` says
it is not isolation against a hostile repository, which can mount `/` or the
Docker socket without any host hook. Do not flip the default back without
revisiting that.

**Resolution order** (`cli.rs` global flags → `core::trust::resolve_host_policy`
→ `resolve_policy`), first match wins:

1. `--trust-workspace` or `--trust-workspace-persist` → `AlwaysAllow`
   (persist also records to `{user_data_folder}/trusted_workspaces.json`).
2. `--workspace-trust <off|allowlist|deny>` / `DEACON_WORKSPACE_TRUST` (clap `env=`).
3. `DEACON_NO_PROMPT=1` → `Deny`. It ignores the store.
4. The `workspaceTrust` setting in machine-owner `settings.json`. A bad value
   is an error, never a silent `off`.
5. Default → `Off`.

None of these is ever read from the workspace. `allowlist` →
`Allowlist({user_data_folder}/trusted_workspaces.json)`;
   pass only if the canonicalized workspace path is in the store. `trust.rs`'s
   `canonicalize_workspace` still resolves symlinks ON PURPOSE and must not be unified
   with `workspace::absolutize`, which stopped doing so in #665: trust keys on the
   directory whose contents will actually run, not on the path the user typed.

On deny, return `DeaconError::WorkspaceUntrusted { workspace, reason,
instructions }`. The display string already names the workspace and the
opt-in flags — don't reformat at higher layers.

**Adding a new host-side exec site:**
1. Resolve the policy at the CLI tier (don't pass raw flags deeper).
2. Call `check_workspace_trust(&workspace, policy).await?`.
3. Convert via `decision_to_result(decision)?` — `Trusted` becomes
   `Ok(())`, `Denied` becomes `DeaconError::WorkspaceUntrusted`.
4. If the trust source is workspace-resident, set the appropriate
   `HostTrustSource` on the consumer struct (see `DotfilesPhaseConfig`).

**No `deacon-core` API runs host shell around the gate** (#1087). The host-side Feature
installer (`FeatureFetcher::install_feature`) is gone — Features install in the image
build, through `DockerfileGenerator` — the synchronous host `lifecycle::run_phase` exists
only under `cfg(any(test, feature = "test-support"))`, and `dotfiles::apply_dotfiles` is
`pub(crate)`, reachable only through the gated `execute_dotfiles_phase`. Keep it that way:
a new public function that execs host shell is a new host-side exec site.

**This gate is deacon-specific.** The upstream containers.dev spec does
not mandate it. See `SECURITY.md` for the threat model and end-user
documentation. Every new host-side exec site MUST consult the policy, so
that a machine owner who enabled the gate gets it everywhere; skipping it
is a security regression — surface it in code review.

## Container Environment Probe Caching

**Architecture Overview:**
All subcommands that execute commands in containers use the shared `resolve_env_and_user()` helper with optional caching:

```rust
// Pass --container-data-folder to enable caching
let env_user = resolve_env_and_user(
    &docker_client,
    &container_id,
    cli_user,
    config_remote_user,
    probe_mode,
    config_remote_env,
    &cli_env_map,
    args.container_data_folder.as_deref(),  // Cache folder
).await?;
```

**Cache behavior:**
- Location: `{cache_folder}/env_probe_{container_id}_{user}_{mode}.json` (container and user percent-encoded; written atomically)
- Performance: 10-50x speedup on cache hit (90-98% latency reduction)
- Invalidation: Automatic on container ID change
- Error handling: Best-effort with graceful fallback

**Implemented in:** `up`, `exec`, `run-user-commands`
**Future subcommands:** Any command executing lifecycle hooks should implement this pattern

See `docs/ARCHITECTURE.md` for implementation checklist and code references.

## Differential Parity Suite (`crates/parity-harness/`)

**Design, vocabulary and the two authorities live in [`docs/PARITY.md`](docs/PARITY.md)** —
what a divergence is, what a tolerance is and how one goes stale, the three oracle types,
the eleven observable channels and the normalization philosophy, what to do when you find a
difference, and the maintainer's standing rule on waivers. Read it once. This section is the
operational half: how the lanes run, how to verify a change locally, and the rules that have
cost time.

**Current state is `parity/SPEC_STATUS.md`; the current verdict is the latest nightly**
(`gh run list --workflow=parity.yml --branch=main`). Neither belongs in prose — a status
snapshot in a markdown file goes stale within the day. When a scenario teaches us something,
the `SPEC_STATUS.md` row changes in the same commit.

**The lanes**, split by what a case NEEDS rather than by what it is about — which is what
lets most of the suite gate every pull request:

| Binary | Needs | Runs where |
|---|---|---|
| `parity_hermetic` | nothing | every profile, `dev-fast` included; Linux, macOS and Windows (#441) |
| `parity_registry` | an OCI registry (no daemon, no oracle) | profiles whose JOB is provisioned for `ghcr.io`: `mvp-integration` (a required PR check with a GHCR token), `ci`, `docker`, `full`, `default`, the release gate — NOT `dev-fast` (#544) |
| `parity_docker` | Docker | wherever a daemon exists; the release gate |
| `parity_differential` | Docker + the pinned oracle | `--profile parity` ONLY (nightly) |
| `parity_harness_faults` | nothing | `default`, `dev-fast` — the hermetic guard proving the comparison can fail (oracle mismatch, timeout, normalization failure, injected difference) |

`driver::lane_of` derives a case's lane from THREE prerequisites — `oracleType` (the
reference), `resourceGroup` (the daemon) and `needsRegistry` (a registry) — so a lane
never *skips* a case it cannot run — a case it cannot run is in another lane, written down
rather than discovered at run time. Live parity runs ONLY under `cargo nextest run --profile
parity`; every other profile excludes it, so those lanes are truthful by non-selection — a
green fast run never implies parity ran. There is no env-var opt-in and no silent skip: a
missing oracle, absent Docker, or a normalization failure FAILS with a cause-specific
`HarnessError`. The nightly runs `--no-fail-fast` (its job is to enumerate a work queue, not
to stop at the first item) and gates nothing; the three no-oracle lanes DO gate —
`release.yml` runs `binary(=parity_hermetic) | binary(=parity_registry) |
binary(=parity_docker)` in its verify job.

**The registry axis is DERIVED from case data, never hand-listed** (#544). A case that
reaches `ghcr.io` declares `"needsRegistry": true` in its own record, exactly as a
Docker-backed case declares its `resourceGroup`; `driver::needs_registry` reads it and
`lane_of` routes on it. Adding one stays a pure data edit. Two rules travel with it:
re-laning is a **laning** change, so nothing a moved case asserts may be rewritten to fit
the new lane (`bhv-extends-feature-version-override` keeps its `git:1.3.2` → `git:1.3.8`
pin — that pin IS the behavior); and a Docker case that also reaches a registry stays in
`parity_docker`, since every job with a daemon has network.

**`parity_hermetic`'s "no network" is enforced, not promised.** Its own
`hermetic_lane_runs_without_a_network` re-runs the lane's drivers inside a fresh user +
network namespace (`unshare --map-root-user --net`). Reproduce a suspected leak with
`unshare -rn cargo nextest run -E 'binary(=parity_hermetic)' --no-fail-fast --offline`. The
guard is `#[cfg(target_os = "linux")]` — a visible non-selection off Linux, never a runtime
skip — and FAILS with a cause-specific message when the host cannot create a namespace. If
it goes red, move the case with `needsRegistry`; do NOT weaken what the case asserts.
Its sibling `hermetic_lane_requests_no_real_host` catches what the namespace cannot: a case
that reaches out and IGNORES the answer (#1052). It re-runs the drivers under a recording proxy
and fails on any request to a non-reserved host; to find the case, drive the group one case at
a time under a logging proxy. If the request is incidental to the case's subject, point it at
a reserved host or a closed loopback proxy (the case's own `env`) instead of re-laning it.

**`.config/nextest.toml` gotcha, learned the hard way.** Editing the profiles once silently
dropped the `default-filter` from four of them, so `dev-fast` selected every Docker binary.
`tomllib` still reports a profile as *present* when only its `[[…overrides]]` blocks
survive — so "the profile exists" is NOT the check. After any edit, assert that **every**
profile carries a filter.

**The two pins are WATCHED, weekly, by a check that reports and never gates.**
`.github/workflows/pinned-authorities.yml` runs
`scripts/parity/check-pinned-authorities.sh`, which compares `parity/oracle.json`
against npm's `latest` and every document in `parity/spec/<pin>/manifest.json` against
upstream HEAD **by recorded `sha256`, per document**. `parity.yml` already asserts the
INSTALLED oracle equals the pin — right for reproducibility, structurally blind to
upstream moving — and this asks the other question. Run it by hand any time:
`./scripts/parity/check-pinned-authorities.sh` (exit 0 current, 10 drift).

Two things about it are deliberate. It compares **documents, not commits**: at the time
it was written exactly one of eighteen had changed since the pin, and that one was
`supporting-tools.md`, a listing of editors — a check firing on any new commit would have
cried wolf and been ignored. And it **never gates**: a bump re-baselines every
`live-differential` case, so the procedure is bump → run the nightly → diff the diverging
set → adjudicate each change, which is a human exercise. Drift produces one tracking
issue, updated in place. Its title is `chore(parity): …` with NO `parity-drift` label on
purpose — `registry.rs::owes_a_behavior_row` would otherwise demand a `SPEC_STATUS.md`
row for it and redden the ledger check on every open PR; drift in a pin is not a behavior
difference and owes no row.

**Verifying locally.** Docker works in this dev container and the pinned oracle installs
cleanly, so verify parity changes for real rather than reasoning about them:

```bash
npm install -g @devcontainers/cli@0.93.0
cargo nextest run --profile parity
```

Docker etiquette, every line of it learned from a leak:

- Docker-backed cases run in isolated temp workspaces behind the `DockerWorkspace` RAII
  guard. A run cancelled partway leaves orphans that trip the next run's resource
  reclamation guard (`all predefined address pools have been fully subnetted`).
- Reclaim by removing containers whose `devcontainer.local_folder` label names a directory
  that no longer exists **and** containers/networks carrying the `deacon-conf-` name prefix.
  A label-only sweep is not enough: Compose sidecars (`deacon-conf-*-db-1`) carry no label
  and keep their network referenced, so `docker network prune` skips it and the leaked
  network trips the guard anyway.
- **Name-marker sweeps match case-INSENSITIVELY, and a case's workspace basename must be
  lowercase** (#442). Compose lowercases its project name and derives it from the workspace
  basename, so a mixed-case `tempfile` basename names resources that match nothing and the
  sweep looks like it is working while the leak stays. `DockerWorkspace::new` creates a
  lowercase child directory for exactly this reason.
- A guard that scans daemon-global state races sibling cases mid-teardown and reports a
  false leak (#442). Scope any new guard to the resources its own tier created.

**Growth rule: every wild bug becomes a scenario before it is fixed.** Adding one is a pure
data edit in `parity/cases/<area>.json` — no new Rust. Periodically mine the reference's own
e2e fixtures and real-world configs for scenarios the suite does not have yet.

**Every case runs against a COPY of its fixture, never `parity/fixtures/` itself** (#680), and
`workspace::FixtureIntegrity` fingerprints the committed trees before/after each case and fails
if they changed. Isolation used to be Docker- and `fs-heavy`-only, on a read-only assumption
nothing enforced — a `build` past a policy gate wrote a `devcontainer-lock.json` into the repo.
The guard should never fire; it is the proof the copy works. A fixture write matters beyond a
dirty tree: `fixtureHash` feeds `caseHash`, so such a case changes its own hash by running.

**An operation can set environment variables** (`"env": {"DEACON_X": "..."}`), which is how a
knob with no backing flag becomes reachable from a case at all. `${WORKSPACE}` is substituted in
VALUES as well as argv, so a case can point a source-shaped knob at a file its own fixture
materialized. A `DEACON_`-prefixed variable is REFUSED on a `live-differential` at load time —
the reference cannot honor one, so the sides would get different inputs and any difference would
be the suite's own doing; use `spec-expectation`. See `docs/PARITY.md`.

**A case whose subject is an INPUT must be perturbed at the input, not the assertion.** Disable
the channel that carries it and confirm the case diverges. `case-build-disallowed-env-gate`
asserted `outcome: error` on a policy refusal and passed with the policy input disabled, because
`build` fails in a hermetic lane anyway — a case that covers nothing is indistinguishable from a
passing one until you take the input away.

**Rules that have cost time:**

- **Measure the divergence before sizing the fix.** A diverging path that names an array
  names one opaque blob, not one field: `compare.rs::diff_paths` diffs arrays wholesale, so
  filling the fields an issue happens to name can turn *zero* cases green.
- **A "deacon follows the spec, the CLI deviates" row is only as good as the spec text
  behind it.** Grep `parity/spec/c95ffeed/` before trusting one — on a spec-silent output
  surface the reference is the authority, and the difference is deacon's.
- **Case data can be environment-pinned** (host OS, Docker capabilities, uid assumptions,
  image pulls). The first run on a new substrate is a measurement, not a regression.
- **Before assuming a change made things worse**, diff your run's diverging case ids against
  a recent `main` nightly; identical sets mean your change is neutral.

## Pre-Implementation Checklist

Before implementing any new subcommand or feature:
1. Read complete spec (SPEC.md, data-model.md, contracts/)
2. Verify data structures match spec shapes exactly
3. Identify all spec-defined algorithms to implement precisely
4. Plan input validation and filtering per spec requirements
5. Ensure full config resolution with extends chains if needed
6. Verify JSON schema, ordering, and exit code contracts
7. List all spec-mandated tests to implement
8. Identify existing helpers/loaders to reuse (not reimplement)
9. Plan nextest test groups for new integration tests

Document this checklist in plan.md or PR description to prevent spec drift.

**When adding a `String` / `Option<String>` field to `DevContainerConfig` or
`FeatureMetadata`:**

1. Does it hold a user-template string (image ref, env value, path, command) or a fixed
   identifier (enum-like, service name)?
2. If template: add it to `apply_variable_substitution` AND
   `apply_variable_substitution_advanced` in `crates/core/src/config.rs`. Add a unit test
   mirroring `test_substitution_covers_image_and_compose_file`. If the field lives on
   `FeatureMetadata` instead, substitute at the read site (see PR #122 for the mount
   pattern and PR #125 for the entrypoint / container_env pattern — both build a
   `SubstitutionContext` anchored to the workspace folder with `devcontainerId` from
   `compute_dev_container_id(&identity.labels())`).
3. Before deciding a field is a "fixed identifier" that stays unsubstituted, MEASURE the
   reference: it substitutes the whole document, enum-valued and identifier fields
   included (`shutdownAction`, `waitFor`, `userEnvProbe`, `service`, `runServices`,
   `capAdd`, `securityOpt` — all MEASURED at oracle 0.93.0, #939). A field with an enum
   check is checked on the SUBSTITUTED value (`ConfigLoader::validate_substituted`), so
   `--strict` never rejects a template, only what it resolves to.

**Object-shaped raw-JSON fields carrying user templates must ALSO be substituted.**
The checklist above is worded for `String`/`Option<String>` fields, but a
`serde_json::Value` field that holds user template strings (`build`, `mounts`,
`customizations`) must be recursively substituted via
`VariableSubstitution::substitute_json_value{,_with_options}` in BOTH passes — the
reference CLI resolves `${localWorkspaceFolder}` / `${localEnv:*}` /
`${containerWorkspaceFolder}` inside them (e.g. `customizations.vscode.settings`).
`customizations` was missed this way (#312). The `#[serde(flatten)] extra` UNMODELED
passthrough is substituted the same way, in both passes (#921): the reference substitutes
its whole document generically, so an unknown top-level key's string leaves resolve like a
modeled field's (object KEYS stay as written).

**Config validation philosophy (constitution IV — "strict on mistakes, faithful on the
unmodeled"):** two-sided, applied consistently. *Since #916 (pending sign-off), "fail fast" on a
mistake the reference tolerates means strict mode; default mode tolerates it with one warning via
`Strictness::tolerate`.*
- **Modeled fields fail fast on the developer's mistakes.** Typed fields already do this
  (e.g. `forwardPorts: "3000"` → type error). Object-shaped fields stored as raw JSON MUST
  match: `features` and `customizations` use `deserialize_object_value` to reject a non-object
  with a precise message. When you add a new object-shaped `serde_json::Value` field, wire it
  to that deserializer too — don't leave it lenient (inconsistent strictness is a defect).
- **Unmodeled fields are preserved, never dropped.** `DevContainerConfig` carries
  `#[serde(flatten)] pub extra: serde_json::Map<…>` so unknown / future / editor-specific
  top-level keys round-trip through `read-configuration` instead of being silently dropped
  (a fidelity loss vs the reference). It is merged (deep, overlay-wins) in `merge_two_configs`
  and variable-substituted in both passes, as the reference substitutes it (#921). A key in it
  that the pinned schema does not allow (`SCHEMA_TOP_LEVEL_PROPERTIES`, kept equal to
  `parity/spec/c95ffeed/devContainer.base.schema.json` by a unit test; `extends` is exempt)
  gets ONE warning naming it in default mode and is rejected under `--strict`. The same map
  also holds schema keys deacon does not model (`$schema`, legacy `context`) and wrong-typed
  properties set aside by #916 — neither is "unknown", so neither warns twice. Adding any field to
  `DevContainerConfig` forces updates to the `Default` impl and `merge_two_configs` (both
  exhaustive); the compiler flags the few non-`..Default` test literals (e.g. `plugins.rs`).
  Nested-struct unknown-field preservation (HostRequirements/PortAttributes/SecretMetadata)
  is a deferred follow-up (~43 exhaustive-literal edits); top-level + untyped passthrough
  (`build`, `gpu`) already cover the real forward-compat surface.
- **Every modeled optional is `Option<T>` + `skip_serializing_if`, including the
  collections** (#398/#400). `read-configuration` must emit an authored `"capAdd": []` and
  omit an unauthored one; a bare `Vec` cannot tell those apart, and a
  `skip_serializing_if = "Vec::is_empty"` on a bare field collapses the distinction from
  the *other* direction and makes the defect permanent. Read the flat view through the
  same-named borrowing accessor (`config.cap_add()` → `&[String]`); the field
  (`config.cap_add`) is the authored-or-not `Option`. When *writing*, materialize only on a
  real contribution — `get_or_insert_default()` inside a guard, never before an `extend`
  that may be a no-op, or you re-create a key nobody wrote. Merging goes through
  `combine_if_authored`, which stays `None` when neither side authored the property.
  An authored `null` is the third state: the loader strips top-level nulls before typing
  (typed behaviour is as if the key were omitted) and records their key paths in
  `DevContainerConfig::authored_nulls`; `insert_authored_nulls` puts each back where the
  serialized output has no value, as the reference echoes them
  (`bhv-readconfig-authored-null-echoed`). `mergedConfiguration` is SYNTHESIZED, not
  echoed: like the reference, deacon materializes `containerEnv`/`remoteEnv`/
  `portsAttributes`/`hostRequirements` there even when empty, and recomputes
  `hostRequirements` (`normalize_merged_configuration_shape`,
  `bhv-readconfig-merged-computed-empties-emitted`). The parity normalizer no longer
  drops absent optionals on that block, so a regression there is visible.

**Dockerfile location parity:** the canonical containers.dev form is nested
`build.dockerfile`; the top-level `dockerFile` is legacy. Any code resolving the Dockerfile
must accept BOTH (see `extract_build_config` in `commands/build/mod.rs` and `up`'s
`image_build.rs`).

**Build feature installation (`deacon build`):** all four config shapes install features
and the user `--image-name` must resolve to the FEATURE-EXTENDED image, not the base.

**The Feature-install stage becomes `root` and restores the image's user** (#685). Emit
`USER root` right after the stage's `FROM`, and `ARG _DEV_CONTAINERS_IMAGE_USER=<image user>`
+ `USER $_DEV_CONTAINERS_IMAGE_USER` after the install layers and `containerEnv` — on BOTH
generator entry points (`generate` and `generate_install_stage_from`). Unconditionally, never
gated on knowing who the base runs as. Without the switch, every Dockerfile ending in a
non-root `USER` — what the `mcr.microsoft.com/devcontainers/*` images and most hand-written
devcontainer Dockerfiles do — fails its first `install.sh` write. The restored user follows
the IMAGE (the Dockerfile's own `USER`, else the base image's), NOT the configuration's
`containerUser`; that is `FeatureInstallEnv::image_user`, and it is what the reference
restores.

**`dockerfile_utils` is a full port of the reference's `dockerfileUtils.ts`, not a subset**
(#686 — it used to say otherwise in its own module doc, and the gap that claim excused made
`${cloud:+mcr.microsoft.com/}azure-cli:latest` resolve to `trueazure-cli:latest`). Anything
touching `FROM`/`USER` resolution must keep `crates/core/tests/dockerfile_utils_parity.rs`
at zero divergences. **Every expectation in its fixture was MEASURED against the reference's
own compiled source at the pinned oracle version — never hand-edit one to make a test pass**;
regenerating it means re-measuring. `Dockerfile::base_image` is the faithful answer;
`resolve_base_image` is that plus the reference CALLER's one step (an empty answer means
"nothing to inspect"), and it reports `scratch` as the reference does (#916). A run that would
then inspect `scratch` fails, as the reference's does on `docker pull scratch`: every caller
about to inspect the base image goes through `ensure_inspectable_base_image` first.

**Never chain a build through a daemon-local tag** (#595). A `docker-container` driver
builder runs in an isolated BuildKit container that cannot read the daemon's image store,
so a second build whose `FROM` names a tag deacon just created can only run on the docker
driver. deacon used to force that with `--builder default`, which silently overrode the
builder the user selected and took OCI export, local cache export and multi-platform output
with it — and was also why a foreign `--platform` could not resolve its own base (#593).
The shape now, which is the reference CLI's own:
- Dockerfile / image-reference: ONE BuildKit invocation over ONE document —
  `base_stage_for_features` names the stage to build on (the config's `build.target`, else
  the final stage, aliased if unnamed), `prepare_feature_layer` emits the install stage, and
  `merge_dockerfile_with_feature_stage` splices them. An image-reference config synthesizes
  `FROM <image>` into a temp context first. Driven by `execute_single_container_build` →
  `execute_docker_build(..., &BuildOverlay)`.
- Because there is only one build, anything the BASE half needs must arrive on it:
  `build.args`, `build.options`, `--target`. A missing `--build-arg` here is invisible in
  the JSON outcome and shows up only in the image (`integration_up_dockerfile_features`).
- `devcontainer.metadata` is computed BEFORE the build, from the base image resolved out of
  the Dockerfile (`dockerfile_utils::resolve_base_image`, the reference's `findBaseImage`)
  plus one entry per Feature plus the config pick, and written as a `--label` on that same
  build. There is no stamping pass.
- The primary build runs `docker buildx build`, never `docker build`: the latter always uses
  the daemon's own "default" instance and ignores the selected builder, pin or no pin. Only
  `--buildkit never` keeps `docker build` (it is the only way to reach the legacy builder).
- `--output` rides the build. Only `--push` is deferred (single-platform builds load
  locally, so the push happens from the daemon afterwards; a multi-platform build cannot
  `--load`, so its push stays on the invocation).
- Compose: `execute_compose_build_with_features` resolves the service shape and reuses
  `up::compose::resolve_compose_feature_image` (shared with `up`), which builds the service's
  Dockerfile and the Feature stage as one document too — THROUGH Compose for both shapes. An
  `image:` service's document is the reference's one-`FROM`
  `FROM <image> AS dev_container_auto_added_stage_label`, built over the reference's empty
  context (`<user-data-folder>/empty-folder`) and tagged `vsc-<folder>-<sha256>` by an
  `image:` in the build override (#1082) — never the service's own `image:`, which is the
  pulled base and must not be clobbered. It still `retag_image`s the produced
  image with the deterministic tag + every `--image-name`; otherwise `--image-name` points at
  the pre-feature base and the installed features are invisible — and canaries that only
  check the JSON outcome (not image contents) won't catch it, so verify with
  `docker run <tag> cat <marker>`.
- **Never build a Compose service outside Compose** (#628, #629, #1082). A `build:` service's own
  `build:` keys — `args`, `labels`, `target`, and whatever is added next — apply only if
  Compose renders the service, so both the Features-free and the Features-declaring build run
  `docker compose build` and layer ONE inline override (`ComposeBuildOverlay::to_yaml`, written
  to `<user-data-folder>/docker-compose/` and passed with `-f <path>`, #1080) naming ONLY what deacon adds: the merged Dockerfile, `target`,
  and `additional_contexts`. This is the reference CLI's
  own shape. Forwarding the keys instead is what dropped `build.args` for a year with
  `outcome: success` on both sides — enumerate nothing, override narrowly. Settings Compose
  has no document key for (`--no-cache`, `--builder`) ride the invocation; ones it has no
  flag for (`cache_from`, `cache_to`, `platforms`) ride the document.
- **`devcontainer.metadata` on a Compose build is a Dockerfile `LABEL`, NEVER a `build.labels`
  value in the override.** Compose hands the build to `docker buildx bake` as JSON, and bake
  interpolates the document's values a SECOND time, so a `$$`-doubled `${devcontainerId}` (every
  `docker-in-docker` Feature's metadata has one) or any `${…}` in the configuration as authored
  fails the build with `Unknown variable`. The reference writes `LABEL devcontainer.metadata="…"`
  in the document it builds (`getDevcontainerMetadataLabel`), and so does deacon
  (`features_build::metadata_label_instruction`, a backslash before every `"`, `\` and `$`): at the
  end of the Feature stage, in an `image:` service's synthesized one-`FROM` document, and in the
  reference's added `dev_containers_target_stage` on a Features-free `build:` service
  (`up::compose::write_label_stage_dockerfile`). `ComposeBuildOverlay` has no label field, so the
  key cannot come back. Single-container builds keep `--label`, which nothing interpolates.
- `up` follows the same rule: a Dockerfile config that declares Features defers its base
  build (`deferred_dockerfile_build` in `up/mod.rs`) so `container.rs` can build base +
  Features together.
- **The merged Dockerfile a Compose override names MUST live inside a declared local build
  context** (#743). buildx 0.37 gates reading any local path outside a build context behind
  an `fs.read` entitlement, and a Compose `build.dockerfile:` IS such a read — a CLI `-f` is
  NOT (it is client-sent, which is why the single-container executors are unaffected and why
  only the Compose route broke). Declaring a directory as a named local context grants the
  entitlement for that directory, so the document goes in `feature_staging_dst_folder` (the
  `dev_containers_feature_content_source` context) via `compose_feature_dockerfile_path`,
  NOT in `feature_staging_root` one level up. This is also the reference CLI's layout — its
  `Dockerfile-with-features` sits in the same `dstFolder` it passes as `additional_contexts`.
  The old comment claiming "BuildKit resolves it independently of where the context lives"
  was true until 0.37 and is the trap; the invariant is guarded hermetically by
  `the_merged_dockerfile_sits_inside_the_declared_feature_content_context`, because the
  defect itself reproduces only on buildx >= 0.37 and a Docker-gated test would have been
  green on every machine that had the bug.

## Deferral Tracking

When implementing complex features in phases (MVP-first approach):

1. **Document deferrals in research.md** with numbered decisions explaining rationale
2. **Add deferred work to tasks.md** under a "## Deferred Work" section:
   - Reference the research.md decision number
   - Include specific acceptance criteria
   - Use `[Deferral]` tag in task description
3. **A spec is NOT complete** while deferred tasks remain unresolved

Example tasks.md entry:
```markdown
## Deferred Work

- [ ] T050 [Deferral] Thread resolved FeatureMetadata through flows per research.md Decision 6
  - **Decision**: Use from_config_entry() for MVP; from_resolved() when metadata available
  - **Rationale**: Requires architectural threading beyond MVP scope
  - **Acceptance**: featureMetadata includes version, name, description from resolved features
```

When reviewing PRs, verify research.md deferrals have corresponding tasks.md entries.

## Common Anti-Patterns to Avoid

- **Data Structure Mismatch**: Using `Vec` when spec defines `map<string, T>`
- **Incomplete Resolution**: Loading top-level config only, ignoring extends chains
- **Silent Fallbacks**: Passing invalid inputs to downstream logic instead of filtering
- **Ordering Violations**: Using `BTreeMap` when spec requires declaration order (use `Vec` or `IndexMap`)
- **Exit Code Gating**: Only honoring special exit codes in one output mode (spec applies to all)
- **Test Gaps**: Implementing features without spec-mandated tests
- **Missing Nextest Config**: Adding integration tests without configuring test groups
- **Suboptimal Test Grouping**: Using docker-exclusive when docker-shared would work
- **Untracked Deferrals**: Documenting deferrals in research.md without corresponding tasks.md entries

## Verified Non-Bugs (Don't Re-File)

Things that LOOK like bugs but aren't, with rationale. Adding here prevents the
rediscover-and-investigate loop:

- **`ContainerIdentity::hash_workspace_path` walks to git root unconditionally**
  (`crates/core/src/container.rs:152`). This is SYMMETRIC across `up`/`exec`/`down`/
  `run_user_commands`, so identities match. The exec bug #111 was elsewhere (exec walked
  the path BEFORE `load_config`, loading the wrong config). Confirmed empirically by
  running `up --workspace-folder X` then `down --workspace-folder X` — same workspace_hash.
- ~~`cap_add`, `security_opt`, `service`, `run_services`, `wait_for` not substituted~~ —
  REVERSED by #939. #124 ruled these fixed identifiers without measuring the reference,
  which substitutes every one of them (oracle 0.93.0, `configuration` and
  `mergedConfiguration`). They are substituted in both passes now; don't re-file the old
  ruling as a non-bug.
- **`down` and `up --remove-existing-container` don't touch the host lifecycle records
  (`~/.deacon/state/<workspace hash>/<phase>.json`).** Correct since #944, which REVERSED
  the entry that stood here ("markers should survive `down && up` for resume workflows")
  and the #280/#117 rationale behind it: nothing skips a hook on those records any more.
  The only completion gate is the reference's in-container markers
  (`core::container_markers`, #895), keyed on the container's `Created` / `StartedAt`, so a
  NEW container — after `docker rm -f`, `down --remove` or `--remove-existing-container` —
  runs its create-time hooks and dotfiles again, and the SAME container does not. The host
  records are a write-only log (`deacon clean --lifecycle-markers` deletes them); do not
  reintroduce a read of them as a skip gate.
- **deacon reads a malformed or mistyped `devcontainer.json` the way the reference does, and
  that is the design, not a lost validation** (#916). Default mode: a hard JSONC syntax error is
  recovered by `deacon_core::jsonc_recover` (a token-for-token port of the reference's bundled
  `jsonc-parser`, consulted only after deacon's own parse fails — keep
  `crates/core/tests/jsonc_recovery_parity.rs` green and never hand-edit its MEASURED fixture);
  a top-level property that does not type on its own (wrong JSON type, or a value outside a
  closed enum such as `userEnvProbe: telepathy`) is set aside verbatim — `features` into its
  raw-JSON field, anything else into the `extra` passthrough — so `read-configuration` echoes it
  as authored and no typed consumer acts on it. Each tolerance warns ONCE per process
  (`config.rs::tolerate_once`, because one run can read a document twice). Consumers then act
  as the reference acts: Feature resolution iterates a non-object `features` with JavaScript's
  `Object.keys` (`DevContainerConfig::features_as_reference_iterates`, so a string fails on the
  id `"0"`), an unknown `waitFor` runs every phase (`lifecycle::wait_for_phase_with`), and an
  unknown `userEnvProbe` probes with a plain `shell -c` (`effective_user_env_probe` →
  `ContainerProbeMode::PlainShell`). Strict mode (`--strict` / `DEACON_STRICT`) returns the
  pre-#916 error verbatim. Rows: `bhv-readconfig-malformed-jsonc-rejected`,
  `bhv-readconfig-wrong-type-{features,forwardports}-rejected`,
  `bhv-readconfig-unsupported-enum-rejected` (ids kept for stability; all "matches the
  reference"). Their live-differential cases carry NO tolerance; the `DEACON_STRICT=1`
  spec-expectation cases pin the strict errors. Trust decisions stay strict in both modes
  (`initialize_command_author_trusted` loads fragments with `Strictness::Strict`). Still
  divergent, unchanged by #916: the `extends` family
  `bhv-readconfig-extends-{missing,cycle}-rejected` / `bhv-readconfig-extends-merged`
  (`deacon-extension`, linked from `ext-extends-resolution`, waiver-backed). Conversely,
  deacon **preserving** unknown fields matches the reference
  (`bhv-readconfig-unknown-field-preserved`); silently dropping them WOULD be a bug. These are
  the declarative `case-errors-decl-*` / `case-*-reference-lenient-*` cases in `parity/cases/`;
  tolerances resolve against `parity/ALLOWLIST.json`.
- **The three `bhv-readconfig-extends-*` behaviors carry `reference: divergent`, not
  `not-applicable`, and that is correct** — even though every other `deacon-extension`
  behavior uses `not-applicable`. The axis records whether the reference *has the surface*,
  not whether it has the feature: `not-applicable` means the reference CLI has no concept of
  the behavior at all (`down`, `doctor`, host CA injection, user profiles — no such
  subcommand or knob exists). The reference **does** have `read-configuration` and **does**
  process a config containing `extends`; it just echoes it literally instead of resolving.
  That is an observable difference on a surface both sides expose, so it is `divergent`, and
  RULES.md line "Backs which reference status: `divergent`" is why each one is waiver-backed.
  Do not "normalize" these three to match their siblings.

## Output Streams Contract

**JSON modes** (`read-configuration` and `up`, always; `build` unless `--output-format text`; `doctor --json`; `down`/`clean`/`outdated --output json`). `up`, `build` and `run-user-commands` write their result on ONE line, as the reference does (#893):
- **stdout**: Single JSON document only (newline terminated)
- **stderr**: All logs, diagnostics, progress via tracing

**Text modes** (default):
- **stdout**: Human-readable results only
- **stderr**: All logs, diagnostics, progress via tracing

**Examples:**
```bash
# JSON mode - safe parsing (read-configuration always prints JSON; it has no --output flag)
deacon read-configuration > config.json 2> logs.txt

# Text mode - human readable
deacon doctor > diagnosis.txt 2> logs.txt

# Parse JSON safely
OUTPUT=$(deacon read-configuration 2>/dev/null)
echo "$OUTPUT" | jq '.configuration'
```

## Makefile Targets Reference

**Fast Development Loop:**
- `make dev-fast` - fmt + clippy + fast tests (recommended during iteration)
- `make test-nextest-fast` - Unit/bins/examples + doctests (excludes docker/smoke)

**Targeted Testing:**
- `make test-nextest-unit` - Unit tests only (super fast)
- `make test-nextest-docker` - Docker integration tests
- `make test-nextest-smoke` - High-level smoke tests

**Full Validation:**
- `make test-nextest` - Complete parallel suite (before PR)
- `make release-check` - Full quality gate (fmt + clippy + test + build)

**Utilities:**
- `make test-nextest-audit` - View test group assignments
- `make fmt` - Format all code
- `make clippy` - Lint with warnings as errors
- `make coverage` - Generate coverage report with llvm-cov

## Important Files & References

**Must-Read Documentation:**
- `.specify/memory/constitution.md` - Development principles and constraints
- `AGENTS.md` - Quick reference for AI assistants
- `parity/SPEC_STATUS.md` - Hand-maintained record of deacon's behavior vs the reference CLI; `parity/cases/` holds the scenarios behind it (see Differential Parity Suite)
- `docs/ARCHITECTURE.md` - Cross-cutting patterns (env probe caching, etc.)
- `.github/copilot-instructions.md` - Detailed development guidelines

**Key Implementation Files:**
- `crates/core/src/config.rs` - Configuration resolution with extends chains
- `crates/core/src/container_env_probe.rs` - Environment probing with caching
- `crates/core/src/container_lifecycle.rs` - Lifecycle command execution
- `crates/deacon/src/commands/shared/` - Shared command helpers

**Configuration Files:**
- `.config/nextest.toml` - Test parallelization and grouping
- `Cargo.toml` - Workspace configuration
- `Makefile` - Common development tasks

## Dependencies & Toolchain

**Active Technologies:**
- Rust 1.70+ (Edition 2021, stable toolchain)
- `clap` - CLI argument parsing
- `serde`/`serde_json` - Configuration and JSON handling
- `tracing`/`tracing-subscriber` - Structured logging
- `thiserror` - Domain errors (core)
- `anyhow` - Error context (binary)
- `tokio` - Async runtime
- `reqwest` - HTTP client (rustls TLS)
- `cargo-nextest` - Parallel test execution

**Container Runtimes:**
- Docker (default, production-ready)
- Podman (supported; required CI lane runs the integration suite against rootless Podman). Podman-specific handling lives behind `CliRuntime::is_podman()` in `crates/core/src/docker.rs`: image-ref qualification (`localhost/…` / `docker.io/library/…`), `podman ps` JSON shape (`Id`+`Names` array), SELinux `--security-opt label=disable`, and rootless `--userns=keep-id` for non-root users (`podman_create_args`, mirroring upstream `getPodmanArgs`). Remaining gap: GPU passthrough is not wired for Podman (`detect_gpu_capability` short-circuits to "unavailable").

## CI/CD Requirements

GitHub Actions runs on every PR:
- Format check: `cargo fmt --all -- --check` (must pass)
- Lint: `cargo clippy --all-targets -- -D warnings` (zero warnings)
- Tests: `make test-nextest-fast` (Ubuntu), `make test-nextest-ci` (full)
- Smoke tests: `make test-nextest-smoke` (serial with Docker)
- Coverage: Minimum threshold enforced via cargo-llvm-cov
- PR title: must follow Conventional Commits (`.github/workflows/pr-title.yml`)

**PR Title Conventional-Commit Types (CI-enforced):**
The "Validate PR title follows Conventional Commits" check (amannn/action-semantic-pull-request)
allows ONLY these types: `feat`, `fix`, `perf`, `docs`, `refactor`, `ci`, `build`,
`chore`. **`test` and `style` are NOT allowed** and will fail the check / block merge.
Use `chore` for test-only or tooling PRs (e.g. `chore(tests): …`). The squash merge
uses the PR **title**, not the commit subject — so a commit may say `test(up): …` as
long as the PR title is an allowed type. Editing the title (`gh pr edit <n> --title …`)
re-triggers the check.

**Common CI Failures:**
- Trailing whitespace anywhere (run `cargo fmt --all`)
- Clippy warnings (run `cargo clippy --all-targets -- -D warnings`)
- Doctest failures (missing trait imports, missing Default implementations)
- Test race conditions (reclassify to more conservative nextest group)
- PR title using a disallowed type (`test`/`style`) — retitle to `chore`

**Every GitHub Action is pinned to a full commit SHA** (`uses: owner/repo@<40-hex> # vX.Y.Z`).
`scripts/check-action-pins.sh` (run by `scripts/lint-scripts.sh`, i.e. the CI
`Lint (shell + workflows)` job) fails on any tag/branch ref; local `./…` and `docker://`
refs are exempt. Resolve a new pin with
`git ls-remote https://github.com/<owner>/<repo> 'refs/tags/<tag>' 'refs/tags/<tag>^{}'`
(take the peeled `^{}` commit for an annotated tag) and keep the `# <tag>` comment —
Dependabot (github-actions, one grouped weekly PR) bumps SHA and comment together.

**MSRV / `dtolnay/rust-toolchain` gotcha:** the toolchain is the step's
`with: toolchain:` input, NOT the action ref — the action is SHA-pinned to its `master`
branch (`# master`). The `MSRV (cargo check)` job (and `release.yml`'s verify job) pass
`toolchain: "1.95"`, which MUST equal `rust-version` in root `Cargo.toml`
`[workspace.package]` (`check-action-pins.sh` enforces it; keep the value QUOTED — YAML
reads a bare `1.100` as the float `1.1`). The MSRV used to be the ref (`@1.95`), and
dependabot read it as an ordinary action version and bumped it — PR #168 pushed it to
`@1.100`, a Rust release that doesn't exist (`rustup` 404). With the toolchain in `with:`,
dependabot only ever moves the SHA, so the old ignore rule is gone. Raising the MSRV is a
deliberate, in-lockstep decision (bump `toolchain:` AND `rust-version` together), never an
automatic dependency bump.

## Release Process

Releases are **tag-triggered**: pushing a `v*.*.*` tag runs `.github/workflows/release.yml`,
which verifies (fmt/clippy/lib tests), then builds + publishes binaries for 8 targets
(Linux gnu/musl × {x86_64, aarch64}, macOS × {x86_64, aarch64}, Windows × {x86_64, aarch64})
plus per-archive SHA256, an aggregate `SHA256SUMS`, SPDX SBOMs, and SLSA build provenance,
and deploys the install script to Pages. `-rc`/pre-release tags are flagged prerelease.

To cut a release:
1. Bump the version in **all four spots** (they must stay in sync): root `Cargo.toml`
   (`deacon-core` dep `version = …`), `crates/deacon/Cargo.toml`, `crates/core/Cargo.toml`,
   and refresh `Cargo.lock` (`cargo update -p deacon -p deacon-core`). Land it via a normal
   PR (CI-gated).
2. On the merged `main` commit, push an **annotated** tag matching the crate version
   (`git tag -a vX.Y.Z -m … && git push origin vX.Y.Z`). The workflow **validates the tag
   equals `crates/deacon/Cargo.toml`'s version** and fails otherwise.
3. `workflow_dispatch` with a `version` input can re-build/re-publish an existing tag.

Stacked-PR gotcha learned cutting rc.6: merging a base PR with `--delete-branch` **closes**
any PR stacked on that branch (GitHub does not retarget to `main`). Retarget the child to
`main` first, or rebase + open a fresh PR.

## Cross-Platform / Windows Notes

CI runs the `dev-fast` nextest profile on `windows-latest` (no Docker — `dev-fast`
excludes Docker/smoke/testcontainers, so it exercises platform-agnostic logic only).
We ship Windows binaries, so keep this lane green. Hard-won lessons:

- **Main-thread stack is ~1 MiB on Windows** (vs ~8 MiB on Unix). `main.rs` does NOT
  use `#[tokio::main]`; it runs the runtime on a 16 MiB `STACK_SIZE` thread (driver +
  `thread_stack_size` for workers). Without this, deep subcommand futures (doctor,
  read-configuration) crash with `STATUS_STACK_OVERFLOW` (0xC00000FD) — and `--version`
  survives (clap short-circuits), so a `--version` smoke test will NOT catch it. Don't
  reintroduce `#[tokio::main]`.
- **`if !cfg!(target_os = "windows") { … }` does NOT prevent compilation.** `cfg!` is a
  runtime boolean; both branches still compile. To exclude unix-only APIs
  (`std::os::unix`, `PermissionsExt`, `from_mode`) on Windows, use a `#[cfg(unix)]`
  **attribute** block (or gate the whole test). nextest compiles *all* test binaries
  before filtering, so even `dev-fast`-excluded Docker tests must compile on Windows.
- **Windows paths use `\`.** deacon's path output is correct (the reference CLI also emits
  `\` on Windows). Make path assertions separator-agnostic (`.replace('\\', "/")`) for
  relative fragments; for absolute paths compare the **leaf component**
  (`dest_dir.file_name()`), which survives any spelling, rather than the full path string.
  Since #665 the workspace path is **absolutized, not canonicalized**
  (`deacon_core::workspace::absolutize`), so it no longer acquires the `\\?\` verbatim
  prefix or 8.3 expansion — but other paths still can, and the leaf-comparison habit costs
  nothing.
- **A fixture whose BYTES are the expectation must be pinned `-text` in `.gitattributes`.**
  Git's autocrlf rewrites LF to CRLF on a Windows checkout, so a test comparing a file's
  content to a `"…\n"` literal fails on bytes git introduced, not on anything the code did
  — that is what kept `parity_hermetic` off Windows (#441), fixed by
  `parity/fixtures/** -text`. Prefer `-text` over `eol=lf` (it matches the other pins here
  and cannot corrupt a binary fixture), and run `git add --renormalize <path>` after adding
  the rule: it must produce NO diff, or every contributor sees the tree as modified.
- **A test that holds a path and compares it against a path the CLI printed must expect
  every SPELLING of it.** Canonicalization renames: Windows returns the `\\?\` verbatim
  form with 8.3 short names expanded (`RUNNER~1` → `runneradmin`), macOS resolves `/var` →
  `/private/var`, and the string the test passed in is then not a substring of what it gets
  back. The parity normalizer's `TokenMap::workspace` registers all three spellings for this
  reason. **The WORKSPACE path no longer moves this way (#665)** — it is absolutized, so
  what goes in comes out — which flips the hazard around: a test that canonicalizes
  `temp_dir.path()` to build an EXPECTATION now passes on Linux and fails on macOS. Build
  such expectations with `deacon_core::workspace::absolutize`, or name the workspace in
  canonical form on the way IN so both sides agree.
- **`--no-fail-fast`** is set on the test step so one run reports the full failure set
  (a single failure otherwise cancels the run and hides the rest — `nextest` shows
  `N/Total tests run` when cancelled vs `Total tests run` when complete).
- Genuinely Unix-only tests (POSIX-shell `initializeCommand`, bash `install.sh`,
  `/usr/bin/true`, the Unix-only port-forward daemon / `pid_alive`) are `#[cfg(unix)]`-gated
  with a one-line reason. Tracked Windows follow-ups: host-path mount semantics and
  host-hook (`initializeCommand`) execution.

## Debugging Tips

**Enable debug logging:**
```bash
RUST_LOG=debug cargo run -- <command>
DEACON_LOG=deacon=trace,deacon_core=debug cargo run -- <command>
```

**Test a specific nextest group:**
```bash
cargo nextest run --profile full --filter-expr 'test(integration_)*'
```

**View nextest configuration:**
```bash
cargo nextest show-config test-groups
make test-nextest-audit
```

**Verify cache behavior:**
```bash
RUST_LOG=debug cargo run -- up --container-data-folder /tmp/cache
# Check /tmp/cache/env_probe_* files
```

## Active Technologies

- Rust, Edition 2024, MSRV 1.95 (`unsafe_code = "deny"` workspace-wide)
- Product deps: `clap`, `serde`/`serde_json`, `indexmap`, `tokio`, `reqwest` (rustls),
  `tracing`, `thiserror` (core), `anyhow` (binary), `nix`/`fs2` (Unix port-forward daemon)
- Test tooling: `cargo-nextest` (the sole test executor), `tempfile`
- `crates/parity-harness` is dev-only (`publish = false`) and is NOT a dependency of the
  shipped binary

## Recent Changes

- 024-examples-docs-governance: example inventory and canary dispositions, doc pins (MSRV 1.95, stable `v0.5.0`, oracle `0.92.0`), `docs/MIGRATION.md`, clap-generated `docs/CLI_REFERENCE.md` (`make docs-cli-reference`), Hangar governance evidence, tracked-content audit (readiness tasks 27–31). Docker canaries in that session were NOT-RUN (no daemon).
- 023-cli-agent-polish: `deacon settings` and `deacon clean`; `down --output json`; doctor runtime/context/socket/BuildKit/Compose probes. Task 14 (1.0 stability promises) is not closed.
- **Replaced the conformance machinery with a differential parity suite.** Deleted the
  `deacon-conformance` crate and the discovery / drift / canary / coverage / certification
  layers built on it (~90k LOC, 78% the size of the product), along with four workflows,
  three nextest profiles and the `certify` release gate. What survives is the kernel:
  scenarios as data, one normalizer, one comparison, one nightly lane that gates nothing.
  `parity/SPEC_STATUS.md` is the harvested, hand-maintained answer to "does deacon behave
  like the CLI?". See the Differential Parity Suite section.
- The five legacy `parity_*` carriers are retired, their residual coverage ported as
  declarative data. The waiver, aggregator and corpus modules are gone: the nextest exit
  code is the verdict. The data root is `parity/`, with the 14 waiver files and 11
  extension records folded into `parity/ALLOWLIST.json`.
