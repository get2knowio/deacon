# deacon

**The DevContainer CLI, minus the parts you don't use.**

A fast, focused Rust CLI for developers who use [dev containers](https://containers.dev) and CI pipelines — not for feature authors.

<!-- Badges -->
<p>
  <a href="https://github.com/get2knowio/deacon/releases/latest">
    <img alt="Latest Release" src="https://img.shields.io/github/v/release/get2knowio/deacon" />
  </a>
  <a href="https://github.com/get2knowio/deacon/actions/workflows/ci.yml?query=branch%3Amain">
    <img alt="CI" src="https://github.com/get2knowio/deacon/actions/workflows/ci.yml/badge.svg?branch=main" />
  </a>
  <a href="https://github.com/get2knowio/deacon/actions/workflows/codeql.yml?query=branch%3Amain">
    <img alt="CodeQL" src="https://github.com/get2knowio/deacon/actions/workflows/codeql.yml/badge.svg?branch=main" />
  </a>
  <a href="https://scorecard.dev/viewer/?uri=github.com/get2knowio/deacon">
    <img alt="OpenSSF Scorecard" src="https://api.scorecard.dev/projects/github.com/get2knowio/deacon/badge" />
  </a>
  <img alt="MSRV" src="https://img.shields.io/badge/MSRV-1.95-blue.svg" />
  <a href="https://github.com/get2knowio/deacon/security/policy">
    <img alt="Security Policy" src="https://img.shields.io/badge/security-policy-blue.svg" />
  </a>
  <a href="https://github.com/get2knowio/deacon/blob/main/LICENSE">
    <img alt="License: MIT" src="https://img.shields.io/badge/License-MIT-green.svg" />
  </a>
</p>

## Install

```bash
curl -fsSL https://get2knowio.github.io/deacon/install.sh | bash
```

The default install is the latest stable release. `--prerelease` is optional and installs the newest release including pre-releases.

The installer verifies that this repository's release workflow built the archive, with `gh attestation verify`, and installs nothing if it cannot. So it needs the [GitHub CLI](https://cli.github.com) (`gh`) on `PATH`. Without it, either install `gh` or opt out explicitly, which installs on the checksum alone:

```bash
curl -fsSL https://get2knowio.github.io/deacon/install.sh | DEACON_SKIP_ATTESTATION=true bash
```

<details>
<summary>Other installation methods</summary>

### macOS and Linux (Homebrew)

A formula for the published `v0.5.0` archives is in
`specs/021-release-integrity/contracts/homebrew-deacon.rb`, ready to copy to
`Formula/deacon.rb` in `get2knowio/homebrew-tap`. It is unpublished until that
tap pull request is merged with owner approval. `brew install` from the tap
will not succeed before then.

### Windows (PowerShell)

`scripts/install.ps1` uses the same checksum, path, and attestation rules as
`install.sh`. GitHub Pages publishes it next to `install.sh` when this tree
is deployed:

```powershell
irm https://get2knowio.github.io/deacon/install.ps1 | iex
```

WinGet and Scoop packages were evaluated and were not submitted.

### Manual Download
Choose an archive from the [latest stable release](https://github.com/get2knowio/deacon/releases/latest)
or the [full release list](https://github.com/get2knowio/deacon/releases) for pre-releases.
Match the target in `deacon-<version>-<target>` to your system and download its checksum
from the same release. See [Binary Authenticity & Code Signing](#binary-authenticity--code-signing).

| Platform | Targets | Archive |
|----------|---------|---------|
| Linux (glibc) | `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | `.tar.gz` |
| Linux (musl) | `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | `.tar.gz` |
| macOS | `x86_64-apple-darwin`, `aarch64-apple-darwin` | `.tar.gz` |
| Windows | `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc` | `.zip` |

### From Source
```bash
git clone https://github.com/get2knowio/deacon.git
cd deacon
cargo build --release
./target/release/deacon --help
```

### Installer Options
The install script supports a `--prerelease` flag and these environment variables:
- `--prerelease` (or `DEACON_PRERELEASE=true`) — Install the latest release including pre-releases
- `DEACON_VERSION` — Specific version (default: latest stable)
- `DEACON_INSTALL_DIR` — Install directory (default: `~/.local/bin`)
- `DEACON_FORCE=true` — Overwrite an existing binary without a prompt. With no terminal and without this variable, the installer exits instead of waiting.
- Attestations are **required by default**: the install fails unless `gh attestation verify` succeeds for the archive against `get2knowio/deacon` and `.github/workflows/release.yml`, for its build provenance and its SBOM attestation, and it fails if `gh` is not installed. Releases through v0.6.0-rc.1 have no SBOM attestation (they also have no `SHA256SUMS.sigstore.json`, which is how the installer tells), so for those only provenance is checked.
- `DEACON_SKIP_ATTESTATION=true` — Skip the attestation checks and install on the checksum alone, with a warning. Checksum verification still runs.
- `DEACON_REQUIRE_ATTESTATION=false` — Check attestations only when `gh` is installed, and warn instead of failing when a check fails. `DEACON_REQUIRE_ATTESTATION=true` keeps the default and wins over `DEACON_SKIP_ATTESTATION`.
- `DEACON_REQUIRE_SIGNATURE=true` — (`install.sh`) Fail unless `cosign verify-blob` verifies `SHA256SUMS` against its Sigstore bundle, signed by `.github/workflows/release.yml` in `get2knowio/deacon`. Without it, the check runs only when `cosign` is on `PATH`, and a failure is a warning.
- `DEACON_SKIP_SIGNATURE=true` — (`install.sh`) Skip the optional signature check. Ignored when require is set. Checksum verification still runs.

Checksum verification is mandatory. If `sha256sum` and `shasum` are both missing (or `Get-FileHash` in PowerShell), the installer exits non-zero and does not write a binary. A digest mismatch does the same and leaves a previous binary in place. The installer does not clear the macOS quarantine attribute. Current releases are not Apple-notarized and not Authenticode-signed; see `SECURITY.md`.

```bash
# Install a specific version
curl -fsSL https://get2knowio.github.io/deacon/install.sh | DEACON_VERSION=0.5.0 bash

# Install the latest pre-release
curl -fsSL https://get2knowio.github.io/deacon/install.sh | bash -s -- --prerelease
```

</details>

## Quick Start

```bash
# Start a dev container
deacon up

# Run a command in the container
deacon exec -- npm install

# Stop and remove the container
deacon down --remove
```

Coming from `@devcontainers/cli`: [docs/MIGRATION.md](docs/MIGRATION.md).
Command and flag reference (generated from clap): [docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md).
What this tree may call supported: [docs/readiness/SUPPORT_TIERS.md](docs/readiness/SUPPORT_TIERS.md)
and [docs/readiness/PLATFORM_MATRIX.md](docs/readiness/PLATFORM_MATRIX.md).
The readiness record is [docs/readiness/LEDGER.md](docs/readiness/LEDGER.md). Historical Notion notes are not that record.

Verify installation:
```bash
deacon --version
```

## What deacon adds beyond the reference CLI

deacon covers the consumer surface of `@devcontainers/cli` (pinned at the version in
[`parity/oracle.json`](parity/oracle.json)) and adds the commands below, which the reference
does not have. `deacon --help` marks each with `[deacon]`. The list lives in one table,
`DEACON_ONLY_COMMANDS` in `crates/deacon/src/cli.rs`, so the help markers and
[docs/CLI_REFERENCE.md](docs/CLI_REFERENCE.md) cannot drift from each other.

| Command | What it adds |
|---|---|
| `down` | Stop the workspace's container or Compose project, and remove it with `--remove` |
| `doctor` | Host, runtime, BuildKit and Compose diagnostics (`--json`), plus a redacted support bundle |
| `config substitute` | Preview variable substitution over a configuration without running anything |
| `templates pull` | Pull a template from an OCI registry without applying it |
| `trust list` / `revoke` / `check` | Inspect and revoke persisted [workspace trust](#workspace-trust) |
| `settings` | Read and write machine-owner settings and [profiles](#user-profiles---profile) |
| `clean` | Inspect, and optionally delete, deacon-owned cache, forwarder and lifecycle state |

Notable flags the reference does not have:

- `--workspace-trust off|allowlist|deny` (`DEACON_WORKSPACE_TRUST`): an opt-in gate on the host-side `initializeCommand`, off by default; `--trust-workspace` / `--trust-workspace-persist` allow one workspace past it.
- `--strict` (`DEACON_STRICT`, or `deacon settings set strict true`): reject mistakes the reference tolerates. See [Strict mode](#strict-mode---strict).
- `--runtime docker|podman` (`DEACON_CONTAINER_RUNTIME`): select the runtime explicitly; Podman gets rootless handling.
- `--profile` and `--merge-config`: overlay machine-owner profiles and configuration fragments on the workspace config.
- `--control-manifest`: an opt-in Feature deny/advisory list. The reference always fetches a hard-coded one.
- `--no-redact`: turns off secret redaction, which is on by default.
- `up --auto-forward`, `up --forward-port`, `up --inject-host-ca`, `up --ignore-host-requirements`.
- `build --scan-image` / `--fail-on-scan`, `outdated --fail-on-outdated`.
- `--secrets-file` also accepts a `.env` (`KEY=VALUE`) file. The reference takes JSON only.

Why each one is worth having: [docs/DIFFERENTIATORS.md](docs/DIFFERENTIATORS.md). The
authoritative per-behavior record, including every documented divergence:
[parity/SPEC_STATUS.md](parity/SPEC_STATUS.md). Command-by-command mapping:
[docs/MIGRATION.md](docs/MIGRATION.md). A `--compat` mode that would let deacon stand in
for `devcontainer` unchanged is tracked in
[#874](https://github.com/get2knowio/deacon/issues/874).

## Auto-forward ports (`up --auto-forward`)

A deacon extension (modeled on VS Code Dev Containers) that dynamically forwards
container TCP ports to **loopback** host ports — including `127.0.0.1`-bound
servers that static `-p` publishing cannot reach.

```bash
# Start the container and a detached forwarder, then return to the shell.
deacon up --auto-forward
#   stderr: Forwarding container 3000 -> http://127.0.0.1:3000 (web)
curl http://127.0.0.1:3000        # reaches a loopback-only server in the container

# Ports that start later (entrypoint / postStart / exec) are auto-detected
# within ~1-2s; no extra flags needed. Multiple devcontainers get collision-free
# host ports (the actual port is always reported, e.g. "(remapped; host 3000 in use)").

deacon down                        # reaps the forwarder and releases its host ports
```

How it works: the forwarder polls the container's listening sockets and relays
bytes via `docker exec` into the container's network namespace. Declared ports
(`forwardPorts`/`appPort`/`--forward-port`) forward eagerly and are not also
`-p` published; `portsAttributes.onAutoForward`
(`ignore`/`silent`/`notify`/`openBrowser`/`openBrowserOnce`/`openPreview`) is
honored; compose `"service:port"` declared ports are forwarded too.

**Auto-open a browser.** A port whose `onAutoForward` is `openBrowser` (every
time it forwards) or `openBrowserOnce` (the first time per forwarder session)
opens your browser at the forwarded loopback URL. `openPreview` has no CLI
analog and is treated as `notify`. Which browser is a **machine-owner** choice,
resolved with precedence:

```bash
DEACON_BROWSER=firefox deacon up --auto-forward     # env var (highest)
# or persist it: ~/.deacon/settings.json  ->  { "browser": "firefox" }
# else the OS default opener (xdg-open / open / start) is used.
```

The value is a bare program (the URL is appended as the final argument — no
shell). Auto-open is **skipped in CI / non-TTY sessions** unless a browser is
explicitly configured. Nothing in `devcontainer.json` can choose the program;
the workspace can only *request* an open via `onAutoForward` (a loopback URL).

**Limits (v1):** loopback-only (never `0.0.0.0`/LAN), TCP only, Unix hosts only,
and best-effort — if forwarding (or the browser launch) can't start you get a
clear warning but `up` still succeeds. Forwarder logs:
`~/.deacon/forward_daemon_<container_id>.log`.

## Corporate CA injection (`--inject-host-ca`)

On a machine behind a TLS-intercepting corporate proxy, dev containers need the
corporate root CA to validate HTTPS. Two capabilities (opt-in for the second):

- **Always on:** deacon's own feature/template pulls trust the host OS trust
  store automatically — if your browser works behind the proxy, `deacon up` can
  fetch features with no configuration. `DEACON_CUSTOM_CA_BUNDLE=/path.pem` is
  still additive on top.
- **Opt-in, machine-side:** inject the corporate CA into the container at build
  and runtime so feature installs and `postCreateCommand` network calls succeed.

```bash
deacon up --inject-host-ca                      # auto-discover the corporate root CA delta
deacon up --inject-host-ca /etc/corp/root.pem   # or inject a specific PEM bundle verbatim
deacon build --inject-host-ca                    # build-time injection into the feature Dockerfile
DEACON_INJECT_HOST_CA=auto deacon up             # env var (CI / one-shot)
```

Persist it for every `up`/`build` via `~/.deacon/settings.json`
(`{ "hostCa": "auto" }`). Precedence: `--inject-host-ca` flag >
`DEACON_INJECT_HOST_CA` > `settings.json` > off. Activation is **machine-owner
controlled only** — nothing in `devcontainer.json` or the workspace can enable
or redirect it (see [SECURITY.md](SECURITY.md#corporate-ca-injection---inject-host-ca)).

When enabled, deacon installs the CA into the container trust store **before**
any lifecycle hook and sets the standard CA env vars (`SSL_CERT_FILE`,
`NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `PIP_CERT`, `GIT_SSL_CAINFO`,
`CURL_CA_BUNDLE`). On an unsupported distro or non-root container it warns and
falls back to env-var-only. deacon never rewrites user-authored Dockerfiles —
see SECURITY.md for the manual `ARG`/`COPY` convention.

## User profiles (`--profile`)

Profiles are named, mutually-exclusive startup configurations kept in the
**machine-owner's** `~/.deacon/settings.json` — never in a project. A repo cannot
define or select a profile. `deacon settings set|get|list|reset` edits the
top-level keys (`hostCa`, `browser`, `mergeConfig`, `defaultProfile`) with
validated, locked, atomic writes; the `profiles` map itself is edited by hand
(`deacon settings list` shows it). See [CLI_REFERENCE.md](docs/CLI_REFERENCE.md#settings).

Select one with the global `--profile <NAME>` flag (or `DEACON_PROFILE` env var),
honored by `up`, `read-configuration`, `build`, and `outdated` (not `set-up`).
Selection precedence: `--profile` > `DEACON_PROFILE` > `defaultProfile` (in
settings) > none. With no profiles — or no `defaultProfile` — a bare command
behaves exactly as it does today.

```json
{
  "browser": "firefox",
  "defaultProfile": "dev",
  "profiles": {
    "dev":   { "mergeConfig": "overrides/dotfiles.json" },
    "agent": { "mergeConfig": "overrides/agent.json", "browser": "none" }
  }
}
```

Each profile's `mergeConfig` is a `devcontainer.json` fragment **deep-overlaid**
on the base config. Fragment paths resolve relative to `~/.deacon/` and may be a
single string or an ordered array (later entries win). The full layering
precedence, low→high, is:

```
base config                          (discovered devcontainer.json + extends,
                                      OR the --override-config file if given)
  <  root "mergeConfig"              (settings.json, always applied — optional)
      <  selected profile "mergeConfig"
          <  --merge-config          (CLI, repeatable, highest merge layer)
```

Two distinct CLI flags act on configuration:

- **`--override-config <path>`** — **replaces** the discovered base config with
  this file (resolved through its own `extends` chain), matching the reference
  devcontainer CLI. Also `DEACON_OVERRIDE_CONFIG`.
- **`--merge-config <path>`** — **deep-overlays** this fragment onto the base
  (repeatable; later wins). This is the CLI analogue of a profile `mergeConfig`.
  A single path is also settable via `DEACON_MERGE_CONFIG`.

A profile may also override the root scalars `browser` / `hostCa` (profile value
wins over root; a CLI flag or env var still wins over both). The reserved value
`browser: "none"` (case-insensitive) **disables** port auto-open rather than
naming a program.

Naming an undefined profile — via `--profile` or a dangling `defaultProfile` —
errors and lists the available profiles. When a profile is applied, deacon logs a
diagnostic to **stderr** naming it; stdout / `--output json` documents are
unchanged.

## Shipped Commands

| Command | Description |
|---------|-------------|
| `up` | Create and start a dev container (features installed at build time via BuildKit) |
| `down` | Stop a dev container or Compose project, with optional removal through `--remove` |
| `exec` | Execute a command in a running container |
| `build` | Build a dev container image (with feature layering for Dockerfile configs) |
| `read-configuration` | Resolve and output `devcontainer.json` (with extends + variable substitution) |
| `run-user-commands` | Run lifecycle commands in an existing container |
| `set-up` | Convert an already-running container into a DevContainer (lifecycle + dotfiles + `/etc` patches) |
| `upgrade` | Regenerate the lockfile from the currently resolved feature set |
| `outdated` | Report current / wanted / latest feature versions |
| `templates apply` | Scaffold a project from a template |
| `templates pull` | Pull a template from an OCI registry |
| `config substitute` | Preview variable substitution applied to a configuration |
| `trust list` / `revoke` / `check` | Inspect, revoke, or check persisted [workspace trust](#workspace-trust) |
| `settings` | Read and write machine-owner settings (`list` / `get` / `set` / `reset`) |
| `clean` | Inspect and optionally delete deacon-owned cache, forwarder, and lifecycle state |
| `doctor` | Environment diagnostics and support bundle creation |

## Known limitations

| Limitation | Notes |
|---|---|
| **Podman runtime** | **Not a packaged support claim.** Linux rootless Podman is an intended primary runtime: a required CI lane runs the integration suite against it with a cargo-built binary, and `up`/`exec`/`down`/`run-user-commands`/`set-up` handle Podman's image-ref qualification, `ps`-JSON shape, SELinux `label=disable`, and rootless `--userns=keep-id`. That CI job does not qualify the release archive. Dated cells are in [docs/readiness/PLATFORM_MATRIX.md](docs/readiness/PLATFORM_MATRIX.md); the tiers this tree may state are in [docs/readiness/SUPPORT_TIERS.md](docs/readiness/SUPPORT_TIERS.md). Limitations that stay even after a future pass: **GPU passthrough is not wired for Podman** (`up --gpu-availability detect`, the default, reports no GPU; CDI/`--device` support is a follow-up); `build` refuses the BuildKit-only shapes Podman's Buildah builder cannot honour (`--output` other than `type=local`/`type=tar`, a multi-platform `--platform`, `--cache-to`/`--cache-from type=…`) before building, rather than reporting a success Podman did not deliver; and Compose configurations need a Podman API socket (see [Runtime Selection](#runtime-selection)). Windows + Podman is **preview** only: the non-required [windows-podman-smoke](.github/workflows/windows-podman-smoke.yml) workflow runs a cargo debug binary through an image `up`/`exec`/`down` ([#239](https://github.com/get2knowio/deacon/issues/239)). It is not full support. [#773](https://github.com/get2knowio/deacon/issues/773) (orphaned `podman events`) is closed by [#781](https://github.com/get2knowio/deacon/pull/781); [#774](https://github.com/get2knowio/deacon/issues/774) (cgroupfs) is closed by [#786](https://github.com/get2knowio/deacon/pull/786). Outstanding Podman work is tracked in [#860](https://github.com/get2knowio/deacon/issues/860). |
| **`build` on Compose configs** | Features install during `build` for every configuration shape — Dockerfile, image reference, and Compose. A Compose configuration does not accept `--push`, `--output`, `--cache-to` or `--platform`, and `build` fails fast when one is given. |

For the full 1.0 roadmap, see [docs/ROADMAP_TO_1.0.md](docs/ROADMAP_TO_1.0.md). Post-1.0 hardening landed in May 2026 — redaction wiring into the tracing pipeline, a [workspace-trust gate](#workspace-trust) for host-side lifecycle hooks, async I/O conversion across `crates/core`, typed errors throughout `crates/core`, and the `json5`→`jsonc-parser` migration (see closed [#52](https://github.com/get2knowio/deacon/issues/52)).

## How deacon verifies correctness

deacon is a reimplementation, so "is it correct?" is really two questions: does it
match the pinned [containers.dev spec](https://containers.dev), and does it match the
pinned reference CLI (`@devcontainers/cli` v0.93.0)? Those can disagree — and
sometimes deacon differs from both on purpose.

The instrument is one sentence: run both CLIs over the same scenarios, normalize
the outputs, and diff them. A difference is either a bug (an issue) or a
documented choice (one allowlist entry), and every wild bug becomes a scenario
before it is fixed.

- **[parity/SPEC_STATUS.md](parity/SPEC_STATUS.md)** — the behavior-by-behavior
  answer, each row stating its evidence. Five plain statuses, including one for
  the case that trips people up: deacon following the spec where the reference
  deviates is the *reference's* deviation, not work deacon owes.
- **[docs/PARITY.md](docs/PARITY.md)** — how it
  works and what **divergence**, **waiver** and **out of scope** each mean.

Start there if you've seen those words in a PR and weren't sure whether they meant
the same thing.

## Filesystem Artifacts

Like the reference DevContainers CLI, deacon keeps its machine-level state (the
OCI cache, lifecycle-resume markers, build cache, feature entrypoint wrappers,
trust store, port-forward registry) in the host **user-data folder** (`~/.deacon/`
by default, override with `--user-data-folder`) — never inside your project. The
**only** file written into the workspace is the spec-mandated feature lockfile
(`devcontainer-lock.json`), which is meant to be committed.

For the full enumeration (what each path is for, a parity comparison with the
reference CLI, and a `.gitignore` snippet), see
[docs/FILESYSTEM_ARTIFACTS.md](docs/FILESYSTEM_ARTIFACTS.md).

## Examples

Self-contained categorized examples live under [`examples/`](examples/README.md):

- Feature System: dependencies, caching, and lockfile support (`examples/features/`)
- Template Management: template application with options (`examples/template-management/`)

See the full details and additional commands in `examples/README.md`.

## Runtime Selection

Deacon runs on **Docker** (default) and **Podman**. Linux Docker Engine and
Linux rootless Podman are the intended primary runtimes. "Intended" is not a
current support claim: every combination's allowed-now tier is Unverified or
stricter until a packaged binary passes on that OS and runtime. A required CI lane
runs the integration suite against rootless Podman with a cargo-built binary,
and the consumer commands handle Podman's specifics automatically: local image-ref
qualification (`localhost/…`), the `podman ps` JSON shape, SELinux relabeling
(`--security-opt label=disable`), and rootless UID mapping (`--userns=keep-id`
for non-root users). That lane is not a packaged-binary qualification. Tiers
and dated cells: [docs/readiness/SUPPORT_TIERS.md](docs/readiness/SUPPORT_TIERS.md),
[docs/readiness/PLATFORM_MATRIX.md](docs/readiness/PLATFORM_MATRIX.md).
GPU passthrough is not wired for Podman (`up --gpu-availability detect`, the
default, reports no GPU; [#860](https://github.com/get2knowio/deacon/issues/860)). Windows + Podman is
preview, not full support (see the limitations table).

`--docker-path podman` selects Podman too: with no explicit `--runtime`, deacon
detects the flavor from the binary, which is also how it recognizes a
`podman-docker` shim installed as `docker`.

**Compose configurations need Podman's API socket.** `podman compose` hands the
work to a Compose provider (such as `docker-compose`), which talks to Podman over
`$XDG_RUNTIME_DIR/podman/podman.sock`. If nothing is listening there, every
Compose call fails with `Cannot connect to the Docker daemon`. Start it with
`systemctl --user enable --now podman.socket`, or run
`podman system service --time=0 &` for the session.

**Rootless Compose on Ubuntu 26.04 may need an AppArmor fix.** Ubuntu's
AppArmor profile for `pasta` (`/etc/apparmor.d/usr.bin.pasta`) has no `signal`
rule. When the last container on Podman's shared rootless network stops, Podman
cannot stop `pasta`: the kernel logs `apparmor="DENIED" operation="signal"
profile="pasta" … signal=term peer="podman"`, Podman reports
`rootless netns: kill network process: permission denied`, and later execs into
Compose containers can fail with `crun: open /proc/<pid>/ns/mnt: Permission
denied`. Measured with Podman 5.7.0 on GitHub's Ubuntu 26.04 runner
([#853](https://github.com/get2knowio/deacon/pull/853)). This is a host
configuration problem, not a deacon one. Until the profile is fixed upstream,
allow the signal and reload the profile:

```bash
sudo sed -i 's|^\([[:space:]]*\)include <abstractions/pasta>|&\n\1signal (receive) set=(term) peer=podman,|' \
  /etc/apparmor.d/usr.bin.pasta
sudo apparmor_parser -r /etc/apparmor.d/usr.bin.pasta
```

**Podman's builder is not BuildKit.** `podman buildx` is an alias for
`podman build`, whose builder is Buildah. Several BuildKit-only `build` flags
used to reach it and report success while Podman ignored them or did something
else (`--output type=docker` wrote a root filesystem into a directory named
`type=docker`; a multi-platform `--platform` tagged a single-architecture image),
so under Podman `deacon build` refuses them before building, naming the flag:

| Flag under Podman | Result |
|---|---|
| `--output type=local,dest=…`, `--output type=tar,dest=…`, `--output <dir>` | Works (Buildah's own exporters); the image is also in local storage |
| `--output` with any other `type=` (`docker`, `oci`, `image`, `registry`, …) | Refused |
| `--platform <one platform>` | Works |
| `--platform a,b` (multi-platform) | Refused: Podman would tag only the last platform |
| `--cache-to` / `--cache-from <repository>` | Works (Buildah's layer cache) |
| `--cache-to` / `--cache-from type=…` | Refused: Buildah takes only a repository |
| `--push` (single platform) | Works: pushed with `podman push` after the build |

The reference CLI passes all of these through to Podman unchanged.

```bash
# Explicitly select Docker (optional, it's the default)
deacon --runtime docker up

# Select Podman
deacon --runtime podman up

# Or via environment variable
DEACON_CONTAINER_RUNTIME=podman deacon up
```

**Without an explicit choice, deacon uses what is installed.** If you pass no
`--runtime`, set no `DEACON_CONTAINER_RUNTIME`, and leave `--docker-path` at its
default, deacon runs `docker` — unless there is no `docker` on your `PATH` and
there is a `podman`, in which case it runs podman (logged at `info`, visible with
`-v`; `deacon doctor` reports the runtime it picked). Only a *missing* `docker`
binary triggers this: a `docker` that is installed but not running is reported as
such rather than silently swapped for podman. The reference CLI has no
equivalent and fails on a podman-only host.

## Runtime Configuration

### Logging
Deacon supports both human-readable text and structured JSON logging formats.

**Text Logging (Default):**
```bash
deacon --help  # Standard text output
```

**JSON Logging:**
```bash
export DEACON_LOG_FORMAT=json
deacon doctor  # Structured JSON logs for machine parsing
```

The JSON format is useful for CI/CD systems and log aggregation tools that need structured data.

### Quiet mode and spinner (TTY only)

The default log level is `warn`, so routine `info` progress noise stays out of your way unless you ask for it. When running in a real terminal (stderr is a TTY) and using the default text output, deacon also shows a small spinner during long-running operations like `up` and `down`. JSON mode or non‑TTY environments (CI, redirections) do not render a spinner.

Verbosity is a single axis (`error < warn < info < debug < trace`). Use the `-v`/`-q` shortcuts to shift it, or `--log-level` to set the baseline directly:

- `-v`/`--verbose` raises verbosity one step (`-v`=info, `-vv`=debug, `-vvv`=trace); repeatable.
- `-q`/`--quiet` lowers it (`-q`=error, silencing warnings).
- `--log-level <level>` sets the baseline that `-v`/`-q` shift from.
- `DEACON_LOG`/`RUST_LOG` take precedence over all of the above.

Tips:
- Want details? Use `-v` (or `--log-level info`); `-vv` for debug.
- Prefer structured logs? Use `--log-format json` (no spinner) and parse stderr.

Color and accessibility:
- Help/usage output uses automatic color when writing to a terminal. Spinner/status messages also use subtle colors (yellow for in‑progress, green for success, red for failures).
- Respecting your environment, color is disabled when not writing to a TTY and when `NO_COLOR` is set (see https://no-color.org/). To force-disable colors, export `NO_COLOR=1`.

### Build output

When `deacon up` or `deacon build` runs `docker build` (for a Dockerfile, a
feature-extended image, or a compose service), the way that build's output is
presented follows the same verbosity/TTY signals as logging:

| Situation | What you see |
|-----------|--------------|
| Interactive terminal, default verbosity | **Compact**: one collapsing line per build step (feature-install steps are named), with a live spinner for the current step. On failure, only the **failing step's log tail** is shown — not the whole BuildKit firehose. |
| Interactive terminal, `-v`/`--verbose` | **Inherit**: the terminal is handed to BuildKit so you get its full native, collapsing progress UI. |
| Non‑TTY (CI, redirection), `--log-format json`, or an explicit `--progress` | **Plain**: build output is streamed verbatim to stderr as it arrives (stdout stays reserved for the command result). |

In all modes stdout stays reserved for the command's result (so `--output json`
/ piped output remain parseable); build progress and diagnostics go to stderr.

### Lifecycle command output

Lifecycle commands (`onCreate`, `postCreate`, `postStart`, …) follow the same
signals:

| Situation | What you see |
|-----------|--------------|
| Interactive terminal, default verbosity | **Compact**: output is buffered behind the per‑phase spinner (`Running postCreate…` → `postCreate completed in N ms`). On failure the captured output is replayed (redacted, tail‑capped to the last 100 lines) so you still see why it failed. |
| `-v`/`--verbose`, non‑TTY (CI, redirection), or `--log-format json` | **Streamed**: each command's output is forwarded to stderr verbatim as it runs, exactly as before. |

This keeps a verbose `postCreateCommand` (e.g. an installer that downloads
hundreds of MB) from burying the progress spinner, while a failing hook still
surfaces its log. It applies to string and array (`exec`) form commands; parallel
(object‑form) and dotfiles installation still stream so their interleaved output
stays attributable.

### PTY Allocation for JSON Log Mode

When using JSON logging format (`--log-format json`), lifecycle commands (onCreate, postCreate, etc.) run without PTY (pseudo-terminal) allocation by default. This is ideal for non-interactive scripts and automated environments.

However, if your lifecycle commands need interactive terminal behavior while maintaining structured JSON logs, you can force PTY allocation:

**Via CLI Flag:**
```bash
deacon up --log-format json --force-tty-if-json
```

**Via Environment Variable:**
```bash
# Enable PTY allocation
export DEACON_FORCE_TTY_IF_JSON=true
deacon up --log-format json

# Disable PTY allocation (default)
export DEACON_FORCE_TTY_IF_JSON=false
deacon up --log-format json
```

**Truthy values** (case-insensitive): `true`, `1`, `yes`
**Falsey values**: `false`, `0`, `no`, or unset

**Precedence:**
1. CLI flag (`--force-tty-if-json`)
2. Environment variable (`DEACON_FORCE_TTY_IF_JSON`)
3. Default (no PTY allocation)

**Important Notes:**
- This setting only applies when `--log-format json` is active
- With PTY allocation enabled, interactive commands work correctly while JSON logs remain structured on stderr and machine-readable output stays on stdout
- Without PTY allocation (default), lifecycle commands run in non-interactive mode

## Output Streams

Deacon follows a strict stdout/stderr separation contract to ensure reliable machine-readable output:

### Stream Usage Contract

1. **JSON Output Modes** — `read-configuration` (always JSON), `doctor --json`, `down` / `clean` / `outdated --output json`, `build` (JSON unless given `--output-format text`), and `up` (its result document is always JSON). `up` and `build` write their document on one line, as the reference CLI does:
   - **stdout**: Single JSON document (newline terminated), nothing else
   - **stderr**: All logs, diagnostics, and progress messages via `tracing`
   - **Guarantee**: Scripts parsing stdout will receive only valid JSON

2. **Text Output Modes** (default):
   - **stdout**: User-facing result summaries and human-readable reports only
   - **stderr**: All logs, diagnostics, and progress messages via `tracing`
   - **Note**: Text format content may evolve; use JSON modes for stable parsing

3. **Error Conditions**:
   - **Non-zero exit**: stdout may be empty unless partial results are explicitly supported
   - **All errors**: Logged to stderr, never stdout

### Examples

```bash
# JSON mode - stdout contains only JSON, logs go to stderr
# (read-configuration always prints JSON; it has no --output flag)
deacon read-configuration > config.json 2> logs.txt

# Text mode - stdout contains human-readable results, logs to stderr
deacon doctor > diagnosis.txt 2> logs.txt

# Parsing JSON output safely
OUTPUT=$(deacon read-configuration 2>/dev/null)
echo "$OUTPUT" | jq -r '.configuration.configFilePath.fsPath'
```

### Integration Guidelines

- **Automation/CI**: Always use the JSON output modes above for reliable parsing
- **Human Use**: Default text modes provide better readability and context
- **Logging**: Use `--log-level` and `--log-format` to control stderr verbosity and format

### Docker Integration
All Docker functionality is available when Docker is installed and running. If the Docker daemon isn’t available, deacon emits a clear runtime error with guidance to install or start Docker.
Podman is supported via `--runtime podman` (see [Runtime Selection](#runtime-selection)).

## Strict mode (`--strict`)

By default deacon matches the reference CLI: stdout, exit code and the files it writes. Where
the reference quietly accepts or drops a mistake in `devcontainer.json` or its inputs, deacon
does the same and prints **one warning line on stderr** naming the problem. Strict mode turns
each of those warnings into an error with a non-zero exit, for a stricter reading of the
specification (useful in CI).

```bash
deacon --strict read-configuration      # this run only
DEACON_STRICT=1 deacon up               # true/false, 1/0, yes/no, on/off
deacon settings set strict true         # every run on this machine
DEACON_STRICT=false deacon up           # opt one run back out of the setting
```

Precedence: `--strict` > `DEACON_STRICT` > the `strict` setting > off. Strict mode is
machine-owner controlled: nothing in the workspace can turn it on or off. `deacon doctor`
reports the resolved mode. Security checks, such as a `--control-manifest` that cannot be read,
fail in both modes. Strict mode also masks declared secrets (`--secrets-file`, `build --secret`)
in the result document on stdout, which by default carries them as the reference's does; logs
on stderr are masked in both modes ([#1009](https://github.com/get2knowio/deacon/issues/1009)).
Which mistakes are tolerated, and what strict mode does with each, is
recorded per behaviour in [parity/SPEC_STATUS.md](parity/SPEC_STATUS.md)
([#916](https://github.com/get2knowio/deacon/issues/916)).

## Workspace Trust

`deacon up` runs `initializeCommand` on the **host** — outside the container sandbox — as the reference CLI does, and says so on stderr. Dotfiles installation runs **inside the container**, not as a host shell. deacon can also gate `initializeCommand` behind a workspace-trust check. **The gate is off unless you turn it on**: `allowlist` runs the hook only for workspaces you have trusted, `deny` never runs it.

```bash
# Turn the gate on for this machine (or per run: --workspace-trust / DEACON_WORKSPACE_TRUST):
deacon settings set workspaceTrust allowlist

# Now untrusted workspaces error out:
$ deacon up
Error: ... workspace trust is enabled on this machine and the workspace is not trusted.

# Allow it for this run only:
deacon --trust-workspace up

# Allow it and remember (persisted to ~/.deacon/trusted_workspaces.json):
deacon --trust-workspace-persist up

# See what is persisted, check one workspace, and forget one:
deacon trust list
deacon trust check /path/to/workspace
deacon trust revoke /path/to/workspace

# Never run host hooks (the store is ignored):
DEACON_WORKSPACE_TRUST=deny deacon up    # DEACON_NO_PROMPT=1 means the same
```

The check only fires when a host-side `initializeCommand` is configured. Trusting a workspace authorizes that host hook only; it is not a sandbox against privileged mounts, capabilities, or third-party Features. See [SECURITY.md](./SECURITY.md#workspace-trust-model-host-side-lifecycle-hooks) for the full threat model.

### Refusing Features

`DEACON_DISALLOWED_FEATURES` is a comma-separated list of Features `up` and `build` must refuse to install. The refusal happens before deacon contacts a registry or a daemon, so nothing is fetched and nothing is created:

```bash
# Refuses any run that would install this Feature at any version.
DEACON_DISALLOWED_FEATURES=ghcr.io/devcontainers/features/node deacon up
```

An entry matches by **prefix terminated at a Feature-id separator** (`/`, `:` or `@`), so `ghcr.io/devcontainers/features/node` covers `…/node`, `…/node:1`, `…/node/js` and `…/node@sha256:…`, and covers neither `…/nodejs` nor `…/node.js`. The gate sees the Features a run would actually install — the configuration's own plus anything added with `--additional-features` — so it cannot be sidestepped from the command line. `up` names the blocked Feature in its error JSON as `disallowedFeatureId`.

This is deacon's own knob and is empty unless you set it.

#### Control manifests

For a shared or organizational list, `--control-manifest` (`DEACON_CONTROL_MANIFEST`) points `up` and `build` at a JSON document in the reference CLI's format — either an `http(s)://` URL or a local file:

```bash
# Your own list, reviewed in your own repository.
deacon --control-manifest https://example.com/devcontainer-control-manifest.json up
deacon --control-manifest ./policy/control-manifest.json build
```

```json
{
  "disallowedFeatures": [
    { "featureIdPrefix": "ghcr.io/example/features/legacy-tooling",
      "documentationURL": "https://wiki.example.com/why-legacy-tooling-is-banned" }
  ],
  "featureAdvisories": [
    { "featureId": "ghcr.io/example/features/build-tools",
      "introducedInVersion": "1.2.0", "fixedInVersion": "1.4.1",
      "description": "Ships a vulnerable toolchain.",
      "documentationURL": "https://wiki.example.com/advisories/17" }
  ]
}
```

`disallowedFeatures` entries match by the same prefix rule as `DEACON_DISALLOWED_FEATURES` and refuse the run, naming the entry and its `documentationURL` (which `up` also reports as `learnMoreUrl`). `featureAdvisories` warn about a half-open version range `[introducedInVersion, fixedInVersion)` and never block.

**Unset by default — deacon fetches and reads nothing unless you name a source.** The reference CLI hard-codes `https://containers.dev/static/devcontainer-control-manifest.json` and consults it on every `up` and `build`. deacon does not, because that capability was proposed to the spec as [devcontainers/spec#226](https://github.com/devcontainers/spec/issues/226) and **closed as out of scope**, and because the list behind that URL is a single mutable `latest` tag on `ghcr.io/devcontainers/control-manifest` with no public source, review or history. You can opt into exactly that behavior by naming the URL.

Two failure-mode differences from the reference, both deliberate: when a fetch fails the reference falls back to an *empty* manifest, silently disabling the policy — deacon uses a stale cached copy with a warning, and fails outright if it has none. A manifest source that cannot be read or parsed is likewise an error, not a shrug. A URL response is cached for 5 minutes.

## Usage

### Reading DevContainer Configuration
The `read-configuration` command loads, processes, and outputs your devcontainer.json:

```bash
# In a directory with .devcontainer/devcontainer.json or .devcontainer.json
deacon read-configuration

# With explicit config path
deacon read-configuration --config /path/to/devcontainer.json

# Include merged configuration (with extends resolution)
deacon read-configuration --include-merged-configuration

# With debug logging
deacon read-configuration --log-level debug
```

**Example output** (abridged; the resolved configuration is wrapped under `configuration`, next to the computed `workspace`):
```json
{
  "configuration": {
    "name": "my-dev-container",
    "image": "mcr.microsoft.com/devcontainers/base:ubuntu",
    "features": {
      "ghcr.io/devcontainers/features/docker-in-docker:2": {}
    },
    "customizations": {
      "vscode": {
        "extensions": ["ms-python.python"]
      }
    },
    "configFilePath": {
      "$mid": 1,
      "fsPath": "/home/user/my-project/.devcontainer/devcontainer.json",
      "path": "/home/user/my-project/.devcontainer/devcontainer.json",
      "scheme": "vscode-fileHost"
    }
  },
  "workspace": {
    "workspaceFolder": "/workspaces/my-project",
    "workspaceMount": "type=bind,source=/home/user/my-project,target=/workspaces/my-project"
  }
}
```

**Variable Substitution:**
Variables like `${localWorkspaceFolder}` are automatically replaced:
```json
{
  "workspaceFolder": "${localWorkspaceFolder}/src",
  "containerEnv": {
    "PROJECT_ROOT": "${localWorkspaceFolder}"
  }
}
```
becomes:
```json
{
  "workspaceFolder": "/home/user/project/src",
  "containerEnv": {
    "PROJECT_ROOT": "/home/user/project"
  }
}
```

### Logging

Deacon uses the `tracing` ecosystem for structured logging.

- Default log level: `warn`
- Default log format: text (human-readable)
- CLI flag overrides: `--log-level` (`error|warn|info|debug|trace`), `-v`/`--verbose` and `-q`/`--quiet` (repeatable shortcuts that shift the baseline), `--log-format` (`text|json`)
- Environment overrides (take precedence before CLI flag processing sets `RUST_LOG`):
  - `DEACON_LOG`: Full filter specification (e.g. `DEACON_LOG=deacon=debug,deacon_core=debug`)
  - `RUST_LOG`: Standard Rust filter fallback if `DEACON_LOG` unset

When you specify `--log-level`, the CLI sets `RUST_LOG` internally to `deacon=<level>,deacon_core=<level>` prior to initializing the subscriber. Use `DEACON_LOG` for advanced per-module filtering; it will be honored as-is (and will emit a warning and fall back to `info` if invalid).

Guidance on levels:
- `info`: High-level milestones and user‑visible state changes (container start/stop, template application summary, configuration load boundaries)
- `debug`: Detailed decision points (config discovery paths, feature resolution steps, variable substitution reports)
- `trace`: Very fine‑grained internals (iteration over collections, per-file copy decisions) – typically for deep troubleshooting only
- `warn`: Recoverable issues or unexpected states deviating from normal expectations
- `error`: Failures causing command termination or skipped critical workflow phases

Examples:
```bash
# Increase verbosity for troubleshooting configuration issues
deacon read-configuration --log-level debug

# Use JSON logs (machine parsing / CI ingestion)
deacon up --log-format json

# Advanced module filtering (show trace for config, keep others at info)
DEACON_LOG=deacon_core::config=trace,deacon=info deacon read-configuration
```

If you disable secret redaction (`--no-redact`), secret values may appear in logs—avoid in shared terminals or CI unless strictly necessary. Even with redaction on, the result document on stdout (for example `up --include-configuration`) carries secret values unmasked unless you pass `--strict`, as the reference CLI's does.

### Development Build
```bash
cargo run -- --help
cargo test
```

### Running Tests

The project supports both traditional `cargo test` and parallel execution via [cargo-nextest](https://nexte.st/).

#### Standard Test Commands (Serial Execution)
```bash
# Run all tests serially (default)
make test

# Cargo unit, binary, example, and documentation tests (no integration)
make test-fast

# Development fast loop: fmt-check + clippy + fast tests
make dev-fast
```

#### Parallel Test Execution with cargo-nextest

For faster feedback, install [cargo-nextest](https://nexte.st/):
```bash
cargo install cargo-nextest --locked
# Or follow: https://nexte.st/book/pre-built-binaries.html
```

Then use the nextest targets:
```bash
# Fast parallel tests (excludes smoke/parity tests)
make test-nextest-fast

# Full test suite with parallel execution and test grouping
make test-nextest

# CI-aligned conservative profile
make test-nextest-ci
```

**Test Groups**: The project organizes tests into groups based on resource requirements (defined in `.config/nextest.toml`; a test matched by no override runs ungrouped at nextest's normal parallelism):
- **docker-exclusive**: Tests requiring exclusive Docker daemon access (serial)
- **docker-shared** / **docker-slow-shared**: Tests that can share the Docker daemon (limited parallelism; the slow variant for heavy builds)
- **fs-heavy**: Filesystem-intensive tests (limited parallelism)
- **env-probe**: Host-only environment probe tests
- **long-running**: Heavy end-to-end or large-build-context tests
- **smoke-heavy** / **smoke-lite** / **smoke-cli**: High-level `smoke_*` integration tests, split by how much daemon work they do
- **parity** / **parity-cli**: Upstream CLI comparison tests

Timing data is automatically captured in `artifacts/nextest/` for performance analysis.

The nextest Make targets install `cargo-nextest` with Cargo if it is missing. `make test`
is also available for running the serial suite.

#### Test Classification Checklist

When adding new tests, classify them into the appropriate group:

1. **Does the test use Docker?**
   - No → no group (the default) or `fs-heavy`
   - Yes → Continue to step 2

2. **Does it require exclusive Docker daemon access?**
   - Yes (manipulates daemon state) → `docker-exclusive`
   - No (just runs containers) → `docker-shared`

3. **Does it perform heavy filesystem operations?**
   - Yes (large files, many I/O ops) → `fs-heavy`

4. **Is it an end-to-end integration test?**
   - Yes (validates complete workflow) → a `smoke_*` binary (`smoke-heavy`, `smoke-lite` or `smoke-cli`)
   - Yes (compares with the upstream CLI) → **not a test function at all.** Add a
     scenario record to `parity/cases/<area>.json`; the two
     `--profile parity` runners pick it up from its `resourceGroup`.

**Audit test assignments:**
```bash
# List all tests with their group classifications
make test-nextest-audit
```

**Example test naming for automatic classification:**
```rust
// Docker-exclusive tests
#[test]
fn integration_lifecycle_full_up_down() { ... }

// Docker-shared tests  
#[test]
fn integration_build_with_cache() { ... }

// Smoke tests
#[test]
fn smoke_basic_workflow() { ... }
```

#### Troubleshooting Test Issues

**Flaky tests in parallel execution:**
- Test passes with `make test` but fails with `make test-nextest`
- **Solution**: Reclassify to more conservative group (e.g., `docker-shared` → `docker-exclusive`)
- Update test name or `.config/nextest.toml` filter
- Verify with `make test-nextest-audit`
- Validate with multiple runs of `make test-nextest`

**Tests requiring specific order:**
- **Preferred**: Refactor test to be independent
- **If unavoidable**: Move to `docker-exclusive` (serial execution)
- Document the dependency in test comments

**Slow tests:**
- Profile to identify bottleneck
- Consider splitting into smaller tests
- Move inherently slow end-to-end tests to `long-running` or `smoke-heavy`
- Use `#[ignore]` for very slow tests: `cargo nextest run -- --ignored`

For comprehensive troubleshooting, classification workflows, and remediation steps, see [docs/testing/nextest.md](docs/testing/nextest.md).

## Roadmap

Deacon focuses on consuming dev containers — building, running, and managing them — rather than authoring reusable features or publishing to registries. Coverage continues to expand across these specification domains:

- Configuration resolution and parsing (`devcontainer.json`)
- Feature consumption: installing and resolving community features during container builds
- Template system for scaffolding new projects
- Container lifecycle management
- Docker/OCI integration
- Cross-platform support

See the [containers.dev specification](https://containers.dev) and the [reference CLI](https://github.com/devcontainers/cli) for authoritative behavior.

### Binary Authenticity & Code Signing

Release archives (tar.gz / zip) are **not** Apple-notarized and **not** Windows
Authenticode-signed (macOS binaries carry only an ad-hoc `codesign -s -` signature so arm64
will execute them). Every release publishes:

- a per-archive `.sha256` and an aggregate `SHA256SUMS`;
- `SHA256SUMS.sigstore.json`, a keyless [Sigstore](https://www.sigstore.dev) signature
  over `SHA256SUMS`, whose certificate names the release workflow run that made it;
- an SPDX 2.3 SBOM per target (`sbom-<version>-<target>.spdx.json`) listing the Rust
  crates in that binary. Native targets are built with
  [`cargo-auditable`](https://github.com/rust-secure-code/cargo-auditable), which embeds the
  dependency list in the binary; the SBOM is read from it, and `cargo audit bin deacon`
  scans an installed binary. The two musl targets are built with `cross`, so their SBOM
  comes from `Cargo.lock` for that target (a superset that also names compile-time
  proc-macro crates);
- GitHub artifact attestations: SLSA build provenance for every archive and `SHA256SUMS`,
  and an SBOM attestation binding each archive to its SBOM.

Verify before you run:

```bash
VERSION=v0.5.0
TARGET=x86_64-unknown-linux-gnu
ARCHIVE="deacon-${VERSION}-${TARGET}.tar.gz"
BASE="https://github.com/get2knowio/deacon/releases/download/${VERSION}"
curl -fLO "${BASE}/${ARCHIVE}"
curl -fLO "${BASE}/SHA256SUMS"

# Select the checksum for the exact archive basename.
awk -v archive="$ARCHIVE" '$2 == archive' SHA256SUMS | sha256sum -c -
# Equivalent: sha256sum -c --ignore-missing SHA256SUMS

# Provenance: archive digest, this repository, and the release workflow.
gh attestation verify "${ARCHIVE}" --repo get2knowio/deacon \
  --signer-workflow get2knowio/deacon/.github/workflows/release.yml

# SBOM attestation (releases after v0.6.0-rc.1): the same archive, bound to its
# SPDX SBOM. The jq step confirms the attested SBOM is the file published next
# to the archive.
SBOM="sbom-${VERSION}-${TARGET}.spdx.json"
curl -fLO "${BASE}/${SBOM}"
gh attestation verify "${ARCHIVE}" --repo get2knowio/deacon \
  --signer-workflow get2knowio/deacon/.github/workflows/release.yml \
  --predicate-type https://spdx.dev/Document/v2.3 --format json \
  | jq -e --slurpfile shipped "${SBOM}" \
      'any(.[]; .verificationResult.statement.predicate == $shipped[0])'
```

For releases after v0.6.0-rc.1, `SHA256SUMS` is also signed. With
[cosign](https://docs.sigstore.dev/cosign/system_config/installation/) v3:

```bash
curl -fLO "${BASE}/SHA256SUMS.sigstore.json"
cosign verify-blob --bundle SHA256SUMS.sigstore.json \
  --certificate-identity-regexp "^https://github\.com/get2knowio/deacon/\.github/workflows/release\.yml@refs/(tags/${VERSION//./\\.}|heads/main)\$" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  SHA256SUMS
```

The identity is the release workflow at the version's tag (a tag push) or on `main` (a
maintainer re-running the workflow for that tag). No long-lived signing key exists: the
signature is tied to the workflow's GitHub OIDC identity and logged in Sigstore's public
transparency log.

`install.sh` always verifies the checksum, verifies the `SHA256SUMS` signature when `cosign`
is on `PATH`, and requires the provenance and SBOM attestation checks by default (see the installer
options above). Not yet in place: macOS Developer ID + notarization and Windows Authenticode.
The decision record is
[`signing-decision.md`](specs/021-release-integrity/contracts/signing-decision.md).

For a comparison build, each release records the `rustc -Vv` it used. `v0.5.0` ships one
`RUSTC_VERSION.txt`; releases after it ship one note per target,
`RUSTC_VERSION-<target>.txt`. Both contain the `release:` line:

```bash
TARGET=x86_64-unknown-linux-gnu
NOTE="RUSTC_VERSION-${TARGET}.txt"
curl -fLO "${BASE}/${NOTE}" || { NOTE=RUSTC_VERSION.txt; curl -fLO "${BASE}/${NOTE}"; }
rustup toolchain install "$(awk '/^release:/ {print $2}' "${NOTE}")"
# in a clone of this repository:
git checkout "${VERSION}"
cargo build --release --locked --target "${TARGET}"
```

## Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md) for development workflow, testing guidelines, and contribution requirements.

## Continuous Integration

CI runs via GitHub Actions and uses the Makefile + cargo-nextest:

The jobs in `.github/workflows/ci.yml` (on pushes and PRs to `main`, plus a nightly schedule):

- `Security (cargo deny)`: `cargo deny check`, then `cargo audit` over the whole `Cargo.lock`
- `Lint (fmt + clippy)`: rustfmt check, `cargo check --workspace --all-targets`, clippy with `--all-features -D warnings`, the installer script tests, and doctests
- `Lint (shell + workflows)`: `scripts/lint-scripts.sh` (shellcheck + actionlint)
- `Ledger (issue coverage)`: every open parity issue has a `parity/SPEC_STATUS.md` row
- `MSRV (cargo check)`: `cargo check` on the pinned MSRV toolchain
- `Test (MVP fast)`: `cargo nextest run --profile dev-fast` on `ubuntu-latest`, `macos-15` and `windows-latest`. That profile does not start Docker. macOS does not use Colima in this workflow. Windows container behavior is not covered there.
- `Test (MVP integration)` (Ubuntu, Docker): `make test-nextest-mvp-integration`
- `Test (Podman)` (Ubuntu, rootless Podman): the `mvp-integration` profile against Podman. Windows + Podman is the non-required `windows-podman-smoke.yml` preview, not a support claim.

Notes:
- Networked integration tests run only where `DEACON_NETWORK_TESTS=1` is set — the `Test (MVP integration)` and `Test (Podman)` jobs, and the coverage workflow — to keep the fast test job hermetic.
- Test grouping and concurrency are configured in `.config/nextest.toml`. See docs/testing/nextest.md for details.

## Test Coverage

We use cargo-llvm-cov (LLVM source-based coverage) locally and in CI.

- Install toolchain addon and helper:
	- rustup component add llvm-tools-preview
	- cargo install cargo-llvm-cov

- Run coverage locally and open HTML report:
	- cargo llvm-cov --workspace --open

- Generate LCOV for external services:
	- cargo llvm-cov --workspace --lcov --output-path lcov.info

The `Coverage` workflow (`.github/workflows/coverage.yml`, on pushes to `main`) enforces a minimum line coverage threshold (`MIN_COVERAGE`, currently 80%). To try the same locally:

- cargo llvm-cov --workspace --fail-under-lines 80

Each run uploads its `lcov.info` as the `coverage-lcov` artifact of the Coverage workflow run; it is not published to an external coverage service.
