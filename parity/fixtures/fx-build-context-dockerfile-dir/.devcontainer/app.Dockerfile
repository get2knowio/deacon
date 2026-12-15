FROM alpine:3.19
# marker.txt sits beside THIS Dockerfile, not beside devcontainer.json (one level
# down, in minimal/). It is only in the build context when the context defaults to
# the Dockerfile's directory, which is what the reference CLI does.
COPY marker.txt /marker.txt
