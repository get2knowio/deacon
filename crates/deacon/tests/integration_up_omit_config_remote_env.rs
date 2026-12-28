//! Docker-gated checks of `up --omit-config-remote-env-from-metadata` (#987).
//!
//! With the flag, the reference leaves `remoteEnv` out of the configuration's
//! entry in the `devcontainer.metadata` label it stamps (`containerFeatures.ts`,
//! `getOmitDevcontainerPropertyOverride`), on every shape that writes the label:
//! an image, an image with Features, a Dockerfile, a Compose `image:` service.
//! Only the label loses it: the lifecycle hooks still see `remoteEnv`, and
//! `read-configuration --container-id … --include-merged-configuration` still
//! reports it, because the workspace configuration still carries it. That is
//! what the reference suite's `imageMetadata.test.ts` ("should avoid storing
//! remoteEnv in metadata label with --omit-config-remote-env-from-metadata")
//! asserts, and what each case below checks against the running container.
//!
//! Without the flag the same configuration's entry carries `remoteEnv` — the
//! control that proves the label inspection can see it at all.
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

/// Tears down what an `up` in `workspace` left: `deacon down`, a forced remove
/// of every container the test saw, a Compose project's networks, and the images
/// `up` built for it.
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
        let _ = support::deacon_command()
            .arg("down")
            .arg("--workspace-folder")
            .arg(&self.workspace)
            .output();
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
            if let Ok(out) = Command::new("docker")
                .args([
                    "network",
                    "ls",
                    "-q",
                    "--filter",
                    &format!("label=com.docker.compose.project={project}"),
                ])
                .output()
            {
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

fn write(workspace: &Path, rel: &str, body: &str) {
    let path = workspace.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn docker_inspect(object: &str, format: &str) -> Option<String> {
    let out = Command::new("docker")
        .args(["inspect", "-f", format, object])
        .output()
        .ok()?;
    let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !value.is_empty()).then_some(value)
}

/// The single JSON document on stdout, asserting the run succeeded. A container
/// the document names is handed to `cleanup` first, so a failed run leaks nothing.
fn success_document(out: &Output, cleanup: &mut Cleanup) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "stdout must be exactly one JSON document ({e}):\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    if let Some(id) = doc["containerId"].as_str() {
        cleanup.containers.push(id.to_string());
    }
    assert_eq!(
        doc["outcome"],
        "success",
        "{doc}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    doc
}

/// The container's `devcontainer.metadata` label, parsed.
fn metadata_label(container: &str) -> Vec<Value> {
    let raw = docker_inspect(
        container,
        "{{index .Config.Labels \"devcontainer.metadata\"}}",
    )
    .unwrap_or_else(|| panic!("container {container} has no devcontainer.metadata label"));
    match serde_json::from_str::<Value>(&raw) {
        Ok(Value::Array(entries)) => entries,
        other => panic!("devcontainer.metadata is not a JSON array: {other:?} ({raw})"),
    }
}

const REMOTE_ENV: &str = r#""remoteEnv": { "TEST": "ENV" },
  "postCreateCommand": "echo \"Val: ${TEST}\" > /tmp/postCreateCommand.txt""#;

/// Brings the workspace up (with or without the flag), and checks what the
/// reference suite checks. Returns the label's last entry for the caller's own
/// assertions.
fn up_and_check(workspace: &Path, omit: bool, cleanup: &mut Cleanup) -> Value {
    let mut cmd = support::deacon_command();
    cmd.arg("up").arg("--workspace-folder").arg(workspace);
    if omit {
        cmd.arg("--omit-config-remote-env-from-metadata");
    }
    let out = cmd.output().expect("spawn deacon up");
    let doc = success_document(&out, cleanup);
    let container = doc["containerId"]
        .as_str()
        .unwrap_or_else(|| panic!("no containerId: {doc}"))
        .to_string();
    if let Some(image) = docker_inspect(&container, "{{.Config.Image}}") {
        if image.starts_with("deacon-") || image.starts_with("vsc-") {
            cleanup.images.push(image);
        }
    }

    let entries = metadata_label(&container);
    let last = entries
        .last()
        .cloned()
        .unwrap_or_else(|| panic!("devcontainer.metadata is empty on {container}"));

    // The hooks still see the configuration's remoteEnv either way.
    let hook = Command::new("docker")
        .args(["exec", &container, "cat", "/tmp/postCreateCommand.txt"])
        .output()
        .expect("spawn docker exec");
    assert_eq!(
        String::from_utf8_lossy(&hook.stdout),
        "Val: ENV\n",
        "postCreateCommand must see remoteEnv; stderr: {}",
        String::from_utf8_lossy(&hook.stderr)
    );

    // And read-configuration still reports it, from the workspace configuration.
    let read = support::deacon_command()
        .arg("read-configuration")
        .arg("--container-id")
        .arg(&container)
        .arg("--workspace-folder")
        .arg(workspace)
        .arg("--include-merged-configuration")
        .output()
        .expect("spawn deacon read-configuration");
    let read_doc: Value = serde_json::from_slice(&read.stdout).unwrap_or_else(|e| {
        panic!(
            "read-configuration stdout is not JSON ({e}); stderr: {}",
            String::from_utf8_lossy(&read.stderr)
        )
    });
    assert_eq!(
        read_doc["configuration"]["remoteEnv"]["TEST"], "ENV",
        "{read_doc}"
    );
    assert_eq!(
        read_doc["mergedConfiguration"]["remoteEnv"]["TEST"], "ENV",
        "{read_doc}"
    );
    last
}

fn assert_omitted(workspace: &Path) {
    let mut cleanup = Cleanup::new(workspace);
    let last = up_and_check(workspace, true, &mut cleanup);
    assert!(
        last.get("remoteEnv").is_none(),
        "the config entry must carry no remoteEnv under the flag: {last}"
    );
    assert!(
        last.get("postCreateCommand").is_some(),
        "the last entry must be the config's own: {last}"
    );
}

#[test]
fn image_config_entry_omits_remote_env() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        &format!("{{\n  \"image\": \"alpine:3.18\",\n  {REMOTE_ENV}\n}}\n"),
    );
    assert_omitted(ws.path());
}

#[test]
fn image_config_entry_keeps_remote_env_without_the_flag() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        &format!("{{\n  \"image\": \"alpine:3.18\",\n  {REMOTE_ENV}\n}}\n"),
    );
    let mut cleanup = Cleanup::new(ws.path());
    let last = up_and_check(ws.path(), false, &mut cleanup);
    assert_eq!(last["remoteEnv"]["TEST"], "ENV", "{last}");
}

#[test]
fn image_with_features_config_entry_omits_remote_env() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        &format!(
            "{{\n  \"image\": \"alpine:3.18\",\n  \"features\": {{ \"./marker\": {{}} }},\n  {REMOTE_ENV}\n}}\n"
        ),
    );
    write(
        ws.path(),
        ".devcontainer/marker/devcontainer-feature.json",
        r#"{ "id": "marker", "version": "1.0.0", "name": "marker" }"#,
    );
    write(
        ws.path(),
        ".devcontainer/marker/install.sh",
        "#!/bin/sh\nset -e\necho installed > /omit-remote-env-marker\n",
    );
    let mut cleanup = Cleanup::new(ws.path());
    let last = up_and_check(ws.path(), true, &mut cleanup);
    assert!(last.get("remoteEnv").is_none(), "{last}");
    // The Feature really is in the image the container runs.
    let container = cleanup.containers[0].clone();
    let marker = Command::new("docker")
        .args(["exec", &container, "cat", "/omit-remote-env-marker"])
        .output()
        .expect("spawn docker exec");
    assert_eq!(String::from_utf8_lossy(&marker.stdout), "installed\n");
    let entries = metadata_label(&container);
    assert!(
        entries.iter().any(|e| e["id"] == "./marker"),
        "the Feature entry is still recorded: {entries:?}"
    );
}

#[test]
fn dockerfile_config_entry_omits_remote_env() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        &format!("{{\n  \"build\": {{ \"dockerfile\": \"Dockerfile\" }},\n  {REMOTE_ENV}\n}}\n"),
    );
    write(ws.path(), ".devcontainer/Dockerfile", "FROM alpine:3.18\n");
    assert_omitted(ws.path());
}

#[test]
fn compose_image_config_entry_omits_remote_env() {
    if !is_docker_available() {
        eprintln!("skipping: docker unavailable");
        return;
    }
    let ws = TempDir::new().unwrap();
    write(
        ws.path(),
        ".devcontainer/devcontainer.json",
        &format!(
            "{{\n  \"dockerComposeFile\": \"docker-compose.yml\",\n  \"service\": \"app\",\n  \"workspaceFolder\": \"/workspace\",\n  {REMOTE_ENV}\n}}\n"
        ),
    );
    write(
        ws.path(),
        ".devcontainer/docker-compose.yml",
        "services:\n  app:\n    image: alpine:3.18\n    command: [\"sleep\", \"infinity\"]\n    volumes:\n      - ..:/workspace\n",
    );
    assert_omitted(ws.path());
}
