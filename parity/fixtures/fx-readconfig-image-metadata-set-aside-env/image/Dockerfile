# Fixture image for `case-readconfig-image-metadata-set-aside-env-differential` (#1120).
# Its `devcontainer.metadata` label types `remoteEnv` and `portsAttributes` as objects;
# the sibling configuration sets both aside as the string "ab", so the merge meets the
# reference's `Object.assign({}, ...entries.map(entry => entry.X))`
# (`src/spec-node/imageMetadata.ts:189,192`), which spreads a string to index keys over
# the image's names.
#
# Built locally (never published) to the `:local` tag the configuration names, by
# `scripts/parity/prepull-fixture-images.sh` and the parity workflow.
FROM alpine:3.19
LABEL devcontainer.metadata='[{"remoteEnv":{"IMAGE":"1"},"portsAttributes":{"3000":{"label":"web"}}}]'
