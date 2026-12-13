# Quickstart: Running Qualification Scenarios

## Prerequisites

- Docker Engine **or** rootless Podman with API socket (for Compose).
- Packaged binary from GitHub Releases (`v0.5.0`+). A cargo-built binary is non-qualifying: record `cargo`, not `pass`.
- Network for image pulls (or pre-pulled alpine/debian fixtures).

## Record a cell

```bash
# Example: digest + versions
BIN=${BIN:-$(command -v deacon)}
sha256sum "$BIN"
docker version  # or: podman version
uname -srm

# Minimal image config
WORKDIR=$(mktemp -d)
mkdir -p "$WORKDIR/.devcontainer"
printf '%s\n' '{
  "name": "q",
  "image": "alpine:3.18",
  "workspaceFolder": "/workspace",
  "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind"
}' > "$WORKDIR/.devcontainer/devcontainer.json"
"$BIN" up --workspace-folder "$WORKDIR" --trust-workspace --remove-existing-container
"$BIN" exec --workspace-folder "$WORKDIR" -- true
# Plain `down` only stops. `--remove` deletes the container this run created.
"$BIN" down --workspace-folder "$WORKDIR" --remove
# Paste outcomes into docs/readiness/PLATFORM_MATRIX.md
# A missing runtime is NOT-RUN, not pass.
```

## Helper script (when present)

```bash
./scripts/qualify/run-shapes.sh --runtime docker --bin /path/to/deacon
./scripts/qualify/run-shapes.sh --runtime podman --bin /path/to/deacon
```

Scripts MUST clean containers/networks they create and print JSON or markdown-ready metadata (digest, versions, results).

## Remo note

See `docs/readiness/REMO_DOWNSTREAM.md`. Do not run Remo announce/publish steps from this batch.
