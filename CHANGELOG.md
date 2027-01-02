# Changelog

All notable changes to **Deacon** are recorded here. Format based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); this project follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

The 1.0 release is being assembled across a series of PRs tracked in
[`docs/ROADMAP_TO_1.0.md`](docs/ROADMAP_TO_1.0.md).

## [Unreleased]

### Changed

- **An empty `remoteUser`, `containerUser`, `waitFor` or `shutdownAction` no longer hides the
  image's value** ([#1124](https://github.com/get2knowio/deacon/issues/1124)). The merge with
  the image's and Features' `devcontainer.metadata` skips a typed `""` for these properties, as
  the reference CLI does, so `"containerUser": ""` beside an image's `vscode` now creates the
  container as `vscode`, where deacon used `""`. An empty user is also read as no user, and an
  empty `waitFor` as the default phase, wherever deacon reads a configuration outside that
  merge. `otherPortsAttributes: {}` still wins, because an empty object is truthy in JavaScript.
  An `extends` overlay's `""` still replaces its base's value, and the result then meets the
  image-metadata merge like any configuration.
- **A Compose devcontainer's primary service runs as `containerUser`**
  ([#1122](https://github.com/get2knowio/deacon/issues/1122)). The override deacon hands
  `docker compose up` now writes the merged configuration's `containerUser` (image and Feature
  metadata included) as the service's `user:`, as the reference CLI does, so it overrides a
  `user:` in the compose file. deacon used to leave the service's own user in place. A numeric
  `containerUser` such as `"1000"` is written unquoted, as the reference writes it, and Compose
  rejects that (`user must be a string`); use a name, `uid:gid`, or `--strict`, which quotes it.

- **Commands act on a configuration value that does not type as the reference CLI does, and
  `down` and `config substitute` resolve `extends`**
  ([#1120](https://github.com/get2knowio/deacon/issues/1120)). A `remoteUser` or
  `containerUser` kept as written because it does not type (`"remoteUser": 7`) is now the user
  `up`, `exec`, `run-user-commands`, `set-up` and `build` run as, create as and install Features
  for, in JavaScript's string form (`7`), where deacon used no user from the configuration. A
  falsy one (`0`, `false`) still means no user. A `waitFor` that does not type runs every
  lifecycle command, with `--skip-non-blocking-commands` too. A `remoteEnv` or `portsAttributes`
  that does not type is merged with the image's metadata by `Object.assign`, as `containerEnv`
  already was (#954). So a string `"ab"` becomes the names `0` and `1` beside the image's, in
  `mergedConfiguration` and in the environment of every command; `up` fails on an object value
  in it. `down` and `config substitute` used to read only the named document. They now read its
  `extends` chain, so a mistake in a base is reported, a missing base is an error, and
  `config substitute` prints the merged configuration. `--strict` still rejects every such
  value at load.

- **An object-form mount passes only `type`, `source` and `target` to Docker, as the reference
  CLI does.** Any other key — `readonly`, `consistency`, a Docker option — is dropped, for a
  configuration's and a Feature's object mounts alike, with one warning at load. When the dropped
  key is `readonly: true` the warning says the mount is **writable**. Write the mount as a string
  (`"type=bind,source=…,target=…,readonly"`) to keep those options; `--strict` / `DEACON_STRICT`
  refuses the object form with extra keys, as the spec's schema does (`Mount` allows only the three).
  A Feature object mount with a boolean `readonly` used to fail outright ("Mount object values must
  be strings"); it now takes the same shape.
- **`forwardPorts`, `portsAttributes`, `otherPortsAttributes` and `hostRequirements` are
  variable-substituted** ([#1110](https://github.com/get2knowio/deacon/issues/1110)), as in the
  reference CLI. A `${localEnv:…}`, `${localWorkspaceFolderBasename}` or
  `${containerWorkspaceFolder}` in them used to reach `read-configuration`'s output, `up` and
  the strict checks as literal text. Only string values change: a `portsAttributes` key stays as
  written, a number stays a number, and a string that substitutes to digits stays a string, all
  as the reference does. The schema checks on these properties (#1019, #1020) and the warning
  about a `portsAttributes` port missing from `forwardPorts` now judge the substituted value, so
  a template can be valid or draw a warning (or, under `--strict`, an error) by what it becomes.
  `mergedConfiguration` also reports a string `hostRequirements.cpus` as the reference does
  (`"2"` becomes `2`), where deacon reported `0`.

- **A templated `onAutoForward` is judged after substitution, and `extends` merges templated
  values by what they substitute to** ([#1114](https://github.com/get2knowio/deacon/issues/1114)).
  `portsAttributes.<port>.onAutoForward` and `otherPortsAttributes.onAutoForward` written as
  `"${localEnv:X}"` used to fail typing before substitution: one spurious `unknown variant`
  warning by default, and a rejection under `--strict` whatever `X` held. A value that
  substitutes to a valid action is now typed with no warning in either mode. One that names no
  action is kept as written, as the reference keeps it, with one warning (an error under
  `--strict`). Across an `extends` chain, `hostRequirements` now takes each resource's maximum
  of the substituted values. A template used to count as zero, so the other document's smaller
  value won or the key disappeared. A later document's templated `userEnvProbe` or
  `onAutoForward` now wins over an earlier literal, which used to be kept.

- **A configuration value that does not type merges with the image's metadata as the reference
  merges it, and every command that loads a configuration reports the same findings**
  ([#1118](https://github.com/get2knowio/deacon/issues/1118)). Beside an image whose
  `devcontainer.metadata` types `remoteUser`, `shutdownAction`, `init` or `overrideCommand`, a
  configuration value kept as written because it does not type (`"remoteUser": 7`) used to lose
  to the image's. It now follows the reference CLI's `mergeConfiguration`: a truthy value wins
  and a falsy one is skipped, a wrong-typed `init` / `privileged` counts as true or false, and a
  wrong-typed `overrideCommand` / `updateRemoteUserUID` is ignored. This applies to
  `mergedConfiguration`, `up`, `set-up`, `exec` and `run-user-commands`. `down`, `outdated`,
  `features resolve-dependencies` and `config substitute` now run the checks that follow
  variable substitution, as the other commands do, so they too report a literal `onAutoForward`
  outside the enum (one warning, an error under `--strict`, which `down` honours as it already
  did for the other findings).

- **An unknown `onAutoForward` no longer costs the rest of `portsAttributes`, and a value an
  `extends` overlay sets aside wins over the base's** ([#1116](https://github.com/get2knowio/deacon/issues/1116)).
  A literal `onAutoForward` outside the enum (`"bogus"`) used to fail typing, so the whole
  `portsAttributes` or `otherPortsAttributes` was set aside and `up` lost every port's attributes,
  labels included. Now only that value is unrecognized: it is echoed as written, as the reference
  CLI echoes it, no action is taken for it, and it draws one warning naming it
  (`` `portsAttributes.3000.onAutoForward`: "bogus" is not one of … ``), an error under `--strict`.
  A value that is not a string is still a typing error. Across `extends`, a top-level property
  that a later document sets aside because it does not type (`"forwardPorts": "3000"`,
  `"shutdownAction": 5`) used to lose to an earlier document's typed value; the later document
  now wins for every such property, as it does for typed values, and two set-aside values are no
  longer deep-merged. Each set-aside value still draws its warning, and `--strict` still rejects it.

- **`up`, `build` and `features resolve-dependencies` check `devcontainer-lock.json` the way
  `outdated` does** ([#1029](https://github.com/get2knowio/deacon/issues/1029)). These commands
  read the lockfile only for its `integrity` pins, as the reference CLI does, so a lockfile that
  `outdated --strict` refused could still drive `up --strict` without a word, and an entry that
  had lost its `integrity` silently installed that Feature unpinned. They now hold the file to
  the spec's shape with the same check `outdated` makes: no object `features`, an entry with no
  `integrity`, or an entry whose `version`, `resolved` or `dependsOn` is invalid. By default
  deacon pins exactly as before and prints one warning on stderr naming the file and the
  problem. Under `--strict` / `DEACON_STRICT` the run fails before anything is fetched. Unparseable
  JSON and a malformed `integrity` still fail in both modes, and `--no-lockfile` and
  `--frozen-lockfile` are unchanged. `features resolve-dependencies` now reads the lockfile
  before it fetches any Feature.

- **User-visible: a host `initializeCommand`'s output is shown on stderr**
  ([#1101](https://github.com/get2knowio/deacon/issues/1101)), as in the reference CLI. deacon
  used to capture it and drop it, on success and on failure, so a failing hook gave no clue why.
  The string and array forms now stream the command's stdout and stderr live to deacon's stderr
  under `Running the initializeCommand from devcontainer.json...`; each entry of the object form
  is written in one block, under `Running '<name>' from initializeCommand...`, when that entry
  finishes, so parallel entries never interleave. Lines are redacted like the container-side
  hooks' output. stdout stays the single result document, and the exit code and error message
  are unchanged.

- **User-visible: an `image:` Compose service extended with Features is built through Compose**
  ([#1082](https://github.com/get2knowio/deacon/issues/1082)), as in the reference CLI. `up` and
  `build` used to build its Feature-extended image with the single-container builder and point the
  service at it from the start override alone. They now write a build override
  (`docker-compose.devcontainer.build-<ms>.yml`) naming `image: vsc-<folder>-<sha256>`, the merged
  `Dockerfile-with-features` over `FROM <image> AS dev_container_auto_added_stage_label`, an empty
  context (`<user-data-folder>/empty-folder`) and the Feature contexts, and run
  `docker compose build`, so the container's `com.docker.compose.project.config_files` names the
  project's file, the build override and the start override. The image name is unchanged. The
  Feature install users (`_REMOTE_USER`, `_CONTAINER_USER`) and the user the Feature stage
  restores now fall back to the base image's `USER` and `devcontainer.metadata` on every
  Dockerfile-shaped Feature build whose Dockerfile names no `USER`, as the reference's do; they
  used to be left unset there, and the stage restored `root`.

- **User-visible: containers start with the reference CLI's keep-alive script**
  ([#1084](https://github.com/get2knowio/deacon/issues/1084)), on single containers and Compose
  services alike: `echo Container started`, `trap "exit 0" 15`, one line per Feature entrypoint,
  `exec "$@"`, then `while sleep 1 & wait $!; do :; done` (`/bin/sh -c … -`; in the Compose
  override, with `$` doubled). `docker logs` now starts with `Container started`, and the
  container's `Config.Entrypoint`/`Config.Cmd` are the reference's. `docker stop` still ends the
  container in about 0.15 s with exit 0, on Alpine and Debian. Consequences:
  - Feature entrypoints run as lines of that script, verbatim, and no longer through
    `~/.deacon/entrypoints/<workspace hash>/entrypoint-wrapper.sh`, which is no longer written or
    bind-mounted. A failing entrypoint no longer stops the ones after it, as in the reference.
  - With `overrideCommand: false` a single container still gets `--entrypoint /bin/sh` and the
    script, followed by the image's own Entrypoint and Cmd for `exec "$@"` to run, as in the
    reference; deacon used to start the image's entrypoint directly.
  - The script no longer prepends a standard `PATH`, so a `containerEnv` that removes `/bin` and
    `/usr/bin` from `PATH` stops the container (`sleep: not found`), as it does under the reference.
  - On Compose a Feature entrypoint is inserted as the reference inserts it, so Compose
    interpolates a `$` in it, and deacon warns once when that changes one; `--strict` escapes it
    so the shell receives the text as written, which is what the single-container path delivers.

  This reverses the documented choice to keep deacon's own script (`sleep infinity || tail -f
  /dev/null`, trapping `TERM INT`) because its measured behaviour was equal.

- **User-visible: Compose overrides are files in the user-data folder, and a stopped project
  reuses them** ([#1080](https://github.com/get2knowio/deacon/issues/1080)), as in the reference
  CLI. `up` and `build` used to pipe each override they layer over a workspace's Compose files to
  Compose on stdin (`-f -`). They now write them to `<--user-data-folder>/docker-compose/` (without
  the flag, `<temp dir>/devcontainercli-<user>/docker-compose/`) as
  `docker-compose.devcontainer.build-<ms>.yml` and
  `docker-compose.devcontainer.containerFeatures-<ms>-<uuid>.yml`, and pass them with `-f <path>`,
  so the container's `com.docker.compose.project.config_files` label names them. An `up` that
  finds the project stopped reads that label and, when the files it names still exist, starts the
  project with `up -d --no-recreate` over them; otherwise it starts the existing containers as
  before. The files are not cleaned up, as the reference does not clean up its own. This reverses
  the choice recorded on 2026-08-03 to keep stdin delivery.
  The `docker-compose/` folder is set to 0700 and each override file is created 0600, because
  the start override carries the service's `environment:` (which can hold `${localEnv:…}` values)
  and the folder may already exist at 0755 from the reference CLI.
- **Faster `run-user-commands`, `set-up` and `up`: the lifecycle completion-marker checks share one
  shell in the container**, as the reference CLI's `shellServer` does, instead of one `docker exec`
  per hook (about 80 ms each on a local engine). With four marker-gated hooks, `run-user-commands`
  goes from 12 engine calls to 7 and `set-up` from 13 to 9; `run-user-commands` also inspects the
  container once where it inspected it four times. Nothing the hooks see or print changes.
- **User-visible: a Feature value of `false`, `true` or a string is kept as written**
  ([#1006](https://github.com/get2knowio/deacon/issues/1006)), as in the reference CLI. `false` is a
  different Feature instance from `{}`, so `"x": false` plus another Feature's `dependsOn: {"x": {}}`
  installs `x` twice (was: once), in `features resolve-dependencies`, `read-configuration` and
  `up`/`build` alike, and a string `"1.2"` is likewise a different instance from `{"version": "1.2"}`; and `false` installs the Feature (it never skipped it). On a Feature that
  declares a `version` option, a bare `true`/`false`/string sets that option, so `"x": false` installs
  with `VERSION="false"` and `"x": "1.2"` now reaches `up`/`build` as `VERSION="1.2"` (it used to
  be dropped there). `read-configuration` now uses the shared option conversion.
- **User-visible: `set-up` refuses `--secrets-file`**
  ([#1010](https://github.com/get2knowio/deacon/issues/1010)) with a usage error (exit 1), as the
  reference does; it used to accept and ignore it. `DEACON_SECRETS_FILE` is not refused.
- **Faster Compose `up`: the project's configuration is rendered once.** `up` read the
  `docker compose … config --format json` document six times — for the external volumes, the
  profiles, the service's build plan, its shape, its `user:` and its entrypoint — each a full
  Compose start-up;
  it now renders it once per distinct invocation, plus once to name the project, as the reference
  CLI does. `up` also inspects the image once for its metadata merge and its
  `devcontainer.metadata` label, where it inspected it twice. A Compose `up` goes from 21 engine
  calls to 15, an image `up` from 13 to 12.
- **User-visible: a relative `--docker-path` / `--docker-compose-path` is resolved against
  the directory deacon was run from, once, and every engine call runs that binary**
  ([#951](https://github.com/get2knowio/deacon/issues/951)). It used to name a different
  binary per call: the cwd one for most calls, the workspace folder's for `buildx build` and
  every `docker compose` call. The reference resolves both against the workspace folder;
  deacon deliberately does not, so that a repository cannot supply the program that runs on
  the user's machine. A bare name (`docker`, `podman`, `docker-compose`) is still looked up
  on `PATH`, as in the reference.
- **User-visible: Compose falls back to `--docker-compose-path` when the engine has no Compose
  plugin** ([#951](https://github.com/get2knowio/deacon/issues/951)), as the reference does:
  `<docker> compose version --short` is tried once per run, and when it fails every Compose
  call runs `--docker-compose-path` (default `docker-compose`) with no `compose` subcommand and
  no `--docker-arg` values. deacon used to ignore the flag and fail with `Docker compose
  command failed` when the plugin was missing. When neither answers, the error names both
  attempts.
- **User-visible: Features referenced by a direct `https://…/devcontainer-feature-<id>.tgz` URL
  are downloaded and installed** ([#992](https://github.com/get2knowio/deacon/issues/992)), as the
  reference CLI and the Features distribution spec do (was: the URL was parsed as an OCI reference
  and failed with a registry 404). The lockfile records such a Feature under its URL, with the URL
  as `resolved` and the archive's `sha256` as `integrity`, and a locked `integrity` the download
  does not have fails the Feature. `GITHUB_TOKEN` is sent only to `github.com`/`api.github.com`.
- **User-visible: `outdated` reports what the reference reports**
  ([#994](https://github.com/get2knowio/deacon/issues/994)). `wanted` is the newest published
  version the declared tag allows (no longer the tag text when the registry lists nothing that
  satisfies it), `current` is the locked version or else `wanted`, and a field that is not known is
  left out of the JSON instead of being `null` — an entry can be `{}`. Keys the reference cannot
  read as OCI references are skipped (a legacy bare id such as `terraform`, as well as local paths
  and tarball URLs). The text report is the reference's aligned table
  (`Feature  Current  Wanted  Latest`, two-space columns) keyed by the id without its version, in
  place of deacon's `Feature | Current | Wanted | Latest` rows. With the registry unreachable
  `--fail-on-outdated` therefore finds nothing to compare and exits 0.
- **User-visible: `--frozen-lockfile` refusals are the reference's sentences**
  ([#990](https://github.com/get2knowio/deacon/issues/990)): the result document of `up` and
  `build` carries exactly `Lockfile does not exist.` or `Lockfile does not match.` as `message`,
  with the reference's description, and the explanation (which file, which Features differ) goes
  to stderr as a warning. An empty lockfile under `--frozen-lockfile` is `Lockfile does not
  match.` (was a read failure).
- **User-visible: a Compose devcontainer gets the configuration's and the Features'
  `privileged`, `init`, `capAdd`, `securityOpt` and Feature `entrypoint`s**
  ([#1065](https://github.com/get2knowio/deacon/issues/1065)). `up` used to warn that these
  "must be defined in docker-compose.yml" and apply none of them, so `docker-in-docker` could
  not start its daemon on Compose. They now go into the override deacon hands `compose up`,
  as the reference CLI does, and a Feature's `entrypoint` runs in the keep-alive wrapper
  before the service's own entrypoint and command. `runArgs` are still ignored on Compose.
- **User-visible: each lifecycle command is announced on stderr**
  ([#998](https://github.com/get2knowio/deacon/issues/998)) with the reference CLI's
  `Running the postCreateCommand from devcontainer.json...` (or `Running <name> of
  <hook> from Feature '<id>'...` for a named command), under `up`, `run-user-commands` and
  `set-up`.
- **User-visible: a newline in a Compose `containerEnv` value reaches the container as the two
  characters `\n`, as the reference CLI delivers it**
  ([#996](https://github.com/get2knowio/deacon/issues/996)). deacon now writes each
  `environment:` entry of the Compose override exactly as the reference does
  (`- 'KEY=value'`, the value's newlines replaced by `\n` and `$` and `'` doubled), so Compose
  reads it as the reference's: a carriage return arrives as a space, a tab or backslash
  verbatim, and another control character such as 0x01 fails `up`. When a value holds a
  line break deacon prints one warning naming the variables and recommending `--strict`.
  Under `--strict` / `DEACON_STRICT` deacon keeps its earlier rendering and delivers real
  newlines, as the image path does. The image and Dockerfile paths are unchanged.
- **User-visible: a failed `build` reports the command that failed, as the reference CLI
  does** ([#1061](https://github.com/get2knowio/deacon/issues/1061)). When the builder exits
  non-zero, the JSON result's `message` is now `Command failed: <cmd> <args>` and its
  `description` `An error occurred building the image.` (Dockerfile configurations) or
  `An error occurred building the container.` (image reference with Features). It was
  `Docker CLI error: Docker build failed: <builder stderr>` with no `description`. The builder's
  output is still streamed, and the text-mode diagnostic on stderr still ends with
  `Docker build failed: <builder stderr>`.
- **User-visible: a failed image build during `up` reports the command that failed, as the
  reference CLI does** ([#1062](https://github.com/get2knowio/deacon/issues/1062)). The JSON
  result's `message` is now `Command failed: <cmd> <args>` and its `description` names the stage:
  `An error occurred building the image.` (Dockerfile configurations, with or without Features),
  `An error occurred building the Docker Compose images.` (Compose configurations) or
  `An error occurred setting up the container.` (an image extended with Features). It was
  `message: "Docker CLI operation failed"` with the builder's whole stderr as the `description`.
  The builder's output is still streamed to stderr. Only the builder exiting non-zero changes;
  every other Docker failure is reported as before.
- **User-visible: lifecycle hooks run as `/bin/sh -c <command>`**
  ([#966](https://github.com/get2knowio/deacon/issues/966)). `up`, `run-user-commands` and
  `set-up` used to run each string-form hook in the detected shell (the user's `$SHELL`,
  else zsh/bash/sh) with login and interactive flags taken from `userEnvProbe`
  (`/bin/bash -l -i -c` under `up`). They now run it the way the reference CLI does:
  `/bin/sh -c`, no login or interactive flags, with the probed environment passed in. A hook
  that uses bash syntax on a bash-default image (`[[ … ]]`, arrays, `source`) now fails as it
  does under the reference, and startup files are no longer sourced again inside each hook.
- **User-visible: `run-user-commands` and `set-up` follow `userEnvProbe`**
  ([#964](https://github.com/get2knowio/deacon/issues/964)). Both used a login shell (`-lc`)
  for the environment probe whatever the configuration said. They now use the merged
  configuration's `userEnvProbe`, else `--default-user-env-probe` (default
  `loginInteractiveShell`, `-lic`), and make no probe for `none`, as `up` and `exec` already
  did. Variables an interactive rc file exports now reach these commands' hooks.
- **User-visible: `set-up` hands its hooks `remoteEnv`, not `containerEnv`**
  ([#957](https://github.com/get2knowio/deacon/issues/957),
  [#976](https://github.com/get2knowio/deacon/issues/976)). The hooks get `--remote-env` with
  the configuration's `remoteEnv` over it (`${localEnv:…}` and `${containerEnv:…}` resolved),
  so the configuration's value wins for a name both set, as in `run-user-commands` and the
  reference. `containerEnv`, a create-time property `set-up` never applies, is no longer
  exported to them.
- **User-visible: `set-up` runs hooks in the remote user's home when `workspaceFolder` is
  unauthored** ([#967](https://github.com/get2knowio/deacon/issues/967)), was `/`. A Compose
  configuration without `workspaceFolder` still uses `/`, as the reference does.
- **User-visible: `run-user-commands` hooks see the `${devcontainerId}` `up` stamped**
  ([#959](https://github.com/get2knowio/deacon/issues/959)): the hash of
  `{devcontainer.local_folder, devcontainer.config_file}` (or of `--id-label`), not of the
  workspace label alone. A resource a hook keyed on the old id under `run-user-commands` is
  not reused afterwards; nothing is deleted.
- **User-visible: a Dockerfile beside `image` is built, as the reference CLI does**
  ([#1033](https://github.com/get2knowio/deacon/issues/1033),
  [#1034](https://github.com/get2knowio/deacon/issues/1034)). A configuration that sets
  `image` and a top-level `dockerFile` used to fail every subcommand with `Cannot specify
  both 'image' and 'dockerFile' - choose one`; one that set `image` and `build.dockerfile`
  silently built from the image. Both are now Dockerfile configurations (the reference's
  `isDockerFileConfig`): `build` and `up` build the Dockerfile and ignore `image`, with one
  warning, and `read-configuration` echoes both. `--strict` refuses either document (the
  schema's root `oneOf`).
- **User-visible: `build.options` of `null` or `""` means no options**
  ([#1037](https://github.com/get2knowio/deacon/issues/1037)), with one warning, where it
  used to fail the build. Every other non-array shape still fails. `--strict` keeps the
  refusal.
- **User-visible: an `overrideFeatureInstallOrder` entry that names no Feature in the set is
  ignored** ([#1035](https://github.com/get2knowio/deacon/issues/1035)), with one warning,
  where it used to fail with `does not exist in feature set`. An OCI entry is still fetched,
  as the reference does, and one that cannot be fetched fails with `Feature '<id>' in
  'overrideFeatureInstallOrder' could not be processed.` `--strict` keeps the refusal.
- **User-visible: `build --no-cache` / `up --build-no-cache` add `--pull` and drop
  `--cache-from`, and `build.cacheFrom` reaches the builder**
  ([#949](https://github.com/get2knowio/deacon/issues/949)). On a Dockerfile configuration
  `--no-cache` now also passes `--pull` (when BuildKit runs the build or no Feature stage is
  built) and no `--cache-from`, so the base image is fetched fresh. Without it, the
  configuration's `build.cacheFrom` (string or array) follows the CLI's `--cache-from`s.
- **User-visible: `build` no longer warns about `hostRequirements.gpu`**
  ([#973](https://github.com/get2knowio/deacon/issues/973)). `build` creates no container, so
  it no longer reports `GPU: required, not available` (which it printed even on a GPU host);
  `up` decides the GPU when it creates the container, as before.
- **User-visible: a command-line usage error exits 1, and every option takes the reference
  CLI's spellings** ([#983](https://github.com/get2knowio/deacon/issues/983)). The camelCase
  name (`--workspaceFolder`, `--skipFeatureAutoMapping`), a boolean followed by `true`/`false`
  (`--push true`, `--push=false`) and a bare valued boolean (`--mount-workspace-git-root`)
  all parse, as they do under the reference's yargs parser. A `--no-` negation
  (`--no-push`) does not: the reference turns yargs' negation off, so it is an unknown
  argument on both.
  A usage error exits 1 (was clap's 2); `--help`, `--version` and
  `outdated --fail-on-outdated` are unchanged.
- **User-visible: a Feature whose manifest cannot be fetched fails with the reference CLI's
  sentence** ([#991](https://github.com/get2knowio/deacon/issues/991)). `Could not resolve
  Feature '<id>'.  Ensure the Feature is published and accessible from your current
  environment.`, followed by the registry's answer in parentheses, after the reference's
  warning that suggests `docker login`. It used to be `Authentication error: Failed to
  authenticate for manifest: …` or `Failed to download manifest: …`.
- **User-visible: a warm `up` on a running Compose project goes through the lifecycle**
  ([#968](https://github.com/get2knowio/deacon/issues/968)). It used to return without any
  `docker exec`, so `postAttachCommand` never ran on a second `up`, hooks deferred by
  `up --skip-post-create` never ran, `initializeCommand` was skipped and no state was
  recorded for `down` ([#941](https://github.com/get2knowio/deacon/issues/941)). It now takes
  the reattach path a stopped project takes, without starting anything, as the reference CLI
  does; completed hooks are still skipped by their in-container markers.
- **User-visible: `up --override-config` stops no other container of the workspace**
  ([#978](https://github.com/get2knowio/deacon/issues/978)). A reattaching
  `up --override-config` stopped a sibling `--config` document's container and an override
  container from a deacon before v0.6.0-rc.3. The workspace-wide supersede scope is gone; every
  sweep is pinned to the document, and the reference stops nothing on `up`.
- **User-visible: a plain `down` finds a container the reference CLI created**
  ([#941](https://github.com/get2knowio/deacon/issues/941)) when no state is recorded: one with
  no `devcontainer.source` whose `devcontainer.config_file` names this configuration, which is
  what `up` adopts.
- **A Compose `build:` service with no Features is built with `devcontainer.metadata`**
  ([#943](https://github.com/get2knowio/deacon/issues/943)) by `up`, as by `build` and the
  reference; its container inherits the label instead of getting one stamped. The
  configuration used for the lifecycle and the result document is read from that label, as
  the reference reads it. So a `devcontainer.metadata` `LABEL` written by the service's own
  Dockerfile (not by its base image) now counts only when the configuration contributes
  nothing to the label; otherwise it is replaced, as in the reference. Metadata on the base
  image is kept either way.
- **No "created from an earlier version of this configuration" warning for a container the
  reference CLI created** ([#942](https://github.com/get2knowio/deacon/issues/942)), on `up`
  (single and Compose) and `exec`. Only a `devcontainer.configHash` that is present and
  differs is stale.
- **User-visible: an object in `forwardPorts`, or an object `containerEnv` value, fails `up`**
  ([#955](https://github.com/get2knowio/deacon/issues/955)), before anything is created, as
  the reference CLI's `up` fails with `Cannot convert object to primitive value`. An object
  anywhere in `forwardPorts` (`{"a": 3000}`, `[{"a": 1}]`, `[[3000, {"a": 1}]]`) also fails
  `read-configuration --include-merged-configuration`. deacon used to warn and continue. A
  plain `read-configuration` still exits 0, as the reference's does.
- **User-visible: `templates apply` accepts any option value, as the reference CLI does**
  ([#1036](https://github.com/get2knowio/deacon/issues/1036)). An option the template does not
  declare, a value outside a declared `enum` and a non-`true`/`false` value for a boolean option
  are substituted as given with one warning each, and an option with no value and no default
  becomes the empty string (was: exit 1, nothing written). An unset boolean option whose default
  is `false` now substitutes as the empty string, as in the reference (was `false`). Under
  `--strict` the out-of-`enum` and non-boolean values are still refused, as the templates spec
  forbids them.
- **User-visible: `templates apply` writes the template's own file modes**
  ([#977](https://github.com/get2knowio/deacon/issues/977)). Directories and files take the
  mode the template archive records, filtered by the umask, as the reference does: under umask
  `002` that is `755`/`644`, where deacon wrote `775`/`664`, and a templated executable keeps
  its execute bit. Unix only.
- **User-visible: OCI Feature and Template references are lowercased before they are fetched**
  ([#993](https://github.com/get2knowio/deacon/issues/993)), as the reference CLI does, tag
  included. `ghcr.io/codspace/dependson/A:2` now resolves instead of failing with 404. Lockfile
  keys keep the id as written.
- **User-visible: `upgrade --feature` matches a declared Feature by its id without version**
  ([#995](https://github.com/get2knowio/deacon/issues/995)), as the reference does:
  `--feature ghcr.io/x/foo --target-version 2` rewrites a declared `ghcr.io/x/foo:1` to
  `ghcr.io/x/foo:2` (was: `Feature … was not found`).
- **User-visible: `read-configuration --container-id <id>` fails when `<id>` names no
  container** ([#960](https://github.com/get2knowio/deacon/issues/960)): exit 1, `Dev container
  not found.`, nothing on stdout, as the reference does (was exit 0 with the configuration).
  An `--id-label` that matches nothing still reads the configuration.
- **`build` reports a variable lookup with no name bare**
  ([#956](https://github.com/get2knowio/deacon/issues/956)): the result document's `message`
  is the reference's sentence with no `Configuration error: ` prefix, as on the other
  subcommands.
- **User-visible: a missing configuration fails every subcommand with the reference CLI's
  sentence** ([#988](https://github.com/get2knowio/deacon/issues/988)). `Dev container config
  (<path>) not found.`, bare (no `Configuration error: ` prefix), naming `--config` when given
  and otherwise `<workspace>/.devcontainer/devcontainer.json`. This now also covers a
  `--workspace-folder` that does not exist, which used to say `Failed to resolve workspace
  path '…': path does not exist or cannot be accessed` (`up`, `exec`, `build`,
  `run-user-commands`, `read-configuration`); `up` used to say `No devcontainer.json found in
  workspace`, and the others `Configuration file not found: …`. A configuration's missing
  Dockerfile, which shared that error and so was called a configuration file, now says
  `Dockerfile (<path>) not found.`, the reference's own sentence for it
  (`singleContainer.ts`). Exit codes are unchanged (1).
- **User-visible: `build`'s flag refusals use the reference CLI's sentences**
  ([#989](https://github.com/get2knowio/deacon/issues/989)). A Compose configuration with
  `--platform` or `--push` says `--platform or --push not supported.`, with `--output`
  `--output not supported.`, and with `--cache-to` `--cache-to not supported.` (was `Cannot
  use <flag> with Docker Compose configurations`). `--push` with `--output` says `--push true
  cannot be used with --output.` (was `Cannot use both --push and --output`). A
  classic-builder build with `--platform` or `--push` says `--platform or --push require
  BuildKit enabled.` (was `BuildKit is required for <flag>`); the `description` still names
  why the builder is classic. The strict-only `--output`/`--cache-to` refusals say
  `<flag> requires BuildKit enabled.` The refusals now follow the configuration load, in the
  reference's order (`--push`/`--output`, then Compose, then BuildKit), so a missing
  configuration is reported as one whatever the flags, and a Compose configuration with
  `--buildkit never --platform` gets the Compose refusal. `--push` also takes an optional
  value, `--push true` / `--push false`, as the reference's boolean option does (the general
  spelling question is [#983](https://github.com/get2knowio/deacon/issues/983)).
- **User-visible: a three-part Feature id with no registry host is now a GitHub Releases
  Feature, as in the reference CLI** ([#1012](https://github.com/get2knowio/deacon/issues/1012)).
  A `features` key such as `codspace/myfeatures/helloworld` or
  `codspace/myfeatures/helloworld@v0.0.8` — three segments, the first with no `.`, no `:`
  and not `localhost` — is the deprecated GitHub Releases form. deacon used to fetch it
  from `ghcr.io`, which failed with an authentication error for every such Feature. It now
  does what the reference does: it warns `Could not resolve Feature manifest for '…'`,
  then downloads `https://github.com/<owner>/<repo>/releases/latest/download/<feature>.tgz`
  (or `…/releases/download/<tag>/…` for `@tag`), then the v1 collection
  `devcontainer-features.tgz`, and installs it — a v1 collection through its own
  `install.sh` with the `_BUILD_ARG_*` options in `devcontainer-features.env`. With
  `GITHUB_TOKEN` set it asks the GitHub API for the asset first, as the reference does.
  A failure reads `Failed to fetch tarball for '…' after attempting 2 possibilities.`
  This applies to `up`, `build`, `read-configuration`, `upgrade` and
  `features resolve-dependencies` (which, like the reference, classifies the id without
  downloading it). A key that relied on the old implicit `ghcr.io` (for example
  `devcontainers/features/node`) must now name the registry
  (`ghcr.io/devcontainers/features/node`).
  **Security:** these downloads cannot be integrity-pinned. A release asset has no digest,
  the lockfile does not record the Feature (the reference's does not either), and its
  content can change under the same tag. The download is HTTPS-only, goes only to
  `github.com` / `api.github.com` and the HTTPS hosts GitHub redirects to, and sends
  `GITHUB_TOKEN` only to the two GitHub hosts. deacon prints a second warning saying the
  Feature came from this deprecated, unpinnable source. `--strict` / `DEACON_STRICT`
  refuses these ids, citing the spec (`devcontainer-features.md:53`,
  `devcontainer-lockfile.md:32`).
- **User-visible: create-time lifecycle hooks and the dotfiles install run again on a
  new container** ([#944](https://github.com/get2knowio/deacon/issues/944)). After
  `docker rm -f`, `down --remove` or `up --remove-existing-container`, the next `up` runs
  `onCreateCommand`, `updateContentCommand` and `postCreateCommand` and installs the
  dotfiles on the new container, as the reference CLI does. deacon used to skip them,
  because it also gated on host-side records under
  `~/.deacon/state/<workspace hash>/`, keyed by workspace, which outlived the container.
  The only gate now is the reference's own markers inside the container (#895), so a
  second `up` on the SAME container still skips them. The host records are still written
  but nothing reads them; `down` and `--remove-existing-container` no longer touch them.
  A create-time hook that is not idempotent against a persistent volume (seeding a
  database, appending to a file) now runs again on every new container, as it does under
  the reference. A hook interrupted midway is not retried by the next `up` on the same
  container, also as in the reference (its marker is written before the hook). This
  reverses three older deacon decisions: the CLAUDE.md "Verified Non-Bug" that markers
  survive `down && up` for resume workflows, #280's rationale for keying markers by
  workspace, and #117's clearing of them on `--remove-existing-container`.

- **User-visible: the result document on stdout may now contain declared secret
  values, unless you run in strict mode**
  ([#1009](https://github.com/get2knowio/deacon/issues/1009), PR
  [#1011](https://github.com/get2knowio/deacon/pull/1011)). The reference CLI masks
  `--secrets-file` values only in its log stream; its `up` result on stdout (for
  example `configuration` and `mergedConfiguration` under `--include-configuration`)
  prints them as they are. deacon used to mask that document too. It now matches the
  reference by default for `up`, `build` and `read-configuration`. Logs, diagnostics
  and hook output on stderr are masked exactly as before. `--strict` /
  `DEACON_STRICT` keeps masking the stdout document; `--no-redact` still turns every
  surface off. If you store or forward the stdout of `deacon up` and your
  configuration or image names contain secret values, use `--strict`.

- **Breaking: a Compose devcontainer's project name now matches the reference CLI's**
  ([#997](https://github.com/get2knowio/deacon/issues/997)). A configuration that names no
  project used to get `deacon_<folder>_<workspaceHash>_<configHash>`; it now gets what
  `devcontainer up` and the VS Code Dev Containers extension give it —
  `<workspace folder>_devcontainer` for the usual `.devcontainer/docker-compose.yml` layout
  (the folder name lowercased and stripped to `a-z`, `0-9`, `-` and `_`), else the compose
  file's directory name — after `COMPOSE_PROJECT_NAME` from the environment, from the
  workspace folder's `.env`, and an authored `name:` in the compose files, in the
  reference's order. Those values now go through the same lowercase-and-strip step, as in
  the reference. Compose prefixes containers, networks and named volumes with the project
  name, so **an existing deacon Compose devcontainer comes up as a new project, and its old
  named volumes (a database, say) are not reused**. Nothing is deleted: the old project and
  its volumes stay as they were, and `up` no longer looks for them or warns about them.
  To clean up, `docker compose -p <old name> down` (add `-v` to delete its volumes); to
  carry data over, copy each volume, e.g.
  `docker run --rm -v <old name>_db-data:/from -v <new name>_db-data:/to alpine cp -a /from/. /to/`.
  `docker compose ls -a` lists the old `deacon_*` names. As a result, deacon and the
  reference CLI now share one project for the same workspace.
- **User-visible: `up` gives a container a GPU only when its configuration asks for
  one.** Until now `up` ran `docker info` on every invocation and, on a host with the
  NVIDIA container runtime, created EVERY container with `--gpus all`, including
  configurations that never mention a GPU. Now, as in the reference CLI, a configuration
  without `hostRequirements.gpu` (or with `"gpu": false`) gets no GPU, and nothing is
  probed. If you relied on the old behavior, add `"hostRequirements": {"gpu": true}` (or
  `"optional"`) to `devcontainer.json`. `--gpu-availability all` no longer adds a GPU on
  its own: as in the reference, it only says a GPU is available (so nothing is probed) for
  a configuration that asks for one. A configuration that asks is probed
  (`docker info -f {{.Runtimes.nvidia}}`, the reference's own query) only when a
  container is being created, never when `up` reattaches to an existing one, and when a
  required (not `"optional"`) GPU is missing `up` warns with the reference's sentence and
  continues. `--gpu-availability none` still never requests a GPU and now never probes.
  The probe was also ≈60 ms of every `up`: a warm `up` makes 7 container-engine calls
  instead of 8, a stopped one 10 instead of 11. A Compose configuration that asks for a
  GPU now gets one through the reference's `deploy.resources.reservations.devices`
  override: deacon used to pass `--gpus all` to `docker compose up`, which has no such
  flag, so a Compose `up` on a GPU host failed with `unknown flag: --gpus`. Podman still
  reports no GPU. A `hostRequirements.gpu` value the spec does not define (`"maybe"`, a
  number, an array) is no longer an error: it is read as the reference reads it (truthy
  means a required GPU, `0` and `""` mean none), with one warning naming the value.
  `--strict` / `DEACON_STRICT` keeps rejecting it. `deacon build` takes the same warning
  or strict-mode error.
- **A cold `up` lists containers once, as the reference CLI does**: 21 → 19
  container-engine calls for an `image` configuration, about 50–80 ms less. The
  create path no longer lists containers by deacon's `devcontainer.configHash` label
  before `docker create`, or lists the workspace again afterwards to stop other
  containers. Both were guards for containers that the id-label lookup
  (`devcontainer.local_folder` + `devcontainer.config_file`) cannot see. Compose is
  unchanged. Upgrading (see [`docs/MIGRATION.md`](docs/MIGRATION.md)): a container
  that `up --override-config` created with deacon before v0.6.0-rc.3 used to be
  reused; `up --override-config` now creates a new container next to it, as the
  reference does. `up --override-config` no longer stops the workspace's other
  containers when it creates one.
- **A cold `up` inspects the new container once**: 14 → 11 container-engine calls for
  an `image: alpine:3.20` configuration, about 60 ms less (median of 10 interleaved
  release-build runs, 654 → 590 ms). The inspect that confirms the container is running
  after `docker start` is now kept and reused for the image id (it used to ask again with
  `inspect --format {{.Image}}`), for `Config.Env` when writing `/etc/environment`
  (#965), for `Config.User` in the result document's `remoteUser`, and for the
  `Created` / `State.StartedAt` that key the lifecycle completion markers, and
  `--include-merged-configuration` reads the container's labels from it. Nothing starts
  the container again in between, so every value is the one a fresh inspect returned.
  Compose `up` does the same with the inspect that canonicalizes the primary container's
  id, instead of inspecting it again for each of those readers (and, on a reattach,
  twice in a row), and `set-up` keys its completion markers on the inspect it already
  took. Warm and stopped single-container `up` make the same calls as before.
- **Two documents with identical content in one workspace get a container each**, as
  in the reference CLI. `up --config b.json` used to report the container of another
  document with the same content. deacon now names a container it creates after the
  id labels the lookup uses (workspace path + document path) rather than after the
  content; nothing finds a container by that name, so existing containers are still
  reattached by their labels.
- **`up` against a container that already exists makes fewer container-engine calls**:
  17 → 8 when it is running (the reference CLI makes 10), 18 → 11 when it is stopped.
  It no longer starts a running container again, inspects the container once instead
  of six times (once more after a real start, which keys the `postStartCommand`
  marker), reuses the workspace listing that found the container for the superseded
  container sweep instead of listing again, and runs shell detection and the
  userEnvProbe in one `docker exec`. The same container state, result document and
  lifecycle-hook decisions as before.
- **The Feature-extended image of a Compose `image:` service is named the way the
  reference CLI names it** ([#265](https://github.com/get2knowio/deacon/issues/265)):
  `vsc-<workspace folder name>-<sha256 of the workspace path>` replaces
  `deacon-devcontainer-features:<hash>-compose-<service>` (and `build`'s
  `…-build-compose-<service>`). When deacon and the reference share a Compose project
  (an authored `name:`), the reference now reuses a stopped container deacon created
  instead of failing with `docker pull vsc-…`. Single-container Feature images,
  Dockerfile images and Compose `build:` services are unchanged. Upgrading: an existing
  container on the old name is reattached as before; the reference can reuse it once it
  has been recreated (`deacon up --remove-existing-container`). The old image is not
  removed.
- **A malformed or mistyped `devcontainer.json` is read the way the reference CLI
  reads it** ([#916](https://github.com/get2knowio/deacon/issues/916)). By
  default deacon now recovers a hard JSONC syntax error exactly as the reference's
  recovering parser does (the property it cannot parse is dropped, the rest kept),
  and keeps a wrong-typed `features` / `forwardPorts` or an out-of-range enum value
  (`userEnvProbe`, `waitFor`, `shutdownAction`) as written, so `read-configuration`
  reports it and the run proceeds — or fails — where the reference's does: a string
  `features` fails on the Feature id `"0"`, an unknown `waitFor` runs every
  lifecycle command, an unknown `userEnvProbe` probes with a plain `shell -c`. Each
  mistake prints one warning on stderr. `--strict` / `DEACON_STRICT` keeps the
  previous errors.

- **Unknown top-level properties in `devcontainer.json` have their variables
  substituted, as the reference CLI substitutes them**
  ([#921](https://github.com/get2knowio/deacon/issues/921)). A property the dev
  container schema does not declare (often a typo such as `forwardsPorts`) is still
  kept and reported by `read-configuration`, in `configuration` and
  `mergedConfiguration`, but `${localEnv:…}`, `${localWorkspaceFolder}`,
  `${containerWorkspaceFolder}` and the rest now resolve inside it (nested values
  included) instead of being echoed as written. deacon prints one warning per such
  property, naming it. `--strict` / `DEACON_STRICT` rejects it, per the schema's
  top-level `"unevaluatedProperties": false` (spec `c95ffeed`, now vendored under
  `parity/spec/c95ffeed/`). `customizations` and every nested value stay free-form.

- **Variable substitution compiles its pattern once**
  ([#1088](https://github.com/get2knowio/deacon/issues/1088)). The `${…}` regex used to be
  compiled for every string substituted, in both passes and through `customizations`, `mounts`
  and `build`; one call took about 200 µs and now takes under 1 µs. `read-configuration` on a
  configuration with a few hundred substitutable strings went from about 170 ms to about 100 ms.
  Output is unchanged.

- **`read-configuration`, `run-user-commands` and `features resolve-dependencies` fetch
  Features concurrently** ([#1088](https://github.com/get2knowio/deacon/issues/1088)), at most eight at a time, as `up`
  already did. This covers the declared Features, each Feature's `dependsOn` closure and the
  metadata re-read for `--include-merged-configuration`. Results are taken in declaration order,
  so stdout, the exit code and the reported error are the same; on a failure, Features after the
  failing one may already have been fetched, so their log lines can appear on stderr. Eight
  `ghcr.io` Features with `--include-features-configuration --include-merged-configuration`:
  about 10 s before, about 5 s after.

- **A host `initializeCommand` is killed when `up` is cancelled**
  ([#1088](https://github.com/get2knowio/deacon/issues/1088)). It used to run through
  `std::process` on a blocking thread, which nothing could stop once `up` gave up on it; it now
  runs as an async child process that is killed if `up` stops waiting. Its output is still
  captured as before.

### Added

- **Feature option values are checked against the Feature's declared `options`**
  ([#1026](https://github.com/get2knowio/deacon/issues/1026)). A value outside a declared
  `enum`, a value that is not of the option's declared `type` (`boolean` or `string`; a number,
  array, object or null is neither), and an option id the Feature does not declare each print
  one warning on stderr naming the Feature and the option, for `up`, `build`,
  `read-configuration`, `features resolve-dependencies` and `run-user-commands`, for local and
  OCI Features and for the options a `dependsOn` entry passes to its dependency. Nothing else
  changes by default: as in the reference CLI, every value is exported to `install.sh` as
  written. Under `--strict` / `DEACON_STRICT` the `enum` and `type` violations are refused
  before anything is built, as the Features spec forbids them; an undeclared option only warns
  in both modes. The string shorthand (`"…/go": "1.18"`) is checked as the `version` option.

- **A local Feature's folder name is checked against its `id`, and the folder for an `install.sh`**
  ([#1027](https://github.com/get2knowio/deacon/issues/1027)). The Features spec requires both
  for a locally referenced Feature. Each finding prints one warning on stderr naming the Feature
  and the rule, for `up`, `build`, `read-configuration`, `features resolve-dependencies` and
  `run-user-commands`, including local `dependsOn` targets. Nothing else changes by default, as
  in the reference CLI, which takes the id from the folder name; a missing `install.sh` still
  fails the build as before. Under `--strict` / `DEACON_STRICT` each is refused at resolution,
  before anything is built. The comparison is exact (case included).
- **Strict mode: `${devcontainerId}` in properties that build the image**
  ([#1030](https://github.com/get2knowio/deacon/issues/1030)). The spec allows
  `${devcontainerId}` only in a closed list of properties that are not used to build the image
  (`name`, `runArgs`, the lifecycle commands, `workspaceFolder`, `workspaceMount`, `mounts`,
  `containerEnv`, `remoteEnv`, `containerUser`, `remoteUser`, `customizations`; in a Feature's
  metadata `entrypoint`, `mounts`, `customizations`), because an image keyed to one dev
  container's id can never be prebuilt. Elsewhere — `build.args`, `image`, `build.target`, a
  Feature option, `dockerComposeFile` — it is still substituted, as in the reference CLI, with
  one warning per property. `--strict` / `DEACON_STRICT` rejects it.

- **Strict mode: object-form lifecycle command entries that are not commands**
  ([#1025](https://github.com/get2knowio/deacon/issues/1025)). An entry of a lifecycle
  command's object form that is `null`, a number, a boolean or a nested object is still skipped,
  and the other entries still run, but the warning now names it (`postCreateCommand.x: expected
  a string or an array of strings, found null`) and is given once, when the configuration or
  the Feature's `devcontainer-feature.json` is read. `--strict` / `DEACON_STRICT` refuses it
  there, before any hook runs, so a strict failure never leaves a phase half-run.

- **Strict mode: duplicate keys where the spec requires unique ones**
  ([#1024](https://github.com/get2knowio/deacon/issues/1024)). A Feature key repeated in
  `features`, or a command name repeated in the object form of a lifecycle command (in
  `devcontainer.json` or a Feature's `devcontainer-feature.json`), now prints one warning; the
  last occurrence is still the one used, as in the reference CLI, so the earlier Feature options
  or command are still dropped. `--strict` / `DEACON_STRICT` rejects it. A repeated key anywhere
  else (the top level, `customizations`) stays a silent last-wins in both modes.

- **Strict mode: a configuration that mixes configuration types**
  ([#1023](https://github.com/get2knowio/deacon/issues/1023)). A Docker Compose configuration
  that also sets `runArgs`, `appPort` or `workspaceMount` (which only image and Dockerfile
  configurations use) and a `shutdownAction` of the other type (`stopCompose` without Compose,
  `stopContainer` with it) now print one warning each when the configuration is read, on every
  subcommand; the values are ignored or kept exactly as before. This replaces `up`'s `runArgs
  (…) are ignored in Docker Compose mode` line. `--strict` / `DEACON_STRICT` rejects each, as
  it already rejected `image` beside a Dockerfile.

- **Strict mode: the `build` object is checked against the schema**
  ([#1021](https://github.com/get2knowio/deacon/issues/1021)). An unknown key inside `build` —
  most often `build.dockerFile`, the legacy top-level casing, which left the configuration with
  no Dockerfile and a confusing "no image" error — now prints one warning (with a "did you mean
  `build.dockerfile`?" hint), as does a non-string `dockerfile`, `context` or `target`, a
  non-object `args` or non-string `args` value (still passed stringified), and a `cacheFrom`
  that is not a string or an array of strings. Nothing deacon reads or builds changes.
  `--strict` / `DEACON_STRICT` rejects each when the configuration is read.

- **Strict mode: `hostRequirements` values and unknown keys in the schema's closed nested
  objects** ([#1020](https://github.com/get2knowio/deacon/issues/1020),
  [#1022](https://github.com/get2knowio/deacon/issues/1022)). A `hostRequirements.cpus` that is
  not an integer of at least 1, a `memory`, `storage` or `gpu.memory` that does not match
  `^\d+([tgmk]b)?$` (an uppercase `"8GB"`, `"4 gb"`, `"1GiB"`, a bare number), a `gpu.cores`
  below 1, an unknown key in `hostRequirements` (such as `cpu`), its `gpu` object,
  `otherPortsAttributes`, a `secrets` entry or an object-form `mounts` entry (`readonly`,
  `consistency`: use the mount string form), and a `secrets` name that is not an
  environment-variable name each print one warning and change nothing deacon reads, builds or
  outputs. `--strict` / `DEACON_STRICT` rejects each when the configuration is read, before any
  Docker call. The `Failed to parse memory/storage requirement` warnings `up` printed at
  evaluation are gone: the value is reported once, at load.

- **Strict mode: closed enums and patterns the typing step did not check**
  ([#1019](https://github.com/get2knowio/deacon/issues/1019)). A `portsAttributes.<port>.protocol`
  or `otherPortsAttributes.protocol` other than `http`/`https`, `otherPortsAttributes.onAutoForward:
  "openBrowserOnce"` (valid only in `portsAttributes`), an object-form `mounts` entry whose `type`
  is not `bind`/`volume`, and a `forwardPorts` string that is not `host:port` (such as `"3000"`)
  each print one warning and are kept as written, as the reference CLI keeps them. `--strict` /
  `DEACON_STRICT` rejects each, naming the property, per the pinned schema. `waitFor:
  "postAttachCommand"`, which is not in the schema's `waitFor` enum, warns once where `up` and
  `run-user-commands` read it and still runs every lifecycle command; under `--strict` it, and
  any other `waitFor` outside the enum, is now refused when the configuration is loaded, before
  any container work. A mount `type` is judged after substitution. An invalid `shutdownAction`
  is now warned about once, not twice.

- **An `overrideFeatureInstallOrder` that contradicts the dependency graph is reported, and
  `--strict` fails it** ([#1028](https://github.com/get2knowio/deacon/issues/1028)). When the
  override lists a Feature before one it depends on (`dependsOn` or `installsAfter`, directly or
  through other Features), the graph wins, as in the reference CLI, and the install order is
  unchanged; deacon now prints one warning naming each such pair and the edges between them
  (`overrideFeatureInstallOrder lists './b' before './a', but './b' depends on './a' (dependsOn);
  the order cannot be honoured; …`). Under `--strict` / `DEACON_STRICT` dependency resolution
  fails with that message, as the spec asks (`devcontainer-features.md:323`), on `up`, `build`,
  `read-configuration --include-features-configuration`, `run-user-commands` and
  `features resolve-dependencies`. An override that agrees with the graph prints nothing.
- **Every image deacon builds carries an `org.deacon.localFolder` label** naming the workspace
  folder it was built for, in the normalized form `devcontainer.local_folder` uses: `up`'s and
  `build`'s Dockerfile and Feature images (including `deacon-build:<hash>`), the
  `updateRemoteUserUID` image, and the images deacon has Compose build (as a `LABEL` in the
  document Compose builds, like `devcontainer.metadata`). deacon-only: the reference CLI labels
  an image with `devcontainer.metadata` and the user's `--label`s alone. A container created
  from such an image inherits the label. Because the label is part of the image's
  configuration, the same build in two workspaces now produces two image IDs (the layers are
  still shared and the build cache still hits), so `up`'s image-ID-derived `deacon-build:<hash>`
  tag differs per workspace. An image `deacon build` pushes (`--push`) or exports (`--output`)
  carries no such label, so a published image never names the developer's host path.
- **`run-user-commands` takes `--mount-git-worktree-common-dir`, and `run-user-commands` and
  `exec` take the hidden `--skip-feature-auto-mapping`**
  ([#985](https://github.com/get2knowio/deacon/issues/985)), as the reference CLI does. Both
  used to be refused (`run-user-commands`: `unexpected argument`, exit 2), and `exec` took
  `--skip-feature-auto-mapping` as the command to run. `--mount-git-worktree-common-dir` (with
  `--mount-workspace-git-root`, as on `up`) moves the derived container workspace folder of a
  worktree created with relative paths to where `up` mounts it, on `exec` as well;
  `--skip-feature-auto-mapping` has no effect and says so, as on `up`.
- **`build --skip-persisting-customizations-from-features`**
  ([#984](https://github.com/get2knowio/deacon/issues/984)). The reference CLI's hidden flag:
  each Feature's `customizations` are left out of the image's `devcontainer.metadata` label,
  while its other properties are kept. `build` only, as in the reference.
- **Strict mode: `up` refuses a `updateRemoteUserUID` remap the image cannot honour**
  ([#1048](https://github.com/get2knowio/deacon/issues/1048)). When another `/etc/passwd`
  entry already owns the host uid, or another `/etc/group` entry the host gid, the
  reference's `updateUID.Dockerfile` only echoes `User with UID exists (…)` / `Group with
  GID exists (…)` and `up` succeeds with the user at its old ids (or its old gid). That
  stays the default. Under `--strict` / `DEACON_STRICT` deacon reads the image's
  `/etc/passwd` and `/etc/group` first (one `run --rm` of the image, made only in strict
  mode and only when a remap is planned) and fails `up` with exit 1 before anything is
  built, naming the user, the host id, the entry that owns it, and the two remedies (a
  base image without the collision, or `"updateRemoteUserUID": false`). The spec says the
  user's UID/GID "will be updated to match the local user's UID/GID". As a root host user
  every such remap is refused this way, since uid 0 is always `root`'s.
- **Strict mode: `updateRemoteUserUID` remaps only a configured user**
  ([#1049](https://github.com/get2knowio/deacon/issues/1049)). The reference remaps
  `remoteUser`, else the run user, else the image's `USER`, and so does deacon by
  default. The spec makes the remap conditional on "`containerUser` or `remoteUser`"
  being specified, so under `--strict` / `DEACON_STRICT` an image whose `USER` is the only
  user named is not remapped, and stderr says `updateRemoteUserUID: no containerUser or
  remoteUser is configured; not remapping the image user '<user>' (--strict)`. Values from
  image or Feature `devcontainer.metadata` count as configured; a `runArgs` `-u` or a
  Compose service `user:` does not.
- **`features resolve-dependencies`** ([#1000](https://github.com/get2knowio/deacon/issues/1000)),
  the reference CLI's read-only command that prints a configuration's Feature dependency
  graph (a Mermaid `flowchart`) and its install order as JSON
  (`{"installOrder": [{"id", "options"}, …]}`). It takes `--workspace-folder` (default: the
  current directory), reads `.devcontainer.json` or `.devcontainer/devcontainer.json`
  (or `--config`), reports an OCI Feature as `<registry>/<repository>@<manifest digest>` at
  the digest the lockfile pins, and never writes a lockfile. It exits 1 when the
  configuration is missing, declares no Features, or has no viable install order. The
  `features` group holds only this command: Feature authoring (`test`, `info`,
  `package`, `publish`, `generate-docs`) stays out of scope.
- **Strict mode: `--strict`, `DEACON_STRICT` and the `strict` setting**
  ([#916](https://github.com/get2knowio/deacon/issues/916)). deacon's default
  is moving to match the reference CLI on mistakes the reference tolerates,
  with one warning line on stderr for each; strict mode turns those warnings
  into errors. Precedence is `--strict` > `DEACON_STRICT` (`true`/`false`,
  `1`/`0`, `yes`/`no`, `on`/`off`) > `deacon settings set strict true` > off,
  and nothing in the workspace can change it. `deacon doctor` reports the
  resolved mode (`strict_mode` in `--json`) and whether `DEACON_STRICT` is set.
  This release adds the switch and the principle; the individual behaviours
  move to reference-by-default in follow-up changes.

- **`--oci-auth-hardening` and `--allow-cross-origin-auth-host`**
  ([#894](https://github.com/get2knowio/deacon/issues/894)), the reference CLI's
  global flags. With hardening on, a registry's credentials go only to its own
  origin and the token service it names there, a token service on another host is
  refused unless `--allow-cross-origin-auth-host <registry-host>=<auth-host>` (or a
  built-in Docker Hub/GitLab mapping) trusts it, and token requests do not follow
  redirects. Off by default, as in the reference; deacon used to reject both flags.

- **`run-user-commands` accepts and implements the reference CLI's
  `--remote-env`, `--dotfiles-repository`, `--dotfiles-install-command`,
  `--dotfiles-target-path` and `--mount-workspace-git-root`**
  ([#894](https://github.com/get2knowio/deacon/issues/894)), which it used to
  refuse with `error: unexpected argument`. `--remote-env NAME=value`
  (repeatable) reaches the hooks and the dotfiles installer; as in the reference,
  a `remoteEnv` entry in the configuration for the same name takes precedence,
  and a value with no name before `=` fails the run with `Unmatched argument
  format: remote-env must match <name>=<value>`. Dotfiles are installed between
  `postCreateCommand` and `postStartCommand`, exactly as on `up`.
  `--mount-workspace-git-root false` roots the container workspace folder at the
  workspace folder where the container's workspace mount does not already decide
  it.

- **`up` and `build` accept the reference CLI's deprecated lockfile flags**
  ([#894](https://github.com/get2knowio/deacon/issues/894)).
  `--experimental-lockfile` has no effect (lockfiles are written by default) and
  `--experimental-frozen-lockfile` is an alias for `--frozen-lockfile`. Each
  prints the reference's deprecation warning on stderr and is refused beside
  `--no-lockfile`. deacon used to reject both as unknown arguments.
- **`templates apply` accepts the reference CLI's flags**
  ([#899](https://github.com/get2knowio/deacon/issues/899)), so
  `devcontainer templates apply …` command lines run unchanged:
  `--template-id`/`-t` (beside the positional template), `--workspace-folder`/`-w`
  (beside `--output`), `--template-args`/`-a` (a JSON object of string values,
  merged with `--option`), `--features`/`-f` (a JSON array of Features added to the
  applied `devcontainer.json`, keeping its comments) and `--tmp-dir` (where a
  registry template is downloaded and extracted, instead of the shared cache).
  Giving both spellings of one input is refused. `DEACON_WORKSPACE_FOLDER` still
  does not redirect `templates apply`.

### Changed

- **`${localEnv}`, `${env}` and `${containerEnv}` with no variable name now fail
  the run, as in the reference CLI**
  ([#916](https://github.com/get2knowio/deacon/issues/916)). deacon used to
  leave the token unchanged and exit 0. `read-configuration` now exits 1 with
  nothing on stdout, and `up`, `build` and `run-user-commands` exit 1 with the
  reference's message, `'${localEnv}' in devcontainer.json can not be resolved
  because no environment variable name is given.`, in their result document.
  deacon also prints that message on stderr. `${containerEnv}` fails only once
  there is a container to look it up in. `${localEnv:}`, with an empty name,
  still resolves to the empty string.

- **A Dockerfile whose target stage is built `FROM scratch` now fails `build`,
  `up` and `read-configuration --include-merged-configuration`, as in the
  reference CLI** ([#916](https://github.com/get2knowio/deacon/issues/916)). The
  reference reads the base image's `devcontainer.metadata` and `USER` and fails
  because `scratch` can't be pulled. deacon used to skip `scratch` and build
  the image. `up` then created a container it couldn't start. deacon now fails
  before it builds anything, and the error says that `scratch` can't be
  inspected. A `FROM` whose `ARG` resolves to nothing is still not inspected,
  as in the reference.

- **`read-configuration` echoes a property authored as `null`, and
  `mergedConfiguration` carries the properties the reference always computes**
  ([#916](https://github.com/get2knowio/deacon/issues/916)), as the reference CLI
  does. `{"name": null}` is reported as `"name": null` rather than as a property
  that was never written, including inside `hostRequirements` / `portsAttributes`,
  and `"features": null` / `"customizations": null` now load instead of being
  rejected; the `null` changes nothing deacon does. `mergedConfiguration` always
  reports `containerEnv`, `remoteEnv` and `portsAttributes` (as `{}` when nothing
  contributed), reports `hostRequirements.cpus` as `0` beside a contributed
  `memory`, `storage` or `gpu`, and, for a configuration with no image metadata,
  no Features and none of the properties the merge picks, reports the reference's
  `hostRequirements: {"cpus": null, "memory": "-Infinity", "storage": "-Infinity"}`.
  The same applies to `set-up`'s `configuration` and `mergedConfiguration` blocks.

- **`build`, `up` and `outdated` tolerate what the reference tolerates on three
  paths, with one warning; `--strict` restores the refusal**
  ([#916](https://github.com/get2knowio/deacon/issues/916)). Measured against the
  reference 0.93.0:
  - `build` on the classic builder (no buildx, or `--buildkit never`) drops
    `--output` and `--cache-to`, builds, and exits 0. It used to refuse both.
  - `up --buildkit never --cache-to …` (or `up` on a docker with no buildx) on a
    single-container configuration with Features drops `--cache-to`, builds the
    Features on the classic builder, and exits 0. It used to exit 1.
  - `outdated` with a `devcontainer-lock.json` that parses but fails validation
    reports from the file's `version` fields and exits 0. It used to exit 1. A
    lockfile that is unreadable, not JSON, or has no `features` still fails, as it
    does in the reference; an empty one is now treated as no lockfile.

  Each tolerance prints one `WARN` line on stderr naming what was dropped or
  ignored. Under `--strict` / `DEACON_STRICT` each is the error it was before.

- **`up` and `exec` reach a running container in a fraction of the time**
  ([#912](https://github.com/get2knowio/deacon/issues/912)). A warm `up` used to
  make 18 sequential `docker exec` calls: the shell was detected three times and
  the environment probed twice. It now probes once and hands the result to the
  lifecycle hooks, and shell detection is one `docker exec` instead of up to six.
  On the spec 025 benchmark host, warm `up` went from 1.94 s to 0.61 s (the
  reference CLI: 0.57 s), cold `up` from 2.26 s to 0.86 s, and `exec` from 0.83 s to
  0.42 s. The order in which the shell is chosen is unchanged.
- **`templates apply` writes and prints what the reference CLI does**
  ([#908](https://github.com/get2knowio/deacon/issues/908)). Only
  `${templateOption:…}` is substituted in the scaffolded files, so
  `${localWorkspaceFolder}` stays as written and is resolved later against
  wherever the workspace is, instead of being baked in as the absolute target
  path. The template's root `README.md` and `NOTES.md` are no longer copied into
  the workspace (a nested `docs/README.md` still is), which also ends a misleading
  `Unknown variables found` warning about shell syntax in them. A successful apply
  prints `{"files":["./…"]}` on stdout, listing every file it wrote.
- **`build` prints its JSON result document by default, and `up` prints its
  result on one line, as the reference CLI does**
  ([#893](https://github.com/get2knowio/deacon/issues/893)). The reference's
  `build` always writes `{"outcome":"success","imageName":[…]}` on stdout and
  has no flag to change it; deacon printed a text summary unless given
  `--output-format json`. That summary is now `--output-format text`. `up` used
  to pretty-print its document over many lines, so a caller reading the last
  line of stdout got only `}`.
- **The configuration's `remoteEnv` now wins over `--remote-env`** for a name both
  set, in `exec` and in `up`'s lifecycle hooks
  ([#902](https://github.com/get2knowio/deacon/issues/902)). This is the reference
  CLI's order; deacon used to let the command line win. Names only one side sets are
  unaffected.
- **The workspace-trust gate is opt-in; `initializeCommand` runs by default, as
  in the reference CLI**
  ([#892](https://github.com/get2knowio/deacon/issues/892)). `up` used to refuse
  any `initializeCommand` (`WorkspaceUntrusted`) until the workspace was trusted,
  which failed every config using the hook and was the first difference a user
  switching from the reference CLI hit. It now runs the hook after one stderr
  line saying so. To keep the old behavior, enable the gate:
  `deacon settings set workspaceTrust allowlist`, or per run
  `--workspace-trust allowlist` / `DEACON_WORKSPACE_TRUST=allowlist`; `deny`
  never runs host hooks, and `DEACON_NO_PROMPT=1` still means `deny`.
  `--trust-workspace` and `--trust-workspace-persist` work as before.
  `deacon trust check --output json` reports the active `mode`.
- **`run-user-commands` skips lifecycle hooks the container already ran, as the
  reference CLI does** ([#895](https://github.com/get2knowio/deacon/issues/895)).
  It used to re-run `onCreateCommand`, `updateContentCommand` and
  `postCreateCommand` (and the dotfiles install) on every invocation, so calling it
  again on reconnect repeated non-idempotent setup such as database seeding or
  `git clone`. deacon now keeps the reference's own markers inside the container,
  in the remote user's `~/.devcontainer/`: the create-time hooks run once per
  container, `postStartCommand` once per container start, dotfiles once per
  container, and `postAttachCommand` every time. `up` and `set-up` keep the same
  markers, so one container is handled the same whichever of `deacon` and
  `devcontainer` created it or runs next. One visible change to `up`: reattaching
  to a container that is still running no longer re-runs `postStartCommand`
  (starting a stopped one still does). A hook that fails is not retried by the next
  run; to run every hook again, recreate the container with
  `up --remove-existing-container`.

### Fixed

- **`read-configuration` reports a Feature's options in declaration order**
  ([#1100](https://github.com/get2knowio/deacon/issues/1100)). With
  `--include-features-configuration`, `featuresConfiguration.featureSets[].features[].options`
  came out in a different key order on every run; it now follows `devcontainer-feature.json`, as
  the reference CLI's does. The same holds for the resolved Feature's `dependsOn` there, and for
  the "declared" list in `templates apply`'s undeclared-option warning. When a Feature declares
  more than one invalid option default, the one reported is now always the first declared. The generated Dockerfile was already deterministic and is unchanged.

- **`up` shows why a Compose build failed**
  ([#1094](https://github.com/get2knowio/deacon/issues/1094)). The output of
  `docker compose build` for a Features-free `build:` service was captured and dropped, so a
  failing build reported only "An error occurred building the Docker Compose images." It now
  streams to stderr as it arrives, as the reference CLI streams it to its log at Info level, so
  the builder's failing step appears before that description. The error document's
  `description` is unchanged and stdout is still the single result document. Compose builds run
  by `up` with Features and by `build` streamed their output already, except under `-v` on a
  terminal, where they also showed nothing; they now stream it there too.

- **A Compose build no longer fails when `devcontainer.metadata` contains a `$`.** `deacon
  build` on an `image:` Compose service with Features (a regression of the Compose-routed Feature
  build of #1082), on a Features-free Compose service, and `up` on a Features-free `build:`
  service passed the label as a `build.labels` value in the build override. Compose hands the
  build to `docker buildx bake` as JSON, and bake interpolates those values a second time, so the
  `${devcontainerId}` a `docker-in-docker` Feature's metadata carries — or any `${…}`/`$` in the
  configuration as authored — failed the build with `Unknown variable; There is no variable named
  "devcontainerId"`. The label is now a `LABEL` instruction in the Dockerfile the override names,
  escaped as the reference escapes it (`getDevcontainerMetadataLabel`): at the end of the Feature
  stage, in the synthesized one-`FROM` document of an `image:` service, and — for a Features-free
  `build:` service — in the reference's added `dev_containers_target_stage` on top of the
  service's own Dockerfile. The recorded value is unchanged and keeps its templates verbatim.
- **A Features-free `build:` Compose service builds again on Compose v2.** The fix above wrote
  that service's `Dockerfile-with-features` outside the service's build context and named it in
  the build override without declaring its directory, so Compose v2, which hands the build to
  `docker buildx bake`, refused to read it: `additional privileges requested: pass
  "--allow=fs.read=…/Dockerfile-with-features"`. `deacon build` and `deacon up` (BuildKit) on
  every such configuration failed (reference suite on the GitHub runner: `cli.build` "multiple
  --image-name parameters when dockerComposeFile is present", `cli.exec.buildKit.2` "docker-compose
  alpine with post*Commands", `imageMetadata` "--omit-config-remote-env-from-metadata
  [compose-Dockerfile-without-features, BuildKit]"). The directory is now declared as a named
  build context, as the Feature document's already is (#743); `--buildkit never` declares none,
  since the classic builder rejects additional contexts. The reference CLI declares nothing here
  and fails the same way ([#745](https://github.com/get2knowio/deacon/issues/745)). Compose v5
  does not gate this read, which is why the failure did not reproduce there.
- **`--log-level trace` writes the reference's `LifecycleCommandExecutionMap:` line**
  ([#1071](https://github.com/get2knowio/deacon/issues/1071)). Before any lifecycle hook runs, `up`,
  `run-user-commands` and `set-up` log each hook's commands with their origin (a Feature's id, or
  `devcontainer.json`) as the reference does, masked like every other log line.
- The classic-builder Feature-content image's Dockerfile is written into a private
  temporary directory, so concurrent builds no longer fail intermittently with `failed to
  read dockerfile: open deacon-feature-content-….Dockerfile: no such file or directory`
  ([#1066](https://github.com/get2knowio/deacon/issues/1066)).
- **User-visible: `up --omit-config-remote-env-from-metadata` now leaves `remoteEnv` out of
  the container's `devcontainer.metadata` label**
  ([#987](https://github.com/get2knowio/deacon/issues/987)). deacon accepted the flag and
  ignored it, so the configuration's entry in the label still carried `remoteEnv`. It now
  drops `remoteEnv` from that entry, as the reference CLI does, for image, Dockerfile and
  Compose configurations, with or without Features. Only the label changes: the lifecycle
  hooks still get `remoteEnv`, and `read-configuration --include-merged-configuration` still
  reports it from the workspace configuration. A tool that reads the container's `remoteEnv`
  only from the label will not find it on a container created with the flag. Without the
  flag nothing changes. `build` has no such flag, in deacon or the reference.
- **A Feature's `containerEnv` is set while its own `install.sh` runs**
  ([#1013](https://github.com/get2knowio/deacon/issues/1013)). deacon wrote a Feature's
  `containerEnv` as `ENV` lines after that Feature's install step, so an installer reading its
  own variable saw it unset — `ghcr.io/devcontainers/features/dotnet` installs into
  `"$DOTNET_ROOT"` and failed with `mkdir: cannot create directory ''`. The `ENV` lines now come
  before the install step, as in the reference CLI, on `build` and `up` and every configuration
  shape, and keep the Feature's declaration order instead of being sorted by key. The
  configuration's own `containerEnv` still comes after every Feature's.
- **`upgrade -v` is `--target-version`, as in the reference CLI**
  ([#986](https://github.com/get2knowio/deacon/issues/986)). `deacon upgrade --feature X -v 2`
  now pins `X` to version 2, as `devcontainer upgrade` does; it used to raise the log level and
  reject `2` as an unexpected argument. **User-visible:** on `upgrade` only, `-v` no longer
  means verbose; use `--verbose` there (or put `-v` before the subcommand: `deacon -v upgrade`).
  Every other subcommand keeps `-v`/`-vv` as the verbosity counter. `upgrade -v` with no value
  is a usage error naming `--target-version`.
- **`run-user-commands --secrets-file` passes the secrets to the lifecycle hooks**
  ([#1003](https://github.com/get2knowio/deacon/issues/1003)), as the reference CLI
  does. The file used to be read only to substitute variables in the configuration;
  the hooks' environment never got the values. A secret now also WINS over
  `remoteEnv`, `--remote-env`, `containerEnv` and the probed shell environment for a
  name they share, on `run-user-commands` and on `up`: the reference hands a hook
  `{ ...remoteEnv, ...secrets }` (measured at 0.93.0). `up` used to let an explicit
  `remoteEnv` or `--remote-env` value win. `set-up` passes no secrets to the hooks, as
  in the reference, whose `set-up` has no `--secrets-file` option. A hook that echoes
  a secret prints `********`, as the reference masks it (`--no-redact` prints it raw):
  `--secrets-file` values were already registered for redaction before the
  subcommand runs, so only the values themselves were missing.
- **An OCI Feature reference is case-insensitive, as in the reference CLI.** The
  reference downcases a Feature id before parsing it, so a `features` key or a
  `dependsOn` entry such as `ghcr.io/codspace/dependson/C` names the repository
  `…/dependson/c`. deacon fetched it as written and got a 404 (registry repository names
  are lowercase-only), and an uppercase `dependsOn` entry did not match the Feature it
  named. Found by the reference suite's `features resolve-dependencies` test (#1000).
- **`build` and `up` fail when the base image cannot be inspected or pulled**, as the
  reference does (#929). A `FROM` that only a named build context supplies (a
  `build.options` `--build-context`, or a Compose service's `additional_contexts`)
  used to log the failed pull and build an image without the base's
  `devcontainer.metadata` entries. Both commands now fail before building, on
  Dockerfile and Compose configurations, naming the image.
- **`build --no-cache` rebuilds** instead of returning deacon's cached build result
  (#933), and `--no-cache` now reaches `docker compose build`. `up --build-no-cache`
  rebuilds a Compose `build:` service that already has an image.
- **A relative `--env-file` is resolved from the directory deacon was run in** (#934),
  on `up`, `build` and `exec`, not from the workspace folder `docker compose` runs in.
- **`exec`, `set-up` and `run-user-commands` fail on a `${containerEnv}`, `${localEnv}`
  or `${env}` that names no variable**, as the reference does and as `up` and
  `read-configuration` already did
  ([#930](https://github.com/get2knowio/deacon/issues/930)). `set-up` now prints its
  error document on failure, and `run-user-commands` reports the reference's sentence
  without a `Configuration error: ` prefix.
- **`mergedConfiguration` turns a scalar `forwardPorts`, `capAdd`, `securityOpt` or
  `mounts` into a one-element list**, as the reference's `[].concat` merge does
  ([#931](https://github.com/get2knowio/deacon/issues/931)). `--strict` still rejects it.
- **A `null` in `containerEnv` no longer drops the whole property on `up`**: every entry
  reaches the container, the null one as the string `null`, and a `null` in `remoteEnv`
  is exported as `null`, as in the reference
  ([#932](https://github.com/get2knowio/deacon/issues/932)). `up` also uses a scalar
  `capAdd`/`securityOpt` and fails on a `null` inside `capAdd`, `securityOpt`, `runArgs`
  or `appPort`, as the reference does, where it used to drop the property. `--strict`
  rejects the `containerEnv` null.
- **`up` uses a set-aside `mounts` and `containerEnv` as the reference does**, where it used
  to drop the property with a warning. A `mounts` written as one string (or one object) is
  one mount ([#952](https://github.com/get2knowio/deacon/issues/952)). A `containerEnv`
  number or boolean reaches the container stringified (`A=1`, `C=true`), and every other
  entry with it ([#953](https://github.com/get2knowio/deacon/issues/953)). A string
  `containerEnv` is spread to index keys, `"ab"` setting `0=a` and `1=b`, on `up` and in
  `mergedConfiguration` ([#954](https://github.com/get2knowio/deacon/issues/954)). The warning
  line stays, and `--strict` still rejects each at load.
- **`shutdownAction`, `waitFor`, `userEnvProbe`, `service`, `runServices`, `capAdd` and
  `securityOpt` are variable-substituted**, as the reference substitutes them, and the
  `shutdownAction`/`userEnvProbe` checks run on the substituted value, so `--strict` no
  longer rejects a valid `"${localEnv:SA}"`
  ([#939](https://github.com/get2knowio/deacon/issues/939)). This reverses #124's
  ruling that these fields stay unsubstituted.
- **`read-configuration` resolves `${devcontainerId}` to the id `up` used for the
  container it reads**, as the reference does
  ([#938](https://github.com/get2knowio/deacon/issues/938)). With `--container-id`
  and `--workspace-folder` it reported `0h0jduhl…` — the hash of an empty label set,
  the same for every container — in `name`, `remoteEnv` and `mergedConfiguration`; with
  `--workspace-folder` alone and a container running it left the token literal. The id
  is now computed after the container lookup from the workspace and config-file labels
  `up` stamps (or from `--id-label` when given), and stays literal when no container is
  found. With `--container-id` and no workspace it stays literal on purpose: the
  reference hashes the string `undefined` there, one id for every container on the
  host, which the spec's per-host uniqueness rules out.

- **`outdated` reports the locked version as `current` for a lockfile `upgrade`
  wrote** ([#922](https://github.com/get2knowio/deacon/issues/922)). Both CLIs'
  `upgrade` key each lockfile entry by the Feature reference the configuration
  declared (`ghcr.io/devcontainers/features/git:1`), and the reference CLI's
  `outdated` looks it up the same way; deacon looked it up by the untagged id
  (`…/git`), missed it, and reported the newest version satisfying the pin
  instead (`git:1` locked at 1.3.0 was reported `current` 1.3.8). A lockfile
  keyed by the untagged id is no longer read for a tagged declaration, as in the
  reference.
- **`outdated` reports `wanted` for a Feature declared without a tag or pinned by
  digest** ([#935](https://github.com/get2knowio/deacon/issues/935),
  [#936](https://github.com/get2knowio/deacon/issues/936)), where it reported
  `current`, `wanted` and `wantedMajor` as `null`. As in the reference CLI, an
  untagged reference (`ghcr.io/devcontainers/features/git`) is `latest`, and
  `latest` — spelled out or implied — is the newest published version (deacon
  echoed `:latest` as the string `"latest"`). A digest reference
  (`…/git@sha256:…`) wants its locked `version`, else the version in the pinned
  manifest's `dev.containers.metadata` annotation, and `current` is the same value.
  `outdated --output-format json` now ends its document with a newline, as every
  JSON mode does.
- **`build` resolves a relative `--workspace-folder` against the directory it was
  run in**, as the reference does
  ([#920](https://github.com/get2knowio/deacon/issues/920)). `deacon build
  --workspace-folder s` failed with `unable to prepare context: path
  "s/.devcontainer/." not found` because the engine runs from the workspace
  folder and was handed paths relative to deacon's own working directory. The
  same happened with `./s` (it only seemed to work when an earlier build had
  already populated the build-result cache), on Compose configurations, and with
  Features. `up` was not affected.
- **`templates apply` reads a boolean template option whose `default` is a
  string** (`"default": "true"`), the form the spec gives every Template option
  and the published `ghcr.io/devcontainers/templates/*` use
  ([#899](https://github.com/get2knowio/deacon/issues/899)). deacon refused such a
  template with `invalid type: string "true", expected a boolean`.
- **`run-user-commands --override-config` finds the dev container again.** It
  looked the container up by the override's path instead of the workspace's own
  configuration, so it always failed with `No running container found`. It now uses
  the same identity as `up` and `exec`. Found while fixing
  [#895](https://github.com/get2knowio/deacon/issues/895).
- **A failing `postStartCommand` or `postAttachCommand` fails `run-user-commands`**,
  as in the reference CLI: the run stops there and prints an `outcome: error`
  document. It used to log the failure, run the next hook and exit 0. `up` is
  unchanged.

- **`down` with no configuration found honours `--all` and finds the container by
  label** ([#854](https://github.com/get2knowio/deacon/issues/854)). With the
  workspace's `devcontainer.json` gone, `down --all` used to remove only the
  container the state cache recorded, and a plain `down` with no state found
  nothing; both exited 0. They now sweep, or find the newest deacon container
  labelled for the folder, as they do with a configuration.
- **The trust refusal no longer gives advice that cannot work.** It told CI users
  to set `DEACON_NO_PROMPT=1` and pre-populate the trust store, but
  `DEACON_NO_PROMPT=1` never reads the store.
- **`up` reattaches to the existing dev container instead of rebuilding it**
  ([#882](https://github.com/get2knowio/deacon/issues/882),
  [#883](https://github.com/get2knowio/deacon/issues/883)). `up` now finds the
  workspace's container by its `devcontainer.local_folder` +
  `devcontainer.config_file` labels **before** resolving Features or building, as
  the reference CLI does, and starts it if it is stopped. An edit to
  `devcontainer.json` — or a `${localEnv:…}` value that differs per shell — no
  longer provisions a new container and reinstalls every Feature; a warning names
  `--remove-existing-container` for when you want the rebuild. Compose finds the
  existing project the same way and adopts its name, so an edit no longer brings up
  a second project; a stopped project is started without recreating anything.
  `--remove-existing-container` on Compose now removes the project's containers
  (it used to only stop them) and keeps its named volumes.
- **A `localhost` registry is reached over plain HTTP**, as the reference CLI does;
  deacon always used HTTPS.

### Security

- **The shipped binary no longer contains test doubles**
  ([#1087](https://github.com/get2knowio/deacon/issues/1087)). `deacon-core`'s mock Docker runtime
  (`docker::mock`) and `oci::MockHttpClient` were compiled into every build; they are now behind
  the crate's `test-support` feature, which only test builds enable. A library user of
  `deacon-core` that used them in its own tests enables `test-support` on its dev-dependency.

- **`deacon-core` no longer exposes APIs that run host shell outside the workspace-trust gate**
  ([#1087](https://github.com/get2knowio/deacon/issues/1087)). The binary called none of them.
  `FeatureFetcher::install_feature` (which ran a Feature's `install.sh` on the host; Features
  install in the image build) is removed; the synchronous host-side `lifecycle::run_phase` is
  compiled only for tests (`test-support`); and `dotfiles::apply_dotfiles` is crate-private, so
  dotfiles reach the host only through the trust-gated `execute_dotfiles_phase`. A library user of
  `deacon-core` that called any of them must move to those paths.

- **Under `--strict`, the Compose override quotes service names, volume names and mount paths**
  ([#1087](https://github.com/get2knowio/deacon/issues/1087)). They are written raw, as the
  reference CLI writes them, so a mount path holding `: ` or ` #` rendered a broken document or
  one that mounted a different path. The default still writes the reference's document byte for
  byte; `--strict` / `DEACON_STRICT` writes each as an escaped double-quoted scalar (never
  `$`-doubled, so Compose interpolation is unchanged).

- **The environment-probe cache is keyed by probe mode, encodes its file name, and is written
  atomically** ([#1087](https://github.com/get2knowio/deacon/issues/1087)). With
  `--container-data-folder`, changing `userEnvProbe` kept serving the previous mode's cached
  environment until the container changed; the entry is now
  `env_probe_<container>_<user>_<mode>.json`, as the reference keys its own cache by mode. The
  container and user are percent-encoded, so a user name cannot place the file outside the
  folder, and the entry is written to a temp file and renamed so concurrent `exec`s never read a
  partial one. Entries written by an earlier deacon are no longer read (a one-time re-probe).

- **Registry and release downloads, and GitHub Releases decompression, are bounded**
  ([#1087](https://github.com/get2knowio/deacon/issues/1087)). A response body was read whole
  with no limit, and a gzip-compressed GitHub Releases Feature was decompressed whole, so a large
  body or a small gzip bomb could exhaust memory. A body over 1 GiB (by `Content-Length`, or
  while streaming one without it), an OCI layer whose manifest declares more than that, and a
  release archive that decompresses to more than 1 GiB now fail the pull with an error naming the
  limit. No real Feature or template comes near it.

- **The registry token request encodes the challenge's `service` and `scope`**
  ([#1087](https://github.com/get2knowio/deacon/issues/1087)). They were appended to the realm
  unencoded, so a `&`, `#` or space in either could add a query parameter or cut the query short,
  and a realm that already carried a query got a second `?`. The URL is now built as the
  reference CLI builds it: the realm's own query is kept, and `service`/`scope` are form-encoded
  and replace any the realm already names. A realm that is not a URL now fails the exchange.

- **A registry token request always carries `scope`, empty when the challenge names none**
  ([#1087](https://github.com/get2knowio/deacon/issues/1087)). deacon left the parameter out; the
  reference CLI sends `scope=` (and already did in the refresh-token form, as deacon did), and so
  does deacon now.

- **Under `--strict`, Basic registry credentials are never sent to a plain-HTTP token realm of an
  HTTPS registry** ([#1087](https://github.com/get2knowio/deacon/issues/1087)). A registry reached
  over HTTPS whose `Bearer` challenge names an `http://` realm used to receive the username and
  password there in cleartext, as the reference CLI sends them; the default still does. With
  `--strict` / `DEACON_STRICT` the token request is not made and the pull fails with an error
  naming the registry and the realm and saying strict mode refused it. An anonymous exchange and a
  plain-HTTP registry (`localhost`) are unaffected.

- **A Feature or template archive can no longer use an in-tree symlink to place a link that
  resolves outside its extraction directory.** The containment check judged a symlink's target by
  counting the components of the member's own name, which is only its physical depth when every
  directory in that name is real. An archive that first created a directory link (`a/b/link ->
  ../..`) and then a link beneath it (`a/b/link/x -> ../../outside`), a target that climbed with
  `..` after passing through a link (`c/m -> ../a/b/l/../../outside`), or a hard link to a symlink
  extracted a link to a host path. OCI layers, template layers, GitHub Releases tarballs and direct
  tarballs (all of which share one extractor) now refuse, naming the member: any member created
  beneath a symlink, a hard link to or through a symlink, any `..` in a hard-link target, and a
  `..` after a named component of a symlink target — the rules the reference CLI's node-tar
  applies. Independently, the copy that stages a Feature into the image build context now copies
  a symlink as a symlink instead of copying the file it names (the reference's `ncp` does the
  same), and `templates apply` refuses a symlink whose target is outside the template, copies an
  in-tree file link as that file, and does not descend into a directory link.

- **`updateRemoteUserUID` remaps to the real uid/gid of the deacon process; a previously
  exported `UID`/`GID` no longer changes the remap target**
  ([#1043](https://github.com/get2knowio/deacon/issues/1043)). deacon used to prefer the
  `UID` and `GID` environment variables (`GID` falling back to `UID`) over `id -u`/`id -g`.
  `UID` is a shell parameter that Compose-oriented profiles, CI and `sudo -E` commonly
  export, and when it was set the remote user's home folder — and so everything the
  container writes to the bind-mounted workspace — was re-owned to that uid rather than to
  yours. The reference CLI reads `process.getuid()`/`process.getgid()`; deacon now does the
  same, spawns no `id`, and has no replacement override of any kind.

- **`up` no longer chowns the workspace; a UID remap re-owns only the remote user's home
  folder, as in the reference CLI** ([#1014](https://github.com/get2knowio/deacon/issues/1014)).
  For any non-root `remoteUser` — with or without `updateRemoteUserUID` — deacon ran
  `chown <uid>:<gid>` on the container workspace folder (the authored `workspaceFolder`,
  else `/workspaces/<folder name>`). That folder is normally a bind mount of your host
  project, so the chown rewrote the owner of your own project directory **on the host**;
  where the path did not exist (a git-root mount in a monorepo) every `up` logged
  `WARN User mapping failed (non-fatal): … chown … failed`. The reference never touches
  the workspace: its `scripts/updateUID.Dockerfile` runs only
  `chown -R $NEW_UID:$NEW_GID $HOME_FOLDER`, and only when it actually remaps. deacon now
  does the same, on both the single-container and the Compose path, and the home chown is
  now the reference's recursive `chown -R uid:gid` of the home folder named in
  `/etc/passwd` on every remap — before, the `usermod` route left home files with the
  image's old group. A home folder that cannot be re-owned is reported (as a warning, like
  every user-mapping failure) instead of being silently skipped. If an earlier `deacon up`
  re-owned a project directory, `chown` it back to your account.

- **`updateRemoteUserUID` remaps in a derived `-uid` image built before the container is
  created, as in the reference CLI and the spec; `up` no longer edits the running
  container** ([#1044](https://github.com/get2knowio/deacon/issues/1044)). deacon used to
  `docker exec` `usermod`/`groupmod` (or `/etc/passwd` rewrites) and a `chown -R` of the
  remote user's home folder into the container after creating it, with its mounts in
  place. `chown -R` crosses mount points, so a host directory bind-mounted under the home
  folder (`~/.ssh`, `~/.aws`, `~/.gitconfig` mounts) was re-owned **on the host** to the
  container user's new uid. `up` now builds `vsc-<folder>-<hash>-uid` (the reference's
  name; an image already named after the workspace keeps its name with `-uid` appended)
  from the reference's own `updateUID.Dockerfile`, embedded unchanged, with `BASE_IMAGE`,
  `REMOTE_USER`, `NEW_UID`, `NEW_GID` and `IMAGE_USER`, and creates the container — or, on
  Compose, points the service at it — from that image. The edit sees only image content;
  the entrypoint and the Compose service command now run with the remapped ids too. A
  reattach builds nothing. If an earlier `deacon up` re-owned a directory you mount under
  the container user's home, `chown` it back to your account. Behaviour that changes with
  it, all matching the reference:
  - **A missing `remoteUser` is no longer created**
    ([#1040](https://github.com/get2knowio/deacon/issues/1040)). The build prints
    `Remote user not found in /etc/passwd (<user>).` (as a warning) and changes nothing;
    the user is never created, whether `updateRemoteUserUID` is on or off. A configuration
    that relied on deacon's `useradd` now fails where it first runs something as that user.
  - **A failed remap fails `up`** ([#1041](https://github.com/get2knowio/deacon/issues/1041)),
    before any container exists, with `updateRemoteUserUID failed for '<user>'`. It used to
    be a warning. The script's own refusals ("User with UID exists…", "Group with GID
    exists…") are warnings, not failures.
  - **A numeric `remoteUser` (`"1000"`, `"0"`) is never remapped**
    ([#1042](https://github.com/get2knowio/deacon/issues/1042)).
  - **The remap targets `remoteUser`, else the run user, else the image's `USER`**
    ([#1045](https://github.com/get2knowio/deacon/issues/1045)): for a single container
    the last `--user` in `runArgs`, else `containerUser`; for Compose the service's
    `user:`. A `containerUser`-only configuration, or an image whose `USER` is non-root,
    is now remapped where deacon left it alone.
  - **`--update-remote-user-uid-default never` overrides `updateRemoteUserUID: true`**
    ([#1046](https://github.com/get2knowio/deacon/issues/1046)); `on` (now the explicit
    default) and `off` stay defaults that the configuration overrides. Only `never`, `on`
    and `off` are accepted.
  - **macOS and Windows hosts never remap**
    ([#1047](https://github.com/get2knowio/deacon/issues/1047)), whatever the
    configuration or the flag says.
  - A Compose `build:` service is now built with `docker compose build` before
    `compose up`, as the reference does, so the remap has an image to build on.
  - **A root host user builds the `-uid` image too**, with `NEW_UID=0`, as the reference
    does; deacon used to skip the remap when run as root. On a Debian-style image the
    script refuses uid 0 ("User with UID exists (root=0)") and nothing changes. On an
    Alpine-style `/etc/passwd` the reference script's uid lookup misfires and the remote
    user is rewritten to uid 0, so **`up` run as root on such an image can make the
    remote user root (uid 0) inside the container**. Set `"updateRemoteUserUID": false`
    to keep it non-root.

- **Short secrets are masked too, as `********`**
  ([#1009](https://github.com/get2knowio/deacon/issues/1009)). deacon's redaction
  skipped any registered secret shorter than 8 characters, so a short
  `--secrets-file` value (or `build --secret`, or registry password) echoed by a
  hook or written to a log was printed in the clear. Every non-empty value is now
  masked whatever its length, longer values first so a secret that contains another
  is masked whole, matching the reference CLI's `maskSecrets`. As in the reference, a
  one-character secret masks that character everywhere in the output. The
  placeholder changes from `****` to the reference's `********`, for every redaction
  deacon performs, the `doctor` bundle's key-name sanitizer and the debug form of
  registry credentials included; a script that matched on `****` must match on
  `********`.
- **Debug and trace logs no longer contain the developer's host environment**
  ([#999](https://github.com/get2knowio/deacon/issues/999)). `run-user-commands`
  recorded its variable-substitution context as a tracing span field, and that
  context holds every host variable for `${localEnv:…}` — tokens and credentials
  included. Because tracing repeats a span's fields on every event inside it, each
  line of a `--log-level debug`/`trace` run carried a full copy of the environment:
  one run of the reference suite's lifecycle fixture wrote 3.6 MB of stderr and
  overflowed the reference test's 1 MiB exec buffer. The substitution context, a
  container inspect and a Compose project now print environment variables by NAME
  only whenever they are formatted with `{:?}`, the span no longer records the
  context, and the same audit removed values from other spans and debug lines: whole
  configurations, the `exec`/user-mapping/env-probe env maps, `build`'s `build_args`,
  and the `Resolved variable '…'` and `Variable substitutions applied` debug lines,
  which printed resolved `${localEnv:…}` values. Values deacon was told are secret
  (`--secrets-file`) were already redacted; arbitrary host variables were not.
- **`set-up` no longer writes `remoteEnv` into the container's world-readable
  `/etc/environment`** ([#965](https://github.com/get2knowio/deacon/issues/965)).
  `remoteEnv` is where `${localEnv:TOKEN}`-style secrets go, precisely because it is
  not baked into the container, yet `set-up` persisted it — together with
  `containerEnv` and `--remote-env` — in a file any user in the container can read.
  `up` and `set-up` now write `/etc/environment` exactly as the reference CLI does:
  once per container (marker `<container system data folder>/.patchEtcEnvironmentMarker`),
  as root, they append the container's own `Config.Env` — what `docker inspect` and
  `/proc/1/environ` already expose — as `KEY="VALUE"` lines after a blank line, and
  nothing else. **What changes for users:** after `set-up`, `remoteEnv` and
  `--remote-env` values are gone from `/etc/environment`; after `up` (which used to
  write nothing) the container's environment, `PATH` included, is there, so an SSH or
  `su -` session sees it. `set-up --skip-post-create` now applies this patch and the
  `/etc/profile` one, as the reference does. A failed write after the marker was
  created (a read-only `/etc` beside a writable system data folder) now fails the run,
  as it does in the reference. `remoteEnv` still reaches lifecycle hooks and `exec`
  as before. Containers already patched by an older deacon keep their file: the marker
  is never rewritten.
- **`templates apply` run as root gives the applied files the template archive's owner,
  as the reference CLI does, and warns every time**
  ([#969](https://github.com/get2knowio/deacon/issues/969)). The reference extracts a
  template with `node-tar`, whose default when the process is root is to keep the
  uid/gid each archive entry records; the published `devcontainers` templates record
  `1001:1001`, so the target folder, `.devcontainer/` and every scaffolded file end up
  owned by uid 1001. deacon now does the same by default, and prints one warning on
  stderr naming the uid/gid it applied, saying that a host account with that uid can
  edit `devcontainer.json` (whose `initializeCommand` runs on the host), and
  recommending `--strict`. Under `--strict` / `DEACON_STRICT` deacon keeps its earlier
  behavior: every file is written as the invoking user, nothing is chowned, nothing is
  printed. Run as any other user, both CLIs write the invoking user's files and deacon
  prints nothing. Template cache entries move to a new key (they now record the
  archive's owners); entries written by earlier versions are no longer read.

- **The installers require attestations by default**
  ([#871](https://github.com/get2knowio/deacon/issues/871)). `install.sh` and
  `install.ps1` used to install after a checksum-only check when the GitHub CLI
  was missing, and after a warning when `gh attestation verify` failed. Both now
  stop with nothing installed, and say how to opt out. **This changes the
  one-line install on machines without `gh`:** install `gh`, or set
  `DEACON_SKIP_ATTESTATION=true` to install on the checksum alone, with a
  warning. `DEACON_REQUIRE_ATTESTATION=false` restores the old check-if-possible
  behavior.
- **Every GitHub Action is pinned to a commit SHA.** All 99 `uses:` lines in
  `.github/workflows/` now name a 40-character commit with a `# <tag>`
  comment instead of a mutable tag or branch, and
  `scripts/check-action-pins.sh` (run by the CI `Lint (shell + workflows)`
  job) rejects any new unpinned ref. `dtolnay/rust-toolchain` takes its
  toolchain from `with: toolchain:` (the MSRV value must equal `rust-version`),
  so Dependabot's github-actions updates — now one grouped weekly PR — no
  longer need to ignore it.
- **Lockfile advisories fixed.** `quinn-proto` 0.11.14 → 0.11.19
  (RUSTSEC-2026-0185, -0338, -0339, -0340, -0342, -0523, -0524),
  `quinn-udp` 0.5.14 → 0.5.16 (RUSTSEC-2026-0538) and `rustix` 1.1.4 → 1.1.6
  (RUSTSEC-2026-0486, unsound). The quinn crates are never compiled — reqwest's
  `quinn?/ring` weak feature only writes them into `Cargo.lock` — but
  `cargo audit` and `cargo audit bin` report them all the same. `rustix` is
  compiled (via `tempfile` and `xattr`).
- **The advisory gate now sees them.** `cargo deny check` passed all nine:
  it prunes lockfile-only crates, and advisories v2 reports `unsound` only for
  direct dependencies by default. `deny.toml` sets `unsound = "all"`, and CI's
  `security` job and the release `verify` job add `cargo audit` (pinned
  `cargo-audit@0.23.0`).
- **The installers verify the SBOM attestation too**
  ([#886](https://github.com/get2knowio/deacon/pull/886)). `install.sh` and
  `install.ps1` used to check only the archive's build provenance; they now
  also run `gh attestation verify --predicate-type https://spdx.dev/Document/v2.3`,
  under the same `DEACON_REQUIRE_ATTESTATION` / `DEACON_SKIP_ATTESTATION` rules.
  Releases through v0.6.0-rc.1 carry no SBOM attestation; the installers tell
  them by their missing `SHA256SUMS.sigstore.json` and check provenance only.

## [0.6.0] - 2026-12-15

### Added

- **`deacon settings get|set|list|reset`.** Machine-owner settings in
  `{user_data_folder}/settings.json` (`hostCa`, `browser`, `mergeConfig`,
  `defaultProfile`), written owner-only and replaced atomically
  ([#198](https://github.com/get2knowio/deacon/issues/198)).
- **`deacon clean`.** Removes deacon-owned state (cache, forwarder state,
  lifecycle markers). `--dry-run` lists what would go and creates nothing.
  `--cache` targets the cache deacon actually writes (`DEACON_CACHE_DIR`, else
  `~/.deacon/cache`) and refuses a root that is relative, a symlink, a
  filesystem or top-level directory, or the home directory, a user-data root,
  the workspace or the current directory (or a parent of one).
- **`down --output json`**, and a JSON document on failure for every command
  that advertises a JSON mode. `--progress json` goes to stderr so stdout
  stays a single document.
- **`doctor` runtime probes:** Docker context, socket, BuildKit and Compose,
  with credentials in `DOCKER_HOST` / `CONTAINER_HOST` redacted from bundles.
- **`templates apply --omit-paths`**, matching the reference CLI's exact-file
  and `dir/*` semantics.
- **`--docker-arg=<arg>`** (repeatable), as in the reference CLI 0.91.0+:
  global Docker CLI arguments such as `--docker-arg=--context=ci`, placed
  before the subcommand on every Docker and `docker compose` invocation.
  Accepted on `up`, `build`, `exec`, `read-configuration`, `set-up`,
  `run-user-commands`, `upgrade` and `down`, and refused with an error on
  commands that make no Docker call, rather than ignored
  ([#813](https://github.com/get2knowio/deacon/issues/813)).
- **`scripts/install.ps1`.** Native PowerShell installer with the same
  verification rules as `install.sh`. `DEACON_REQUIRE_ATTESTATION=true` makes
  `gh attestation verify` mandatory; `DEACON_SKIP_ATTESTATION=true` skips only
  that optional check.
- **`deacon trust list`, `trust revoke`, and `trust check`.** Inspect and
  revoke workspaces persisted by `--trust-workspace-persist` in
  `{user_data_folder}/trusted_workspaces.json` (default
  `~/.deacon/trusted_workspaces.json`). The store write takes an advisory
  lock and publishes via a unique temp file plus rename. On Windows the
  current file is moved to a unique `.bak` and restored if the publish
  rename fails, so it is not deleted first. `doctor` reports
  `DEACON_NO_PROMPT` and the trust-store path and entry count, and does not
  grant trust.

### Changed

- Feature builds pass `BUILDKIT_INLINE_CACHE=1`, as the reference CLI does,
  unless `build.options` already exports an inline cache.
- The `--trust-workspace` / `--trust-workspace-persist` help now says what
  the gate covers: the host-side `initializeCommand` only. Dotfiles install
  inside the container and are not gated.
- The differential parity oracle is pinned to `@devcontainers/cli` 0.92.0.
- **`build.context` defaults to the Dockerfile's directory**, as the reference
  CLI does, instead of the folder holding `devcontainer.json` (the spec text's
  `"."`). The two differ only when `build.dockerfile` (or the legacy
  `dockerFile`) points outside the config's folder, as in `"../Dockerfile"`.
  `build` and `up` print one warning naming both directories when they differ;
  set `build.context` explicitly to silence it. The legacy top-level `context`
  is now honoured next to `dockerFile`. This is recorded as a documented choice.
- **`up` patches the container's `/etc/profile` once, as the reference does,
  and `exec` no longer reconstructs `PATH`**
  ([#844](https://github.com/get2knowio/deacon/issues/844)). Each literal
  `PATH=` assignment becomes `PATH=${PATH:-…}`, as root, before the user-env
  probe, guarded by `<container system data folder>/.patchEtcProfileMarker`
  (default `/var/devcontainer`). `set-up`'s former `/etc/profile` block is
  replaced by the same edit. A container created by an earlier deacon is
  patched on its next `up`.
- **The state directory is per-user**: `$TMPDIR/deacon-state-<user>` on Unix
  (`%TEMP%\deacon-state` on Windows, already per-user) instead of one
  `$TMPDIR/deacon-state` shared by every account
  ([#841](https://github.com/get2knowio/deacon/issues/841)). It is created
  `0700`; one that is a symlink, owned by another user, or writable by others is
  refused. Old state is not migrated and does not need to be: `down` finds a
  container started by an earlier deacon by its labels (see below). The old
  `$TMPDIR/deacon-state` can be deleted.

### Fixed

- **The first `up` on an image that is not in the local store honours the
  image's `devcontainer.metadata`** (`remoteUser`, `capAdd`, `securityOpt`,
  `init`, lifecycle hooks). `up` used to read the label before the image was
  pulled and silently skip it, so only a second `up` was right. It now
  inspects, pulls on a miss, and inspects again, as the reference does; a pull
  that fails is an error. A local-only image is never pulled
  ([#840](https://github.com/get2knowio/deacon/issues/840)).
- **`down` finds the workspace's container by its labels when it has no saved
  state for it**, as `up` already did, then stops or removes it exactly as it
  would from state (Compose projects included). The state cache lives in a temp
  directory, so a reboot, a different `TMPDIR` or the per-user move above used
  to leave a plain `down` reporting "No running containers" while the container
  ran on. With several matches it acts on the one `up` would reuse and leaves
  the rest to `down --all`. With a config loaded and no saved state, `down` now
  needs a reachable container runtime
  ([#849](https://github.com/get2knowio/deacon/issues/849)).
- **A second user's `up` no longer fails, leaving its container running, on a
  host where another user ran deacon first** (the per-user state directory
  above, [#841](https://github.com/get2knowio/deacon/issues/841)).
- **Compose `up` reports the user the container runs as and the full
  64-character `containerId`**, and a Compose `build:` service's image
  metadata is applied before the lifecycle hooks, so they run as that user
  ([#842](https://github.com/get2knowio/deacon/issues/842)).
- **`up`'s error document names the container** when the failure comes after
  the container was created, and `up` (success and error) and `build`
  (success) documents carry `ociAuthDiagnostics` in the reference's shape
  ([#843](https://github.com/get2knowio/deacon/issues/843)).
- **A non-root user on a Debian/Ubuntu base keeps `/usr/local/sbin`,
  `/usr/sbin` and `/sbin` in `exec`'s `PATH`** (the `/etc/profile` patch
  above, [#844](https://github.com/get2knowio/deacon/issues/844)).
- **Private Features on token registries.** On a 401 Bearer challenge the
  token request now carries the registry's username/password as Basic
  credentials, and retries once anonymously on 401/403 so stale credentials do
  not break a public pull. A `DEACON_REGISTRY_TOKEN` bearer is never sent to
  the token service ([#821](https://github.com/get2knowio/deacon/issues/821)).
- **`exec`, `run-user-commands` and `read-configuration` find the running
  container after `devcontainer.json` is edited**, by its
  `devcontainer.local_folder` / `devcontainer.config_file` labels, as the
  reference does ([#798](https://github.com/get2knowio/deacon/issues/798)).
- **`FROM`/`USER` resolution sees BuildKit's platform args.** A Dockerfile
  whose base or user is chosen through `${TARGETARCH}` (or the other
  `BUILD*`/`TARGET*` args) now resolves to the stage BuildKit actually builds,
  so `devcontainer.metadata`, the Feature-install user and the image's
  `USER` come from that stage instead of from `base-`. The build platform is
  read from the selected engine (`docker version`, `podman info`), and the
  target from `--platform`. The reference CLI uses the host's OS and
  architecture instead, which differs on Docker Desktop for macOS, a remote
  `DOCKER_HOST` and a podman machine; this is recorded as a documented
  choice. `build` and `up` fail if the engine cannot report its platform
  ([#812](https://github.com/get2knowio/deacon/issues/812)).
- `down --all` treats a container that another process removed first as
  success ([#785](https://github.com/get2knowio/deacon/issues/785)).
- `scripts/install.sh` with no usable terminal (CI, `docker run`) no longer
  prints "Installation cancelled" and exits 0 when asked to overwrite; it
  exits non-zero and names `DEACON_FORCE`
  ([#828](https://github.com/get2knowio/deacon/issues/828)).

### Security

- **Installers fail closed on checksums.** `scripts/install.sh` and
  `scripts/install.ps1` exit non-zero when no checksum tool is available or
  the archive digest does not match an exact `SHA256SUMS` basename. They do
  not replace an existing binary in that case. Replacement writes a temporary
  file in the install directory and renames it; a failure after a backup
  restores the previous binary.
- **No Gatekeeper quarantine bypass.** The shell installer no longer runs
  `xattr -d com.apple.quarantine`. The PowerShell installer does not call
  `Unblock-File`. Releases are not Apple-notarized and not Authenticode-signed;
  verify with `SHA256SUMS` and optionally `gh attestation verify --repo get2knowio/deacon`.
- **Release provenance is fail-closed.** A failed artifact download or
  attestation fails the release job. Published asset bytes are not replaced
  when the digest differs; cut a patch release instead. New releases are
  created as drafts and become public only after the expected asset set
  validates. GitHub Pages on the release path waits for that promotion.
- Workspace trust authorizes host `initializeCommand` only. It is not a
  sandbox: privileged mounts, capabilities, and third-party Features remain
  the developer's responsibility after consent. Dotfiles install runs inside
  the container. OCI layer extraction refuses archive entries and symlink
  targets that escape the staging directory. Explicit host-CA bundle paths
  must be absolute. Registry passwords loaded from `~/.docker/config.json`
  are registered for redaction, matching env-var credentials.
- **Dependency remediation (lockfile only).** `Cargo.lock` now resolves
  `serde_json` 1.0.157 (was 1.0.154, affected by RUSTSEC-2026-0649, -0650 and
  -0659), `serde` / `serde_core` / `serde_derive` 1.0.230 (were 1.0.229, yanked) and
  `pin-project-lite` 0.2.19 (was 0.2.17, yanked). `cargo deny check` is clean with
  no advisory ignores and `yanked = "deny"` unchanged; MSRV 1.95 and edition 2024
  are unchanged. The published `v0.5.0` tag carries the same pre-remediation
  pins; see `docs/readiness/LEDGER.md` for the exposure assessment. `v0.6.0`
  is the first release with the remediated lockfile. `release.yml`'s `verify` job now also
  runs `cargo deny check` (pinned `cargo-deny@0.22.3`, and checks out the same
  ref the build will use on `workflow_dispatch`), and `SECURITY.md` states that
  the Latest published `0.x` receives urgent security fixes until `1.0.0`.

## [0.5.0] and earlier

Everything below was recorded under `[Unreleased]` before `v0.6.0` and shipped
in `v0.5.0` or an earlier release; those releases were not given sections of
their own.

### Added

- **Podman promoted from experimental to supported.** A required CI lane runs the
  integration suite against rootless Podman. Beyond the parity fixes already
  landed (local image-ref qualification, `podman ps` JSON shape, runtime
  selection across `up`/`exec`/`down`), this adds the rootless-host arguments
  mirroring upstream `getPodmanArgs`: `--security-opt label=disable` (so host
  bind mounts are accessible without the destructive `:Z` relabel) and
  `--userns=keep-id` for non-root users (skipped for root, and when the user
  supplies their own `--uidmap`/`--gidmap`). `run-user-commands` and `set-up`
  now honor `--runtime`/`DEACON_CONTAINER_RUNTIME` like the other commands, and
  GPU detection no longer emits a spurious WARN under Podman (it cleanly reports
  no GPU — CDI passthrough remains a follow-up). See
  [#30](https://github.com/get2knowio/deacon/issues/30).

- `DEACON_OVERRIDE_CONFIG` environment variable as an alternative to the
  `--override-config` flag (the explicit flag takes precedence). Uses clap-native
  `env` support, so `--help` advertises it.

- **`--merge-config <path>`** (repeatable; also `DEACON_MERGE_CONFIG` for a single
  path) deep-overlays a `devcontainer.json` fragment onto the base config, later
  flags winning. This is the CLI analogue of a profile `mergeConfig` and the new
  home for the *merge* behavior that `--override-config` used to provide. See
  [#285](https://github.com/get2knowio/deacon/issues/285).

### Changed

- **Breaking: `--override-config` now REPLACES the base config** instead of
  deep-merging a fragment onto it, matching the reference devcontainer CLI
  (`readDocument(overrideConfigFile ?? configFile)`) and fixing the spec-parity
  gap [#285](https://github.com/get2knowio/deacon/issues/285). The named file
  (resolved through its own `extends` chain) becomes the base; settings/profile
  `mergeConfig` and `--merge-config` fragments still overlay on top. To keep the
  old overlay behavior, switch to `--merge-config` (and `DEACON_MERGE_CONFIG` in
  place of `DEACON_OVERRIDE_CONFIG`). The user-scoped profile field is likewise
  named `mergeConfig` (it deep-overlays); `overrideConfig` in `settings.json` is
  no longer recognized.

- **Breaking:** the container runtime environment variable is now
  `DEACON_CONTAINER_RUNTIME` (previously `DEACON_RUNTIME`), aligning the variable
  with the name `doctor` already reported. `DEACON_RUNTIME` is no longer
  recognized; use `DEACON_CONTAINER_RUNTIME` (or the `--runtime` flag).

- Build the entire in-scope consumer CLI surface as a single binary. Removed the
  `default = ["full"]` / `full = []` Cargo feature gate from the `deacon` crate
  along with all ~55 `#[cfg(feature = "full")]` / `#[cfg_attr(not(feature = "full"), …)]`
  attributes, and dropped the MVP-vs-full split from CI (`ci.yml`), the release
  workflow (`release.yml`), and the `Makefile`. `--no-default-features` is now a
  no-op. Subcommands such as `build`, `doctor`, `templates`, `outdated`, and
  `run-user-commands` are always compiled in.

- Minimum Supported Rust Version (MSRV) raised from 1.85 to **1.95**. Direct and
  transitive dependencies (e.g. `sysinfo` 0.39, `testcontainers` 0.27, `etcetera`)
  now require a newer rustc than 1.85, and the MSRV-aware resolver could no longer
  keep `Cargo.lock` compatible with 1.85 without impractical downgrades. The CI
  `MSRV (cargo check)` job now pins `dtolnay/rust-toolchain@1.95`, and `Cargo.lock`
  was regenerated. Restores the green MSRV gate (was failing on `main`). Also
  allows the `clippy::collapsible_if` lint workspace-wide, which clippy 1.95
  newly raises on `if cond { if let .. {} }` (suggesting let-chains); the nested
  form is kept for readability rather than churning ~60 call sites.

### Removed

- Removed out-of-scope feature-authoring (OCI publish/upload) code from
  `deacon-core`. Per the consumer-only constitution (§II), the publish/upload
  implementation was unreachable from any binary (every caller was a test) and
  has been deleted: `publish_feature`, `publish_template`,
  `publish_feature_multi_tag`, `publish_collection_metadata`, the
  `upload_blob`/`upload_manifest` helpers, the `PublishResult` type, the
  `OciPublish*` progress events, the `registry.publish` span, and the
  publish-only `HttpClient::put_with_headers` / `post_with_headers` trait
  methods (with their impls and mocks). The consumer-side fetch/pull/install
  path is unchanged.

### Added
- `cargo-deny` security gate in CI (`.github/workflows/ci.yml` `security` job),
  running on PR/push plus a daily 07:00 UTC schedule. Policy defined in
  `deny.toml`.
- `CHANGELOG.md` (this file) and `docs/ROADMAP_TO_1.0.md` (1.0 readiness
  report and roadmap).
- One-time WARN when `--runtime podman` (or `DEACON_CONTAINER_RUNTIME=podman`) is
  selected, surfacing Podman's experimental status without spamming.
- Smoke tests covering `run-user-commands --container-id` and
  `run-user-commands --id-label` paths.
- **Lockfile graduation (PR-4):** `--no-lockfile`, `--frozen-lockfile`, and
  legacy `--experimental-lockfile <PATH>` / `--experimental-frozen-lockfile`
  (hidden aliases, WARN-on-use). After `up` resolves features the writer
  emits a trailing-newline-terminated `devcontainer-lock.json` byte-identical
  to upstream `devcontainers/cli`'s `writeLockfile`: Feature ids sorted, and
  each entry's keys in the reference's order, `version, resolved, integrity`
  (then `dependsOn`). `--frozen-lockfile` compares the freshly-built lockfile
  against the on-disk file as a *document* rather than as bytes — so a lockfile
  the reference CLI wrote, or one an editor reformatted, still validates
  ([#557](https://github.com/get2knowio/deacon/issues/557)) — and fails with
  the upstream-aligned messages
  `"Lockfile does not exist."` / `"Lockfile does not match."`. Read-only
  workspaces (EROFS/EACCES) downgrade to a WARN. Schema parity fix: the
  `dependsOn` field now serializes as camelCase.
- **`set-up` subcommand** (`deacon set-up --container-id <id>`): convert an
  already-running container into a DevContainer by applying configuration +
  image metadata, executing lifecycle hooks (`onCreate` → `updateContent` →
  `postCreate` → `postStart` → `postAttach`), optionally installing
  dotfiles, and emitting a single-line JSON result on stdout per
  the [`set-up` command reference](docs/CLI_REFERENCE.md#set-up).
  Flags: `--config`, `--skip-post-create`, `--skip-non-blocking-commands`,
  `--remote-env`, `--dotfiles-repository` / `--dotfiles-install-command` /
  `--dotfiles-target-path`, `--include-configuration`,
  `--include-merged-configuration`, `--container-data-folder`,
  `--container-system-data-folder`.
- **`set-up` /etc patches:** marker-guarded, append-only patches to
  `/etc/environment` (PAM-escaped `KEY="VALUE"` block) and `/etc/profile`
  (re-exports PATH from `/etc/environment` for login shells), wrapped in
  `# >>> deacon set-up >>>` ... `# <<< deacon set-up <<<` delimiters. Marker
  files at `{container_system_data_folder}/.patchEtcEnvironmentMarker` and
  `.patchEtcProfileMarker` (default `/var/devcontainer/`). Best-effort:
  failures emit a WARN and proceed (spec §9).
- **`upgrade` subcommand** (`deacon upgrade`): regenerates
  `devcontainer-lock.json` from the currently resolved Feature set. See the
  [`upgrade` command reference](docs/CLI_REFERENCE.md#upgrade).
  Resolves every Feature against the OCI registry, builds a fresh
  `Lockfile`, and either writes it via `write_lockfile(force_init = true)`
  or prints the canonical JSON to stdout with `--dry-run`. Flags:
  `--dry-run`, `--docker-path`, `--docker-compose-path`. Hidden Dependabot
  flags `-f/--feature` + `-v/--target-version` rewrite the matching feature
  key in `devcontainer.json` in place (text-level surgical edit preserving
  comments/whitespace) before the regenerate phase. Argument validation
  mirrors upstream exactly (`"The '--target-version' and '--feature' flag
  must be used together."`, `"Invalid version 'X'.  Must be in the form
  of 'x', 'x.y', or 'x.y.z'"`).
- **Features-during-`build`** for Dockerfile-based configs: `deacon build`
  no longer fails fast when features are declared. After the user's
  `docker build`, a second BuildKit pass layers features on top of the
  resulting image (reuses `up`'s `build_image_with_features` helper) and
  writes the lockfile next to `devcontainer.json` via
  `write_lockfile(force_init = true)`. Read-only workspaces (EROFS/EACCES)
  downgrade to a WARN. Compose and image-reference builds still fail fast
  with features — their integration patterns differ enough to warrant
  separate follow-ups. Cache invalidation: when features are present the
  cache check is skipped (the current `config_hash` does not yet fold in
  feature digests).

### Changed
- **Spec parity:** `devcontainer.metadata` image label is now always emitted as
  a JSON array of partial-config entries, matching
  [devcontainers/cli#1199](https://github.com/devcontainers/cli/pull/1199)
  (v0.86.0). Readers tolerate both the new array form and the legacy single-
  object form for backwards compatibility with images built by older Deacon
  versions.
- `run-user-commands` now honors `--container-id` and `--id-label` (precedence:
  `--container-id` > `--id-label` > workspace-based discovery). Previously both
  flags were accepted but silently ignored (#269).
- Podman runtime status documented as **experimental in 1.0** (trait-level
  support is complete; rootless-Podman parity items and dedicated test coverage
  targeted for 1.1, tracked in
  [#30](https://github.com/get2knowio/deacon/issues/30)). README, `CLAUDE.md`,
  and `--help` text updated.
- Minimum Supported Rust Version (MSRV) bumped from 1.70 to 1.82 (no
  language-feature gates introduced; unblocks modern dependencies under the
  MSRV-aware resolver default).

### Fixed
- `read-configuration` now correctly handles `devcontainer.metadata` labels
  emitted in upstream array form (previously the reader expected a single
  object and would mis-merge).
- `read-configuration` cleanup: removed stale `#[allow(dead_code)]`
  annotations and obsolete `TODO(#268)` comments on the already-implemented
  `--container-id` / `--id-label` fields.
- `docker_retry` unit tests use `/usr/bin/true` instead of `/bin/true` so the
  `Test (MVP fast) (macos)` CI job passes (`/bin/true` is absent on the macOS
  GHA runner images).

### Notes
The 1.0 audit reclassified several roadmap items as non-issues after
exploration. Recording here as an audit trail:

- **`serde_yaml` migration** — not applicable. The workspace does not depend
  on `serde_yaml` (verified via `cargo tree -i serde_yaml`).
- **`async-tar` / `tokio-tar` "TARmageddon" CVE-2025-62518** — not vulnerable.
  Deacon uses the synchronous `tar` crate (0.4.x), which is not affected.
- **`json5` migration to `jsonc-parser`** — deferred. `json5 1.3.x` is the
  maintained fork (the unmaintained crate is the 0.4 line); `cargo deny check
  advisories` confirms RUSTSEC-2025-0120 does not apply. `jsonc-parser` is not
  serde-compatible and would add ~100 lines of AST translation for no
  functional gain.
- **Issue #1** ("features installed in running container instead of during
  image build") — features are already installed at build time via Dockerfile
  composition and BuildKit `RUN --mount=type=bind` (see
  `crates/core/src/dockerfile_generator.rs` and the bead 14a/14b commits
  `f4997b9` / `65af5bb`). Issue can be verified-and-closed; no implementation
  work needed.

## [Pre-history]

Earlier releases were not formally tracked here. Notable inflection points:

- 2026-05: bead 14b — features installed during build for Compose `build:`
  service shapes (commit `65af5bb`).
- 2026-05: feat — retry transient Docker build failures (commit `f094fdb`).
- 2026-04: feat(exec) — three-pass variable substitution with `containerEnv`
  (commit `0461268`).
- 2025-12 → 2026-05: progressive build-out of the consumer-side CLI surface
  (`up`, `down`, `exec`, `build`, `read-configuration`, `run-user-commands`,
  `templates`, `outdated`, `config`) per `.specify/memory/constitution.md`.

[Unreleased]: https://github.com/get2knowio/deacon/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/get2knowio/deacon/compare/v0.5.0...v0.6.0
