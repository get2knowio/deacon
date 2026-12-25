# Migrating from @devcontainers/cli

*Draft. Not published. The authoritative guide is `docs/MIGRATION.md`; this
article is its short version.*

## The short answer

Install deacon and replace `devcontainer` with `deacon` in your scripts. The
configuration does not change: deacon reads the same `devcontainer.json`, from the
same places (`.devcontainer/devcontainer.json`, `.devcontainer.json`, or
`.devcontainer/<name>/devcontainer.json`).

```console
devcontainer up --workspace-folder .        →  deacon up --workspace-folder .
devcontainer exec --workspace-folder . ls   →  deacon exec --workspace-folder . ls
devcontainer read-configuration …           →  deacon read-configuration …
devcontainer build …                        →  deacon build …
```

## What carries over

The consumer commands (`up`, `exec`, `build`, `read-configuration`,
`run-user-commands`, `set-up`, `templates apply`, `outdated`, `upgrade`) and their
flags, the JSON they print, lockfiles (`devcontainer-lock.json`), and the labels
that identify a workspace's container (`devcontainer.local_folder`,
`devcontainer.config_file`). Starting a workspace with one CLI and then the other
is not something the compatibility suite tests, so `down` with the CLI that ran
`up` before switching.

## What is different on purpose

Each of these is recorded with its reason in the compatibility ledger
**[link at publication]**:

- **Stricter configuration errors.** The reference silently drops a malformed
  property or accepts `"forwardPorts": "3000"`; deacon stops with the line and the
  cause. Unknown fields are still preserved.
- **`extends` is resolved.** deacon follows `extends` chains; the reference does
  not.
- **Compose project names** include a hash, so a folder name Compose rejects still
  works and two checkouts with the same name do not collide.
- **Workspace trust** can gate host-side hooks (`initializeCommand`).
- **Extra commands**: `down`, `doctor`, `config substitute`, `trust`, `settings`,
  `clean`.

## What is not there

Feature and template *authoring*: `features test`, `features package`,
`features publish` and their template equivalents. Keep the reference CLI for
those.

## Switching back

Nothing is converted, so there is nothing to undo. Uninstall deacon and use the
reference CLI again. `deacon down --remove` first removes the containers deacon
started; `deacon clean` removes deacon's own caches.
