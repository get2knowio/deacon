# Lockfile Demo Example

This example demonstrates the lockfile functionality for DevContainer feature version management.

## Files

- `devcontainer.json` - DevContainer configuration with features
- `devcontainer-lock.json` - Lockfile with resolved feature versions and integrity information

## Purpose

The lockfile ensures reproducible builds by pinning exact versions and digests of features used in the DevContainer configuration.

## Lockfile Structure

Each feature in the lockfile contains:
- `version`: Semantic version of the feature (e.g., "1.5.0")
- `resolved`: Full OCI reference with digest for integrity verification
- `integrity`: SHA256 digest for additional integrity checking
- `dependsOn` (optional): List of feature dependencies

`version`, `resolved` and `integrity` are required: deacon refuses to read a
lockfile whose entry lacks one (``missing field `integrity` ``).

## Usage

The lockfile is read by `deacon` when building containers so feature versions stay pinned.

`deacon upgrade` regenerates it from the registry (`--dry-run` prints JSON instead of writing). `deacon outdated` reports drift. Both need a registry.

```bash
deacon read-configuration --workspace-folder . --config devcontainer.json
deacon upgrade --dry-run --workspace-folder . --config devcontainer.json
```

The `resolved`/`integrity` digests in the committed lockfile are placeholders,
so a real `build` or `up` of this example refuses when it tries to fetch a
Feature at its pinned digest. That is the lockfile doing its job; the example
exists to show the file and how deacon checks it.

## What `exec.sh` Checks

No registry, no container runtime, no network. Every lockfile scenario runs
`deacon build --frozen-lockfile` against the committed `devcontainer-lock.json`
in a scratch copy (deleted on exit; the example itself is never modified). The
frozen-lockfile check runs before any registry or daemon work, and each
scenario is built to be refused there. `DEACON_CACHE_DIR` points into the same
scratch directory, so nothing is written to `~/.deacon/cache`.

1. **deacon reads every committed entry**: with `git:1` swapped for
   `python:1` in the config, the refusal reads `Lockfile does not match.` and
   names exactly `python:1` (missing from the lockfile) and `git:1` (not
   declared). `node:1` and `docker-in-docker:2` are matched from the file and
   not named.
2. **Required fields** (1b): removing `version`, `resolved` or `integrity`
   from one entry makes deacon refuse to read the lockfile
   (`Failed to read lockfile …: missing field`).
3. **Config**: `read-configuration` accepts `devcontainer.json`.

```bash
# Scenario 1 by hand: edit a copy of devcontainer.json, then
deacon build --workspace-folder . --config devcontainer.json --frozen-lockfile
```

## Path Derivation

Lockfiles follow these naming rules:
- If the config file starts with `.` (e.g., `.devcontainer.json`) → `.devcontainer-lock.json`
- Otherwise (e.g., `devcontainer.json`) → `devcontainer-lock.json`
- Location: Same directory as the config file
