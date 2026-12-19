#!/usr/bin/env bash
# Run the three primary qualification shapes against one deacon binary.
#
# Shapes: image reference, Dockerfile + local Feature, Compose + local Feature.
# Prints one JSON metadata document on stdout (digest, host, runtime, per-shape
# result). Deacon's own stdout/stderr go to files under the temp workspace and
# are removed with it.
#
# A missing runtime, a missing binary, a runtime that does not answer `info`,
# or a Podman API socket that is absent while every command that did run
# succeeded: the document says NOT-RUN and the process exits 2. That is not
# a pass and not a product failure. A shape command that ran and failed
# exits 1 after cleanup.
#
# `down` is always `--remove`. Plain `down` only stops: the container (and,
# for Compose, the project network) would stay behind. `--remove` does not
# delete named volumes. Helper-owned intermediate images (`deacon-build:`,
# `deacon-devcontainer-features:`) are removed explicitly — there is no prune.
# So is every image Compose built for the Compose shape: those are found by the
# `com.docker.compose.project` label of THIS run's container (the project name
# deacon derived from this run's temp workspace), never by a name pattern.
#
# Usage:
#   scripts/qualify/run-shapes.sh --runtime docker --bin /path/to/deacon
#   scripts/qualify/run-shapes.sh --runtime podman --bin /path/to/deacon
set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
# shellcheck source=scripts/qualify/common.sh
source "$SCRIPT_DIR/common.sh"

usage() {
  cat <<'EOF'
Usage: scripts/qualify/run-shapes.sh --runtime docker|podman --bin PATH

Runs image, Dockerfile+Features, and Compose+Features. Removes each
workspace's containers with `down --remove` (plain `down` only stops),
removes helper-owned feature/build image tags and the images Compose built
for this run's project, and deletes the temp dir.

Exit 2, JSON result NOT-RUN: the runtime or binary cannot be used, or the
only gap is a missing prerequisite (Podman API socket) and no shape command
failed. That is not a pass.
Exit 1, JSON result fail: a shape command ran and failed. Read `shapes[]`
for which one. The temp log is removed; its tail is in that shape's cause.
Exit 0, JSON result pass: every shape passed.

Paste each `shapes[]` entry into its own matrix cell. Do not copy a
top-level pass onto a shape that did not run.
EOF
}

RUNTIME=""
BIN_RAW=""
require_value() {
  if [[ $# -lt 2 || -z "${2:-}" ]]; then
    echo "missing value for $1" >&2
    usage >&2
    exit 2
  fi
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --runtime)
      require_value "$@"
      RUNTIME="$2"
      shift 2
      ;;
    --bin)
      require_value "$@"
      BIN_RAW="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "unknown argument: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ -z "$RUNTIME" || -z "$BIN_RAW" ]]; then
  usage >&2
  exit 2
fi
if [[ "$RUNTIME" != "docker" && "$RUNTIME" != "podman" ]]; then
  echo "runtime must be docker or podman (got: $RUNTIME)" >&2
  exit 2
fi

DATE_ISO="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
HOST_UNAME="$(uname -srm)"
ROOT=""
BIN=""
START_DIGEST=""
declare -a CLEANUP_ERRORS=()

emit_json() {
  # Args: top_result cause image_result image_cause docker_result docker_cause compose_result compose_cause
  local cleanup_json=""
  if ((${#CLEANUP_ERRORS[@]} > 0)); then
    cleanup_json=$(printf '%s\n' "${CLEANUP_ERRORS[@]}" | python3 -c 'import json,sys; print(json.dumps([l.rstrip("\n") for l in sys.stdin if l.strip()]))')
  else
    cleanup_json="[]"
  fi
  DATE_ISO="$DATE_ISO" HOST_UNAME="$HOST_UNAME" RUNTIME="$RUNTIME" BIN="$BIN" \
    BIN_SHA256="${START_DIGEST:-}" CLEANUP_JSON="$cleanup_json" \
    TOP_RESULT="$1" TOP_CAUSE="$2" \
    IMAGE_RESULT="$3" IMAGE_CAUSE="$4" \
    DOCKERFILE_RESULT="$5" DOCKERFILE_CAUSE="$6" \
    COMPOSE_RESULT="$7" COMPOSE_CAUSE="$8" \
    python3 - <<'PY'
import json, os, subprocess
bin_path = os.environ["BIN"]
digest = os.environ.get("BIN_SHA256") or None
version = None
runtime_version = None
if digest is None and os.path.isfile(bin_path):
    import hashlib
    h = hashlib.sha256()
    with open(bin_path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    digest = h.hexdigest()
if os.path.isfile(bin_path):
    try:
        version = subprocess.check_output([bin_path, "--version"], text=True, stderr=subprocess.STDOUT).strip()
    except Exception as exc:
        version = f"<unavailable: {exc}>"
runtime = os.environ["RUNTIME"]
try:
    runtime_version = subprocess.check_output([runtime, "version"], text=True, stderr=subprocess.STDOUT).strip()
except Exception:
    runtime_version = None
doc = {
    "date": os.environ["DATE_ISO"],
    "host": os.environ["HOST_UNAME"],
    "runtime": runtime,
    "runtime_version": runtime_version,
    "binary": bin_path,
    "binary_version": version,
    "binary_sha256": digest,
    "result": os.environ["TOP_RESULT"],
    "cause": os.environ["TOP_CAUSE"] or None,
    "cleanup_errors": json.loads(os.environ["CLEANUP_JSON"]),
    "shapes": [
        {"id": "image", "result": os.environ["IMAGE_RESULT"], "cause": os.environ["IMAGE_CAUSE"] or None},
        {"id": "dockerfile+features", "result": os.environ["DOCKERFILE_RESULT"], "cause": os.environ["DOCKERFILE_CAUSE"] or None},
        {"id": "compose+features", "result": os.environ["COMPOSE_RESULT"], "cause": os.environ["COMPOSE_CAUSE"] or None},
    ],
}
print(json.dumps(doc, indent=2))
PY
}

not_run() {
  local cause="$1"
  echo "NOT-RUN: $cause" >&2
  emit_json "NOT-RUN" "$cause" "NOT-RUN" "$cause" "NOT-RUN" "$cause" "NOT-RUN" "$cause"
  exit 2
}

BIN=$(resolve_bin_to_absolute "$BIN_RAW") || not_run "could not resolve binary path: $BIN_RAW"
if [[ ! -f "$BIN" ]]; then
  not_run "binary not found: $BIN"
fi
if [[ ! -x "$BIN" ]]; then
  not_run "binary is not executable: $BIN"
fi
if ! assert_deacon_binary "$BIN"; then
  not_run "binary failed deacon identification (see stderr)"
fi
START_DIGEST=$(sha256_file "$BIN")

if ! command -v "$RUNTIME" >/dev/null 2>&1; then
  not_run "no '$RUNTIME' on PATH (container runtime unavailable)"
fi
if ! "$RUNTIME" info >/dev/null 2>&1; then
  not_run "'$RUNTIME info' failed; daemon is not usable"
fi

PODMAN_SOCK=""
COMPOSE_PREREQ=""
if [[ "$RUNTIME" == "podman" ]]; then
  PODMAN_SOCK="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/podman/podman.sock"
  if [[ ! -S "$PODMAN_SOCK" ]]; then
    COMPOSE_PREREQ="podman API socket is not listening at $PODMAN_SOCK; Compose needs 'podman system service' or the user socket. This is a prerequisite, not a product pass."
  fi
fi

ROOT="$(mktemp -d "${TMPDIR:-/tmp}/deacon-qualify.XXXXXX")"

is_helper_owned_ref() {
  case "$1" in
    deacon-build:* | deacon-devcontainer-features:*) return 0 ;;
    *) return 1 ;;
  esac
}

list_helper_image_refs() {
  "$RUNTIME" image ls --format '{{.Repository}}:{{.Tag}}' 2>/dev/null \
    | grep -E '^(deacon-build|deacon-devcontainer-features):' \
    | sort -u || true
}

remove_image_refs() {
  local ref
  for ref in "$@"; do
    [[ -z "$ref" || "$ref" == "<none>:<none>" ]] && continue
    if ! "$RUNTIME" image rm -f "$ref" >/dev/null 2>&1; then
      CLEANUP_ERRORS+=("image rm failed for $ref")
    fi
  done
}

# Compose project names carried by this workspace's containers. Read from the
# container (its id, else the `devcontainer.local_folder` label deacon stamps
# with the workspace path), so only a project this run created is named.
compose_projects_for() {
  local ws="$1" cid="${2:-}" id project
  local -a ids=()
  if [[ -n "$cid" ]]; then
    ids=("$cid")
  else
    mapfile -t ids < <("$RUNTIME" ps -aq --filter "label=devcontainer.local_folder=$ws" 2>/dev/null || true)
  fi
  for id in "${ids[@]}"; do
    [[ -z "$id" ]] && continue
    project=$("$RUNTIME" inspect -f '{{index .Config.Labels "com.docker.compose.project"}}' "$id" 2>/dev/null || true)
    [[ -z "$project" || "$project" == "<no value>" ]] && continue
    printf '%s\n' "$project"
  done | sort -u
}

# Every image (tag, or id when untagged) Compose built for one project.
list_compose_project_image_refs() {
  local project="$1"
  "$RUNTIME" image ls -a --filter "label=com.docker.compose.project=$project" \
    --format '{{.Repository}}:{{.Tag}} {{.ID}}' 2>/dev/null \
    | awk '{ if ($1 == "<none>:<none>") print $2; else print $1 }' \
    | sort -u || true
}

# Called from the EXIT trap. Shellcheck cannot see that invocation.
# shellcheck disable=SC2317
down_workspace() {
  local ws="$1"
  if [[ -d "$ws" && -n "$BIN" && -x "$BIN" ]]; then
    "$BIN" --runtime "$RUNTIME" down --workspace-folder "$ws" --remove >/dev/null 2>&1 || true
  fi
}

declare -a TRAP_OWNED_REFS=()
declare -a TRAP_COMPOSE_PROJECTS=()

remove_image_refs_quiet() {
  local ref
  for ref in "$@"; do
    [[ -z "$ref" || "$ref" == "<none>:<none>" ]] && continue
    "$RUNTIME" image rm -f "$ref" >/dev/null 2>&1 || true
  done
}

# Called from the EXIT trap (and from INT/TERM via exit).
# shellcheck disable=SC2317
cleanup() {
  local status=$?
  trap - EXIT INT TERM
  if [[ -n "$ROOT" && -d "$ROOT" ]]; then
    local project
    while IFS= read -r project; do
      [[ -n "$project" ]] && TRAP_COMPOSE_PROJECTS+=("$project")
    done < <(compose_projects_for "$ROOT/compose")
    down_workspace "$ROOT/image"
    down_workspace "$ROOT/dockerfile"
    down_workspace "$ROOT/compose"
    remove_image_refs_quiet "${TRAP_OWNED_REFS[@]}"
    for project in "${TRAP_COMPOSE_PROJECTS[@]}"; do
      # shellcheck disable=SC2046
      remove_image_refs_quiet $(list_compose_project_image_refs "$project")
    done
    rm -rf "$ROOT" || true
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

write_local_feature() {
  local dest="$1"
  mkdir -p "$dest/hello-feature"
  cat >"$dest/hello-feature/devcontainer-feature.json" <<'EOF'
{
  "id": "qualify-hello",
  "version": "1.0.0",
  "name": "Qualify hello",
  "description": "Writes a marker file so qualification can see the Feature install."
}
EOF
  cat >"$dest/hello-feature/install.sh" <<'EOF'
#!/bin/sh
set -e
mkdir -p /usr/local/share/deacon-qualify
echo qualify-marker > /usr/local/share/deacon-qualify/marker
EOF
  chmod 755 "$dest/hello-feature/install.sh"
}

capture_tail() {
  local log="$1"
  if [[ -f "$log" ]]; then
    python3 -c 'import pathlib, sys
data = pathlib.Path(sys.argv[1]).read_bytes()[-8000:]
text = data.decode("utf-8", "replace")
sys.stdout.write("\n".join(text.splitlines()[-20:])[:2000])' "$log" || true
  fi
}

fail_shape() {
  local name="$1"
  local log="$2"
  local tail=""
  tail="$(capture_tail "$log")"
  echo "shape ${name} failed; temp log is removed on exit" >&2
  if [[ -n "$tail" ]]; then
    printf '%s\n' "$tail" >&2
    printf '%s' "$tail"
  else
    printf '%s' "command failed with no log output"
  fi
}

extract_container_id_from_log() {
  local log="$1"
  python3 -c 'import json, pathlib, sys

def extract_json(text: str):
    for line in text.splitlines():
        t = line.strip()
        if t.startswith("{") and t.endswith("}"):
            try:
                return json.loads(t)
            except json.JSONDecodeError:
                pass
    lines = text.splitlines()
    for i in range(len(lines) - 1, -1, -1):
        if lines[i].strip().startswith("{"):
            blob = "\n".join(lines[i:])
            try:
                return json.loads(blob)
            except json.JSONDecodeError:
                continue
    raise SystemExit(1)

text = pathlib.Path(sys.argv[1]).read_text(errors="replace")
obj = extract_json(text)
if obj.get("outcome") != "success":
    raise SystemExit(2)
cid = obj.get("containerId") or ""
if not str(cid).strip():
    raise SystemExit(3)
print(cid)' "$log"
}

run_shape() {
  # $1 name, $2 workspace. Returns 0 on success. Logs beside the workspace.
  local name="$1"
  local ws="$2"
  local log="$ROOT/${name}.log"
  local -a owned_refs=()
  local tags_before tags_after ref cid img marker

  collect_owned_refs_after_up() {
    local project
    cid=$(extract_container_id_from_log "$log" 2>/dev/null || true)
    if [[ -n "${cid:-}" ]]; then
      img=$("$RUNTIME" inspect -f '{{.Config.Image}}' "$cid" 2>/dev/null || true)
      if [[ -n "$img" ]] && is_helper_owned_ref "$img"; then
        owned_refs+=("$img")
      fi
    fi
    # Compose-built service images (`<project>-<service>`), by this run's
    # project label. Recorded for the EXIT trap too, before `down` removes the
    # container that names the project.
    while IFS= read -r project; do
      [[ -z "$project" ]] && continue
      TRAP_COMPOSE_PROJECTS+=("$project")
      while IFS= read -r ref; do
        [[ -n "$ref" ]] && owned_refs+=("$ref")
      done < <(list_compose_project_image_refs "$project")
    done < <(compose_projects_for "$ws" "${cid:-}")
    tags_after=$(list_helper_image_refs)
    while IFS= read -r ref; do
      [[ -z "$ref" ]] && continue
      owned_refs+=("$ref")
    done < <(comm -13 <(printf '%s\n' "$tags_before") <(printf '%s\n' "$tags_after"))
  }

  shape_abort() {
    collect_owned_refs_after_up
    if [[ "$name" == "compose" && ${#TRAP_COMPOSE_PROJECTS[@]} -eq 0 ]]; then
      # No container ever named the project, so there is no label to scope a
      # removal by. Say so rather than guess with a name pattern.
      CLEANUP_ERRORS+=("compose shape failed before a container named its project; any image Compose built for it was not removed")
    fi
    "$BIN" --runtime "$RUNTIME" down --workspace-folder "$ws" --remove >>"$log" 2>&1 || true
    if ((${#owned_refs[@]} > 0)); then
      mapfile -t owned_refs < <(printf '%s\n' "${owned_refs[@]}" | sort -u)
      remove_image_refs "${owned_refs[@]}"
      TRAP_OWNED_REFS+=("${owned_refs[@]}")
    fi
  }

  tags_before=$(list_helper_image_refs)

  if ! "$BIN" --runtime "$RUNTIME" up --workspace-folder "$ws" --trust-workspace --remove-existing-container >"$log" 2>&1; then
    echo "qualify: up exited non-zero" >>"$log"
    shape_abort
    return 1
  fi

  if ! extract_container_id_from_log "$log" >/dev/null; then
    echo "qualify: up JSON missing outcome=success or containerId" >>"$log"
    shape_abort
    return 1
  fi

  collect_owned_refs_after_up

  if ! "$BIN" --runtime "$RUNTIME" exec --workspace-folder "$ws" -- test -d /workspace >>"$log" 2>&1; then
    echo "qualify: workspace folder /workspace not present (workspaceMount?)" >>"$log"
    shape_abort
    return 1
  fi

  if ! "$BIN" --runtime "$RUNTIME" exec --workspace-folder "$ws" -- true >>"$log" 2>&1; then
    echo "qualify: exec exited non-zero" >>"$log"
    shape_abort
    return 1
  fi

  if [[ "$name" != "image" ]]; then
    marker=$("$BIN" --runtime "$RUNTIME" exec --workspace-folder "$ws" -- cat /usr/local/share/deacon-qualify/marker 2>>"$log") || {
      echo "qualify: feature marker missing" >>"$log"
      shape_abort
      return 1
    }
    marker=${marker//$'\r'/}
    marker=${marker//$'\n'/}
    if [[ "$marker" != "qualify-marker" ]]; then
      echo "qualify: feature marker content mismatch (got: ${marker})" >>"$log"
      shape_abort
      return 1
    fi
  fi

  if ! "$BIN" --runtime "$RUNTIME" down --workspace-folder "$ws" --remove >>"$log" 2>&1; then
    echo "qualify: down --remove exited non-zero" >>"$log"
    shape_abort
    return 1
  fi

  if ((${#owned_refs[@]} > 0)); then
    mapfile -t owned_refs < <(printf '%s\n' "${owned_refs[@]}" | sort -u)
    remove_image_refs "${owned_refs[@]}"
    TRAP_OWNED_REFS+=("${owned_refs[@]}")
  fi
  return 0
}

mkdir -p "$ROOT/image/.devcontainer"
cat >"$ROOT/image/.devcontainer/devcontainer.json" <<'EOF'
{
  "name": "qualify-image",
  "image": "alpine:3.18",
  "workspaceFolder": "/workspace",
  "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
  "overrideCommand": true
}
EOF

mkdir -p "$ROOT/dockerfile/.devcontainer"
cat >"$ROOT/dockerfile/.devcontainer/Dockerfile" <<'EOF'
FROM alpine:3.18
EOF
write_local_feature "$ROOT/dockerfile/.devcontainer"
cat >"$ROOT/dockerfile/.devcontainer/devcontainer.json" <<'EOF'
{
  "name": "qualify-dockerfile",
  "build": { "dockerfile": "Dockerfile" },
  "workspaceFolder": "/workspace",
  "workspaceMount": "source=${localWorkspaceFolder},target=/workspace,type=bind",
  "overrideCommand": true,
  "features": { "./hello-feature": {} }
}
EOF

mkdir -p "$ROOT/compose/.devcontainer"
cat >"$ROOT/compose/.devcontainer/Dockerfile" <<'EOF'
FROM alpine:3.18
EOF
cat >"$ROOT/compose/.devcontainer/docker-compose.yml" <<'EOF'
services:
  app:
    build:
      context: .
      dockerfile: Dockerfile
    command: sleep infinity
    volumes:
      - ../:/workspace
EOF
write_local_feature "$ROOT/compose/.devcontainer"
cat >"$ROOT/compose/.devcontainer/devcontainer.json" <<'EOF'
{
  "name": "qualify-compose",
  "dockerComposeFile": "docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/workspace",
  "shutdownAction": "stopCompose",
  "features": { "./hello-feature": {} }
}
EOF

IMAGE_RESULT="fail"
IMAGE_CAUSE=""
DOCKERFILE_RESULT="fail"
DOCKERFILE_CAUSE=""
COMPOSE_RESULT="fail"
COMPOSE_CAUSE=""
SHAPE_FAIL=0
PREREQ_GAP=0

if run_shape image "$ROOT/image"; then
  IMAGE_RESULT="pass"
else
  IMAGE_CAUSE="$(fail_shape image "$ROOT/image.log")"
  SHAPE_FAIL=1
fi
if run_shape dockerfile "$ROOT/dockerfile"; then
  DOCKERFILE_RESULT="pass"
else
  DOCKERFILE_CAUSE="$(fail_shape dockerfile "$ROOT/dockerfile.log")"
  SHAPE_FAIL=1
fi
if [[ -n "$COMPOSE_PREREQ" ]]; then
  COMPOSE_RESULT="NOT-RUN"
  COMPOSE_CAUSE="$COMPOSE_PREREQ"
  PREREQ_GAP=1
elif run_shape compose "$ROOT/compose"; then
  COMPOSE_RESULT="pass"
else
  COMPOSE_CAUSE="$(fail_shape compose "$ROOT/compose.log")"
  SHAPE_FAIL=1
fi

END_DIGEST=$(sha256_file "$BIN")
if [[ "$END_DIGEST" != "$START_DIGEST" ]]; then
  emit_json "fail" "binary sha256 changed during qualification run" \
    "$IMAGE_RESULT" "$IMAGE_CAUSE" "$DOCKERFILE_RESULT" "$DOCKERFILE_CAUSE" \
    "$COMPOSE_RESULT" "$COMPOSE_CAUSE"
  exit 1
fi

if ((${#CLEANUP_ERRORS[@]} > 0)); then
  printf 'cleanup warnings:\n' >&2
  printf '  %s\n' "${CLEANUP_ERRORS[@]}" >&2
fi

if [[ "$SHAPE_FAIL" -eq 0 && "$PREREQ_GAP" -eq 0 ]]; then
  emit_json "pass" "" "$IMAGE_RESULT" "$IMAGE_CAUSE" "$DOCKERFILE_RESULT" "$DOCKERFILE_CAUSE" "$COMPOSE_RESULT" "$COMPOSE_CAUSE"
  exit 0
fi
if [[ "$SHAPE_FAIL" -ne 0 ]]; then
  emit_json "fail" "one or more shape commands failed" "$IMAGE_RESULT" "$IMAGE_CAUSE" "$DOCKERFILE_RESULT" "$DOCKERFILE_CAUSE" "$COMPOSE_RESULT" "$COMPOSE_CAUSE"
  exit 1
fi
emit_json "NOT-RUN" "${COMPOSE_CAUSE}" "$IMAGE_RESULT" "$IMAGE_CAUSE" "$DOCKERFILE_RESULT" "$DOCKERFILE_CAUSE" "$COMPOSE_RESULT" "$COMPOSE_CAUSE"
exit 2