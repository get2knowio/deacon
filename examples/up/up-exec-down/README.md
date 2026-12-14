# up → exec → down (compound-flow resolution)

Demonstrates that subcommands resolve the **same** container across a session
using only `--workspace-folder` — no `--container-id` and no `--id-label`.

This is the regression guard for [#187](https://github.com/get2knowio/deacon/issues/187):
`up` and `exec`/`run-user-commands` must compute the **same**
`devcontainer.configHash` label for an identical `devcontainer.json`. When they
diverge, `exec --workspace-folder X` cannot find the container that
`up --workspace-folder X` just created.

## What it does

```bash
# 1. up creates the container; postCreate writes /tmp/identity-marker.
deacon up --workspace-folder . --remove-existing-container

# 2. exec resolves THAT container purely by workspace folder and reads the marker
deacon exec --workspace-folder . cat /tmp/identity-marker
#   -> up-exec-down-ok

# 3. run-user-commands shares the same identity-resolution path
deacon run-user-commands --workspace-folder .

# 4. down --remove resolves the container by workspace folder and removes it.
#    The config is image-based, so its default shutdownAction is stopContainer:
#    plain `down` would only STOP it and leave an exited container behind.
deacon down --workspace-folder . --remove
docker ps -aq --filter "label=devcontainer.local_folder=$PWD"
#   -> (nothing)
```

The canary fails loudly if `exec` resolves a *different* container (the marker
won't match) or none at all (the #187 symptom), or if any container labelled
with this folder remains after `down --remove`.

## Why no `--mount-workspace-git-root false`

`run-user-commands` and `down` do not accept that flag, while `up` and `exec`
do. Passing it to only some subcommands makes them derive different
in-container workspace folders, and `exec` / `run-user-commands` then fail to
`chdir` (rc 127). Every subcommand therefore uses the default: inside this
monorepo `up` mounts the git root. Container **identity** is anchored to
`--workspace-folder` regardless of the mount source, which is the property
under test.

## Run

```bash
./exec.sh
```

Requires Docker. The script removes the container on exit, including after
an early failure (`down --remove`, then a sweep by the
`devcontainer.local_folder` label).
