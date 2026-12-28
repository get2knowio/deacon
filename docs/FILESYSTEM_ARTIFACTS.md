# Filesystem Artifacts

This document enumerates every file and directory `deacon` writes outside of the
container itself, so you know what to expect, what is safe to delete, and what to
add to your project's `.gitignore`.

**Design goal (issue #280): keep the project clean.** Like the reference
DevContainers CLI, `deacon` writes almost nothing into your project. Machine-level
state (OCI cache, lifecycle markers, build cache, entrypoint wrappers, trust store,
port registry) lives in the **host user-data folder** (`~/.deacon/` by default,
override with the global `--user-data-folder`). The **only** artifact written into
your project is the spec-mandated feature lockfile — which is meant to be committed.

## Host user-data folder (`~/.deacon/` by default)

Machine-level state, never inside your project. Everything here is keyed so it
survives `down && up` where that matters (a stable per-workspace hash) and is safe
to delete when you want to reclaim space.

| Path | Written by | Purpose | Cleanup |
| --- | --- | --- | --- |
| `~/.deacon/cache/` | any command that pulls OCI features/images | Content-addressed OCI blob/feature/manifest cache (shared across all workspaces). Override with `DEACON_CACHE_DIR`. | Persistent; safe to delete anytime. |
| `~/.deacon/state/<workspace_hash>/[prebuild/]<phase>.json` | `up`, `build`, `run-user-commands`, `set-up` | A record of which lifecycle phases (`onCreate`, `postCreate`, …) completed, keyed by a stable workspace hash. Nothing reads it to skip a hook (#944): what already ran is decided by the markers inside the container, as in the reference. | `deacon clean --lifecycle-markers`; safe to delete. |
| `~/.deacon/build-cache/<workspace_hash>/<config_hash>.json` | `build` | Build metadata cache keyed by config hash, under a per-workspace subdir. | Auto-invalidated when the cached image disappears; safe to delete. |
| `~/.deacon/entrypoints/<workspace_hash>/entrypoint-wrapper.sh` | `up` (only when multiple feature entrypoints must be chained) | Wrapper script bind-mounted into the container; the stable path lets it survive container restarts. | Safe to delete when the container is gone. |
| `~/.deacon/trusted_workspaces.json` (+ sibling `trusted_workspaces.lock`) | `--trust-workspace-persist`, `deacon trust revoke` | Workspace-trust allowlist for host-side hooks (`initializeCommand`). Inspect with `deacon trust list` / `check`. Writes hold an advisory lock on the sibling `.lock` file and publish via a temp file + `rename`. | Persistent. `deacon clean` never deletes it; use `deacon trust revoke`. |
| `~/.deacon/settings.json` (+ sibling `settings.lock`) | `deacon settings set` / `reset`; read by host-CA, browser, `--merge-config` and profile handling | Machine-owner settings: CA injection (`hostCa`), `browser`, `mergeConfig`, `defaultProfile`, plus the `profiles` map. `settings set`/`reset` edit the four top-level keys with validation, an advisory lock on the sibling `settings.lock`, and a temp file + `rename`; unknown keys in the file are preserved. The `profiles` map is edited by hand. Profile `mergeConfig` fragment paths (deep-overlaid onto the base config; the CLI `--merge-config` is the analogue, and `--override-config` instead *replaces* the base per #285) resolve relative to this file's folder (absolute paths accepted as-is). | Persistent. `deacon clean` never deletes it; use `deacon settings reset`. |
| `~/.deacon/forwarded_ports.json`, `~/.deacon/forward_daemon_<id>.{pid,log}` | `up --auto-forward`, `down` | Host-global port-forward registry + per-container daemon markers/logs. | Reaped on `down` / daemon exit. |

## Project workspace

Only **one** artifact lands in your project:

| Path | Written by | Purpose | Commit it? |
| --- | --- | --- | --- |
| `.devcontainer/devcontainer-lock.json` (or `.devcontainer-lock.json` for a root `.devcontainer.json`) | `up`, `build`, `upgrade` | Spec-mandated feature lockfile pinning resolved feature versions/digests. | **Yes** — like `package-lock.json`, commit it for reproducible builds. |

This matches the reference DevContainers CLI, which also writes the lockfile
in-project and keeps everything else out (see the comparison below).

## Parity with the reference CLI

Verified empirically against `@devcontainers/cli` v0.87.0 (`up`/`build` on clean
projects, diffing the tree before/after):

| Artifact | Reference CLI | deacon |
| --- | --- | --- |
| Feature lockfile | `.devcontainer/devcontainer-lock.json` (in project) | same |
| Lifecycle markers | inside the container (`~/.devcontainer/.<phase>CommandMarker`) | same (the only gate); deacon also writes a host-side record in `~/.deacon/state/…` that nothing gates on |
| Build cache | Docker layer cache + image labels (not in project) | host user-data folder (`~/.deacon/build-cache/…`) |
| Entrypoint chaining | composed inside the image/container | host user-data folder (`~/.deacon/entrypoints/…`) |
| OCI cache | host-global (not in project) | host user-data folder (`~/.deacon/cache/`) |

`deacon` decides which lifecycle hooks a container has already run from the same
in-container markers the reference uses, so a new container runs its create-time hooks
and dotfiles again and the same container does not (#944). It used to gate on the
host-side records instead, which survived `down && up` and so skipped the hooks on a
brand-new container; those records are still written, outside the project, but are no
longer read.

## Recommended `.gitignore` snippet

Because deacon no longer writes markers/build-cache/wrappers into your project,
you generally need **nothing** in `.gitignore` for deacon (and you should *keep*
`devcontainer-lock.json` tracked). If you used an older deacon version, or want a
belt-and-suspenders rule, add:

```gitignore
# Legacy deacon artifacts from versions < 0.2.0 (now under ~/.deacon/)
.deacon/
.deacon-temp-build/
.devcontainer-state/
.devcontainer/build-cache/
.devcontainer/.deacon/
```

A stray `.deacon/` in a repo from an old version is safe to delete; deacon warns
about it on the next run.
