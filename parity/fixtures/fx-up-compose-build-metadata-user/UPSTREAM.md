Authored for this suite (not vendored).

A Compose `build:` service whose image names `remoteUser` ONLY in its
`devcontainer.metadata` label: the configuration names no user and the Dockerfile's own
`USER` is root, so the label is the one place `metauser` can come from. Built from stock
`alpine:3.19` during `up`, so it needs no prepulled `:local` image and can run on the
Docker lane.

The service deliberately names NO `image:`. With one, deacon resolved the service's image
up front and read its metadata even before the fix (measured: `metauser`), so only the
bare `build:` shape — every real template's, the one the G09 run met — tells the fix
apart from its absence.

`workspaceFolder: "/"` and no volumes, so nothing here depends on the host uid.

See #842 and `bhv-up-compose-result-reports-effective-user`.
