# Compose Profiles Example

## Overview

This example demonstrates using Docker Compose profiles with the `up` subcommand to conditionally start services based on the development context.

## Configuration Features

- **Base Services**: Always started (app, cache)
- **Profiles**:
  - `dev`: Development tools (Mailpit for email testing)
  - `test`: Testing infrastructure (ephemeral test database)
  - `prod`: Production-like services (nginx with the committed minimal `nginx.conf`)
- **Project Name**: Set by the top-level `name: myapp` in `docker-compose.yml`
- **Dependencies**: App depends on cache service

## Usage

### Default (No Profiles)

Start only base services:

```bash
deacon up --workspace-folder .
```

Services started: `app`, `cache`

### Development Profile

Start with development tools:

```bash
COMPOSE_PROFILES=dev deacon up --workspace-folder .
```

Services started: `app`, `cache`, `mailpit`

### Multiple Profiles

Combine profiles for comprehensive environment:

```bash
COMPOSE_PROFILES=dev,test deacon up --workspace-folder .
```

Services started: `app`, `cache`, `mailpit`, `test-db`

### Testing Profile Only

```bash
COMPOSE_PROFILES=test deacon up --workspace-folder .
```

Services started: `app`, `cache`, `test-db`

### Production Simulation

```bash
COMPOSE_PROFILES=prod deacon up --workspace-folder .
```

Services started: `app`, `cache`, `nginx`

## Expected Output

```json
{
  "outcome": "success",
  "containerId": "<app-container-id>",
  "composeProjectName": "myapp",
  "remoteUser": "vscode",
  "remoteWorkspaceFolder": "/workspace"
}
```

## Project Name

`docker-compose.yml` declares `name: myapp` at the top level, so the project
name is the same on every invocation and `composeProjectName` is `myapp`.

## Testing Profile Activation

Check which services are running:

```bash
docker compose ps
```

Expected output shows only services for active profiles.

## Use Cases

### Development with Email Testing
```bash
COMPOSE_PROFILES=dev deacon up --workspace-folder .
# Mailpit web UI at http://localhost:8025, SMTP on localhost:1025
```

### Running Integration Tests
```bash
COMPOSE_PROFILES=test deacon up --workspace-folder .
# Test database available at postgresql://testuser:testpass@test-db:5432/testdb
```

### Production Simulation
```bash
COMPOSE_PROFILES=prod deacon up --workspace-folder .
# nginx answers on http://localhost:8080 with the fixed body from nginx.conf
```

## Cleanup

```bash
# Stop and remove every service, including profiled ones, plus the named volume
docker compose -p myapp --profile '*' down -v --remove-orphans
```

## Run

```bash
./exec.sh
```

Requires Docker, and host ports 8025, 1025 and 8080 free. For each scenario
above (default, `dev`, `dev,test`, `test`, `prod`) the script runs `deacon up`,
checks `composeProjectName` is `myapp` and that exactly the listed services are
running, and for `prod` checks nginx serves the committed `nginx.conf`. After
each scenario it runs the cleanup command above and asserts no container,
volume or network labelled `com.docker.compose.project=myapp` remains.

## Related Examples

- `compose-basic/` - Basic compose without profiles
- `basic-image/` - Single container setup
- `lifecycle-hooks/` - Lifecycle commands with compose
