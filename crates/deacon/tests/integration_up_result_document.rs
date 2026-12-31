//! Docker-gated checks of `up`'s JSON result document (#842, #843).
//!
//! The container id differs between deacon and the reference by construction,
//! so these properties cannot be a differential parity case, and the Docker-lane
//! `spec-expectation` cases can pin the id only by its shape; here it is checked
//! against the running container itself.
//!
//! - #842: a Compose `up` reports the `remoteUser` the service's image metadata
//!   names and the container's FULL 64-character id — on the first `up` and on
//!   the reattaching second one — for an `image:` service and for a `build:`
//!   service Compose itself builds. The lifecycle hook runs as that user too.
//! - #842: with no user named anywhere, the container's own `Config.User` is
//!   reported rather than a guessed `root`.
//! - #843: an `up` that fails after its container exists (a failing
//!   `postCreateCommand`) names that container in its error document, on the
//!   single-container and the Compose path; both documents carry
//!   `ociAuthDiagnostics`.
//!
//! Measured against the reference CLI 0.92.0, run as a non-root host user, on
//! the same shapes: it reports exactly these values. On a root runner deacon is
//! started as a non-root user (see [`up`]), so the measured substrate holds there too.
//!
//! Docker-gated: skips cleanly when Docker is unavailable.

mod support;

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn is_docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Tears down whatever an `up` in `workspace` left: the project or container
/// (`deacon down`, then a forced remove of every id the test saw, since `down`
/// may only stop), a Compose project's networks, and the images the test built
/// or Compose built for it.
struct Cleanup {
    workspace: std::path::PathBuf,
    containers: Vec<String>,
    images: Vec<String>,
}

impl Cleanup {
    fn new(workspace: &Path) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            containers: Vec::new(),
            images: Vec::new(),
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = support::deacon_as_remap_host()
            .arg("down")
            .arg("--workspace-folder")
            .arg(&self.workspace)
            .output();
        // A Compose project's network outlives its containers; find the project
        // from each container's own label before the container goes.
        let projects: Vec<String> = self
            .containers
            .iter()
            .filter_map(|id| {
                docker_inspect(
                    id,
                    "{{index .Config.Labels \"com.docker.compose.project\"}}",
                )
            })
            .filter(|p| p != "<no value>")
            .collect();
        for id in &self.containers {
            let _ = Command::new("docker")
                .args(["rm", "-f", "-v", id])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        for project in &projects {
            let networks = Command::new("docker")
                .args([
                    "network",
                    "ls",
                    "-q",
                    "--filter",
                    &format!("label=com.docker.compose.project={project}"),
                ])
                .output();
            if let Ok(out) = networks {
                for network in String::from_utf8_lossy(&out.stdout).split_whitespace() {
                    let _ = Command::new("docker")
                        .args(["network", "rm", network])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                }
            }
        }
        for image in &self.images {
            let _ = Command::new("docker")
                .args(["image", "rm", "-f", image])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn unique(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    )
}

fn write(workspace: &Path, rel: &str, body: &str) {
    let path = workspace.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// `deacon up`, as a non-root host user even when the runner is root.
///
/// The expectations below were measured with a NON-ROOT host user. As root, deacon
/// builds the `-uid` image with `NEW_UID=0`, as the reference does, and on this Alpine
/// fixture the reference script then rewrites the metadata's `metauser` to uid 0, so
/// `id -un` in the hook prints `root` on both CLIs. The host identity is deacon's own
/// real uid (#1043), so a root runner starts deacon as a non-root user
/// (`support::deacon_as_remap_host`), which keeps the measured substrate on every runner.
fn up(workspace: &Path) -> Output {
    support::open_to_remap_host(workspace);
    support::deacon_as_remap_host()
        .arg("up")
        .arg("--workspace-folder")
        .arg(workspace)
        .output()
        .expect("spawn deacon up")
}

/// The single JSON document on stdout.
fn document(out: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout must be exactly one JSON document ({e}):\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

/// `docker inspect -f {{.Id}}` — the full id Docker itself knows the container by.
fn full_id_of(container: &str) -> String {
    let out = Command::new("docker")
        .args(["inspect", "-f", "{{.Id}}", container])
        .output()
        .expect("spawn docker inspect");
    assert!(
        out.status.success(),
        "docker inspect {container} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// `docker inspect -f <format>`, or `None` when the object is gone.
fn docker_inspect(object: &str, format: &str) -> Option<String> {
    let out = Command::new("docker")
        .args(["inspect", "-f", format, object])
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !value.is_empty()).then_some(value)
}

fn docker_exec(container: &str, args: &[&str]) -> String {
    let out = Command::new("docker")
        .arg("exec")
        .arg(container)
        .args(args)
        .output()
        .expect("spawn docker exec");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Asserts `containerId` is the full id of a container that exists, and returns it.
fn assert_full_container_id(doc: &Value) -> String {
    let id = doc["containerId"]
        .as_str()
        .unwrap_or_else(|| panic!("document has no containerId: {doc}"))
        .to_string();
    assert_eq!(
        id.len(),
        64,
        "containerId must be the full 64-character id, got {id:?}"
    );
    assert!(
        id.chars().all(|c| c.is_ascii_hexdigit()),
        "containerId must be hex, got {id:?}"
    );
    assert_eq!(
        full_id_of(&id),
        id,
        "containerId must name a real container"
    );
    id
}

/// The exact object the reference prints when no registry traffic observed
/// anything (`createOCIAuthDiagnostics()`, oracle 0.92.0).
fn assert_default_oci_auth_diagnostics(doc: &Value) {
    assert_eq!(
        doc["ociAuthDiagnostics"],
        serde_json::json!({
            "authLookupWouldBeBlocked": false,
            "authLookupBlockedKinds": [],
            "authLookupBlockedReasons": [],
            "registryRedirectWouldPreventCredentialForwarding": false,
            "authServerRedirect": false
        }),
        "ociAuthDiagnostics missing or misshapen: {doc}"
    );
}

/// A Dockerfile whose image's metadata names a non-root `remoteUser` that its
/// own `USER` does not: only the label can produce the reported user.
const METADATA_USER_DOCKERFILE: &str = concat!(
    "FROM alpine:3.19\n",
    "RUN adduser -D -s /bin/sh metauser\n",
    "LABEL devcontainer.metadata='[{\"remoteUser\":\"metauser\"}]'\n",
);

/// The configuration names no user and the lifecycle hook records who ran it.
const COMPOSE_DEVCONTAINER_JSON: &str = r#"{
  "dockerComposeFile": "docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/",
  "postCreateCommand": "id -un > /tmp/post-create-user"
}
"#;

/// Brings the workspace up twice and checks both documents: the first `up`
/// creates the project, the second reattaches to it through a different branch.
fn assert_compose_reports_metadata_user(workspace: &Path, cleanup: &mut Cleanup) {
    let first = up(workspace);
    let doc = document(&first);
    if let Some(id) = doc["containerId"].as_str() {
        cleanup.containers.push(id.to_string());
        // The `-uid` image the remap built for the service.
        if let Some(image) = docker_inspect(id, "{{.Config.Image}}")
            && image.ends_with("-uid")
        {
            cleanup.images.push(image);
        }
    }
    if let Some(project) = doc["composeProjectName"].as_str() {
        // What Compose names the image it builds for a `build:` service.
        cleanup.images.push(format!("{project}-app"));
    }
    assert!(
        first.status.success(),
        "deacon up failed: {doc}\n{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(doc["outcome"], "success");
    let id = assert_full_container_id(&doc);
    assert_eq!(
        doc["remoteUser"], "metauser",
        "the image metadata's remoteUser must be reported: {doc}"
    );
    assert_default_oci_auth_diagnostics(&doc);
    // The document and the lifecycle agree: the hook ran as the reported user.
    assert_eq!(
        docker_exec(&id, &["cat", "/tmp/post-create-user"]),
        "metauser",
        "postCreateCommand must run as the image metadata's remoteUser"
    );

    let second = up(workspace);
    let doc = document(&second);
    assert!(second.status.success(), "second deacon up failed: {doc}");
    assert_eq!(doc["containerId"], Value::String(id), "reattach: {doc}");
    assert_eq!(doc["remoteUser"], "metauser", "reattach: {doc}");
    assert_default_oci_auth_diagnostics(&doc);
}

/// #842, `build:` shape: Compose builds the service image during `up`, so its
/// metadata could not be read beforehand. This is the `javascript-node-postgres`
/// template's shape, where deacon reported `root` and ran the hook as root: the
/// metadata is on the BASE image the service's Dockerfile builds `FROM`.
///
/// On the base image, not in the service Dockerfile's own `LABEL` (#943): the service
/// is built with a `devcontainer.metadata` of the base image's entries plus the
/// configuration's, as the reference builds it, and that replaces a `LABEL` the
/// Dockerfile itself writes whenever the configuration contributes an entry (this one's
/// `postCreateCommand` does). Measured at oracle 0.93.0: with the `LABEL` in the
/// service Dockerfile the reference reports `root`; on the base image, `metauser`.
#[test]
fn compose_build_service_reports_the_metadata_user_and_the_full_id() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let temp = TempDir::new().unwrap();
    let ws = temp.path();
    let mut cleanup = Cleanup::new(ws);

    let tag = format!("{}:local", unique("deacon-test-842-base"));
    cleanup.images.push(tag.clone());
    write(ws, "image/Dockerfile", METADATA_USER_DOCKERFILE);
    let build = Command::new("docker")
        .args(["build", "-q", "-t", &tag])
        .arg(ws.join("image"))
        .output()
        .expect("spawn docker build");
    assert!(
        build.status.success(),
        "docker build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    write(ws, ".devcontainer/Dockerfile", &format!("FROM {tag}\n"));
    write(
        ws,
        ".devcontainer/docker-compose.yml",
        "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile\n    command: sleep infinity\n",
    );
    write(
        ws,
        ".devcontainer/devcontainer.json",
        COMPOSE_DEVCONTAINER_JSON,
    );

    assert_compose_reports_metadata_user(ws, &mut cleanup);
}

/// #842, `image:` shape, over a locally built image so no registry is needed.
/// The metadata was already merged before the container existed (#840); what
/// was wrong was the document and the short id.
#[test]
fn compose_image_service_reports_the_metadata_user_and_the_full_id() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let temp = TempDir::new().unwrap();
    let ws = temp.path();
    let mut cleanup = Cleanup::new(ws);

    let tag = format!("{}:local", unique("deacon-test-842-image"));
    cleanup.images.push(tag.clone());
    write(ws, "image/Dockerfile", METADATA_USER_DOCKERFILE);
    let build = Command::new("docker")
        .args(["build", "-q", "-t", &tag])
        .arg(ws.join("image"))
        .output()
        .expect("spawn docker build");
    assert!(
        build.status.success(),
        "docker build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    write(
        ws,
        ".devcontainer/docker-compose.yml",
        &format!("services:\n  app:\n    image: {tag}\n    command: sleep infinity\n"),
    );
    write(
        ws,
        ".devcontainer/devcontainer.json",
        COMPOSE_DEVCONTAINER_JSON,
    );

    assert_compose_reports_metadata_user(ws, &mut cleanup);
}

/// #842: when neither the configuration nor the image metadata names a user,
/// the reference reports the container's own `Config.User`
/// (`remoteUser || Config.User || 'root'`); deacon reported `root`.
#[test]
fn an_unnamed_user_is_reported_as_the_one_the_container_runs_as() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let temp = TempDir::new().unwrap();
    let ws = temp.path();
    let mut cleanup = Cleanup::new(ws);

    write(
        ws,
        ".devcontainer/Dockerfile",
        "FROM alpine:3.19\nRUN adduser -D imguser\nUSER imguser\n",
    );
    write(
        ws,
        ".devcontainer/devcontainer.json",
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
    );

    let out = up(ws);
    let doc = document(&out);
    if let Some(id) = doc["containerId"].as_str() {
        cleanup.containers.push(id.to_string());
        // deacon built this image from the test's own Dockerfile; remove it by
        // id so every tag deacon gave it goes too.
        if let Some(image) = docker_inspect(id, "{{.Image}}") {
            cleanup.images.push(image);
        }
    }
    assert!(out.status.success(), "deacon up failed: {doc}");
    assert_full_container_id(&doc);
    assert_eq!(doc["remoteUser"], "imguser", "{doc}");
}

/// The single-container and Compose shapes of a failing `postCreateCommand`:
/// the container exists, so the error document names it.
fn assert_failure_names_the_container(workspace: &Path, cleanup: &mut Cleanup) {
    let out = up(workspace);
    assert!(
        !out.status.success(),
        "a failing postCreateCommand must fail `up`"
    );
    let doc = document(&out);
    if let Some(id) = doc["containerId"].as_str() {
        cleanup.containers.push(id.to_string());
    }
    assert_eq!(doc["outcome"], "error", "{doc}");
    assert!(
        doc["message"]
            .as_str()
            .is_some_and(|m| m.contains("postCreate")),
        "the error must be the hook's, not some other failure: {doc}"
    );
    let id = assert_full_container_id(&doc);
    // And it is the container that ran the hook: this workspace's.
    let labels = Command::new("docker")
        .args([
            "inspect",
            "-f",
            "{{index .Config.Labels \"devcontainer.local_folder\"}}",
            &id,
        ])
        .output()
        .expect("spawn docker inspect");
    let local_folder = String::from_utf8_lossy(&labels.stdout).trim().to_string();
    assert_eq!(
        Path::new(&local_folder).file_name(),
        workspace.file_name(),
        "containerId must name this workspace's container"
    );
    assert_default_oci_auth_diagnostics(&doc);
}

/// #843, single-container.
#[test]
fn a_failing_post_create_names_the_container_single_container() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let temp = TempDir::new().unwrap();
    let ws = temp.path();
    let mut cleanup = Cleanup::new(ws);

    write(
        ws,
        ".devcontainer/devcontainer.json",
        r#"{ "image": "alpine:3.19", "postCreateCommand": "exit 3" }"#,
    );
    assert_failure_names_the_container(ws, &mut cleanup);
}

/// #843, Compose.
#[test]
fn a_failing_post_create_names_the_container_compose() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let temp = TempDir::new().unwrap();
    let ws = temp.path();
    let mut cleanup = Cleanup::new(ws);

    write(
        ws,
        ".devcontainer/docker-compose.yml",
        "services:\n  app:\n    image: alpine:3.19\n    command: sleep infinity\n",
    );
    write(
        ws,
        ".devcontainer/devcontainer.json",
        r#"{
  "dockerComposeFile": "docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/",
  "postCreateCommand": "exit 3"
}
"#,
    );
    assert_failure_names_the_container(ws, &mut cleanup);
}
