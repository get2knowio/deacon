//! `up` on a Compose configuration: what happens to a project that already exists,
//! and what a Features-free `build:` service is built with.
//!
//! - A `build:` service with no Features is rebuilt by `up` after its Dockerfile
//!   changes (#950), and its image and container carry `devcontainer.metadata`
//!   (#943), each holding the configuration's entry exactly once.
//! - An `up` that finds the project RUNNING still goes through the lifecycle:
//!   `postAttachCommand` runs on every `up`, and hooks an earlier
//!   `up --skip-post-create` deferred run (#968).
//! - A project the reference CLI created (its label set: the two id labels, no
//!   `devcontainer.source`, no `configHash`) is adopted by `up` without a stale
//!   configuration warning (#942), and a plain `down` afterwards stops it (#941).
//! - The overrides `up` layers over the project are persisted and named in
//!   `config_files`, and reused on reattach (#1080) — for an `image:` service
//!   extended with Features too, whose Feature layer Compose builds (#1082).
//!
//! Requires Docker; self-skips when unavailable.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn is_docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn docker(args: &[&str]) -> String {
    std::process::Command::new("docker")
        .args(args)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Tears down whatever Compose project ran from `config_dir`: its containers, its
/// default network and the service image it built. Keyed on Compose's own
/// `working_dir` label, so it finds the project however it was named.
struct ComposeProject(PathBuf);

impl Drop for ComposeProject {
    fn drop(&mut self) {
        let filter = format!(
            "label=com.docker.compose.project.working_dir={}",
            self.0.display()
        );
        let project = docker(&[
            "ps",
            "-a",
            "--filter",
            &filter,
            "--format",
            "{{.Label \"com.docker.compose.project\"}}",
        ]);
        for id in docker(&["ps", "-aq", "--filter", &filter]).lines() {
            let _ = docker(&["rm", "-f", id]);
        }
        if let Some(project) = project.lines().next().filter(|p| !p.is_empty()) {
            let _ = docker(&["network", "rm", &format!("{project}_default")]);
            let _ = docker(&["image", "rm", "-f", &format!("{project}-app")]);
        }
    }
}

struct Run {
    result: serde_json::Value,
    stderr: String,
}

/// Run `deacon <subcommand>` with `args` and return its result document and stderr,
/// panicking unless it exits 0.
fn deacon(subcommand: &str, args: &[&str]) -> Run {
    let output = Command::cargo_bin("deacon")
        .unwrap()
        .arg(subcommand)
        .args(args)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "{subcommand} {args:?} failed\nstdout: {stdout}\nstderr: {stderr}"
    );
    let result = serde_json::from_str(stdout.trim()).unwrap_or(serde_json::Value::Null);
    Run { result, stderr }
}

fn up(args: &[&str]) -> Run {
    let run = deacon("up", args);
    assert_eq!(
        run.result["outcome"], "success",
        "up {args:?} did not succeed\nstderr: {}",
        run.stderr
    );
    run
}

fn container_id(run: &Run) -> String {
    run.result["containerId"].as_str().unwrap().to_string()
}

const HOOKS_CONFIG: &str = r#"{
  "dockerComposeFile": "docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/workspace",
  "remoteUser": "root",
  "postCreateCommand": "echo create >> /tmp/hooks",
  "postStartCommand": "echo start >> /tmp/hooks",
  "postAttachCommand": "echo attach >> /tmp/hooks"
}"#;

/// A workspace whose `.devcontainer` holds `devcontainer.json` = `config` and a
/// compose file with one `app` service described by `service_body`.
fn workspace(root: &Path, name: &str, config: &str, service_body: &str) -> (PathBuf, PathBuf) {
    // Lowercase basename: Compose derives the project name from it (#442).
    let workspace = root.join(name);
    let config_dir = workspace.join(".devcontainer");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("docker-compose.yml"),
        format!(
            "services:\n  app:\n{service_body}    command: sleep infinity\n    \
             volumes: [ \"..:/workspace\" ]\n"
        ),
    )
    .unwrap();
    fs::write(config_dir.join("devcontainer.json"), config).unwrap();
    (workspace, config_dir)
}

fn hooks(container: &str) -> String {
    docker(&["exec", container, "cat", "/tmp/hooks"])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn metadata_label_of_container(container: &str) -> String {
    docker(&[
        "inspect",
        "-f",
        "{{index .Config.Labels \"devcontainer.metadata\"}}",
        container,
    ])
}

/// #950 and #943: the Features-free `build:` service is built before `compose up`, so an
/// edited Dockerfile reaches the next container, and the image is built WITH the
/// configuration's `devcontainer.metadata`, which the container inherits. The entry is
/// recorded once and each hook runs once: the built image's own label must not be
/// folded on top of the configuration a second time.
#[test]
fn up_compose_build_service_is_rebuilt_and_labelled() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let root = TempDir::new().unwrap();
    let (ws, config_dir) = workspace(
        root.path(),
        "ws943",
        HOOKS_CONFIG,
        "    build: { context: ., dockerfile: Dockerfile }\n",
    );
    fs::write(
        config_dir.join("Dockerfile"),
        "FROM alpine:3.20\nRUN echo v1 > /marker\n",
    )
    .unwrap();
    let _cleanup = ComposeProject(config_dir.clone());
    let ws = ws.to_str().unwrap();

    let first = up(&["--workspace-folder", ws]);
    let first_id = container_id(&first);
    assert_eq!(docker(&["exec", &first_id, "cat", "/marker"]), "v1");
    assert_eq!(
        hooks(&first_id),
        "create start attach",
        "each hook runs exactly once"
    );

    let container_label = metadata_label_of_container(&first_id);
    let image = docker(&["inspect", "-f", "{{.Config.Image}}", &first_id]);
    let image_label = docker(&[
        "image",
        "inspect",
        "-f",
        "{{index .Config.Labels \"devcontainer.metadata\"}}",
        &image,
    ]);
    let entries: serde_json::Value = serde_json::from_str(&image_label).unwrap_or_else(|e| {
        panic!("the built image carries devcontainer.metadata (#943): {e}: {image_label:?}")
    });
    assert_eq!(
        entries,
        serde_json::json!([{
            "postCreateCommand": "echo create >> /tmp/hooks",
            "postStartCommand": "echo start >> /tmp/hooks",
            "postAttachCommand": "echo attach >> /tmp/hooks",
            "remoteUser": "root"
        }]),
        "the image records the configuration's entry once"
    );
    assert_eq!(
        container_label, image_label,
        "the container inherits its image's label, as the reference's does"
    );

    // #950: edit the Dockerfile, remove the container, `up` again.
    fs::write(
        config_dir.join("Dockerfile"),
        "FROM alpine:3.20\nRUN echo v2 > /marker\n",
    )
    .unwrap();
    let _ = docker(&["rm", "-f", &first_id]);
    let second = up(&["--workspace-folder", ws]);
    assert_eq!(
        docker(&["exec", &container_id(&second), "cat", "/marker"]),
        "v2",
        "an edited Dockerfile reaches the next container (#950)"
    );
}

/// #968: an `up` on a running project runs `postAttachCommand` again and nothing
/// else; an `up` after `up --skip-post-create` runs the deferred hooks.
#[test]
fn up_compose_running_project_goes_through_the_lifecycle() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let root = TempDir::new().unwrap();

    let (warm, warm_dir) = workspace(
        root.path(),
        "ws968warm",
        HOOKS_CONFIG,
        "    image: alpine:3.20\n",
    );
    let _warm_cleanup = ComposeProject(warm_dir);
    let warm = warm.to_str().unwrap();
    let first = up(&["--workspace-folder", warm]);
    let second = up(&["--workspace-folder", warm]);
    assert_eq!(container_id(&first), container_id(&second));
    assert_eq!(
        hooks(&container_id(&second)),
        "create start attach attach",
        "a warm up runs postAttachCommand again, and only it (#968)"
    );

    let (deferred, deferred_dir) = workspace(
        root.path(),
        "ws968deferred",
        HOOKS_CONFIG,
        "    image: alpine:3.20\n",
    );
    let _deferred_cleanup = ComposeProject(deferred_dir);
    let deferred = deferred.to_str().unwrap();
    let skipped = up(&["--workspace-folder", deferred, "--skip-post-create"]);
    assert_eq!(
        hooks(&container_id(&skipped)),
        "",
        "every hook was deferred"
    );
    let resumed = up(&["--workspace-folder", deferred]);
    assert_eq!(
        hooks(&container_id(&resumed)),
        "create start attach",
        "the next up runs the hooks the first one deferred (#968)"
    );
}

/// #941 and #942: a project made with the reference CLI's label set — the two id labels
/// and nothing of deacon's — is adopted without a stale-configuration warning, and a
/// plain `down` stops it.
#[test]
fn up_and_down_handle_a_reference_made_compose_project() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let root = TempDir::new().unwrap();
    let (ws, config_dir) = workspace(
        root.path(),
        "ws941",
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/workspace" }"#,
        "    image: alpine:3.20\n",
    );
    let _cleanup = ComposeProject(config_dir.clone());
    // Deacon (like the reference) spells the labels from the absolute paths as given.
    let config_file = config_dir.join("devcontainer.json");
    let override_yaml = format!(
        "services:\n  app:\n    labels:\n      devcontainer.local_folder: \"{}\"\n      \
         devcontainer.config_file: \"{}\"\n",
        ws.display(),
        config_file.display()
    );
    let override_path = root.path().join("reference-labels.yml");
    fs::write(&override_path, override_yaml).unwrap();
    let compose_file = config_dir.join("docker-compose.yml");
    // The project name the reference gives it: `<workspace basename>_devcontainer`.
    let created = std::process::Command::new("docker")
        .args(["compose", "--project-name", "ws941_devcontainer", "-f"])
        .arg(&compose_file)
        .arg("-f")
        .arg(&override_path)
        .args(["up", "-d"])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    let reference_container = docker(&[
        "ps",
        "-q",
        "--no-trunc",
        "--filter",
        "label=com.docker.compose.project=ws941_devcontainer",
    ]);
    assert!(!reference_container.is_empty());

    let ws_str = ws.to_str().unwrap();
    let adopted = up(&["--workspace-folder", ws_str]);
    assert_eq!(
        container_id(&adopted),
        reference_container,
        "up adopts the reference's project"
    );
    assert!(
        !adopted
            .stderr
            .contains("earlier version of this configuration"),
        "a container with no configHash is not reported stale (#942)\nstderr: {}",
        adopted.stderr
    );

    let exec = deacon("exec", &["--workspace-folder", ws_str, "true"]);
    assert!(
        !exec
            .stderr
            .contains("earlier version of this configuration"),
        "exec does not report it stale either (#942)\nstderr: {}",
        exec.stderr
    );

    deacon("down", &["--workspace-folder", ws_str]);
    assert_eq!(
        docker(&[
            "inspect",
            "-f",
            "{{.State.Running}}",
            reference_container.as_str()
        ]),
        "false",
        "a plain down stops the project up adopted (#941)"
    );
}

/// Compose `up` renders the project's configuration (`docker compose … config --format
/// json`) once for the project name and once for everything after it — the external
/// volumes, the profiles, the service's shape, its `user:` and its entrypoint all read the
/// same document — where it used to render it six times, about 0.1 s each. The reference
/// renders it twice too. The service image is inspected once, for the metadata merge and
/// the `devcontainer.metadata` label alike.
#[test]
fn up_compose_renders_the_configuration_once_per_invocation() {
    use std::os::unix::fs::PermissionsExt;

    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let root = TempDir::new().unwrap();
    let (workspace, config_dir) = workspace(
        root.path(),
        "renderonce",
        HOOKS_CONFIG,
        "    image: alpine:3.20\n",
    );
    let _project = ComposeProject(config_dir);
    let shim = root.path().join("docker-shim");
    fs::write(
        &shim,
        "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$ENGINE_CALL_LOG\"\nexec docker \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let log = root.path().join("calls.log");

    let output = Command::cargo_bin("deacon")
        .unwrap()
        .arg("--docker-path")
        .arg(&shim)
        .args(["up", "--workspace-folder"])
        .arg(&workspace)
        .env("ENGINE_CALL_LOG", &log)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "up failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let calls = fs::read_to_string(&log).unwrap();
    let renders: Vec<&str> = calls
        .lines()
        .filter(|c| c.starts_with("compose ") && c.ends_with(" config --format json"))
        .collect();
    assert_eq!(renders.len(), 2, "{calls}");
    assert!(
        !renders[0].contains(" -p ") && renders[1].contains(" -p "),
        "one render names the project, the other renders it: {renders:?}"
    );
    let image_inspects = calls
        .lines()
        .filter(|c| *c == "image inspect alpine:3.20")
        .count();
    assert_eq!(image_inspects, 1, "{calls}");
}

/// The override files in `<user data folder>/docker-compose/`, by name.
fn persisted_overrides(user_data: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(user_data.join("docker-compose"))
        .map(|dir| {
            dir.map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The `app` service of [`features_workspace`] that builds its own Dockerfile.
const BUILD_SERVICE: &str = "    build: { context: ., dockerfile: Dockerfile }\n";

/// The `app` service of [`features_workspace`] that only names an image.
const IMAGE_SERVICE: &str = "    image: alpine:3.20\n";

/// A Compose workspace whose `app` service (`service_body`) installs a local
/// Feature, as the reference's `compose-Dockerfile-with-features` and
/// `compose-image-with-features` fixtures do.
fn features_workspace(root: &Path, name: &str, service_body: &str) -> (PathBuf, PathBuf) {
    let (ws, config_dir) = workspace(
        root,
        name,
        r#"{
  "dockerComposeFile": "docker-compose.yml",
  "service": "app",
  "workspaceFolder": "/workspace",
  "remoteUser": "root",
  "features": { "./feat": {} }
}"#,
        service_body,
    );
    fs::write(config_dir.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let feat = config_dir.join("feat");
    fs::create_dir_all(&feat).unwrap();
    fs::write(
        feat.join("devcontainer-feature.json"),
        r#"{ "id": "feat", "version": "1.0.0", "name": "feat" }"#,
    )
    .unwrap();
    fs::write(
        feat.join("install.sh"),
        "#!/bin/sh\necho installed > /feature-marker\n",
    )
    .unwrap();
    (ws, config_dir)
}

/// #1080, the reference's `cli.up.test.ts` "with existing container and persisted
/// override files": `up` writes its build and start overrides into
/// `<--user-data-folder>/docker-compose/` under the reference's two prefixes and passes
/// them by path, so Compose records them in `config_files`; an `up` on the stopped
/// project restores those files rather than writing new ones, and starts the same
/// container.
#[test]
fn up_compose_persists_its_overrides_and_reuses_them_on_reattach() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    persists_its_overrides_and_reuses_them_on_reattach("ws1080", BUILD_SERVICE);
}

/// #1082, the same for an `image:` service extended with Features — the
/// reference's `compose-image-with-features` fixture: the reference builds the
/// Feature layer THROUGH Compose with a build override (`image: vsc-…`, an empty
/// context, the merged `Dockerfile-with-features`), so `config_files` names the
/// build override as well as the start override. deacon used to build this image
/// with the single-container builder and name the start override alone.
#[test]
fn up_compose_image_service_with_features_builds_through_compose() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let image = persists_its_overrides_and_reuses_them_on_reattach("ws1082", IMAGE_SERVICE);
    // The reference's `getFolderImageName`, `vsc-<folder>-<sha256>`.
    assert!(image.starts_with("vsc-ws1082-"), "{image}");
    let _ = docker(&["image", "rm", "-f", &image]);
}

/// The body of the two persisted-override tests; returns the image the container
/// runs.
fn persists_its_overrides_and_reuses_them_on_reattach(name: &str, service_body: &str) -> String {
    let root = TempDir::new().unwrap();
    let (ws, config_dir) = features_workspace(root.path(), name, service_body);
    let _cleanup = ComposeProject(config_dir.clone());
    let user_data = root.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let ws = ws.to_str().unwrap();
    let udf = user_data.to_str().unwrap();

    let first = up(&["--workspace-folder", ws, "--user-data-folder", udf]);
    let first_id = container_id(&first);
    assert_eq!(
        docker(&["exec", &first_id, "cat", "/feature-marker"]),
        "installed"
    );
    let written = persisted_overrides(&user_data);
    assert_eq!(
        written.len(),
        2,
        "one build and one start override: {written:?}"
    );
    assert!(
        written
            .iter()
            .any(|f| f.starts_with("docker-compose.devcontainer.build-")),
        "{written:?}"
    );
    assert!(
        written
            .iter()
            .any(|f| f.starts_with("docker-compose.devcontainer.containerFeatures-")),
        "{written:?}"
    );
    let config_files = docker(&[
        "inspect",
        "-f",
        "{{index .Config.Labels \"com.docker.compose.project.config_files\"}}",
        &first_id,
    ]);
    let compose_dir = user_data.join("docker-compose");
    let label: Vec<&str> = config_files.split(',').collect();
    assert_eq!(
        label.len(),
        3,
        "the project's file, then the build and start overrides: {config_files}"
    );
    assert!(label[0].ends_with("docker-compose.yml"), "{config_files}");
    for (named, prefix) in label[1..].iter().zip([
        "docker-compose.devcontainer.build-",
        "docker-compose.devcontainer.containerFeatures-",
    ]) {
        let named = Path::new(named);
        assert_eq!(
            named.parent(),
            Some(compose_dir.as_path()),
            "{config_files}"
        );
        assert!(
            named
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix)),
            "{config_files}"
        );
    }

    let _ = docker(&["stop", &first_id]);
    let second = up(&[
        "--workspace-folder",
        ws,
        "--user-data-folder",
        udf,
        "--log-level",
        "info",
    ]);
    assert_eq!(
        container_id(&second),
        first_id,
        "the stopped container is reused"
    );
    assert_eq!(
        persisted_overrides(&user_data),
        written,
        "the persisted overrides are restored, not written again"
    );
    assert!(
        second.stderr.contains("from persisted storage"),
        "the reattach says it restored the files:\n{}",
        second.stderr
    );
    assert_eq!(
        docker(&["exec", &first_id, "cat", "/feature-marker"]),
        "installed"
    );
    docker(&["inspect", "-f", "{{.Config.Image}}", &first_id])
}

/// #1080, the reference's "with existing container and without persisted override
/// files": with the folder emptied between the two `up`s, the stopped container is
/// still the one started.
#[test]
fn up_compose_reattaches_when_its_persisted_overrides_are_gone() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let root = TempDir::new().unwrap();
    let (ws, config_dir) = features_workspace(root.path(), "ws1080b", BUILD_SERVICE);
    let _cleanup = ComposeProject(config_dir.clone());
    let user_data = root.path().join("user-data");
    fs::create_dir_all(&user_data).unwrap();
    let ws = ws.to_str().unwrap();
    let udf = user_data.to_str().unwrap();

    let first_id = container_id(&up(&["--workspace-folder", ws, "--user-data-folder", udf]));
    let _ = docker(&["stop", &first_id]);
    fs::remove_dir_all(&user_data).unwrap();
    fs::create_dir_all(&user_data).unwrap();

    let second = up(&["--workspace-folder", ws, "--user-data-folder", udf]);
    assert_eq!(
        container_id(&second),
        first_id,
        "the stopped container is reused"
    );
    assert_eq!(
        docker(&["inspect", "-f", "{{.State.Running}}", &first_id]),
        "true"
    );
}
