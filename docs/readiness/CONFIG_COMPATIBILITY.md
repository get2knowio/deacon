# Real-configuration compatibility (gate G09)

**Gate G09:** representative existing configurations work without modification, and the intentional differences are documented.

This file is the evidence for G09. It records what was measured on 2026-12-15, in one environment, against one deacon commit. It is not a support claim.

**Verdict.** G09 cannot be closed from this environment.

- 20 configurations were selected.
- `read-configuration` produced identical output on all 20.
- Only 7 got as far as a running container on both CLIs.
- 12 could not be compared end to end because the environment broke both CLIs the same way. Seven of those 12 need Features or images from `ghcr.io`, whose blob host is refused here.
- Of the 7 that ran, deacon matched the reference's user-visible behavior on 3 without help. The other 4 matched only once the image was already in the local store (defect D1 below).

**Five new defects** were found (D1–D5). Three have red-on-purpose parity cases. All five have `open nonconformance` rows in [`parity/SPEC_STATUS.md`](../../parity/SPEC_STATUS.md). None of them is fixed here.

## Method

**Configs.** Each configuration is a public repository's own committed `devcontainer.json`, pinned to the full commit SHA in the table. Configurations were chosen to cover:

- all three shapes (image, Dockerfile, Compose);
- with and without Features;
- the most-copied starting points (the `microsoft/vscode-remote-try-*` samples and two `devcontainers/templates` templates);
- large real projects whose contributors use the config daily (discourse, n8n, astro, deno, cli/cli, cpython, vscode, home-assistant, mastodon).

**Fresh copies.** Every run used a fresh copy of the pristine checkout, one copy per CLI, so neither side saw the other's artifacts.

**Commands, per configuration** (deacon's side always ran first):

1. `read-configuration` on both sides.
2. `deacon up`, an `exec` smoke command, `exec … env | sort`, then `deacon down --remove --volumes`.
3. The same `up`/`exec` steps with the reference, followed by teardown through `docker compose -p <project> down -v` and `docker rm -f -v`.
4. Image shape only: a second deacon `up --skip-post-create` against the now-warm image store (the "warm" column).
5. Dockerfile and Compose shapes only: `build --image-name g09-<side>-<id>:latest` on both sides, then `docker image inspect`.

**Comparison.** The two sides were compared on:

- the `read-configuration` and `up` documents;
- `exec` stdout and environment;
- a subset of `docker inspect`;
- the built image's labels and user.

The scripts are in [`evidence/g09/tools/`](evidence/g09/tools/). Each configuration's sanitized comparison output is in [`evidence/g09/<id>.txt`](evidence/g09/). Paths are replaced by `<G>` and `<R>`.

**Unmodified, with two exceptions.** No configuration was edited, with two template exceptions:

- **Templates.** `jsnode-pg` and `php-mariadb` are templates. They were instantiated with their **default** options, by substituting `${templateOption:imageVariant}` exactly as `templates apply` does. That is a modification of the template source, so these two rows do not count as "without modification".
- **Pre-pulled images.** Docker Hub answers 429 from this host, so the following images were pulled from `mirror.gcr.io` and `docker tag`ged under the names the configurations use:
  - `postgres:latest`
  - `postgres:18-alpine`
  - `mariadb:10.4`
  - `node:26-alpine`
  - `discourse/discourse_dev:release`

  No configuration was pointed at the mirror.

## Environment

| Item | Value |
|---|---|
| Host | Ubuntu 24.04.5 LTS, Linux 6.18.44 x86_64 |
| Docker | Engine 29.9.3, containerd image store (containerd v2.4.2) |
| Build tooling | buildx 0.39.0, docker driver, BuildKit 0.34.2 |
| Compose | v5.7.1 |
| Node | v22.23.5 |
| Reference CLI | `@devcontainers/cli` 0.92.0 (`parity/oracle.json`) |
| deacon | `e47d62d`, `cargo build --release -p deacon`, reports `deacon 0.5.0`, binary sha256 `d526ff9906cd524fbcdbb87c3da4c0ca10d5a54cd55ae387c1da43f1f5eb30d3` |
| User | Both CLIs ran as uid 1000, with a private `TMPDIR` |
| Network | Outbound HTTPS goes through an intercepting proxy. `pkg-containers.githubusercontent.com` (ghcr.io blob storage) is refused. Docker Hub returns 429. Inside containers and BuildKit `RUN` steps, TLS to package registries fails (`SELF_SIGNED_CERT_IN_CHAIN`) and some builds cannot resolve public hosts (`deb.debian.org`, `cdn.alpinelinux.org`). |

**Why uid 1000.** Running as root hid a reference failure (EACCES on a root-owned workspace) and exposed D2.

**Why a private `TMPDIR`.** It keeps D2 from contaminating the other measurements.

**Host changes for this run.** These were made outside the project:

- `ubuntu` was added to the `docker` group.
- `/home/ubuntu/.ssh` and `/home/ubuntu/.n8n` were created, because n8n's mounts require them on the host.

## Results

**Key:**

- R = reference, D = deacon.
- `pass`: the command succeeded.
- `fail`: it failed for a reason that is not the environment.
- `NOT-RUN`: both sides were stopped by the environment, so nothing was compared.
- `—`: the step does not apply.
- `=` in the read-configuration column: the two documents are byte-identical after path normalization.

| # | Config (repo @ SHA, path) | Shape | Features | read-config | up R / D | exec smoke R / D | build R / D | Classification | Evidence |
|---|---|---|---|---|---|---|---|---|---|
| 1 | `microsoft/vscode-remote-try-node` @ `56c12dca911e43bea1e9ac73dd2f6937bd892c56`, `.devcontainer/devcontainer.json` | image | — | = | NOT-RUN: `postCreateCommand` `npm install` fails on TLS on both sides | runs as `node` / runs as **root** (cold store); warm D: `node` | — | **D1** (new defect); **D4** (error document has no `containerId`) | [try-node](evidence/g09/try-node.txt) |
| 2 | `microsoft/vscode-remote-try-python` @ `2cde56f21795a211ab9e739d0039b95d795d8e87`, same path | image | — | = | NOT-RUN: `postCreateCommand` `pip` fails on TLS on both sides | `vscode` / **root** (cold); warm D: `vscode` | — | **D1**; **D4** | [try-python](evidence/g09/try-python.txt) |
| 3 | `microsoft/vscode-remote-try-go` @ `542656ae0ed7563f71e8cffc265321bd6c2d1c89` | image | — | = | pass / pass | `vscode` / **root** (cold); warm D: `vscode` | — | **D1**: the cold container also lacks `CAP_SYS_PTRACE`, `seccomp=unconfined` and `init` | [try-go](evidence/g09/try-go.txt) |
| 4 | `microsoft/vscode-remote-try-php` @ `43b84de8aecc36092c532bca938c9497d761dd79` | image | — | = | pass / pass | `vscode` / **root** (cold); warm D: `vscode` | — | **D1** | [try-php](evidence/g09/try-php.txt) |
| 5 | `microsoft/vscode-remote-try-dotnet` @ `6b6dac443d1129f6401716da6fd91ce0a6ff5c1d` | image | — | = | pass / pass | `vscode` / **root** (cold); warm D: `vscode` | — | **D1** | [try-dotnet](evidence/g09/try-dotnet.txt) |
| 6 | `microsoft/vscode-remote-try-rust` @ `1abac5a88306beeed679f5274c593bab5e44e5e9` | image | — | = | pass / pass | `vscode` / **root** (cold); warm D: `vscode` | — | **D1** | [try-rust](evidence/g09/try-rust.txt) |
| 7 | `microsoft/vscode-remote-try-cpp` @ `a673af1023cdf1680a09593e1b445baede839247` | Dockerfile | — | = | pass / pass | identical | pass / pass; images equal except `org.deacon.configHash` | Matches, apart from: **D5** (PATH); build stdout is text vs JSON (documented in MIGRATION); characterized items below | [try-cpp](evidence/g09/try-cpp.txt) |
| 8 | `devcontainers/templates` @ `39b7d06eca025291ec630e8378b6ea916ab56811`, `src/javascript-node-postgres` v6.0.3 (default options; **template-modified**) | Compose, 2 services | — | = | pass / pass | identical (`node`, `db` resolves) | pass / pass; images equal except the Compose project label | Matches, apart from: **D3** (document says `remoteUser: root`, short `containerId`); **D5**; build text vs JSON; `composeProjectName` (characterized) | [jsnode-pg](evidence/g09/jsnode-pg.txt) |
| 9 | `discourse/discourse` @ `19bccc61bf88a8631131a8cb736c2e534cc5e458` | image (pre-pulled, see Method) | — | = | pass / pass | identical (user, uid, named volumes, `postStartCommand` effect) | not run (image shape) | Matches, apart from: **D5**; reference uid-image naming (unadjudicated, below); characterized items | [discourse](evidence/g09/discourse.txt) |
| 10 | `withastro/astro` @ `dc810b30833e801b45aae0229fe108df21b3c501`, `.devcontainer/minimal/devcontainer.json` | Dockerfile (`../examples.Dockerfile`, no `context`) | — | = | NOT-RUN on R (its build stops at `npm install -g pnpm`, TLS); **fail** on D (`COPY example-welcome-message.txt` not found) | — | same as up | **New difference** at `e47d62d`: the `build.context` default. deacon followed the spec text; the reference uses the Dockerfile's directory. **Since ADJUDICATED (2026-12-15)**: deacon now uses the Dockerfile's directory too and warns when it differs from the configuration's; a `documented choice` row, pinned by `case-build-context-defaults-to-dockerfile-dir` on this shape. Not re-run on this repository. | [astro-minimal](evidence/g09/astro-minimal.txt) |
| 11 | `devcontainers/templates` @ `39b7d06…`, `src/php-mariadb` v4.4.1 (default options; **template-modified**) | Compose | — | = | NOT-RUN: the build's `apt` cannot resolve `deb.debian.org` on either side | — | NOT-RUN (same) | environment | [php-mariadb](evidence/g09/php-mariadb.txt) |
| 12 | `n8n-io/n8n` @ `7ccffe36bf893da5f642cb490d361d511b457c00` | Compose | — | = | NOT-RUN: the build's `apk` cannot resolve `cdn.alpinelinux.org` on either side | — | NOT-RUN (same) | environment | [n8n](evidence/g09/n8n.txt) |
| 13 | `denoland/deno` @ `cce553420133a4c6369cf56a3105df85cf0746a8` | Dockerfile | — | = | NOT-RUN: the build's `apt` cannot resolve `deb.debian.org` on either side | — | NOT-RUN (same) | environment | [deno](evidence/g09/deno.txt) |
| 14 | `microsoft/vscode-remote-try-java` @ `d475a65f42699fff48d623a517305efca9cece78` | image | `java` (ghcr) | = | NOT-RUN: ghcr Feature | — | NOT-RUN (same) | environment (ghcr) | [try-java](evidence/g09/try-java.txt) |
| 15 | `microsoft/vscode-remote-try-sqlserver` @ `4eeef3a8479dc84167aed20fe75a3012f3139d23` | Compose | `azure-cli` and others (ghcr) | = | NOT-RUN: ghcr Feature | — | NOT-RUN (same) | environment (ghcr) | [try-sqlserver](evidence/g09/try-sqlserver.txt) |
| 16 | `cli/cli` @ `46f1565c7f32772bc99abba1602d2919135b154e` | image | `sshd` (ghcr) | = | NOT-RUN: ghcr Feature | — | NOT-RUN (same) | environment (ghcr) | [cli](evidence/g09/cli.txt) |
| 17 | `python/cpython` @ `b65e6f78f77843018b29ebd4f790712d0259af75` | image (`ghcr.io/python/devcontainer`) | — | = | NOT-RUN: ghcr image pull | — | — | environment (ghcr) | [cpython](evidence/g09/cpython.txt) |
| 18 | `microsoft/vscode` @ `20408a213839eceb37d61d2bfae9b1391336c821` | Dockerfile | `desktop-lite` and others (ghcr) | = | NOT-RUN: ghcr Feature | — | NOT-RUN (same) | environment (ghcr) | [vscode](evidence/g09/vscode.txt) |
| 19 | `home-assistant/core` @ `fb488443844ec708f29df18e278c05c430f9f01c` | Dockerfile | `github-cli` and others (ghcr) | = | NOT-RUN: ghcr Feature | — | NOT-RUN (same) | environment (ghcr) | [core](evidence/g09/core.txt) |
| 20 | `mastodon/mastodon` @ `ae5e2df99a5a00f5b0445b381339f9cee8f97c15` | Compose | `sshd` and others (ghcr) | = | NOT-RUN: ghcr Feature | — | NOT-RUN (same) | environment (ghcr) | [mastodon](evidence/g09/mastodon.txt) |

Rows 2–6 use `.devcontainer/devcontainer.json`, like row 1. So do rows 7, 9 and 12–20, with the exception of row 10.

**Failure messages on ghcr rows.** The two CLIs fail in different words: the reference reports `self-signed certificate in certificate chain`, while deacon reports a blob download error after its retries. Both causes are environmental, so these rows are NOT-RUN and are not compared.

**Already-characterized differences** seen across the rows that ran. These are not new, and each is backed by an allowlist entry:

- The container `Cmd` keep-alive: `bhv-container-keepalive-command` (since [#1084](https://github.com/get2knowio/deacon/issues/1084) deacon emits the reference's script, so this no longer differs).
- deacon's extra container labels (`devcontainer.configHash`, `devcontainer.source`, …): `ext-container-identity-labels`.
- `org.deacon.configHash` on built images: `ext-build-image-bookkeeping-label`.

**One difference was observed and is NOT adjudicated.** For a non-root `remoteUser` on Linux, the reference always builds a `vsc-<name>-<hash>-uid` image and runs the container from it. deacon runs the base image and remaps the user inside the running container. Across the rows that ran:

- The smoke output (user, uid, file ownership) was identical.
- The only visible trace is `docker inspect` `.Config.Image`.

No defect is claimed. A maintainer should decide whether this needs a `documented choice` row.

**Not a defect:** `deacon down --volumes` left discourse's three **named** volumes. The flag is documented as removing *anonymous* volumes, so this is expected. The run removed the named volumes itself.

## New defects (no product fix in this change)

Filed as D1 [#840](https://github.com/get2knowio/deacon/issues/840), D2 [#841](https://github.com/get2knowio/deacon/issues/841), D3 [#842](https://github.com/get2knowio/deacon/issues/842), D4 [#843](https://github.com/get2knowio/deacon/issues/843) and D5 [#844](https://github.com/get2knowio/deacon/issues/844). Each has a row in `SPEC_STATUS.md`.

**Update:** D1 has since been fixed: `up` now pulls a missing image before it merges the image's metadata. Its parity case fails without the fix and passes with it on a cold store. Rows 1–6 above have not been re-measured; the measurements in this document are still those taken at `e47d62d`.

**Update:** D2 has since been fixed: the state directory is now per-user (`$TMPDIR/deacon-state-<user>`, created `0700`; one owned by another user or a symlink is refused). Its parity case fails without the fix and passes with it, as uid 1000 and as root.

| Id | Defect | Parity case (nightly `parity_differential` lane, red on purpose) | Minimal repro |
|---|---|---|---|
| D1 | An image-reference config whose image is not in the local store loses the image's `devcontainer.metadata` on the first `up`: `remoteUser`, `capAdd`, `securityOpt`, `init` and the rest. | `case-up-image-metadata-cold-store-remote-user` (fixture `fx-up-image-metadata-cold-store`) | `{"image":"mcr.microsoft.com/devcontainers/base:alpine3.21"}`. Run `docker rmi` on the image, then `deacon up`, then `deacon exec -- id -un`. deacon prints `root`; the reference prints `vscode`. A second `up` is correct. |
| D2 | The state directory `$TMPDIR/deacon-state` is shared by every user on the host. The reference uses `devcontainercli-<user>`. | `case-up-state-dir-not-user-scoped` (fixture `fx-up-state-dir-not-user-scoped`) | Run `up` as root, then `up` as uid 1000. The second `up` exits 1 with `State cache error … Failed to write cache file` and leaves its container running. The case's stand-in is a regular file at `${TMPDIR}/deacon-state`: deacon exits 1 (`Not a directory`) and the reference exits 0. |
| D3 | The Compose `up` document reports `remoteUser` from the configuration only, falling back to `root`. It also reports a 12-character `containerId`. **Fixed (#842):** the document now reports the effective user and the full id; pinned by `case-up-compose-result-reports-effective-user` (Docker lane). | none: `containerId` differs per side, so the case cannot be expressed | `javascript-node-postgres` template: the document says `"remoteUser":"root"` while `exec` runs as `node`. |
| D4 | The `up` error document never carries `containerId`, and `up`/`build` documents never carry `ociAuthDiagnostics`. **Fixed (#843):** both now appear where the reference emits them; pinned by `case-up-error-document-names-the-container` (Docker lane). | none: same reason as D3 | try-node: the `postCreateCommand` fails after create. The reference's error document names the container and deacon's does not. |
| D5 | A non-root user on a Debian/Ubuntu base loses `/usr/local/sbin:/usr/sbin:/sbin` from `PATH` and gains `/usr/local/games:/usr/games`. **Fixed** (#844): `up` now applies the reference's one-time `/etc/profile` patch instead of reconstructing `PATH`; the case agrees as a non-root host user. | `case-exec-debian-nonroot-path-keeps-image-path` (fixture `fx-exec-debian-nonroot-path`) | `{"image":"mcr.microsoft.com/devcontainers/base:debian","remoteUser":"vscode"}`, then `exec -- sh -c 'echo "$PATH"'`. |

All three cases were run here through the parity harness's own differential driver (`driver::drive_group`) against the pinned oracle, as uid 0, on 2026-12-15. The lane binary has no per-case filter, so the run used a temporary, uncommitted test that selected exactly these three cases. Results:

- **D1 and D5 cases:** both diverged on `chan-stdout`, and `chan-exit-code` agreed.
- **D2 case:** diverged on `chan-exit-code`. deacon exited 1 (`Failed to create cache directory … Not a directory`) and the reference exited 0.

The whole `parity_differential` lane was not run.

## Documented differences

Both are in [`docs/MIGRATION.md`](../MIGRATION.md) under "Intentional differences":

- **`deacon build` stdout.** It is text by default; pass `--output-format json` to get the reference's document. The reference's `build` has no such flag and always prints JSON.
- **The `build.context` default** when the Dockerfile is not beside `devcontainer.json` (row 10). Ruled on 2026-12-15: deacon matches the reference's default (the Dockerfile's directory) and warns, naming both directories, when it differs from the configuration's. The warning is the only remaining difference. It is a `documented choice` row.

## Summary counts

| Measure | Count |
|---|---|
| Configurations | 20 (19 repositories; 2 are template instantiations) |
| `read-configuration` identical | 20 / 20 |
| `up` reached a running container on both sides | 9 (rows 1–9; rows 1–2 then failed in `postCreateCommand` on both sides) |
| Ran cleanly on both sides and smoke output identical without help | 3 (rows 7, 8, 9; row 8 is template-modified) |
| Smoke output identical only with a warm image store (D1) | 6 (rows 1–6) |
| `build` compared | 2 (rows 7, 8): both pass, images equivalent apart from characterized labels |
| New defects | 5 (D1–D5), 3 with parity cases |
| New documented differences | 2 |
| NOT-RUN end to end (environment) | 12 (rows 10–20, plus `up` on rows 1–2) |

## NOT-RUN list and what would close G09

The rows that could not be compared end to end, by cause:

- **ghcr.io blobs refused** (7): try-java, try-sqlserver, cli/cli, cpython, vscode, home-assistant core, mastodon.
- **In-build DNS failure for distro package mirrors** (3): php-mariadb, n8n, deno.
- **TLS interception inside the container** (3): astro-minimal (reference side only; deacon failed earlier, for the context reason), and the `postCreateCommand` of try-node and try-python.

**ghcr Features and images dominate the NOT-RUN set.** G09 cannot be closed from this environment. An environment that can close it needs:

- direct access to `ghcr.io` and `pkg-containers.githubusercontent.com`;
- unthrottled Docker Hub;
- either no TLS interception or a CA that containers and BuildKit trust;
- working DNS inside BuildKit `RUN` steps.

In that environment the next steps are:

1. Rerun [`evidence/g09/tools/`](evidence/g09/tools/) over the same 20 pinned SHAs.
2. Re-measure rows 1–6 after D1 is fixed.

G09 can move past `in-review` only after that rerun, and after D1–D5 each have an issue and either a fix or a ruling.
