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
- `depends_on` (optional): List of feature dependencies

## Usage

The lockfile is read by `deacon` when building containers so feature versions stay pinned.

`deacon upgrade` regenerates it from the registry (`--dry-run` prints JSON instead of writing). `deacon outdated` reports drift. Both need a registry. The canary in `exec.sh` does not call them: it checks the committed lockfile shape and that `read-configuration` accepts the config.

```bash
deacon read-configuration --workspace-folder . --config devcontainer.json
deacon upgrade --dry-run --workspace-folder . --config devcontainer.json
```

## Path Derivation

Lockfiles follow these naming rules:
- If the config file starts with `.` (e.g., `.devcontainer.json`) → `.devcontainer-lock.json`
- Otherwise (e.g., `devcontainer.json`) → `devcontainer-lock.json`
- Location: Same directory as the config file
