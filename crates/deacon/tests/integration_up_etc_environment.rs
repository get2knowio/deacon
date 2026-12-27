//! `up` and `set-up` write `/etc/environment` the way the reference does (#965).
//!
//! Once per container, as root, the reference appends the container's own `Config.Env`
//! to `/etc/environment` — a blank line, then `KEY="VALUE"` per variable — behind
//! `<containerSystemDataFolder>/.patchEtcEnvironmentMarker`. It never writes `remoteEnv`
//! or `--remote-env` there, which matters because `remoteEnv` is where `${localEnv:TOKEN}`
//! secrets go and `/etc/environment` is world-readable. deacon's `set-up` used to write
//! `containerEnv` + `remoteEnv` + `--remote-env` (and nothing at all when neither map was
//! set), and `up` never wrote the file.
//!
//! The expected file contents below were MEASURED against `@devcontainers/cli` 0.93.0 on
//! the same configurations. Each configuration authors at most one `containerEnv` entry,
//! so the expectation does not depend on the order the engine reports `Config.Env` in.
//!
//! Requires Docker; self-skips otherwise, like its siblings.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

const ALPINE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
const SECRET: &str = "s3cr3t-from-local-env";
const CLI_SECRET: &str = "s3cr3t-from-cli";

fn is_docker_available() -> bool {
    std::process::Command::new("docker")
        .arg("info")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

struct ContainerGuard(String);
impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", "-v", &self.0])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// A configuration whose `remoteEnv` carries a `${localEnv:…}` secret.
fn write_config(path: &Path, name: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("create config dir");
    fs::write(
        path,
        format!(
            r#"{{
  "name": "{name}",
  "image": "alpine:3.20",
  "containerEnv": {{ "CE": "ce" }},
  "remoteEnv": {{ "TOKEN": "${{localEnv:DEACON_ETC_ENV_TEST_SECRET}}" }}
}}"#
        ),
    )
    .expect("write config");
}

fn deacon(root: &Path, args: &[&str]) -> std::process::Output {
    Command::cargo_bin("deacon")
        .expect("deacon binary")
        .current_dir(root)
        .args(args)
        .env("DEACON_LOG", "warn")
        .env("DEACON_ETC_ENV_TEST_SECRET", SECRET)
        .output()
        .expect("spawn deacon")
}

fn succeed(output: std::process::Output, what: &str) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{what} failed\nstdout: {stdout}\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_str(stdout.trim()).expect("one JSON document on stdout")
}

fn in_container(container: &str, script: &str) -> String {
    let output = std::process::Command::new("docker")
        .args(["exec", "-u", "root", container, "sh", "-c", script])
        .output()
        .expect("docker exec");
    assert!(
        output.status.success(),
        "`{script}` failed in the container: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn assert_no_secret(content: &str) {
    assert!(
        !content.contains(SECRET) && !content.contains("TOKEN"),
        "remoteEnv must never reach /etc/environment, got:\n{content}"
    );
    assert!(
        !content.contains(CLI_SECRET) && !content.contains("CLI_TOKEN"),
        "--remote-env must never reach /etc/environment, got:\n{content}"
    );
}

#[test]
fn up_writes_the_container_env_once_and_never_remote_env() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    write_config(
        &root.join(".devcontainer/devcontainer.json"),
        "Deacon etc-environment up",
    );
    let workspace = root.to_str().expect("utf-8 path");
    let up_args = [
        "up",
        "--workspace-folder",
        workspace,
        "--remote-env",
        &format!("CLI_TOKEN={CLI_SECRET}"),
    ];

    let mut first_args = up_args.to_vec();
    first_args.push("--remove-existing-container");
    let doc = succeed(deacon(root, &first_args), "first up");
    let container = doc["containerId"]
        .as_str()
        .expect("containerId")
        .to_string();
    let _guard = ContainerGuard(container.clone());

    // MEASURED, reference 0.93.0, same configuration: `$`, `CE="ce"$`, `PATH="…"$`.
    let expected = format!("\nCE=\"ce\"\nPATH=\"{ALPINE_PATH}\"\n");
    let content = in_container(&container, "cat /etc/environment");
    assert_eq!(content, expected);
    assert_no_secret(&content);
    in_container(
        &container,
        "test -f /var/devcontainer/.patchEtcEnvironmentMarker",
    );

    // remoteEnv still reaches what runs in the container; it just isn't persisted.
    let exec = deacon(
        root,
        &[
            "exec",
            "--workspace-folder",
            workspace,
            "--",
            "printenv",
            "TOKEN",
        ],
    );
    assert!(
        exec.status.success(),
        "exec failed: {}",
        String::from_utf8_lossy(&exec.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&exec.stdout).trim(), SECRET);

    // A reattach must not append again: the marker decides.
    let doc = succeed(deacon(root, &up_args), "second up");
    assert_eq!(doc["containerId"].as_str(), Some(container.as_str()));
    assert_eq!(in_container(&container, "cat /etc/environment"), expected);

    // And the converse, so the assertion above cannot pass because the second `up` never
    // reached the patch: without the marker, the next `up` appends again.
    in_container(
        &container,
        "rm /var/devcontainer/.patchEtcEnvironmentMarker",
    );
    succeed(deacon(root, &up_args), "third up");
    assert_eq!(
        in_container(&container, "cat /etc/environment"),
        format!("{expected}{expected}")
    );
}

/// Start a plain container the way `set-up` users do: `docker run -d`, outside any CLI.
fn plain_container(extra: &[&str]) -> String {
    let mut args = vec!["run", "-d"];
    args.extend_from_slice(extra);
    args.extend_from_slice(&["alpine:3.20", "sleep", "infinity"]);
    let output = std::process::Command::new("docker")
        .args(&args)
        .output()
        .expect("docker run");
    assert!(
        output.status.success(),
        "docker run failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn set_up_writes_the_container_env_and_not_the_configuration_s() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    let config = root.join("setup.json");
    write_config(&config, "Deacon etc-environment set-up");
    let container = plain_container(&["-e", "FOO=bar"]);
    let _guard = ContainerGuard(container.clone());
    // An existing file without a trailing newline: the reference APPENDS, and its leading
    // newline is what keeps the first appended line from joining the last existing one.
    in_container(&container, "printf 'EXISTING=1' > /etc/environment");

    let set_up_args = [
        "set-up",
        "--container-id",
        &container,
        "--config",
        config.to_str().expect("utf-8 path"),
        "--remote-env",
        &format!("CLI_TOKEN={CLI_SECRET}"),
    ];
    succeed(deacon(root, &set_up_args), "set-up");

    // MEASURED, reference 0.93.0, same container and configuration. `CE` is not in the
    // container's `Config.Env` (set-up creates nothing), so it is not written either.
    let expected = format!("EXISTING=1\nFOO=\"bar\"\nPATH=\"{ALPINE_PATH}\"\n");
    let content = in_container(&container, "cat /etc/environment");
    assert_eq!(content, expected);
    assert_no_secret(&content);
    assert!(!content.contains("CE="), "got:\n{content}");

    succeed(deacon(root, &set_up_args), "second set-up");
    assert_eq!(in_container(&container, "cat /etc/environment"), expected);
}

#[test]
fn set_up_writes_the_file_with_no_env_configured_and_with_skip_post_create() {
    if !is_docker_available() {
        eprintln!("Skipping: Docker not available");
        return;
    }
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path();
    let config = root.join("bare.json");
    fs::write(&config, r#"{ "image": "alpine:3.20" }"#).expect("write config");
    let container = plain_container(&[]);
    let _guard = ContainerGuard(container.clone());

    succeed(
        deacon(
            root,
            &[
                "set-up",
                "--container-id",
                &container,
                "--config",
                config.to_str().expect("utf-8 path"),
                "--skip-post-create",
            ],
        ),
        "set-up --skip-post-create",
    );
    // MEASURED, reference 0.93.0: written even with `--skip-post-create`, and even when
    // the configuration sets no env at all (deacon used to write nothing then).
    assert_eq!(
        in_container(&container, "cat /etc/environment"),
        format!("\nPATH=\"{ALPINE_PATH}\"\n")
    );
    in_container(
        &container,
        "test -f /var/devcontainer/.patchEtcEnvironmentMarker && test -f /var/devcontainer/.patchEtcProfileMarker",
    );
}
