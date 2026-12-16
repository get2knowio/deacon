# CLI Port Forwarding Example

This example demonstrates using the `--forward-port` CLI flag to forward ports from a container to the host.

## Overview

The devcontainer configuration (`.devcontainer/devcontainer.json`, a discovery location, so no `--config` is needed) defines port attributes for port 80 (nginx), but does not put it in `forwardPorts`. `overrideCommand` is `false` so the image's own nginx actually runs. Inside this repository, add `--mount-workspace-git-root false`.

`--forward-port` adds to the effective `forwardPorts`. Those entries are forwarding **hints**: `up` does not publish them with `docker run -p` (only `appPort` is published). To reach the port from the host, add `--auto-forward`, which starts a detached user-space forwarder that picks a free loopback port and is torn down by `down`. `exec.sh` asserts both: the merged `forwardPorts`, and an HTTP 200 from the forwarded port. It binds no fixed host port: the `HOST:CONTAINER` scenario asks for a port it found free just before `up`, so nothing can collide with it.

## Usage

### Forward a single port

```bash
deacon up --workspace-folder . --mount-workspace-git-root false --forward-port 8080 --include-configuration
```

### Forward multiple ports

```bash
deacon up --workspace-folder . --mount-workspace-git-root false --forward-port 8080 --forward-port 3000 --include-configuration
```

### Host:container form

```bash
deacon up --workspace-folder . --mount-workspace-git-root false --forward-port 8080:80 --include-configuration
```

The result's `configuration.forwardPorts` shows `["8080:80"]`. If the config also has `forwardPorts`, CLI ports are appended.

### Reach the port from the host

```bash
deacon up --workspace-folder . --mount-workspace-git-root false --auto-forward --forward-port 80
# the forwarder logs "Forwarding container 80 -> http://127.0.0.1:<port>" under the user data folder
deacon down --workspace-folder . --remove
```

Without a host port, the forwarder prefers the container port's own number; port 80 is privileged, so it picks the first free port from 1024 up. To choose the host port, use the `HOST:CONTAINER` form:

```bash
deacon up --workspace-folder . --mount-workspace-git-root false --auto-forward --forward-port 8080:80
# "Forwarding container 80 -> http://127.0.0.1:8080"
```

An unprivileged, free `HOST` port is used as given. If it is in use, the forwarder takes the next free port above it; if it is privileged (below 1024), it takes the first free port from 1024. Either way it logs a warning and the line says `remapped` and names the requested port.

### Port events

`--ports-events` prints `PORT_EVENT:` lines for ports Docker has mapped or the configuration declares. A single container created without `-p` has no mapped ports, so this example emits none; see [../../compose/port-events](../../compose/port-events/), which asserts one. The forwarder writes its own `PORT_EVENT:` line to its log.

## Port Event Format

Port events are a `PORT_EVENT:` prefix followed by JSON:

```json
{"port":80,"protocol":null,"label":"Nginx Web Server","onAutoForward":"notify","autoForwarded":true,"localPort":1024,"hostIp":"127.0.0.1","description":null}
```

## Benefits of CLI Port Forwarding

1. **Dynamic Configuration**: Forward ports without modifying devcontainer.json
2. **Environment-Specific**: Different port mappings for different environments
3. **Temporary Testing**: Test port configurations without committing changes

## See Also

- [Port Configuration Documentation](https://containers.dev/implementors/spec/)
- [Compose Port Events Example](../../compose/port-events/)
