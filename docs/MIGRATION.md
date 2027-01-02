# Migrating from `@devcontainers/cli` to Deacon

Deacon is a consumer-side implementation of the [Development Containers](https://containers.dev) CLI. You can point it at an existing `devcontainer.json` without rewriting the file. Keep the reference CLI installed until you are confident.

This guide is not a support promise. Platform tiers are in [readiness/SUPPORT_TIERS.md](readiness/SUPPORT_TIERS.md) and the evidence grid is [readiness/PLATFORM_MATRIX.md](readiness/PLATFORM_MATRIX.md). No combination is called Primary on current evidence.

## Side-by-side install

Install Deacon without removing the reference CLI:

```bash
curl -fsSL https://get2knowio.github.io/deacon/install.sh | bash
```

That installs the latest stable release. For manual installation, choose an archive from
the [latest stable release](https://github.com/get2knowio/deacon/releases/latest).

To build from source:

```bash
git clone https://github.com/get2knowio/deacon.git
cd deacon
cargo build --release
./target/release/deacon --help
```

The reference CLI stays on `PATH` as `devcontainer`:

```bash
npm install -g @devcontainers/cli@0.93.0
```

`0.93.0` is the oracle pin in `parity/oracle.json`. Use a different tag only if you mean to.

## Config reuse

Deacon reads the same config the reference CLI reads:

- `.devcontainer/devcontainer.json`
- `.devcontainer.json` at the workspace root
- `.devcontainer/<name>/devcontainer.json`

A file named `devcontainer.json` sitting directly in the workspace root is **not** a discovery location. Pass it with `--config` if that is where yours lives.

`extends` chains are resolved. Unknown top-level keys are kept. A value with the wrong JSON type (for example `forwardPorts` as a string) is rejected up front instead of being echoed.

## Command map

Checked against the commands `@devcontainers/cli@0.93.0` registers and the cases in
[`parity/cases/`](../parity/cases/).

| Reference | Deacon |
|---|---|
| `devcontainer up` | `deacon up` |
| `devcontainer set-up` | `deacon set-up` |
| `devcontainer build` | `deacon build` |
| `devcontainer exec` | `deacon exec` |
| `devcontainer read-configuration` | `deacon read-configuration` |
| `devcontainer run-user-commands` | `deacon run-user-commands` |
| `devcontainer outdated` | `deacon outdated` |
| `devcontainer upgrade` | `deacon upgrade` |
| `devcontainer templates apply` | `deacon templates apply` |
| `devcontainer features resolve-dependencies` | `deacon features resolve-dependencies` |
| `devcontainer features test` / `package` / `publish` / `info` / `generate-docs` | not implemented (feature authoring is out of scope) |
| `devcontainer templates publish` / `metadata` / `generate-docs` | not implemented |
| — | `deacon templates pull` |
| — | `deacon config substitute` |
| — | `deacon down` |
| — | `deacon doctor` |
| — | `deacon trust` |
| — | `deacon settings` |
| — | `deacon clean` |

`set-up`, `outdated` and `upgrade` exist on both sides and have live-differential cases in
`parity/cases/set-up.json`, `outdated.json` and `upgrade.json`. The rows marked `—` have no
reference counterpart, so there is nothing to compare them against.

The generated flag list is [CLI_REFERENCE.md](CLI_REFERENCE.md).

## Flags and identity

Workspace folder, config path, and user come from the same places as the reference CLI, with Deacon's global flags:

- `--workspace-folder` / `DEACON_WORKSPACE_FOLDER`
- `--config` / `DEACON_CONFIG`
- `--merge-config` appends fragments in order (`DEACON_MERGE_CONFIG`)
- `--override-config` replaces the base config (`DEACON_OVERRIDE_CONFIG`)
- `--id-label` selects a container (`name=value`, repeatable)

Deacon labels containers with `devcontainer.local_folder` and `devcontainer.config_file`, the same identity keys the reference CLI and the VS Code extension use. Paths in those labels are normalized the way the reference normalizes them. `--id-label` values you pass yourself are not rewritten.

Every image deacon builds (`up`'s and `build`'s Dockerfile and Feature images, the `updateRemoteUserUID` image, and the images it has Compose build) also carries `org.deacon.localFolder`, naming the workspace folder it was built for in the same normalized form. The reference CLI writes no such label. It is a different key from `devcontainer.local_folder` on purpose: a container inherits its image's labels, and an image built in one workspace must not carry another workspace's container lookup key. A container created from such an image therefore shows `org.deacon.localFolder` too. An image `deacon build` pushes (`--push`) or exports (`--output`) does not carry it, so a published image never names your host path. Images `deacon build` produces also carry `org.deacon.configHash`.

`deacon exec` takes the command after `--` so flags such as `--version` go to your program: `deacon exec -- node --version`.

Every option also takes the spellings the reference CLI's argument parser accepts: the camelCase name (`--workspaceFolder`, `--skipFeatureAutoMapping`), a boolean followed by `true` or `false` (`--push true`, `--push=false`). A `--no-` negation (`--no-push`) is NOT accepted: the reference turns its parser's negation off, so it is an unknown argument on both. A boolean that is a plain switch in deacon has no explicitly-false form, so `--flag false` leaves it at its default and cannot override a `DEACON_*` variable that turned it on. A command-line usage error exits 1, as the reference's does.

`deacon templates apply` accepts the reference CLI's flags as well as its own, so a `devcontainer templates apply` command line runs unchanged:

| Reference | Deacon's own spelling (also accepted) |
|---|---|
| `--template-id`/`-t <ref>` | positional `<TEMPLATE>`, which may also be a local template directory |
| `--workspace-folder`/`-w <path>` | `--output <path>` |
| `--template-args`/`-a '<json object>'` | repeatable `--option key=value`; both may be given, but not for the same option |
| `--features`/`-f '<json array>'` | — |
| `--tmp-dir <path>` | — (default: the shared Feature cache) |
| `--omit-paths '<json array>'` | same flag |

Giving both spellings of one input is refused. Unlike the reference, deacon validates option values against the template (an unknown option, a non-boolean for a boolean option, or a value outside a declared `enum` is an error) and keeps existing files unless you pass `--force`. `DEACON_WORKSPACE_FOLDER` does not change where `templates apply` writes.

Run as root, `templates apply` gives the applied files, the template's directories and the target folder the uid/gid recorded in the template archive (1001:1001 for the published `devcontainers` templates), as the reference does, and warns that a host account with that uid can edit `devcontainer.json`. Pass `--strict` (or set `DEACON_STRICT=1`) to keep them owned by the invoking user; see [`SECURITY.md`](../SECURITY.md#template-file-ownership-templates-apply).

As in the reference, only `${templateOption:…}` placeholders are substituted (`${localWorkspaceFolder}` is left for whatever reads the configuration), the template's root `README.md` and `NOTES.md` are not applied, and a successful apply prints `{"files":[…]}` on stdout.

## Lockfiles

`up` and `build` write a feature lockfile beside the config. The name follows the config's leading dot: `devcontainer.json` → `devcontainer-lock.json`, `.devcontainer.json` → `.devcontainer-lock.json`.

- `deacon upgrade` regenerates the lockfile from the registry. `--dry-run` prints JSON and does not write.
- `deacon outdated` reports drift.
- `--frozen-lockfile` on `up` refuses to proceed when the lockfile does not match.

A canary that should leave the tree clean deletes the lockfile it generated. A lockfile you authored is the one you commit.

## Trust and CI

`initializeCommand` runs on the host, before the container exists. As in the reference CLI, `up` runs it; Deacon adds one stderr line saying it is about to. Nothing needs to change in a migrating CI job.

Deacon can also gate the hook. The gate is off unless you enable it, and Deacon never prompts:

- `--workspace-trust allowlist` (or `DEACON_WORKSPACE_TRUST=allowlist`, or `deacon settings set workspaceTrust allowlist`) runs it only for a workspace in the trust store; anything else is refused with `WorkspaceUntrusted`.
- `--workspace-trust deny`, or `DEACON_NO_PROMPT=1`, never runs it. The store is ignored.
- `--trust-workspace` allows this run in any mode. `--trust-workspace-persist` allows this run and records the workspace for `allowlist` mode.

Until #892, the gate was on by default in `allowlist` mode. If you relied on that refusal, enable it with the setting above.

Dotfiles install runs inside the container, not on the host, so it does not go through this gate.

Trust is stored in `{user data}/trusted_workspaces.json` (default `~/.deacon/`). Inspect or revoke it with `deacon trust list` and `deacon trust revoke`. The gate is Deacon-specific and opt-in. The containers.dev spec does not require it.

Registry credentials carry over: Deacon reads the reference CLI's sources in its order (`DEVCONTAINERS_OCI_AUTH`, `$DOCKER_CONFIG/config.json` credential helpers and `auths`, the platform default helper, and the `GITHUB_TOKEN` fallback for `ghcr.io`), plus its own `DEACON_REGISTRY_*` default. See [REGISTRY_AUTH.md](REGISTRY_AUTH.md) for the full order and the few small differences.

Other non-interactive knobs: `DEACON_FORCE=true` for the installer, and clap's flag-over-env rules in [CLI_REFERENCE.md](CLI_REFERENCE.md#precedence).

## Automation

JSON commands print one JSON document on stdout. Logs go to stderr. The contract, including failure documents, is [automation-output.md](../specs/023-cli-agent-polish/contracts/automation-output.md).

A `build` whose builder exits non-zero reports `message: "Command failed: <cmd> <args>"` with `description: "An error occurred building the image."` (or `…the container.` for an image reference with Features), as the reference CLI does. Before this release deacon's `message` was `Docker CLI error: Docker build failed: <builder stderr>`; a script that matched that text should match `Command failed` instead ([#1061](https://github.com/get2knowio/deacon/issues/1061)).

The same holds for `up` ([#1062](https://github.com/get2knowio/deacon/issues/1062)): a builder that exits non-zero is reported with `message: "Command failed: <cmd> <args>"` and `description: "An error occurred building the image."` (Dockerfile configurations), `"An error occurred building the Docker Compose images."` (Compose) or `"An error occurred setting up the container."` (an image extended with Features). Before this release `up`'s `message` was `Docker CLI operation failed` and its `description` the builder's stderr.

`deacon exec` does not wrap the command in a JSON envelope. Its exit status is the command's status (or `128` plus the signal when the runtime reports a signal and no code).

## Strict mode

Deacon's default is to match the reference CLI, so a migrating job needs no flag. Where the reference quietly accepts or drops a mistake in a configuration, Deacon does the same and adds one warning line on stderr naming it ([#916](https://github.com/get2knowio/deacon/issues/916)). To make those mistakes fail the run instead, turn on strict mode: `--strict`, `DEACON_STRICT=1`, or `deacon settings set strict true` for every run on the machine (`DEACON_STRICT=false` opts one run back out). The workspace cannot set it. `deacon doctor` reports which mode applies. The per-site changes from strict-by-default to reference-by-default are landing in separate releases; until a site has moved, the difference below still applies to it.

GitHub Releases Features follow it too ([#1012](https://github.com/get2knowio/deacon/issues/1012)). A `features` key such as `codspace/myfeatures/helloworld` (three segments, the first not a registry host) is downloaded from the repository's GitHub Releases, as the reference does, with a warning that its content cannot be pinned. Strict mode refuses it. A key that used to reach `ghcr.io` without naming it, such as `devcontainers/features/node`, is now read this way; write `ghcr.io/devcontainers/features/node` instead.

Object-form mounts follow it too. The reference passes only `type`, `source` and `target` of an object in `mounts` to Docker, so deacon now drops `readonly`, `consistency` and any other key there, with a warning; a dropped `readonly` leaves the mount writable, and the warning says so. Write such a mount as a string (`"type=bind,source=…,target=…,readonly"`) to keep the option. Strict mode refuses the object form with extra keys, as the spec's schema does.

Secrets follow the same rule ([#1009](https://github.com/get2knowio/deacon/issues/1009)). As in the reference, `--secrets-file` values are masked as `********` in logs and hook output, but the result document on stdout (for example `up --include-configuration`) carries them as they are. Strict mode masks that document too.

The lockfile follows it too ([#1029](https://github.com/get2knowio/deacon/issues/1029)). `up`, `build` and `features resolve-dependencies` pin Features from `devcontainer-lock.json` as the reference does, using each entry's `integrity` and ignoring the rest. If the file parses but isn't a spec lockfile, deacon pins from it unchanged and prints one warning naming the file and the problem. That covers a file with no object `features`, an entry with no `integrity` (that Feature installs unpinned) and an entry whose `version`, `resolved` or `dependsOn` is invalid. Strict mode refuses such a file before anything is fetched, as `outdated --strict` already did. Fix the entry, or delete the file and run without `--frozen-lockfile` to regenerate it. A lockfile that just names different Features from the configuration isn't a mistake in either mode; use `--frozen-lockfile` to require a match.

`updateRemoteUserUID` has two strict checks ([#1048](https://github.com/get2knowio/deacon/issues/1048), [#1049](https://github.com/get2knowio/deacon/issues/1049)); the default matches the reference. When the image already gives the host's uid or gid to another user or group, the reference leaves the remote user at its old ids (or its old gid) with a `User with UID exists` / `Group with GID exists` line, and `up` succeeds. Strict mode fails `up` before anything is built, naming the entry that owns the id; use a base image without the collision, or set `"updateRemoteUserUID": false`. Run as root, every remap to a non-root user fails this way under strict mode, because uid 0 is `root`'s. And when neither `containerUser` nor `remoteUser` is configured (in `devcontainer.json` or in image or Feature metadata), the reference still remaps the image's `USER` (or a `runArgs` `-u`, or a Compose service `user:`); strict mode remaps nothing and says so on stderr, as the spec makes the remap conditional on one of those two properties. Name the user in `remoteUser` or `containerUser` to have it remapped under strict mode.

Where the reference itself fails on a mistake, the default fails too. An object in `forwardPorts` (at any depth) or an object `containerEnv` value fails `up`, and the `forwardPorts` one also fails `read-configuration --include-merged-configuration`, where deacon used to warn and continue ([#955](https://github.com/get2knowio/deacon/issues/955)). Replace the object with a port number or `"host:port"` string, and the value with a string.

`templates apply` follows it as well ([#1036](https://github.com/get2knowio/deacon/issues/1036)). Like the reference, it substitutes any option value it is given, warning about an undeclared option, a value outside the option's `enum` and a non-`true`/`false` value for a boolean option, and it leaves an option with no value and no default empty. Strict mode refuses the out-of-`enum` and non-boolean values, which the templates spec forbids.

Feature option values follow it too ([#1026](https://github.com/get2knowio/deacon/issues/1026)). Like the reference, Deacon exports every option value a configuration gives a Feature as written, and warns about a value outside the option's `enum`, a value that is not the option's declared `boolean` or `string` type, and an option the Feature does not declare. Strict mode refuses the out-of-`enum` and wrong-type values before anything is built, which the Features spec forbids; an undeclared option only warns. A local Feature is held to the spec's folder rules the same way ([#1027](https://github.com/get2knowio/deacon/issues/1027)): a folder named otherwise than the Feature's `id`, or without an `install.sh`, warns by default and is refused under strict mode.
Strict mode also holds `devcontainer.json` (and a Feature's `devcontainer-feature.json`) to the pinned schema's closed enums, patterns and closed objects where the reference reads whatever it finds; each of these is one warning by default and an error under strict mode, naming the property:

- A `protocol` other than `http`/`https` in `portsAttributes` or `otherPortsAttributes`, `otherPortsAttributes.onAutoForward: "openBrowserOnce"`, an object-form `mounts` entry whose `type` is not `bind` or `volume` (write a `tmpfs` mount as a string), a `forwardPorts` string that is not `host:port` (write `3000` as a number), and `waitFor: "postAttachCommand"` ([#1019](https://github.com/get2knowio/deacon/issues/1019)).
- `hostRequirements` values outside the schema: a `cpus` that is not an integer of at least 1, and a `memory`, `storage` or `gpu.memory` that does not match `^\d+([tgmk]b)?$` — write `"8gb"`, not `"8GB"` ([#1020](https://github.com/get2knowio/deacon/issues/1020)).
- An unknown key inside an object the schema closes: `hostRequirements` (`"cpu"` for `cpus`), its `gpu` object, `otherPortsAttributes`, a `secrets` entry, and the object form of a `mounts` entry, which allows only `type`, `source` and `target` (write a `readonly` mount as a string); and a `secrets` name that is not an environment-variable name ([#1022](https://github.com/get2knowio/deacon/issues/1022)).
- An unknown key in `build` (`build.dockerFile` is the usual one: inside `build` it is spelled `dockerfile`), a non-string `build.dockerfile`, `context` or `target`, a non-string `build.args` value (write `"18"`, not `18`) and a `build.cacheFrom` that is not a string or an array of strings ([#1021](https://github.com/get2knowio/deacon/issues/1021)).
- Properties of another configuration type: `runArgs`, `appPort` or `workspaceMount` on a Docker Compose configuration, and `shutdownAction: "stopCompose"` without Compose or `"stopContainer"` with it ([#1023](https://github.com/get2knowio/deacon/issues/1023)).
- A key repeated inside `features`, or a command name repeated inside the object form of a lifecycle command; both CLIs keep only the last one ([#1024](https://github.com/get2knowio/deacon/issues/1024)).
- An entry of a lifecycle command's object form that is `null`, a number, a boolean or a nested object; the default skips it, and strict mode refuses the configuration before any hook runs ([#1025](https://github.com/get2knowio/deacon/issues/1025)).
- `${devcontainerId}` outside the properties the spec lists as supporting it (for example in `build.args`, `image` or a Feature option), where it keys the image to one dev container and defeats prebuilding ([#1030](https://github.com/get2knowio/deacon/issues/1030)).

## Intentional differences

Deacon fails fast on malformed config where the reference CLI's `read-configuration` echoes what it could parse. That is deliberate, and it is moving behind `--strict` under [#916](https://github.com/get2knowio/deacon/issues/916). The write-up is [DIFFERENTIATORS.md](DIFFERENTIATORS.md). Rows in [../parity/SPEC_STATUS.md](../parity/SPEC_STATUS.md) marked as intentional divergences are the case-by-case list.

Do not treat a green `deacon` JSON `outcome` as proof the reference CLI would do the same thing. The parity nightly compares them.

The following differences were measured on real public configurations. Each was run unmodified through both CLIs (deacon `e47d62d`, `@devcontainers/cli` 0.92.0). The method and the full table are in [readiness/CONFIG_COMPATIBILITY.md](readiness/CONFIG_COMPATIBILITY.md).

- **`deacon build` and `deacon up` print their result documents the way the reference does.** Both write one JSON line on stdout, `build` by default (#893): a script that parses `devcontainer build` or `devcontainer up` stdout works unchanged, including one that reads only the last line. `build --output-format text` prints a human-readable summary instead, which the reference has no form of. Through 0.6.0-rc.4, `build` printed text unless given `--output-format json`, and `up` pretty-printed its document over many lines.
- **A relative `--docker-path` or `--docker-compose-path` is resolved against the directory you run deacon from, not the workspace folder** ([#951](https://github.com/get2knowio/deacon/issues/951)). The reference spawns its engine calls in the workspace folder, so `devcontainer build --workspace-folder ws --docker-path ./bin/docker` runs `ws/bin/docker`; `deacon` runs `./bin/docker` beside you. This is deliberate (maintainer ruling, 2026-12-30): a repository should not be able to supply the program that runs on your machine. A bare name such as `docker` or `podman` is looked up on `PATH` by both CLIs, and an absolute path means the same to both. To run a program inside the workspace, name it explicitly, for example `--docker-path ws/bin/docker`. Recorded as a `documented choice` in [../parity/SPEC_STATUS.md](../parity/SPEC_STATUS.md) (`build` area).
- **`build.context` defaults to the Dockerfile's folder, as in the reference, and deacon warns when that is not the folder holding `devcontainer.json`.** The spec text says the context is "relative to `devcontainer.json` … Defaults to `"."`". The reference instead uses the Dockerfile's own directory when `build.context` is unset, and real configurations rely on that, so deacon does the same (maintainer ruling, 2026-12-15). The two only differ when `build.dockerfile` (or the legacy `dockerFile`) points outside the config's folder, for example `"../Dockerfile"` from `.devcontainer/<name>/`. Such a config now builds the same way under both CLIs. deacon also prints one warning line on stderr that names both directories. To silence it, and to make the config mean the same thing to any tool that follows the spec text, set `build.context` explicitly. For `../Dockerfile` that is `".."`. Measured on `withastro/astro`'s `.devcontainer/minimal/devcontainer.json`, and recorded as a `documented choice` in [../parity/SPEC_STATUS.md](../parity/SPEC_STATUS.md) (`build` area).

The same run also found defects that were not intentional. All of them are fixed (see [../parity/SPEC_STATUS.md](../parity/SPEC_STATUS.md)):

- The first `up` on an image that was not pulled yet used to ignore the image's metadata (`remoteUser` and the rest). `up` now pulls the image before it reads the metadata, as the reference does.
- The state directory is per-user now: `$TMPDIR/deacon-state-<user>` instead of one `$TMPDIR/deacon-state` for every account, so a second user's `up` no longer fails on a host where someone else ran deacon first. deacon creates it readable only by you and refuses one owned by another user or replaced by a symlink. State in the old directory is not carried over, and it does not need to be: when `down` has no state for the workspace it finds the container by its labels, so a plain `down` still stops a container an earlier deacon started.
- Feature build files are per-user too (#850). The staging tree moved from `$TMPDIR/deacon-features-<workspace hash>` to `$TMPDIR/deacon-features-<user>/<workspace hash>`, and its per-user parent gets the same `0700` and ownership checks as the state directory. The synthesized build contexts (`deacon-temp-build-*`, `deacon-compose-build-*`) are now created fresh with a random suffix and mode `0700`, and the temp-dir fallback for the Features cache is `$TMPDIR/deacon-features-cache-<user>`. Two accounts building the same workspace path no longer share a directory, and another user can no longer plant content in one. `read-configuration` reports the new `featuresConfiguration.dstFolder`. Old `$TMPDIR/deacon-features-*` directories are no longer used and are safe to delete.
- A non-root user on a Debian base no longer loses the `sbin` directories from `PATH`: `up` patches `/etc/profile` once per container, as the reference does.
- A Compose `up` result reports the user the container actually runs as and the full container id, and `up`'s error document names the container it created.
- `run-user-commands` no longer re-runs hooks the container already completed ([#895](https://github.com/get2knowio/deacon/issues/895)). It keeps the reference's own markers in the remote user's `~/.devcontainer/`, so `onCreateCommand`, `updateContentCommand`, `postCreateCommand` and the dotfiles install run once per container, `postStartCommand` once per start, and `postAttachCommand` every time. Both CLIs read the same markers, so you can create a container with one and run `run-user-commands` with the other. If you used `deacon run-user-commands` to re-run setup on purpose, recreate the container with `deacon up --remove-existing-container` instead. A failed hook is not retried by the next run either.
- `up` runs `onCreateCommand`, `updateContentCommand`, `postCreateCommand` and the dotfiles install again on a NEW container ([#944](https://github.com/get2knowio/deacon/issues/944)), as the reference does: after `docker rm -f`, `down --remove` or `up --remove-existing-container`, the next `up` creates a container with no record of having run them. deacon used to skip them, because it also kept a record per workspace on the host (`~/.deacon/state/`) that outlived the container. If one of those hooks is not safe to run twice against a volume that outlives the container (it seeds a database, or appends to a file), make it idempotent, for example by checking for what it creates first. A second `up` on the same container still skips them. Nothing is deleted; the old host records are left in place and can be removed with `deacon clean --lifecycle-markers`.
- A failing `postStartCommand` or `postAttachCommand` now fails `run-user-commands` (exit 1, `outcome: error`) and stops the run, as in the reference CLI; it used to be logged and the run reported success. `up` is unchanged.
- When the configuration's `remoteEnv` and `--remote-env` set the same name, `exec` and `up`'s hooks now use the configuration's value, as the reference does (#902). deacon used to let `--remote-env` win; a script that relied on that must remove the name from `remoteEnv` instead.
- `up` gives a container a GPU only when its configuration asks for one with `hostRequirements.gpu` (`true`, `"optional"` or an object), as the reference does. deacon used to run `docker info` on every `up` and, on a host with the NVIDIA container runtime, create every container with `--gpus all`. A configuration that never mentions a GPU now gets none on any host and nothing is probed; the probe runs only when a container is created, not when `up` reattaches. To keep a GPU, add `"hostRequirements": {"gpu": true}` (or `"optional"`) to the configuration, which works under both CLIs. `--gpu-availability all` used to mean "always request a GPU", even for a configuration that does not ask; it now means what it means in the reference, that a GPU is there, so a configuration that asks gets one without a probe and a configuration that does not ask still gets none. A Compose configuration that asks now gets the GPU through the reference's `deploy.resources.reservations.devices` override; deacon used to pass `docker compose up` a `--gpus` flag it does not have. A `hostRequirements.gpu` value the spec does not define (`"maybe"`, `1`, `[]`) used to fail `up` and `build`; it is now read as the reference reads it (any truthy value is a required GPU, `0` and `""` are none) with one warning, and fails only under `--strict` / `DEACON_STRICT`.

## Upgrading from an earlier deacon

`up` finds a workspace's container by its id labels, `devcontainer.local_folder` and `devcontainer.config_file`, as the reference CLI does. Every deacon release has written both labels. Until this release, `up` also did two things the reference does not: before creating a container it listed containers by deacon's own `devcontainer.configHash` label and reused (or, with `--remove-existing-container`, removed) one it found, and after creating one it stopped other containers in the workspace. Both are gone. Nothing below removes a container or its data.

- **A relative `--docker-path` runs one binary for every call, and `--docker-compose-path` is used** ([#951](https://github.com/get2knowio/deacon/issues/951)). A relative `--docker-path` used to run the binary beside you for most calls and the one in the workspace folder for `buildx build` and every `docker compose` call; both paths are now resolved once, against the directory you run deacon from. Compose is chosen as the reference chooses it: `<docker> compose version --short` first, and when that fails, `--docker-compose-path` (default `docker-compose`) without the `compose` subcommand. deacon used to ignore `--docker-compose-path` and fail when the Compose plugin was missing.
- **A command-line usage error exits 1, not 2** ([#983](https://github.com/get2knowio/deacon/issues/983)). That is the reference CLI's exit code for one; clap's was 2. Scripts that told a usage error apart by exit code 2 should match the message instead. `--help` and `--version` still exit 0, and `outdated --fail-on-outdated` still exits 2.
- **A container that `up --override-config` created with deacon before v0.6.0-rc.3.** Those releases recorded the override file as `devcontainer.config_file`. Since v0.6.0-rc.3 the label names the workspace's own document, as in the reference, so the id-label lookup does not find the old container. deacon used to reuse it anyway, through the `configHash` listing, when the override's content had not changed. Now `up --override-config` creates a new container and leaves the old one as it is, which is what the reference CLI does with the same container. A later `up --override-config` reattaches to the new container and stops the old one (it is not removed). To get rid of the old one, `docker rm` it.

- **A container that `up --override-config` created with deacon before v0.6.0-rc.3.** Those releases recorded the override file as `devcontainer.config_file`. Since v0.6.0-rc.3 the label names the workspace's own document, as in the reference, so the id-label lookup does not find the old container. deacon used to reuse it anyway, through the `configHash` listing, when the override's content had not changed. Now `up --override-config` creates a new container and leaves the old one as it is, which is what the reference CLI does with the same container. A later `up --override-config` reattaches to the new container and leaves the old one running too ([#978](https://github.com/get2knowio/deacon/issues/978)); earlier builds of this release stopped it. To get rid of the old one, `deacon down --all` or `docker rm` it.
- **Two documents with identical content in one workspace.** `up --config b.json`, where `b.json` has the same content as a document that already has a container, used to report that other document's container. Now it creates a container of its own and leaves the other one running, as the reference CLI does. deacon now derives the container name from the workspace path and the document's path (the same `devcontainer.local_folder` + `devcontainer.config_file` pair the lookup uses) instead of from the workspace and the content, so containers deacon creates from now on get different names than before. Nothing looks a container up by its name, so existing containers are still found by their labels.
- **`up --override-config` no longer stops other containers in the workspace, whether it creates a container or reattaches to one** ([#978](https://github.com/get2knowio/deacon/issues/978)). That covers a second document's container (brought up with `--config`) and an `--override-config` container from before v0.6.0-rc.3. They keep running, as they do with the reference CLI. `deacon down --all` stops every container in the workspace.
- **`up` on a RUNNING Compose project now runs `initializeCommand` and the lifecycle** ([#968](https://github.com/get2knowio/deacon/issues/968)), as on the single-container path and in the reference CLI: `postAttachCommand` runs on every `up`, and hooks an earlier `up --skip-post-create` deferred run on the next one. Hooks the container already completed are still skipped by their in-container markers. A warm Compose `up` therefore makes a few `docker exec` calls it did not make before.
- **A Compose `build:` service with no Features is built with the configuration's `devcontainer.metadata`** ([#943](https://github.com/get2knowio/deacon/issues/943)), as the reference CLI builds it. A `devcontainer.metadata` `LABEL` written in the service's own Dockerfile (rather than on its base image) is replaced by that label whenever the configuration contributes to it, so a `remoteUser` or hook kept only there no longer applies. Put it on the base image, or in `devcontainer.json`.
- **A plain `down` also finds a container the reference CLI created** ([#941](https://github.com/get2knowio/deacon/issues/941)) when no state is recorded for the workspace: one with no `devcontainer.source` label whose `devcontainer.config_file` names this configuration, the container `up` would adopt. A container that names another source is still left alone.
- **A newline in a Compose `containerEnv` value now reaches the container as the two characters `\n`** ([#996](https://github.com/get2knowio/deacon/issues/996)), as it does from the reference CLI, and a carriage return as a space. deacon used to deliver real line breaks. A multi-line value such as a key or certificate now arrives flattened on the Compose path (the image and Dockerfile paths still deliver real newlines), and `up` prints one warning naming the affected variables. Run with `--strict` (or `DEACON_STRICT=1`, or `"strict": true` in settings) to keep the real newlines, or convert the `\n` back inside the container. A value holding another control character (such as 0x01) now fails `up` on the Compose path, as it does in the reference; it still works under `--strict`.
- **Compose devcontainers get a new project name** ([#997](https://github.com/get2knowio/deacon/issues/997)). deacon now names a Compose project the way the reference CLI does — `<workspace folder>_devcontainer` for the usual layout, lowercased and stripped to `a-z`, `0-9`, `-` and `_` — instead of `deacon_<folder>_<workspaceHash>_<configHash>`. The next `up` creates a new project next to the old one, and Compose's named volumes belong to a project, so the old volumes are not reused. They are not deleted either. `docker compose ls -a` shows the old `deacon_*` project; `docker compose -p <old name> down` removes its containers and network (`-v` also removes its volumes), and `docker run --rm -v <old volume>:/from -v <new volume>:/to alpine cp -a /from/. /to/` copies a volume's data into the new project. A project the reference CLI created for the workspace is now the same project deacon uses.

- **Behaviour that now matches the reference CLI and can change a script's result.** `read-configuration --container-id <id>` exits 1 when `<id>` names no container ([#960](https://github.com/get2knowio/deacon/issues/960)); drop a stale id, or use `--id-label`, which still reads the configuration when nothing matches. OCI Feature and Template references are lowercased before they are fetched, tag included ([#993](https://github.com/get2knowio/deacon/issues/993)); a registry tag that only exists in mixed case is no longer reachable, as it is not from the reference. `upgrade --feature` matches the declared Feature by id without its version ([#995](https://github.com/get2knowio/deacon/issues/995)). `templates apply` writes the template archive's modes filtered by the umask ([#977](https://github.com/get2knowio/deacon/issues/977)), so under umask `002` the scaffolded directories and substituted files are no longer group-writable. `outdated` prints the reference's aligned text table keyed by the id without its version, and leaves unknown fields out of its JSON instead of writing `null` ([#994](https://github.com/get2knowio/deacon/issues/994)); a script that split rows on ` | ` or tested a field for `null` should read the JSON and test for a missing key. A `--frozen-lockfile` refusal's `message` is now exactly `Lockfile does not exist.` or `Lockfile does not match.` ([#990](https://github.com/get2knowio/deacon/issues/990)).

- **Lifecycle hooks run in `/bin/sh -c`** ([#966](https://github.com/get2knowio/deacon/issues/966)). `up`, `run-user-commands` and `set-up` used to run each string-form hook in the user's shell as a login (and, under `up`, interactive) shell, so bash syntax worked on a bash-default image and every hook re-sourced the startup files. They now run `/bin/sh -c <command>` with the probed environment, as the reference CLI does. Write hooks in POSIX `sh`, or call `bash -c '…'` explicitly, or use the array form (`["bash", "-c", "…"]`).
- **`run-user-commands` and `set-up` probe with `userEnvProbe`** ([#964](https://github.com/get2knowio/deacon/issues/964)), default `loginInteractiveShell`, instead of always `loginShell`. Set `"userEnvProbe": "loginShell"` to keep the old probe.
- **`set-up` hooks get `remoteEnv` and no `containerEnv`** ([#957](https://github.com/get2knowio/deacon/issues/957), [#976](https://github.com/get2knowio/deacon/issues/976)), and the configuration's `remoteEnv` wins over `--remote-env` for the same name. A hook that read a `containerEnv` value on a container `set-up` adopts no longer sees it; move it to `remoteEnv`. On a container deacon created, `containerEnv` is part of the container's environment and nothing changes.
- **`set-up` hooks run in the remote user's home** when the configuration authors no `workspaceFolder` ([#967](https://github.com/get2knowio/deacon/issues/967)), not in `/`. Relative paths in such hooks now resolve under the home folder.
- **Compose devcontainers get `privileged`, `init`, `capAdd`, `securityOpt` and Feature entrypoints** ([#1065](https://github.com/get2knowio/deacon/issues/1065)). deacon used to warn about these on Compose and drop them; the primary service now gets them, from the configuration and from every Feature, as with the reference CLI. A Compose devcontainer that uses a Feature such as `docker-in-docker` now runs privileged, which is what that Feature asks for. To keep a service unprivileged, do not install a Feature that declares `privileged: true`.
- **A Feature written as `false`, `true` or a string, rather than an options object** ([#1006](https://github.com/get2knowio/deacon/issues/1006)). `"x": false` installs the Feature, as the reference CLI does: it is not a way to switch a Feature off. On a Feature that declares a `version` option, a bare `true`, `false` or string now sets that option (`VERSION="true"`, `VERSION="false"`, `VERSION="1.2"`), where deacon used to install with the declared defaults (or, for `true`/`false`, ignore the value). Write `{}` to install with the defaults, or `{"version": "…"}` to pick one. And a `false`, `true` or string value is a different Feature instance from a `{}` or object one, so when another Feature `dependsOn` it with `{}`, it now installs twice. Remove the entry to keep a Feature out.
- **`set-up --secrets-file` is refused** ([#1010](https://github.com/get2knowio/deacon/issues/1010)) with a usage error, exit 1, as in the reference CLI. `set-up` never read the file; drop the flag. `DEACON_SECRETS_FILE` in the environment is still accepted.
- **`run-user-commands` hooks see the `${devcontainerId}` `up` used** ([#959](https://github.com/get2knowio/deacon/issues/959)). Whatever an earlier `run-user-commands` hook created under the old id (a volume, a cache directory) is not reused; it is not deleted either.


- **`run-user-commands` hooks see the `${devcontainerId}` `up` used** ([#959](https://github.com/get2knowio/deacon/issues/959)). Whatever an earlier `run-user-commands` hook created under the old id (a volume, a cache directory) is not reused; it is not deleted either.

- **`image` beside a Dockerfile** ([#1033](https://github.com/get2knowio/deacon/issues/1033), [#1034](https://github.com/get2knowio/deacon/issues/1034)). A configuration that sets `image` and `dockerFile` (or `build.dockerfile`) now builds the Dockerfile and ignores `image`, as the reference CLI does. With `build.dockerfile` deacon used to build from `image`, so the image (and the container `up` creates) changes. Remove whichever property you did not mean; `--strict` refuses a document with both.
- **`build --no-cache` / `up --build-no-cache` pull the base image** ([#949](https://github.com/get2knowio/deacon/issues/949)), and a configured `build.cacheFrom` is now passed to the builder. A build that relied on a locally tagged base image that is not in any registry fails under `--no-cache` now, as it does with the reference CLI.
- **A `remoteUser`, `containerUser`, `waitFor` or `remoteEnv` that does not type is acted on** ([#1120](https://github.com/get2knowio/deacon/issues/1120)), as the reference CLI acts on it. `"remoteUser": 7` now runs every command as `7`, where deacon used the image's user or none. A `waitFor` that is not a string runs every lifecycle command. A string `remoteEnv` adds its characters as the variables `0`, `1`, … Write these as strings and objects, or pass `--strict` to have them rejected.
- **`down` reads the `extends` chain** ([#1120](https://github.com/get2knowio/deacon/issues/1120)), as `up` does, so a configuration whose base is missing now fails `down` with exit 1. Restore the base, or pass `--config` naming a document that loads.
- **`build.options: null` / `""` and unmatched `overrideFeatureInstallOrder` entries** ([#1037](https://github.com/get2knowio/deacon/issues/1037), [#1035](https://github.com/get2knowio/deacon/issues/1035)) warn instead of failing. Pass `--strict` to keep the old refusals.

- **Behaviour that now matches the reference CLI and can change a script's result.** `read-configuration --container-id <id>` exits 1 when `<id>` names no container ([#960](https://github.com/get2knowio/deacon/issues/960)); drop a stale id, or use `--id-label`, which still reads the configuration when nothing matches. OCI Feature and Template references are lowercased before they are fetched, tag included ([#993](https://github.com/get2knowio/deacon/issues/993)); a registry tag that only exists in mixed case is no longer reachable, as it is not from the reference. `upgrade --feature` matches the declared Feature by id without its version ([#995](https://github.com/get2knowio/deacon/issues/995)). `templates apply` writes the template archive's modes filtered by the umask ([#977](https://github.com/get2knowio/deacon/issues/977)), so under umask `002` the scaffolded directories and substituted files are no longer group-writable.

Containers that deacon v0.4.0 or earlier created through a symlinked workspace path carry the resolved path in their labels and in their workspace hash, so neither the lookup nor the old `configHash` listing found them. That has not changed: `up` creates a new container next to the old one, as it did from v0.5.0 on.

## Switching back

Configs Deacon did not rewrite still work with the reference CLI. Point your scripts at `devcontainer` again:

```bash
devcontainer up --workspace-folder .
```

Remove a Deacon-generated lockfile if you do not want the reference CLI to see it. Persisted trust and `settings.json` live under `~/.deacon/` and are ignored by the reference CLI.

## What this guide does not claim

No benchmark numbers. No Remo announcement. No statement that a platform in the support table is Primary. If the matrix and this file disagree, the matrix wins.
