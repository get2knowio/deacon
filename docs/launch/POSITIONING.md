# Positioning (draft, task 34)

**Proposed line:** *Dev Containers, beyond the IDE.*

**One sentence:** deacon is a native command-line tool that builds, starts and
manages Dev Containers from a terminal, a CI pipeline or a coding agent, from the
same `devcontainer.json` your editor already uses, without a Node.js runtime.

**What it is not:** an editor, a container runtime, a sandbox, or an authoring tool.
It is the *consumer* half of the Dev Containers specification only. Feature and
template authoring (`features test/package/publish`) is permanently out of scope.

## Who it is for

| Audience | What they get | Evidence to point at |
|---|---|---|
| Developers who live in a terminal | `up`, `exec`, `down` against their existing configuration, no IDE needed | Demo; [MIGRATION.md](../MIGRATION.md) |
| CI and platform engineers | One self-contained binary; JSON on stdout, logs on stderr; non-interactive by default; meaningful exit codes | README "Output streams"; ledger rows 15–16 |
| People running coding agents | Predictable automation, a trust gate for host-side hooks, `exec` that passes arguments through untouched | Article 4; `SECURITY.md` |
| Teams behind a TLS-intercepting proxy | `--inject-host-ca` carries the host's corporate root CA into builds and containers; deacon's own registry client trusts the host store. Proxy variables themselves are Docker's to handle | Article 6; `SECURITY.md`; ledger row 20 |
| Podman users | Rootless Podman as a first-class target, with its limits stated | Article 5; [SUPPORT_TIERS.md](../readiness/SUPPORT_TIERS.md) |

## The five pillars, and what may be said about each

Every public sentence must trace to a row here. A row marked **pending** may not be
published until its evidence exists for the release being announced.

### 1. Native, single binary

| Claim | Evidence | Status |
|---|---|---|
| One self-contained executable, no Node.js or npm needed | Release archives (8 targets); benchmark footprint: 13.6 MiB binary vs a 2.1 MiB package plus the 117.8 MiB `node` binary it needs | measured (one host) |
| Starts in milliseconds | Benchmark: `--version` 0.006 s vs 0.130 s; `read-configuration` 0.033 s vs 0.223 s | measured (one host) |
| Uses a fraction of the memory | Benchmark: own peak RSS 8–14 MiB vs 58–69 MiB | measured (one host) |
| `up` and `exec` are as fast as the reference | Before [#912](https://github.com/get2knowio/deacon/issues/912), slower (warm `up` 1.94 s vs 0.61 s). With its fix: 0.61 s vs 0.57 s, `exec` 0.42 s vs 0.62 s | **pending**: re-measure on a candidate that contains the fix |
| "N times faster" | — | **never**: the results do not support one number |

### 2. Beyond the IDE: automation you can predict

| Claim | Evidence | Status |
|---|---|---|
| Machine-readable results on stdout, diagnostics on stderr | CLAUDE.md "Output streams contract"; closed-stdout/closed-stderr tests | in tree |
| No prompts in CI; fails closed when it would need one | `DEACON_NO_PROMPT`, trust policy; ledger rows 15–16 | in tree; confirm rows are verified before launch |
| Lifecycle hooks, dotfiles, port forwarding and teardown (`down`) from the CLI | Command reference; `down` is a deacon extension | in tree |

### 3. Evidence-based compatibility

| Claim | Evidence | Status |
|---|---|---|
| Behaviour is compared against the reference CLI, scenario by scenario | `parity/` suite, nightly differential lane, [COMPATIBILITY.md](COMPATIBILITY.md) | in tree |
| "N recorded behaviours, 0 known nonconformances" | `parity/SPEC_STATUS.md` summary at the release commit | **pending**: quote the count at the release commit, and say it is measured coverage, not exhaustive compliance |
| "Every bug a user reports becomes a test first" | Growth rule in `docs/PARITY.md`, CONTRIBUTING | in tree |
| "Drop-in replacement" | — | **never** without the qualifier "for the configurations and platforms listed"; deacon differs deliberately in documented places |

### 4. Security-conscious defaults

| Claim | Evidence | Status |
|---|---|---|
| Host-side hooks (`initializeCommand`) can be gated behind explicit workspace trust | `SECURITY.md`; `crates/core/src/trust.rs` | in tree; opt-in by default since #896, say so |
| Installer verifies checksums and GitHub artifact attestations, failing closed | `scripts/install.sh` (attestation required by default) | in tree |
| SBOMs and build provenance for every release archive | `release.yml`; release assets | in tree |
| Secrets are redacted from logs and output | Ledger row 03 | confirm verified before launch |
| "Sandbox", "safe to open untrusted repositories" | — | **never**: trust is consent, not isolation. Docker privileges, mounts and Features remain a trust boundary |

### 5. IDE-independent developer experience

| Claim | Evidence | Status |
|---|---|---|
| `doctor`, `down`, `config substitute`, `templates pull`, `trust`, `settings`, `clean` | [DIFFERENTIATORS.md](../DIFFERENTIATORS.md) "Commands the reference CLI does not have" | in tree |
| Clear, early configuration errors that name the line | DIFFERENTIATORS "Developer experience" | in tree |

## Platform wording

Use only the tiers in [SUPPORT_TIERS.md](../readiness/SUPPORT_TIERS.md) for the
release being announced. Today that means: **Linux x86_64 with Docker Engine is the
only qualified combination, and only for `v0.5.0`.** Everything else is "archives
available" or "preview", never "supported". Re-qualify on the announced release
first.

## Words to avoid

- "Faster" without the operation it applies to.
- "Supported" for any platform without a qualifying pass.
- "Secure", "sandboxed", "isolated".
- "Replacement for VS Code" (it replaces the reference *CLI*, not an editor).
- "10–50× faster environment probing" (in `DIFFERENTIATORS.md`): the cache is
  opt-in (`--container-data-folder`) and that figure is from an earlier
  measurement; do not repeat it without a new one.
