#!/usr/bin/env bash
# Reproducible deacon demo: install, up, exec, port forwarding, JSON for CI, down.
#
#   docs/launch/demo/demo.sh [path-to-deacon]
#
# Uses only busybox:1.36, whose httpd serves the page (no Features, no package
# installs inside the container).
# Output is sanitized as it is printed: the user's home and the temp workspace
# become ~ and ~/demo, and container ids become <container-id>, so a recording
# can be shared without leaking machine details. Cleans up after itself.
set -euo pipefail

DEACON="${1:-deacon}"
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"
cp -R "$HERE/project" "$WORK/demo"
WS="$WORK/demo"

sanitize() {
  sed -E \
    -e "s#${WS}#~/demo#g" \
    -e "s#${HOME}#~#g" \
    -e 's#\b[0-9a-f]{64}\b#<container-id>#g' \
    -e 's#\b[0-9a-f]{12}\b#<container-id>#g'
}
show() { printf '\n$ %s\n' "$*" | sanitize; }
run() { show "$*"; "$@" 2>&1 | sanitize; }

cleanup() {
  "$DEACON" down --workspace-folder "$WS" --remove >/dev/null 2>&1 || true
  rm -r "$WORK"
}
trap cleanup EXIT

run "$DEACON" --version

# 1. Start the container from the project's existing devcontainer.json, with the
#    user-space forwarder for its ports. stdout is one JSON document; progress
#    goes to stderr.
show "$DEACON up --workspace-folder $WS --auto-forward | jq '{outcome, remoteUser, remoteWorkspaceFolder}'"
"$DEACON" up --workspace-folder "$WS" --auto-forward 2>/dev/null \
  | jq '{outcome, remoteUser, remoteWorkspaceFolder}' | sanitize

# 2. Run commands in it.
run "$DEACON" exec --workspace-folder "$WS" uname -sm
show "$DEACON exec --workspace-folder $WS sh -c 'echo \"\$GREETING\"'"
# shellcheck disable=SC2016  # $GREETING is expanded inside the container
"$DEACON" exec --workspace-folder "$WS" sh -c 'echo "$GREETING"' 2>&1 | sanitize

# 3. The forwarded port answers on the host.
show curl -s http://127.0.0.1:8000/
for _ in 1 2 3 4 5 6 7 8 9 10; do
  if out="$(curl -s http://127.0.0.1:8000/)"; then echo "$out"; break; fi
  sleep 1
done

# 4. Machine-readable configuration for scripts and agents.
show "$DEACON read-configuration --workspace-folder $WS | jq '.configuration | {name, image, forwardPorts}'"
"$DEACON" read-configuration --workspace-folder "$WS" 2>/dev/null \
  | jq '.configuration | {name, image, forwardPorts}' | sanitize

# 5. A second up reuses the running container.
show "$DEACON up --workspace-folder $WS | jq -r .outcome"
"$DEACON" up --workspace-folder "$WS" 2>/dev/null | jq -r .outcome

# 6. Tear down what up made.
run "$DEACON" down --workspace-folder "$WS" --remove
