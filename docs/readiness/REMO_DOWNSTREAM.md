# Remo downstream record

Readiness task 33. Inspection of [get2knowio/remo](https://github.com/get2knowio/remo)
on 2026-12-13. Remo was not modified. No Remo pull request, release, or
announcement was made. Deacon's 1.0 announcement does not wait on Remo's.

This file is not a second Remo spec. Remo's own authority remains
`specs/026-deacon-default-runtime` in that repository. Workspace trust behavior
on current Remo `main` is spec 035 (`55f8233`).

## Repository inspected

| Field | Value |
|-------|-------|
| Repo | `get2knowio/remo` |
| Commit | `55f8233abde29b8aa67c14b57dda8d9b93fedfa0` |
| Subject | `fix(security): verify host and workspace trust (spec 035) (#320)` |
| Committer date | 2026-12-13T15:19:46Z |
| Default branch | `main` |

Read via `gh api` (`contents` and `commits`). No clone, no test run, no push.

## Deacon pin

From `ansible/roles/deacon/defaults/main.yml` at that commit:

- `deacon_version: "0.5.0"`
- Asset: `deacon-v0.5.0-<arch>-unknown-linux-musl.tar.gz`
- `deacon_sha256["0.5.0"].x86_64` = `bcd93552c8fa7ca01e108d72441953d1a97c5997c88eb01553111f143d519f65`
- `deacon_sha256["0.5.0"].aarch64` = `633a78d47c06fa3809d5122aa00b397fb86bcfba3b343f61f36f6165ef5628b0`
- Install path: `/usr/local/bin/deacon`

The x86_64 musl archive was downloaded here and `sha256sum` matched the pin
and the published `SHA256SUMS`. Inner binary SHA-256 is
`19a41cd7c3d261e7a11d8a671f0793b588071d398cb2c78cb5eddba21b1e4407`.
`deacon --version` printed `deacon 0.5.0`. The aarch64 archive was not
re-downloaded; its pin matches `SHA256SUMS`.

2026-12-14: this same pinned x86_64 musl binary (`19a41cd7…`) passed the
three qualification shapes (image, Dockerfile+Features, Compose+Features) on
Linux x86_64 Docker Engine 29.9.3 outside Remo
([matrix](./PLATFORM_MATRIX.md#linux-x86_64-docker-engine-run-2026-12-14)).
That is runtime evidence for the binary Remo installs. It is not a Remo
surface pass: none of the rows below were run.

## Flags

The role comment says Remo invokes
`up --workspace-folder --trust-workspace-persist --remove-existing-container --build-no-cache`
and `exec --workspace-folder`, verified against this musl binary.

What the templates at `55f8233` actually run (`remo-lib.sh.j2`,
`remo-session-shell.sh.j2`, `devshell.sh.j2`, `project-launch.sh.j2`,
`remo-host.sh.j2`):

| Call | Arguments |
|------|-----------|
| Every deacon launch | `--user-data-folder $HOME/.local/state/remo/deacon` (from `remo_prepare_runtime`) |
| Session / devshell / project-launch `up` | `up --workspace-folder DIR` plus `devcontainer_up_extra_args` (default `""`) plus optional `--remove-existing-container` |
| `projects rebuild` | `up --workspace-folder DIR --remove-existing-container` and, when requested, `--build-no-cache` |
| Exec | `exec --workspace-folder DIR …` |

`--trust-workspace-persist` is **not** on those command lines.
`devcontainer_up_extra_args` defaults to empty, with the comment "The launcher
never grants workspace trust on behalf of the operator." Spec 035's
`remo_prepare_runtime` comment says older launchers populated Deacon's trust
store without asking, and the deacon user-data folder is now Remo's own
directory. The reference CLI path checks a separate trust file; the deacon
path does not.

On the pinned musl binary, `up --help` still lists `--workspace-folder`,
`--trust-workspace-persist`, `--remove-existing-container`, and
`--build-no-cache`, and `exec --help` lists `--workspace-folder`. The flags
exist. Remo does not currently pass the trust-persist flag. This batch does
not change Remo to add or remove it.

## Surfaces

| Surface | Result | Cause |
|---------|--------|-------|
| Provisioning (Ansible install of the pinned archive) | NOT-RUN / blocker | No Remo host and no Ansible run. Pin and x86_64 digest were checked by download only. |
| Attach / resume | NOT-RUN | No provisioned host. This VM has no container runtime. |
| Rebuild | NOT-RUN | Flags exist on the pinned binary. Live `up --remove-existing-container` was not run. |
| Agent exec | NOT-RUN | `exec --workspace-folder` exists on the pinned binary. Not run. |
| Nested runtime (overlayfs / OrbStack / sandbox) | NOT-RUN | Spec 026 R4 and R9 still say deacon-on-nested-overlayfs is not verified. Not run here. |
| Cleanup | NOT-RUN | No Remo resources were created. |
| Workspace trust | NOT-RUN | Source inspection only (table above). The host gate was not executed. |

Blocker for every live surface: this environment cannot provision a Remo host
(and, on 2026-12-13, had no Docker or Podman; the 2026-12-14 host has Docker
but still no Remo host). A green reading of the pin is not a pass of
those surfaces.

## Separate PR policy

Deacon product changes for Remo, and any bump of Remo's pin, happen only in a
separate pull request that the owner authorizes. None was opened. Remo's pin
stays `0.5.0`.

## Non-goals (held)

- Remo's provider matrix is not installed in Deacon CI.
- [#793](https://github.com/get2knowio/deacon/issues/793) (detect Docker Sandbox
  nesting) stays open. This batch does not take sandbox or microVM lifecycle
  ownership. Detection and docs remain Remo's or a later Deacon change, not
  this qualification.
- No Remo announcement, and no dependency from a Deacon release announcement
  on one.
