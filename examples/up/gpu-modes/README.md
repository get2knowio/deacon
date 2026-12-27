# GPU Modes Up Example

## Overview

This example shows how `up` decides whether a container gets a GPU. Two inputs decide it:

- the configuration's `hostRequirements.gpu`, which says whether the dev container wants a GPU;
- the `--gpu-availability` flag (alias `--gpu-mode`), which says whether the host has one, or how to find out.

As in the reference CLI, a configuration that does not ask for a GPU gets none, and `up` does not
probe the host for one, whatever `--gpu-availability` says. This example's configuration does not set
`hostRequirements.gpu`.

## How `hostRequirements.gpu` is read

| Value | Meaning |
|---|---|
| absent or `false` | No GPU wanted. Nothing is probed and no GPU is requested, under every `--gpu-availability` value. |
| `true` or an object (`{ "cores": 2 }`) | A GPU is required. If none is available, `up` warns and continues without one. |
| `"optional"` | A GPU is used when available. No warning when it is not. |
| anything else (`"maybe"`, `1`, `[]`) | Not defined by the spec. Treated as the reference CLI treats it: required if truthy, not wanted if `0` or `""`. `up` prints one warning naming the value; with `--strict` (or `DEACON_STRICT=1`) it fails instead. |

`hostRequirements` are advisory, so a missing GPU never fails `up`.

## GPU Mode Options

- **detect** (default): when the configuration asks for a GPU, probe the host
  (`docker info -f {{.Runtimes.nvidia}}`) and request the GPU (`--gpus all`) if one is found. When the
  configuration does not ask, do nothing.
- **all**: when the configuration asks for a GPU, request it (`--gpus all`) without probing: a GPU
  is known to be there. When the configuration does not ask, do nothing, as in the reference CLI.
- **none**: never probe and never request GPU resources.

Only a container being **created** is affected. `up` reattaching to an existing container probes
nothing and keeps what the container was created with.

## Configuration Features

- **Image**: Uses a pinned Alpine Linux base image (`alpine:3.18`)
- **Remote User**: Configured to run as root
- **Workspace**: Mounts workspace at `/workspace`
- **Lifecycle Hook**: Simple `postCreateCommand` for verification
- **No `hostRequirements.gpu`**: so every mode creates the container without a GPU

## Usage Scenarios

### 1. Explicit CPU-Only Runs (Mode: none)

```bash
deacon up --workspace-folder . --gpu-mode none
```

This command will:
1. Skip the GPU probe
2. Request no GPU resources
3. Produce no GPU-related warnings

### 2. Default Detection (Mode: detect)

```bash
deacon up --workspace-folder . --gpu-mode detect
```

Or omit the flag (`detect` is the default):

```bash
deacon up --workspace-folder .
```

With this example's configuration, which does not ask for a GPU, this command will:
1. Skip the GPU probe
2. Create the container without a GPU, on any host
3. Print nothing about GPUs

To have `detect` request a GPU, ask for one in the configuration:

```json
"hostRequirements": { "gpu": "optional" }
```

`up` then probes the host when it creates the container. With `"gpu": true` and no GPU available,
it prints this warning on stderr and continues:

```
No GPU support found yet a GPU was required - consider marking it as "optional"
```

### 3. Always Request a GPU (Mode: all)

```bash
deacon up --workspace-folder . --gpu-mode all
```

With this example's configuration, which does not ask for a GPU, this command will:
1. Skip the GPU probe
2. Create the container without a GPU, on any host

With `"hostRequirements": {"gpu": true}` (or `"optional"`), `all` skips the probe and passes
`--gpus all` to `docker create`; on a host that cannot provide a GPU the container then fails to
start with a Docker error.

**When to use**: a GPU host where the probe cannot see the GPU (for example a runtime other than
`nvidia-container-runtime`), for a configuration that asks for one.

## Expected Output Structure

All GPU modes return the same JSON structure on success:

```json
{
  "outcome": "success",
  "containerId": "<container-id>",
  "remoteUser": "root",
  "remoteWorkspaceFolder": "/workspace"
}
```

GPU mode selection affects container runtime configuration but does not change the JSON output format.

## Testing

### Test GPU Mode: none

```bash
deacon up --workspace-folder . --gpu-mode none --remove-existing-container
```

### Test GPU Mode: detect

```bash
# On any host: succeeds without a GPU, and says nothing about GPUs
deacon up --workspace-folder . --gpu-mode detect --remove-existing-container 2>&1 >/dev/null | grep -Ei "gpu support|gpu was required" || echo "No GPU messages (expected)"
```

### Test GPU Mode: all

```bash
# On any host: succeeds without a GPU, because this configuration does not ask for one
deacon up --workspace-folder . --gpu-mode all --remove-existing-container
docker inspect -f '{{json .HostConfig.DeviceRequests}}' <container-id>  # null: no GPU requested
```

With a configuration that asks for a GPU, verify GPU access in the container:
```bash
docker exec <container-id> nvidia-smi  # Shows GPU info when a GPU was attached
```

## Docker Compose

On a Compose configuration the same rule applies to the primary service. A GPU is requested
through the override deacon gives `docker compose up` (the reference CLI's form):

```yaml
services:
  app:
    deploy:
      resources:
        reservations:
          devices:
            - capabilities: [gpu]
```

## Output Streams

Per Deacon's output contract:

- **stdout**: JSON result only (parseable)
- **stderr**: Logs, warnings, diagnostics (including the missing-GPU warning)

Example safe parsing:
```bash
RESULT=$(deacon up --workspace-folder . --gpu-mode detect 2>/dev/null)
echo "$RESULT" | jq '.containerId'
```

## Cleanup

```bash
# Get container ID from output
CONTAINER_ID=$(deacon up --workspace-folder . --gpu-mode none | jq -r '.containerId')

# Remove container
docker rm -f "$CONTAINER_ID"
```

## Edge Cases

- **GPU mode "all" on non-GPU host**: fine for a configuration that does not ask; one that asks fails to start with a Docker error
- **`hostRequirements.gpu: true` on a non-GPU host**: warning on stderr, `up` continues without a GPU
- **Reattaching**: `up` on an existing container probes nothing; the container keeps what it was created with
- **Podman**: no GPU is detected (`detect` finds none; GPU passthrough is not wired for Podman)

## Related Examples

- `basic-image/` - Simple image-based container (similar base configuration)
- `compose-basic/` - Multi-service setup
- `../doctor/gpu-host-requirements/` - The `hostRequirements.gpu` shapes

## Specification Reference

- Feature Spec: `specs/001-gpu-modes/spec.md`
- Up Subcommand Spec: the containers.dev spec
