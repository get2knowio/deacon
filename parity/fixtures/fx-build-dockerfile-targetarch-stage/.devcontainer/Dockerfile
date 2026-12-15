# #812: the stage this build derives from is named by BuildKit's own `TARGETARCH`.
# Every architecture a CI host can have gets a stage, and they agree, so the case
# says the same thing on amd64 and arm64: what is under test is that the name
# RESOLVES, not which stage it picks (the unit tests cover the pick).
FROM alpine:3.19 AS base-amd64
USER nobody
FROM alpine:3.19 AS base-arm64
USER nobody
FROM base-${TARGETARCH}
RUN true
