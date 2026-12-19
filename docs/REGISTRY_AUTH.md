# OCI registry credentials

This page covers how Deacon authenticates to OCI registries when it pulls Features, and for everything else that goes through `crates/core/src/oci/`: `upgrade`, `outdated`, `templates pull` and `templates apply` with a registry reference. It describes what the code does today. Where the reference CLI (`@devcontainers/cli`) does something different, [Differences](#differences-from-devcontainerscli) says so.

**Not covered here:** the container's own image. `image`, a Dockerfile `FROM`, and Compose service images are pulled by Docker or Podman, using their own login (`docker login`, `podman login`). None of the settings below apply to those pulls.

## Where credentials come from

Deacon builds its registry client once per command and loads credentials in this order:

1. Environment variables (a default for every registry).
2. `~/.docker/config.json` `auths` entries (per registry).

Per-registry entries from `config.json` win over the environment default for that registry. A registry with neither gets no `Authorization` header, which is how public registries work.

### Environment variables

| Variable | Effect |
|---|---|
| `DEACON_REGISTRY_TOKEN` | Bearer token, sent as `Authorization: Bearer <token>`. Wins over the user/password pair when both are set. |
| `DEACON_REGISTRY_USER` + `DEACON_REGISTRY_PASS` | Basic authentication. Both must be set; one alone is ignored. |

These are a **default for every registry Deacon contacts**, not for one. A job that pulls Features from `ghcr.io` and a Template from another registry sends the same credential to both unless the second registry has its own `config.json` entry. Prefer `config.json` when more than one registry is involved.

They are environment-only: no CLI flag backs them.

### Docker `config.json`

Deacon reads `$HOME/.docker/config.json` (`USERPROFILE` when `HOME` is unset). Only the `auths` map is used. Per entry:

- `auth`: base64 of `user:password`. Used when present. An entry whose `auth` is not valid base64, not UTF-8, or has no `:` is skipped without a message.
- otherwise `username` and `password`, when both are present.

`identitytoken` and any other field are ignored.

**The registry key must equal the registry host in the Feature reference.** Deacon looks up the exact host of the request URL (`https://<registry>/v2/...`): no scheme, no port, no path. Forms that work: `ghcr.io`, `registry.example.com`. Forms that do not match: `https://ghcr.io`, `ghcr.io:443`, and Docker's legacy `https://index.docker.io/v1/` key. A key that does not match is not an error; the lookup just falls through to the environment default, or to no credentials.

If `config.json` does not exist, nothing is loaded and nothing fails.

### What is not read

Each of these was checked in the source and is **not implemented**:

- `credsStore` and `credHelpers`. On Docker Desktop, or anywhere a credential helper is configured, `docker login` stores the secret in the helper and writes no `auth` field, so Deacon finds nothing for that registry. Use one of the environment variables, or write an `auths` entry yourself.
- `DOCKER_CONFIG`. Deacon always reads `$HOME/.docker/config.json`. (`deacon doctor` reports `DOCKER_CONFIG` if set, but only as a diagnostic.)
- `DEVCONTAINERS_OCI_AUTH`.
- Any `GITHUB_TOKEN` fallback for `ghcr.io`.

### A malformed `config.json` fails the command

A `config.json` that is not valid JSON, or a missing `HOME` and `USERPROFILE`, is **not** skipped. The registry client cannot be created, and the command fails before contacting anything:

```text
Error: Failed to create OCI client: Feature error: Authentication error: Failed to create HTTP client: key must be a string at line 1 column 3
```

Fix or remove the file, or point `HOME` at a directory without one.

## What happens on a request

1. If credentials resolve for the registry host, the first request carries them (`Basic` or `Bearer`).
2. On `401` with a `WWW-Authenticate: Bearer realm=...,service=...,scope=...` challenge, Deacon asks the realm for a token and retries once with `Authorization: Bearer <token>`. The token request carries the registry's username/password credentials as `Authorization: Basic ...`, which is how ghcr.io, Docker Hub and most registries grant access to a private repository. If the token service answers `401` or `403` to them, Deacon logs a warning that they may be expired and asks once more anonymously, so stale credentials do not break a public pull. This is the reference CLI's flow.
   - The realm can be on another host (Docker Hub's is `auth.docker.io`). Like the reference without its auth hardening, Deacon sends the credentials there. `ociAuthDiagnostics` (below) records when hardening would have refused that realm.
   - A `DEACON_REGISTRY_TOKEN` is a token *for the registry* and is never sent to the token service: with one, or with no credentials, the token request is anonymous.
3. If there is no Bearer challenge, the token request fails, or the retry is not successful, the command fails.

All credential values, including the raw base64 `auth` string, are registered for redaction, so they do not appear in logs or error text.

### What you see on a failure

The error names the stage, the URL and nothing secret:

```text
Authentication error: Failed to authenticate for manifest: Authentication failed for URL: https://ghcr.io/v2/<owner>/<repo>/manifests/<tag>
```

`Failed to authenticate for layer` and `... for tags list` are the same failure at other stages. A `403` or `404` is not reported as authentication: it appears as `Failed to download manifest: HTTP 403 for URL: ...`. A private repository with no usable credentials looks like the first form, so check the registry key spelling (above) before suspecting the token.

`read-configuration` also emits an `ociAuthDiagnostics` object. It is an observation of what the reference CLI's auth hardening *would* have refused (a token realm on another host, or a redirect), recorded whether or not anything is enforced. It does not change what Deacon sends.

## CI recipe

GitHub Actions, pulling Features from `ghcr.io`:

```yaml
- name: up
  env:
    DEACON_REGISTRY_USER: ${{ github.actor }}
    DEACON_REGISTRY_PASS: ${{ secrets.GITHUB_TOKEN }}
  run: deacon up --workspace-folder . --trust-workspace
```

Remember the credential goes to every registry that step contacts. To scope it to one registry, write a `config.json` instead:

```yaml
- name: registry credentials
  run: |
    mkdir -p "$HOME/.docker"
    auth="$(printf '%s:%s' "$GITHUB_ACTOR" "$GITHUB_TOKEN" | base64 -w0)"
    printf '{"auths":{"ghcr.io":{"auth":"%s"}}}' "$auth" > "$HOME/.docker/config.json"
  env:
    GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
```

(`base64 -w0` is GNU; on macOS runners use `base64 | tr -d '\n'`.) That overwrites an existing `config.json`; merge instead if the runner already has one.

## Differences from `@devcontainers/cli`

Confirmed by reading the reference's compiled source at the pinned version (`parity/oracle.json`). The reference resolves registry credentials, in order:

1. `DEVCONTAINERS_OCI_AUTH` (`registry|user|pass`, comma-separated for several registries).
2. The Docker config at `$DOCKER_CONFIG/config.json` (else `~/.docker/config.json`): a per-registry `credHelpers` entry, then `credsStore`, then `auths[registry]` (including `identitytoken`). If the file configures none of these, it also tries a platform default helper (`pass` or `secret` on Linux, `wincred`, `osxkeychain`).
3. `GITHUB_TOKEN` for `ghcr.io` (when `GITHUB_HOST` is unset or `github.com`).

Deacon has none of (1), none of the helper lookups in (2), the `DOCKER_CONFIG` location, `identitytoken`, or (3). It adds `DEACON_REGISTRY_TOKEN`, `DEACON_REGISTRY_USER` and `DEACON_REGISTRY_PASS`, which the reference does not read. A `config.json` that cannot be read is logged and ignored by the reference; in Deacon it fails the command.

Practical consequence for a migration: a setup that works with the reference because of a credential helper, `DEVCONTAINERS_OCI_AUTH` or the Actions `GITHUB_TOKEN` fallback needs one of the Deacon environment variables or an explicit `auths` entry.
