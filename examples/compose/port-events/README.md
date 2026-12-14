# Port Events with Docker Compose Example

## What This Demonstrates

This example shows how to use port events with Docker Compose services:

- **Port forwarding with compose**: Exposing ports from compose services
- **Port events**: Machine-readable PORT_EVENT output for tooling integration
- **Port attributes**: Configuring labels and auto-forward behavior for ports
- **Service ports**: Ports defined in docker-compose.yml and referenced in devcontainer.json

## Why This Matters

This configuration pattern is useful for:
- **IDE integration**: Editors and IDEs can parse PORT_EVENT messages to provide port forwarding UI
- **Automated workflows**: CI/CD or testing tools can discover and connect to service ports
- **Port management**: Declarative configuration of port labels, protocols, and auto-forward behavior
- **Multi-service coordination**: Managing ports across multiple compose services

## DevContainer Specification References

This example aligns with:
- **[Port Forwarding](https://containers.dev/implementors/json_reference/#port-attributes)**: forwardPorts, portsAttributes properties
- **[Docker Compose](https://containers.dev/implementors/json_reference/#compose-specific)**: dockerComposeFile, service properties
- **Port Events**: Machine-readable output for tooling (deacon-specific via --ports-events flag)

## Usage

`shutdownAction` is `stopCompose`, so a plain `down` only stops containers; `--remove` deletes them. Inside this repository, pass `--mount-workspace-git-root false`. The config lives at `.devcontainer/devcontainer.json`, a discovery location, so no `--config` is needed. Host port 8080 must be free.

```sh
cd examples/compose/port-events
deacon up --workspace-folder . --mount-workspace-git-root false --ports-events
deacon down --workspace-folder . --remove --volumes
```

`--ports-events` prints one `PORT_EVENT:` line per forwarded port on stdout, before the JSON result, and `up` returns. `exec.sh` asserts that line. Its shape:

```
PORT_EVENT: {"port":8080,"protocol":null,"label":"Web Server","onAutoForward":"notify","autoForwarded":true,"localPort":8080,"hostIp":"0.0.0.0",...}
```

Resolved port fields, without a daemon:

```sh
deacon read-configuration --workspace-folder .
```

## Port Event Format

Port events are emitted as JSON with these fields (unset ones are `null`):
```json
{"port":8080,"protocol":null,"label":"Web Server","onAutoForward":"notify","autoForwarded":true,"localPort":8080,"hostIp":"0.0.0.0","description":null,"openPreview":null,"requireLocalPort":null,"elevateIfNeeded":null}
```

## Files

- **.devcontainer/docker-compose.yml**: Defines a web service with port 8080 exposed
- **.devcontainer/devcontainer.json**: DevContainer configuration with forwardPorts and portsAttributes
- **README.md**: This file

## Notes

- The `web` service uses Alpine Linux with `nc` (netcat) to simulate a simple HTTP server
- Port 8080 is both exposed in docker-compose.yml and configured in forwardPorts
- Port events are only emitted when using the `--ports-events` flag with `deacon up` (it returns; it does not stream)
- The example uses minimal images (alpine) that should be available offline after first pull
- Port attributes like "label" and "onAutoForward" provide metadata for IDE/tooling integration
