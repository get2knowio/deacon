# Security Policy

## Supported versions

**Status: pre-1.0.** The latest release and `main` are supported. Older releases get no backports.

Security fixes ship in a new release on the latest supported line. We do not backport them unless a table here says so.

"The latest release" is the newest non-prerelease GitHub Release
(<https://github.com/get2knowio/deacon/releases>); release candidates are not
a supported line. A fix for it ships as a patch release on its minor line. A
release stops receiving fixes when a newer one is published. Pre-1.0 is not a
long-term support line. Once `1.0.0` is published, this section moves to the
versioned status, with a table of supported lines, and no `0.x` release is
supported after that.

This section covers which *releases* receive security fixes. It is not a
platform support claim: OS and runtime tiers are in
[docs/readiness/SUPPORT_TIERS.md](docs/readiness/SUPPORT_TIERS.md), and no
combination there is Primary on current evidence.

## Reporting a vulnerability

If you believe you've found a security vulnerability in deacon, **please do
not file a public issue.** Instead, use one of the private channels below:

- **GitHub Security Advisory** (preferred): open a private report at
  <https://github.com/get2knowio/deacon/security/advisories/new>.
- **Email**: send details to `security@get2know.io` with the subject line
  starting `[deacon]`.

Please include:

- A description of the vulnerability and its impact.
- Reproduction steps or a proof-of-concept, if available.
- The affected version(s) (commit hash or release tag).
- Your name/handle for credit (or "anonymous" if you prefer).

The maintainer, [@pofallon](https://github.com/pofallon), acknowledges every report within 7 days. Once a report is confirmed, we share a plan for the fix; we do not promise a fix date. We follow a 90-day coordinated-disclosure window.

Critical issues affecting users of released versions are prioritized. See
[Coordinated disclosure](#coordinated-disclosure) for when advisories are
published.

## Scope

deacon is a command-line tool that manages DevContainers. The following
attack surfaces are in scope for reports:

- **Command injection** via untrusted workspace inputs (lifecycle commands,
  dotfiles install commands, feature option strings, etc.).
- **Path traversal** in feature/template extraction, lockfile derivation, or
  configuration file resolution.
- **Secret leakage** through logs, JSON output, or persisted state — the
  redaction layer (`crates/core/src/redaction.rs`) is the trust boundary.
- **TLS / OCI authentication** in the registry client
  (`crates/core/src/oci/`).
- **Container runtime privilege escalation** via mount, capability, or
  security-option handling.

The following are **out of scope**:

- Vulnerabilities in upstream Docker / Podman / BuildKit. Please report
  those to the respective projects.
- Vulnerabilities in features authored by third parties. The
  feature-installer trust boundary is documented in `CLAUDE.md`.
- Sandboxed compromise of feature install scripts running inside the
  containers deacon launches — by design these run with whatever
  privileges the container/Dockerfile grant.
- Denial-of-service against the local CLI process (e.g. crafted
  `devcontainer.json` that triggers an OOM).

## Security model

This is the short version. The sections after it give the detail for each
deacon-specific surface.

### What deacon trusts

- **The machine owner.** CLI flags, environment variables,
  `{user_data_folder}/settings.json`, owner-authored profile fragments and the
  workspace-trust store decide the trust-gate mode, host-CA injection, the
  browser program and strict mode. None of these is read from the workspace.
- **Strict mode is machine-owner controlled** ([#916](https://github.com/get2knowio/deacon/issues/916)).
  `--strict`, `DEACON_STRICT` and the `strict` key in
  `{user_data_folder}/settings.json` decide whether a mistake the reference CLI
  tolerates is a warning (the default) or an error. A repository cannot turn
  it on or off, so it cannot make a checked pipeline accept what the owner
  meant to refuse. Strict mode is not a security control: security checks (for
  example a `--control-manifest` source that cannot be fetched, read or
  parsed) fail the run in both modes and never go through it.
- **The workspace you run.** Running a repository's dev container means
  trusting that repository. Its `devcontainer.json` can ask for bind mounts,
  the Docker socket, `privileged`, `capAdd` and `securityOpt`, and its
  Features' `install.sh` runs with the container's privileges.
- **The host and the container runtime** (Docker, Podman, BuildKit).
- **Registries, over verified TLS.** deacon's own OCI client trusts its bundled
  public roots, the host trust store and `DEACON_CUSTOM_CA_BUNDLE`. It never
  weakens verification to make a registry succeed.

### What it protects, and from whom

- **Machine-owner settings, from a hostile workspace.** A cloned repository
  cannot switch the trust gate off, enable or redirect CA injection, or choose
  the browser program
  ([workspace trust](#workspace-trust-model-host-side-lifecycle-hooks),
  [CA injection](#corporate-ca-injection---inject-host-ca)).
- **The host, from `initializeCommand`, when you enable the gate.** In
  `allowlist` or `deny` mode, host-side hooks from an untrusted workspace do
  not run, and a corrupt trust store fails closed.
- **Forwarded ports, from the network.** `--auto-forward` binds `127.0.0.1`
  only and never needs host root
  ([port forwarding](#dynamic-port-forwarding-up---auto-forward)).
- **Secrets, from output.** Values deacon knows to be secret are redacted from
  logs, diagnostics and command output on stderr (`crates/core/src/redaction.rs`).
  The result document on stdout (`up`, `build`, `read-configuration`) is masked only
  in strict mode: by default it carries a secret as it is, as the reference CLI's
  does ([#1009](https://github.com/get2knowio/deacon/issues/1009)). If you keep or
  forward that document and it can contain a secret, for example under
  `up --include-configuration`, use `--strict`.
- **You, from a tampered download.** The installers verify the checksum and
  GitHub's build attestation by default
  ([verification](#release-artifacts-and-platform-trust)).
- **Your files, from `deacon clean`.** It deletes only paths it has classified
  as deacon-owned.

### What it does not protect against

- **A hostile repository.** The workspace-trust gate is opt-in and off by
  default, and consent is not a sandbox. On a rootful Docker daemon, a
  `devcontainer.json` that mounts `/` or the Docker socket reaches the host
  without any host hook.
- **Third-party Features**, and anything their install scripts do inside the
  container.
- **A GitHub Releases Feature's content** ([#1012](https://github.com/get2knowio/deacon/issues/1012)).
  A `features` key of the deprecated form `owner/repo/feature[@tag]` is downloaded,
  as the reference CLI downloads it, from the repository's GitHub Releases. The
  asset has no digest, the lockfile does not record it, and the release can be
  replaced under the same tag, so nothing pins or verifies what is installed.
  deacon fetches it over HTTPS only, from `github.com` and `api.github.com` and
  the HTTPS hosts GitHub redirects a download to, sends `GITHUB_TOKEN` only to
  those two GitHub hosts, and warns on every run. To refuse these Features, use
  `--strict` / `DEACON_STRICT`.
- **Vulnerabilities in Docker, Podman or BuildKit.** Report those upstream.
- **Denial of service** against the local CLI, such as a crafted
  `devcontainer.json` that exhausts memory.
- **Platform code-signing checks.** Binaries are not Apple-notarized or
  Authenticode-signed, so Gatekeeper and SmartScreen may warn.

### Where secrets and credentials live

- **Registry credentials** are read, never stored, from the same sources as
  the reference CLI: `DEVCONTAINERS_OCI_AUTH`, the Docker config
  (`$DOCKER_CONFIG/config.json` or `~/.docker/config.json`) and its credential
  helpers, deacon's `DEACON_REGISTRY_*` variables, the platform's default
  helper, and `GITHUB_TOKEN` for `ghcr.io` (`crates/core/src/oci/credentials.rs`).
  On a `Bearer` challenge, username/password credentials go to the token realm
  the registry names, as in the reference CLI, even a plain-`http://` one. Under
  `--strict` / `DEACON_STRICT`, an HTTPS registry's credentials are never sent to
  an `http://` realm: the pull fails, naming the realm
  ([#1087](https://github.com/get2knowio/deacon/issues/1087)).
- **`--secrets-file`** values (`KEY=VALUE`) are used for substitution and
  registered for redaction: masked in logs always, and in the stdout result
  document only under `--strict` / `DEACON_STRICT`. `--no-redact` (or
  `DEACON_NO_REDACT`) turns redaction off everywhere, for debugging only.
- **The environment-probe cache**, written only when `--container-data-folder`
  is given, stores the container user's environment as JSON
  (`env_probe_<container>_<user>_<mode>.json`). Treat that folder as holding whatever
  that environment holds.
- **`{user_data_folder}`** (default `~/.deacon`) holds `settings.json`,
  `trusted_workspaces.json` and `forwarded_ports.json`. They hold no
  credentials.

### How to verify a release

Every release ships `SHA256SUMS`, SLSA build provenance and SBOM attestations,
and a keyless Sigstore signature on `SHA256SUMS`. Check the archive against
`SHA256SUMS`, then run `gh attestation verify` against this repository's
release workflow. The installers do both and refuse to install on a failure.
The exact commands, the opt-outs and the SBOM and signature checks are in
[Release artifacts and platform trust](#release-artifacts-and-platform-trust).

## Workspace-trust model (host-side lifecycle hooks)

`initializeCommand` — host-side shell that runs on the developer's machine
before any container sandboxing — can be gated by a workspace-trust check.
**The gate is opt-in** ([#892](https://github.com/get2knowio/deacon/issues/892)):
with nothing configured, `initializeCommand` runs, as it does in the reference
CLI, and `up` prints one stderr line saying so before it runs. Dotfiles
installation runs **inside the container** (`docker exec`); it is not a
host-shell trust vector on the shipped CLI. The threat the gate addresses:
`git clone <hostile-repo> && deacon up` executes arbitrary shell from
`devcontainer.json` on the host before any container sandboxing.

**Why it is not on by default.** The gate closes one vector of several. A
hostile `devcontainer.json` can bind-mount `/` or `~/.ssh`, mount the Docker
socket, or ask for `privileged` and then run a container-side hook; on a
rootful Docker daemon that reaches the host with no `initializeCommand` at
all. Running a repository's dev container is trusting the repository. On by
default, the gate failed every legitimate config that uses the hook, which is
the first difference a user switching from the reference CLI hit. It is worth
enabling where the container is not host-equivalent (rootless Podman, a user
namespace) or as a policy on shared machines.

**Consent is not a sandbox.** Trusting a workspace authorizes that host
hook only. A trusted `devcontainer.json` may still request privileged
runtime settings (`privileged`, `capAdd`, `securityOpt`), bind mounts, and
third-party Features whose `install.sh` runs with the privileges of the
container. Those are the developer's responsibility once the workspace is
trusted. The gate is not isolation against a hostile repository.

**Modes.** `off` (the default: run host hooks), `allowlist` (run them only
for workspaces in the trust store) and `deny` (never run them).

**Policy resolution** (see `crates/core/src/trust.rs`), first match wins:

1. `--trust-workspace` / `--trust-workspace-persist` — allow, in every mode.
2. `--workspace-trust <mode>` or `DEACON_WORKSPACE_TRUST=<mode>`.
3. `DEACON_NO_PROMPT=1` — `deny`.
4. The `workspaceTrust` setting in `{user_data_folder}/settings.json`
   (`deacon settings set workspaceTrust allowlist`). A value that is not a
   mode is an error, never a silent `off`.
5. `off`.

None of these is read from the workspace, so a repository cannot switch its
own gate off.

- `--trust-workspace` — one-shot trust for the current invocation. This
  flag wins over every mode, `DEACON_NO_PROMPT` included.
- `--trust-workspace-persist` — one-shot trust plus appends the
  canonicalized workspace path to
  `{user_data_folder}/trusted_workspaces.json` (default
  `~/.deacon/trusted_workspaces.json`) so future invocations pass the gate
  in `allowlist` mode without a flag. Also wins over `DEACON_NO_PROMPT`.
- `deacon trust list` — print each persisted canonical path and
  last-trusted timestamp. Does not run host hooks.
- `deacon trust revoke <path>` — remove the canonicalized workspace from
  the store. A missing path or a corrupt store is a non-zero exit and does
  not rewrite a corrupt file into an allow-all.
- `deacon trust check [path]` — report whether the current policy would
  allow host hooks, and (in JSON) the active `mode`. No mutation.
- `DEACON_NO_PROMPT=1` — env-only (no flag), the older spelling of `deny`.
  It ignores the trust store: a persisted workspace is still refused unless
  a trust flag is also set. `doctor` reports whether it and
  `DEACON_WORKSPACE_TRUST` are set.
- `allowlist` mode — consult the persisted allowlist; if the current
  canonical workspace path is present, allow; otherwise refuse.

An `initializeCommand` that comes from an owner-authored profile fragment
inside the user-data folder (FR-020a) is not workspace content. That hook
bypasses the gate, including under `DEACON_NO_PROMPT`. Workspace config,
`--override-config`, and CLI `--merge-config` stay gated.

The trust file is written under an advisory file lock. The writer loads the
store, mutates it in memory, and writes a unique temp file in the same
directory. On Unix, `rename` replaces the existing file in one step, so a
crash leaves either the previous file or the new file. On Windows, `rename`
cannot replace an existing file. The writer moves the current file to a
unique `.bak` sibling, renames the temp into place, then deletes the `.bak`.
If that publish rename fails, the `.bak` is moved back, so the previous
store stays readable. A crash in the short window after the aside and before
the publish rename leaves the previous bytes in the `.bak` sibling and no
file at the store path; readers fail closed rather than seeing a partial
file. The previous file is not deleted before the new one is published.
Concurrent persist and revoke writers do not share a temp path. A corrupt
store fails closed (deny); it is never treated as allow-all. `doctor`
reports the store path and entry count and does not add trust.

This trust check is **deacon-specific** and off unless enabled: the upstream
[containers.dev spec](https://containers.dev) does not mandate it.

## Template file ownership (`templates apply`)

**What happens by default, and why.** deacon matches the reference CLI here
([#969](https://github.com/get2knowio/deacon/issues/969)). The reference
extracts a template's archive with `node-tar`, whose default when the process
runs as **root** is to keep the uid/gid recorded in each archive entry. The
published `ghcr.io/devcontainers/templates/*` archives record `1001:1001`, so
`sudo devcontainer templates apply …` leaves the target folder, `.devcontainer/`,
`.github/` and every scaffolded file owned by uid 1001. `deacon templates apply`
run as root does the same: the files it writes, the directories the archive
lists and — when the archive has a `./` entry, as published templates do — the
target folder itself get the archive's uid/gid (`lchown`, never following a
symlink). Parent directories the archive does not list, files deacon keeps
because they already exist (no `--force`), and paths the archive's filter omits
are left alone.

**The risk.** Whoever holds that uid on your host — a different local account,
a service user, or nobody yet — can then edit `devcontainer.json`, and its
`initializeCommand` runs **on the host** the next time anyone opens the
workspace. So every run that hands a path to another uid prints one warning on
stderr:

```text
templates apply ran as root, so the applied files were given the owner recorded in the template archive, as the reference CLI does: uid 1001 gid 1001 (5 paths), including the target folder /srv/project. Any host account with uid 1001 can now edit the applied devcontainer.json, whose initializeCommand runs on this host. Use --strict (or DEACON_STRICT=1) to keep the files owned by the invoking user.
```

**The recommendation: use strict mode when you apply templates as root.**
`--strict`, `DEACON_STRICT=1` or `deacon settings set strict true` keeps every
applied file owned by the invoking user, copies no ownership and prints nothing.
Like the rest of strict mode it is machine-owner controlled; a template cannot
turn it off. To fix files a default-mode run already handed over, `chown -R` the
target folder back to the account that should own it.

**When nothing is chowned.** Run as any user other than root, `chown` to another
account is impossible: both CLIs write the invoking user's files, and deacon
prints no warning. As root, an archive whose entries already record the invoking
user's uid and gid (`0:0`) needs no change and prints nothing either. A template
applied from a local directory has no archive and keeps the invoking user's
ownership.

## Container user remapping (`updateRemoteUserUID`)

`up` never changes the ownership of the workspace
([#1014](https://github.com/get2knowio/deacon/issues/1014)). The workspace is
normally a bind mount of your host project, so any `chown` of it inside the
container rewrites the owner of your files on the host. Earlier deacon versions
did exactly that — `chown <uid>:<gid>` on the container workspace folder for any
non-root `remoteUser` — and a directory re-owned that way should be `chown`ed
back to the account that should own it.

`updateRemoteUserUID` never edits a running container
([#1044](https://github.com/get2knowio/deacon/issues/1044)). Like the reference CLI,
`up` builds a derived image, `vsc-<folder>-<hash>-uid`, from the reference's own
`scripts/updateUID.Dockerfile` and creates the container from it. The build rewrites the
remote user's uid/gid in `/etc/passwd` and `/etc/group` and runs
`chown -R <uid>:<gid>` on that user's home folder (as `/etc/passwd` names it), only when it
actually remaps. Because this is an image build, nothing is mounted: a host directory you
bind-mount under the remote user's home (`~/.ssh`, `~/.aws`) and named volumes keep their
ownership. Earlier deacon versions ran that `chown -R` inside the running container, which
re-owned such a bind mount on the host; `chown` any such directory back to your account.

The uid and gid the remote user is moved to are the real uid and gid of the deacon
process, as the reference's `process.getuid()`/`process.getgid()`
([#1043](https://github.com/get2knowio/deacon/issues/1043)). No environment variable
changes them: earlier deacon versions honoured an exported `UID`/`GID`, so a stray value
from a shell profile, CI or `sudo -E` re-owned the remote user's home, and what the
container wrote to the workspace, to a uid that was not yours. There is deliberately no
override; to remap to a different identity, run `up` as that user.

The remap never creates a user that is not in the image, refuses to move a user onto a
uid another user already owns ([#618](https://github.com/get2knowio/deacon/issues/618)),
and does nothing for a root or numeric remote user, on a non-Linux host, or under
`--update-remote-user-uid-default never`. A build that fails fails `up` before a container
exists.

**A root host user builds the `-uid` image too, with `NEW_UID=0`, as the reference
does.** On a Debian-style image the script sees that uid 0 is root's ("User with UID
exists (root=0)") and changes nothing. On an image whose `/etc/passwd` has entries with
gid 0 after root's (Alpine's `sync`, `shutdown`, `halt`), the reference script's uid
lookup misfires and the configured non-root remote user is rewritten to uid 0: **running
`up` as root on an Alpine-style image can make the remote user root inside the
container.** deacon does exactly what the reference does here. Run `up` as a non-root
user, or set `"updateRemoteUserUID": false`, if the remote user must stay non-root.

## Dynamic port forwarding (`up --auto-forward`)

`up --auto-forward` (a deacon-specific extension, not part of the
containers.dev spec) introduces two new host-side surfaces, both opt-in
behind the flag:

- **A persistent host process** — a detached forwarder
  (`__forward-daemon`) survives `up` and runs until the container is torn
  down or vanishes. It is single-owner per container (pid marker), reaped
  on `down`/replace, and self-exits when its container is gone, so it does
  not silently accumulate. Its only privileged action is `docker exec`
  into the user's own container — the same capability the `exec`
  subcommand already exposes — to read `/proc/net/tcp{,6}` and run a relay
  program. It never executes workspace-sourced host shell, so it is not a
  new host-trust vector.
- **Bound host ports** — for each forward the daemon binds a TCP listener.
  These binds are **always `127.0.0.1` (loopback) only** — never
  `0.0.0.0`/LAN — so forwarded container services are reachable only from
  the local host, not the network. Privileged container ports (<1024)
  always remap to an unprivileged host port, so the forwarder never needs
  host root. Allocations are recorded in a host-global
  `{user_data_folder}/forwarded_ports.json` registry written atomically
  under an advisory file lock; every host port is unique file-wide.

Mitigations: loopback-only binds, no host root, `docker exec` is standard
consumer behavior, and the whole feature is off unless `--auto-forward` is
passed. LAN/`0.0.0.0` exposure is explicitly out of scope for v1 and would
require a separate, documented opt-in. Reviewers evaluating whether
forwarding warrants opt-in beyond the flag itself should weigh that it
only ever exposes the user's own container to the user's own loopback.

- **Browser auto-open** — a forwarded port whose `onAutoForward` is
  `openBrowser`/`openBrowserOnce` launches a host browser at the forwarded
  **loopback** URL. The `onAutoForward` value is **workspace-requested**
  (`devcontainer.json` can ask deacon to open a `127.0.0.1` URL, exactly like
  the VS Code Dev Containers extension), but the **browser program itself is
  machine-owner-only** — `DEACON_BROWSER` env var or the `browser` key in
  `{user_data_folder}/settings.json`, never sourced from the workspace. So a
  hostile workspace can never choose *which* program runs, only request that
  the OS-default/owner-chosen browser open a loopback port. The URL is passed
  as a non-shell argument (no shell interpolation of a workspace-influenced
  URL), and the whole action is best-effort and suppressed in CI/non-TTY
  sessions unless a browser is explicitly configured. No trust gate is applied
  (the program is machine-owner-controlled, the same rationale as host-CA
  injection).

## Corporate CA injection (`--inject-host-ca`)

Behind a TLS-intercepting corporate proxy, dev containers need the corporate
root CA to validate HTTPS. deacon ships two capabilities for this (016):

- **Always-on (deacon's own client).** deacon's own OCI pulls trust the host
  OS trust store (union of the bundled public roots + host roots, plus the
  additive `DEACON_CUSTOM_CA_BUNDLE`). This changes only what *deacon* trusts
  for its own requests; it injects nothing into containers.
- **Opt-in, machine-side injection.** When enabled, deacon discovers the
  corporate root CA delta on the host and installs it into the container — at
  build time (a deterministic `RUN` step in the deacon-generated
  feature-layering Dockerfile, before any feature `install.sh`) and at runtime
  (streamed over `docker exec -i` into the distro trust store before any
  lifecycle hook, plus six synthesized CA env vars: `SSL_CERT_FILE`,
  `NODE_EXTRA_CA_CERTS`, `REQUESTS_CA_BUNDLE`, `PIP_CERT`, `GIT_SSL_CAINFO`,
  `CURL_CA_BUNDLE`).

**Threat model — machine-owner controlled only.** Injection activation is
read **only** from machine-owner sources, in precedence order:

1. the `--inject-host-ca [PATH]` flag (on `up` and `build`),
2. the `DEACON_INJECT_HOST_CA` environment variable,
3. `{user_data_folder}/settings.json` (`{ "hostCa": "auto" | "<abs path>" }`).

It is **never** read from the workspace — nothing in `devcontainer.json` or any
workspace-resident file can enable, disable, or redirect injection (FR-015,
SC-007). This mirrors the [workspace-trust gate](#workspace-trust-model-host-side-lifecycle-hooks):
a hostile workspace cloned onto a corporate machine cannot trick deacon into
trusting or installing an attacker-chosen CA. The CLI tier resolves activation
via `resolve_host_ca_activation_cli`, which by contract receives only the three
sources above; adding a workspace-sourced input there is a security regression
and must be rejected in review.

**Degraded paths never silent.** Unsupported distro / non-root → warn + the
six CA env vars still point at the written bundle (env-var-only). A non-absolute
explicit bundle path is rejected before the read. Unreadable or non-PEM
explicit bundle → fail fast naming the path. Zero corporate certs discovered →
log and proceed without injection. TLS verification is not weakened to make a
corporate or private registry succeed.

**User-authored Dockerfiles are not rewritten.** deacon never edits a
user-authored `Dockerfile`. If your own Dockerfile needs the CA at build time,
mirror deacon's convention manually: declare a build context and copy the
bundle before your network steps, e.g.

```dockerfile
# docker build --build-context corp_ca=/etc/corp ...
RUN --mount=type=bind,from=corp_ca,target=/tmp/corp \
    cp /tmp/corp/root.pem /usr/local/share/ca-certificates/corp.crt \
    && update-ca-certificates
```

`deacon settings get|set|list|reset` writes `{user_data_folder}/settings.json`
only (advisory lock, temp file, `rename`). It does not read or write the
workspace. Unknown keys and relative `hostCa` / `mergeConfig` paths are
rejected. Nested `profiles.*` editing is not on this CLI; `list` shows
profiles and unknown keys are preserved on read-modify-write. `settings reset
--all` requires `--yes` and is the only path that replaces a corrupt file.

`deacon clean` deletes only paths it has classified as deacon-owned: the
user-data `cache/` directory, dead forwarder registry rows and
`forward_daemon_*.pid` markers, and lifecycle markers for an explicit
`--workspace-folder`. It does not remove containers, images, volumes,
`settings.json`, or `trusted_workspaces.json`. A cache directory that is a
symlink pointing outside the user-data folder is refused. A forwarder whose
pid is still alive (including a pid reused by an unrelated process) is left
in place.

## Release artifacts and platform trust

Published Deacon binaries are **not** Apple-notarized and **not** Windows
Authenticode-signed. The project does not remove the macOS quarantine
attribute, and the PowerShell installer does not clear Mark-of-the-Web.
Gatekeeper and SmartScreen may warn. That warning is the platform behaving
as designed.

Verify a download before you run it:

1. Check the archive against `SHA256SUMS` from the same GitHub release
   (`sha256sum -c SHA256SUMS`, or `Get-FileHash` on Windows). The installers
   do this themselves and exit non-zero if `sha256sum` / `shasum` /
   `Get-FileHash` is missing or the digest does not match. They will not
   install an unverified binary.
2. Confirm GitHub's build attestation for this repository:

   ```bash
   gh attestation verify deacon-vX.Y.Z-<target>.tar.gz --repo get2knowio/deacon --signer-workflow get2knowio/deacon/.github/workflows/release.yml
   ```

   The installers run that check and **require it by default**: if `gh` is
   not installed, or the check fails, they install nothing. The opt-outs are
   explicit: `DEACON_SKIP_ATTESTATION=true` installs on the checksum alone
   (it never skips the checksum), and `DEACON_REQUIRE_ATTESTATION=false`
   checks only when `gh` is present and warns on failure.
   `DEACON_REQUIRE_ATTESTATION=true` wins over skip.
3. Optionally confirm the SBOM attestation, which binds the archive to its
   SPDX SBOM (`sbom-vX.Y.Z-<target>.spdx.json`, the Rust crates in that
   binary):

   ```bash
   gh attestation verify deacon-vX.Y.Z-<target>.tar.gz --repo get2knowio/deacon --signer-workflow get2knowio/deacon/.github/workflows/release.yml --predicate-type https://spdx.dev/Document/v2.3
   ```

   The installers run this check too, right after the build attestation and
   under the same `DEACON_REQUIRE_ATTESTATION` / `DEACON_SKIP_ATTESTATION`
   rules. Releases through v0.6.0-rc.1 have no SBOM attestation; the
   installers recognize them by their missing `SHA256SUMS.sigstore.json`
   (both shipped together) and check provenance only.

   That proves *an* SBOM was attested for the archive. To prove the attested
   SBOM is the `sbom-vX.Y.Z-<target>.spdx.json` you downloaded, which is
   what the release pipeline itself checks before publishing, compare the
   attested predicate with the file:

   ```bash
   gh attestation verify deacon-vX.Y.Z-<target>.tar.gz --repo get2knowio/deacon --signer-workflow get2knowio/deacon/.github/workflows/release.yml --predicate-type https://spdx.dev/Document/v2.3 --format json \
     | jq -e --slurpfile shipped sbom-vX.Y.Z-<target>.spdx.json 'any(.[]; .verificationResult.statement.predicate == $shipped[0])'
   ```

   Native-target binaries are built with `cargo-auditable`, so
   `cargo audit bin <path-to-deacon>` checks an installed binary against the
   RustSec advisory database. The musl binaries are built with `cross` and
   carry no embedded dependency list; their SBOM is derived from `Cargo.lock`
   for that target.
4. Optionally confirm the keyless Sigstore signature on `SHA256SUMS`
   (releases after v0.6.0-rc.1; cosign v3):

   ```bash
   cosign verify-blob --bundle SHA256SUMS.sigstore.json \
     --certificate-identity-regexp '^https://github\.com/get2knowio/deacon/\.github/workflows/release\.yml@refs/(tags/vX\.Y\.Z|heads/main)$' \
     --certificate-oidc-issuer https://token.actions.githubusercontent.com \
     SHA256SUMS
   ```

   The certificate must name this repository's release workflow running at
   the version's tag (a tag push) or on `main` (a maintainer rebuild of that
   tag). There is no long-lived signing key to steal or rotate; the
   signature is recorded in Sigstore's public transparency log. `install.sh`
   runs this check when `cosign` is on `PATH`; `DEACON_REQUIRE_SIGNATURE=true`
   makes a failed or skipped check fatal, and `DEACON_SKIP_SIGNATURE=true`
   skips only that check, never the checksum.

The release workflow runs every one of these checks itself, fail closed,
before it undrafts a release.

The macOS release job may run `codesign --sign -` after stripping. That is an
ad-hoc signature so arm64 macOS will execute the file. It is not a Developer
ID and it is not notarization.

Developer ID notarization and Windows Authenticode need owner-held
certificates and CI secrets. They are not configured. See
`specs/021-release-integrity/contracts/signing-decision.md`.

## Security-relevant CI gates

- `cargo-deny` (advisories + bans + licenses + sources) and `cargo audit`
  run on every PR, on a daily schedule and in the release `verify` job. See
  `.github/workflows/ci.yml` `security` job and `deny.toml`. They are not
  redundant: `cargo-deny` judges the graph that compiles, `cargo audit` every
  `Cargo.lock` entry — which is what `cargo audit bin` reports for a shipped
  binary. `deny.toml` reports `unsound` advisories at every depth, not only
  for direct dependencies.
- CodeQL scanning runs on every PR and weekly. See
  `.github/workflows/codeql.yml`.
- OpenSSF Scorecard scores the repository's supply-chain practices (pinned
  dependencies, token permissions, branch protection, signed releases, ...)
  weekly, on every push to `main` and on branch-protection changes. Findings go
  to GitHub code scanning and the public
  [Scorecard viewer](https://scorecard.dev/viewer/?uri=github.com/get2knowio/deacon).
  See `.github/workflows/scorecard.yml`.
- Release artifacts carry SLSA build provenance and SBOM attestations,
  `SHA256SUMS` is signed keylessly with Sigstore, and every SBOM must list
  the binary's dependency graph or the build fails. See
  `.github/workflows/release.yml` and `scripts/release/`.

## Coordinated disclosure

We follow a 90-day coordinated-disclosure window. Once a fix is released
and users have had a reasonable upgrade period, the advisory is
published with credit to the reporter.
