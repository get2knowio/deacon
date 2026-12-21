# OCI registry credentials

This page covers how Deacon authenticates to OCI registries when it pulls Features, and for everything else that goes through `crates/core/src/oci/`: `upgrade`, `outdated`, `templates pull` and `templates apply` with a registry reference. It describes what the code does today. Where the reference CLI (`@devcontainers/cli`) does something different, [Differences](#differences-from-devcontainerscli) says so.

**Not covered here:** the container's own image. `image`, a Dockerfile `FROM`, and Compose service images are pulled by Docker or Podman, using their own login (`docker login`, `podman login`). None of the settings below apply to those pulls.

## Where credentials come from

Deacon builds its registry client once per command. The `DEACON_REGISTRY_*` default is read then. Every other source is resolved **only when a registry asks for credentials**: the first time that registry answers a request with an authentication challenge (see [What happens on a request](#what-happens-on-a-request)), and then once per registry. So a credential helper runs at most once per registry per command, and never for a registry that serves the pull anonymously. Resolving one registry's credentials never waits on another's: a slow helper for one registry holds up only that registry. For one registry, the first source that yields a credential wins:

1. **`DEVCONTAINERS_OCI_AUTH`**: the entry for this registry.
2. **Docker `config.json`** (`$DOCKER_CONFIG/config.json`, else `~/.docker/config.json`):
   1. the `credHelpers[<registry>]` helper, else the `credsStore` helper;
   2. then the `auths[<registry>]` entry (`identitytoken`, else `auth`, else `username` + `password`).
3. **`DEACON_REGISTRY_TOKEN`**, else **`DEACON_REGISTRY_USER` + `DEACON_REGISTRY_PASS`**: a default for every registry.
4. **The platform default credential helper**, only when the `config.json` is absent or defines none of `credHelpers`, `credsStore` and `auths`.
5. **`GITHUB_TOKEN`**, for `ghcr.io` only, unless `GITHUB_HOST` is set to something other than `github.com`.
6. Nothing: the challenge is answered anonymously where the registry allows it (an anonymous token), which is how public registries work.

Sources 1, 2, 4 and 5 are the reference CLI's, in the reference's order. Source 3 is Deacon's own and keeps the position it has always had: a per-registry entry you configured wins over it, and it wins over the two implicit fallbacks.

Every source is best-effort. A malformed `config.json`, a missing home directory, or a credential helper that is missing, fails, times out or prints something other than JSON is logged and the search moves on to the next source. None of them fails the command.

### The registry key

Every per-registry lookup uses the registry exactly as the Feature reference names it, lowercased: the host, plus `:port` when the reference has one. No scheme, no path. Forms that work: `ghcr.io`, `registry.example.com`, `localhost:5000`. Forms that do not match: `https://ghcr.io`, `ghcr.io:443` for a reference that says `ghcr.io`, and Docker's legacy `https://index.docker.io/v1/` key. A key that does not match is not an error; the lookup just moves on. The reference CLI uses the same key.

### `DEVCONTAINERS_OCI_AUTH`

`registry|user|token` entries separated by commas, for example `ghcr.io|octocat|ghp_xxx,registry.example.com|ci|s3cret`. The first entry whose registry field equals the registry is used, as `Basic user:token`. Everything after the second `|` is the token. An entry with fewer than three fields is logged and ignored.

Unlike `DEACON_REGISTRY_*`, this is scoped: each registry gets only its own entry.

### Docker `config.json`

The file is `$DOCKER_CONFIG/config.json` when `DOCKER_CONFIG` is set, else `$HOME/.docker/config.json` (`USERPROFILE` when `HOME` is unset). It may contain comments, as the reference accepts. If it does not exist, nothing is loaded. If it cannot be read or parsed, Deacon logs `Failed to read docker config.json at '<path>': …` and continues without it, which also skips the platform default helper (the reference does the same). If neither `DOCKER_CONFIG` nor a home directory is set, Deacon logs that and continues.

**Credential helpers.** For `credHelpers[<registry>]`, else `credsStore`, Deacon runs `docker-credential-<name> get`, found on `PATH`, with the registry on stdin, and gives it 30 seconds. Its JSON answer is used as `Username`/`Secret`; a `Username` of `<token>` means `Secret` is an identity token (below). A helper that is not on `PATH`, exits non-zero (helpers do that when they hold nothing for the registry), times out or prints something that is not JSON yields nothing, and the `auths` entry is tried next.

**`auths` entries.** Per entry, in order:

- `identitytoken`: an identity (refresh) token. It is never sent to the registry; it is exchanged at the registry's token service (see [What happens on a request](#what-happens-on-a-request)).
- `auth`: base64 of `user:password`. An `auth` that is not valid base64, not UTF-8, or has no `:` is logged and skipped.
- `username` and `password`, when both are present. (Deacon reads this pair; the reference does not.)

An entry with none of these, such as the empty `{}` entries `docker login` writes next to a `credsStore`, yields nothing and the search moves on.

**Platform default helper.** When the file is absent, or defines no `credHelpers`, `credsStore` or `auths`, Deacon tries the helper the reference falls back to: `pass` on Linux when a `pass` executable is on `PATH`, else `secret`; `wincred` on Windows; `osxkeychain` on macOS. On a machine without that helper this costs one `PATH` lookup.

### Environment variables

| Variable | Effect |
|---|---|
| `DEACON_REGISTRY_TOKEN` | Bearer token for the registry itself, presented as `Authorization: Bearer <token>` when a registry challenges. Wins over the user/password pair when both are set. |
| `DEACON_REGISTRY_USER` + `DEACON_REGISTRY_PASS` | Basic authentication. Both must be set; one alone is ignored. |
| `DEVCONTAINERS_OCI_AUTH` | Per-registry credentials (above). |
| `DOCKER_CONFIG` | Directory holding the `config.json` to read. |
| `GITHUB_TOKEN` | Used as `Basic USERNAME:<token>` for `ghcr.io` when nothing earlier in the order matched. |
| `GITHUB_HOST` | When set to anything other than `github.com`, `GITHUB_TOKEN` is not used (a GitHub Enterprise token is not valid on `ghcr.io`). |

`DEACON_REGISTRY_*` are a **default for every registry Deacon contacts** that has no per-registry source. A job that pulls Features from `ghcr.io` and a Template from another registry offers the same credential to both, whenever either challenges. Prefer `DEVCONTAINERS_OCI_AUTH` or `config.json` when more than one registry is involved.

They are all environment-only: no CLI flag backs them. `deacon doctor` reports each secret-bearing one (`DEACON_REGISTRY_TOKEN`, `DEACON_REGISTRY_USER`, `DEACON_REGISTRY_PASS`, `DEVCONTAINERS_OCI_AUTH`, `GITHUB_TOKEN`) as `<set>` when it is set, never its value, in both `doctor --json` and `--bundle`. `DOCKER_CONFIG` and `GITHUB_HOST` are reported with their values.

## What happens on a request

This is the reference CLI's flow (`requestEnsureAuthenticated` and `fetchRegistryBearerToken` at 0.92.0), for `GET` and `HEAD` alike.

1. **The first request to a registry is anonymous.** It carries no `Authorization` header, whatever credentials are configured. A registry that answers it (any public registry that does not challenge) never sees a credential, and no credential source is consulted for it.
2. **A challenge triggers resolution.** Only when the registry answers `401` (or `403` with a `WWW-Authenticate` header) does Deacon resolve that registry's credentials from the sources above, then answer the challenge once:
   - **`Bearer realm=...,service=...,scope=...`**: Deacon asks the realm for a token and retries with `Authorization: Bearer <token>`. The registry's username/password go **only to the token service**, as `Authorization: Basic ...` on the token request, which is how ghcr.io, Docker Hub and most registries grant access to a private repository. If the token service answers `401` or `403` to them, Deacon logs a warning that they may be expired and asks once more anonymously, so a stale credential (an expired `GITHUB_TOKEN`, say) does not break a pull the anonymous token allows.
     - The realm can be on another host (Docker Hub's is `auth.docker.io`). Like the reference without its auth hardening, Deacon sends the credentials there. `ociAuthDiagnostics` (below) records when hardening would have refused that realm.
     - An identity token (`identitytoken`, or a helper's `<token>` answer) is sent to the realm as an OAuth2 refresh-token grant: a `POST` with the form fields `client_id=devcontainer`, `grant_type=refresh_token`, `service`, `scope` and `refresh_token`. That request never follows a redirect, so the token cannot be re-posted to another server; a redirect, a `401` or a `403` falls back to one anonymous token request, as with rejected username/password credentials.
   - **`Basic`**: Deacon retries once with the registry's username/password as `Authorization: Basic ...`. With no username/password for the registry there is nothing to answer with, and the request fails, as in the reference.
   - A `DEACON_REGISTRY_TOKEN` (Deacon's own; the reference has no equivalent) is a token *for the registry*: on a challenge it is presented as `Authorization: Bearer <token>`. It is never sent to a token service; if the registry refuses it on a `Bearer` challenge, Deacon falls back to an anonymous token request.
3. If the challenge cannot be answered (an unsupported scheme, a failed token request) or the retry is not successful, the command fails.

All credential values, from every source (including the raw base64 `auth` string, identity tokens and what a credential helper returns), are registered for redaction, so they do not appear in logs or error text.

### What you see on a failure

The error names the stage, the URL and nothing secret:

```text
Authentication error: Failed to authenticate for manifest: Authentication failed for URL: https://ghcr.io/v2/<owner>/<repo>/manifests/<tag>
```

`Failed to authenticate for layer` and `... for tags list` are the same failure at other stages. A `403` or `404` is not reported as authentication: it appears as `Failed to download manifest: HTTP 403 for URL: ...`. A private repository with no usable credentials looks like the first form, so check the registry key spelling (above) before suspecting the token. `--log-level debug` names the source each registry's credentials came from, or says that none was found.

`read-configuration` also emits an `ociAuthDiagnostics` object. It is an observation of what the reference CLI's auth hardening *would* have refused (a token realm on another host, or a redirect), recorded whether or not anything is enforced. It does not change what Deacon sends.

## CI recipe

GitHub Actions, pulling Features from `ghcr.io`. Exporting the job token as `GITHUB_TOKEN` is enough, as with the reference CLI:

```yaml
- name: up
  env:
    GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
  run: deacon up --workspace-folder . --trust-workspace
```

`GITHUB_TOKEN` is only ever sent to `ghcr.io`. For other registries, scope each credential to its registry with `DEVCONTAINERS_OCI_AUTH`:

```yaml
- name: up
  env:
    DEVCONTAINERS_OCI_AUTH: ghcr.io|${{ github.actor }}|${{ secrets.GITHUB_TOKEN }},registry.example.com|ci|${{ secrets.REGISTRY_PASSWORD }}
  run: deacon up --workspace-folder . --trust-workspace
```

`DEACON_REGISTRY_USER` / `DEACON_REGISTRY_PASS` still work, but remember they go to every registry that step contacts.

## Differences from `@devcontainers/cli`

Confirmed by reading the reference's compiled source at the pinned version (`parity/oracle.json`, 0.92.0: `dist/spec-node/devContainersSpecCLI.js`, the credential lookup behind its OCI requests, its docker-config reader, its credential-helper runner and `fetchRegistryBearerToken`). Deacon reads the same sources in the same order. What differs:

- **`DEACON_REGISTRY_*`** are Deacon's own; the reference does not read them. They sit between the configured sources and the implicit fallbacks (step 3 above).
- **An accepted credential is not remembered between requests.** The reference caches the `Authorization` header that satisfied a registry and puts it on that registry's next first request; Deacon starts every request anonymously and answers the challenge again (the credentials themselves are resolved once). The outcome is the same; Deacon makes one more round trip per request.
- **The identity-token `POST` does not follow redirects** in Deacon; a redirect is treated like a refusal (anonymous fallback). The reference follows it.
- **An empty `auths` entry does not end the search.** The reference stops at an `auths[<registry>]` entry with no `auth` or `identitytoken` and goes anonymous, skipping `GITHUB_TOKEN`. `docker login` with a credential store writes exactly such entries, so a missing helper would mask the fallbacks; Deacon moves on.
- **`auths` `username` + `password`** are read by Deacon, not by the reference.
- **A `DEVCONTAINERS_OCI_AUTH` token containing `|`** is kept whole by Deacon; the reference keeps only the text up to the next `|`. An entry with fewer than three fields is ignored by Deacon; the reference would send `undefined` for the missing fields.
- **Credential helpers time out** after 30 seconds in Deacon; the reference waits indefinitely.
- **Auth hardening** (`--oci-auth-hardening` in the reference) is not implemented; `ociAuthDiagnostics` records what it would have refused.
