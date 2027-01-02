# Fixture image for `case-readconfig-image-metadata-set-aside-differential` (#1116
# follow-up). Its `devcontainer.metadata` label TYPES every property the sibling
# configuration sets aside, so the merge meets a typed image value beside a
# wrong-typed configuration value for each of the reference's merge rules
# (`src/spec-node/imageMetadata.ts`, `mergeConfiguration`): the last truthy value
# (`remoteUser`, `containerUser`, `shutdownAction`), `some` (`init`) and the last
# boolean (`overrideCommand`).
#
# Built locally (never published) to the `:local` tag the configuration names, by
# `scripts/parity/prepull-fixture-images.sh` and the parity workflow.
FROM alpine:3.19
LABEL devcontainer.metadata='[{"remoteUser":"imageuser","containerUser":"imageuser","shutdownAction":"none","overrideCommand":false,"init":false}]'
