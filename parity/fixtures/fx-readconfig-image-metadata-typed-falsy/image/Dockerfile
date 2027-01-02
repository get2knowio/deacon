# Fixture image for `case-readconfig-image-metadata-typed-falsy-differential` (#1124).
# Its `devcontainer.metadata` label sets a truthy value for every property the sibling
# configuration sets to a TYPED falsy one, so the merge meets the reference's rules
# (`src/spec-node/imageMetadata.ts`, `mergeConfiguration`): the last truthy value
# (`remoteUser`, `containerUser`, `shutdownAction`, `waitFor`, `otherPortsAttributes`),
# `some` (`init`) and the last boolean (`overrideCommand`, `updateRemoteUserUID`).
#
# Built locally (never published) to the `:local` tag the configuration names, by
# `scripts/parity/prepull-fixture-images.sh` and the parity workflow.
FROM alpine:3.19
LABEL devcontainer.metadata='[{"remoteUser":"imageuser","containerUser":"imageuser","shutdownAction":"none","waitFor":"postCreateCommand","otherPortsAttributes":{"onAutoForward":"silent"},"overrideCommand":true,"updateRemoteUserUID":true,"init":true}]'
