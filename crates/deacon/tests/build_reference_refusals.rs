//! `build`'s and `exec`'s refusals say what the reference CLI says (#988, #989).
//!
//! The reference's own e2e suite (`src/test/cli.build.test.ts`,
//! `cli.exec.base.ts`) matches on these sentences, so they are its observable
//! contract on a surface the spec does not define. Every case here is hermetic:
//! `--docker-path` names a binary that does not exist, and each refusal is
//! raised before anything would run it.

use std::path::Path;
use std::process::Output;

use tempfile::TempDir;

mod support;

/// A workspace whose `.devcontainer/` holds `config` and, when given, a
/// `docker-compose.yml`.
fn workspace(root: &Path, name: &str, config: &str, compose: Option<&str>) -> String {
    let dc = root.join(name).join(".devcontainer");
    std::fs::create_dir_all(&dc).expect("create .devcontainer");
    std::fs::write(dc.join("devcontainer.json"), config).expect("write devcontainer.json");
    if let Some(compose) = compose {
        std::fs::write(dc.join("docker-compose.yml"), compose).expect("write compose file");
    }
    std::fs::write(dc.join("Dockerfile"), "FROM alpine:3.18\n").expect("write Dockerfile");
    root.join(name).to_string_lossy().into_owned()
}

fn compose_workspace(root: &Path) -> String {
    workspace(
        root,
        "compose",
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app" }"#,
        Some("services:\n  app:\n    image: alpine:3.18\n"),
    )
}

fn dockerfile_workspace(root: &Path) -> String {
    workspace(
        root,
        "dockerfile",
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
        None,
    )
}

/// Run `deacon <args>` against a runtime binary that does not exist.
fn run(root: &Path, args: &[&str]) -> Output {
    let missing_runtime = root.join("no-such-docker");
    support::deacon_command()
        .current_dir(root)
        .env_remove("DOCKER_BUILDKIT")
        .env_remove("DEACON_STRICT")
        .arg("--docker-path")
        .arg(&missing_runtime)
        .args(args)
        .output()
        .expect("run deacon")
}

/// Run `deacon build <args> --output-format json`, and return its exit code
/// and its result document.
fn build(root: &Path, args: &[&str]) -> (Option<i32>, serde_json::Value) {
    let mut argv = vec!["build"];
    argv.extend_from_slice(args);
    argv.extend_from_slice(&["--output-format", "json"]);
    let output = run(root, &argv);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let doc = serde_json::from_str(stdout.trim()).unwrap_or_else(|e| {
        panic!(
            "build {args:?}: stdout is not one JSON document ({e}):\n{stdout}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code(), doc)
}

fn assert_refused(root: &Path, args: &[&str], message: &str) {
    let (code, doc) = build(root, args);
    assert_eq!(code, Some(1), "build {args:?}: {doc}");
    assert_eq!(doc["outcome"], "error", "build {args:?}: {doc}");
    assert_eq!(doc["message"], message, "build {args:?}: {doc}");
}

/// A Compose configuration refuses `--platform`, `--push`, `--output` and
/// `--cache-to` in the reference's three sentences (`devContainersSpecCLI.ts`
/// :757-766). `--platform` and `--push` share one.
#[test]
fn compose_refusals_use_the_reference_sentences() {
    let root = TempDir::new().expect("temp dir");
    let ws = compose_workspace(root.path());
    let ws = ws.as_str();
    for (flags, message) in [
        (
            &["--platform", "linux/amd64"][..],
            "--platform or --push not supported.",
        ),
        (&["--push"][..], "--platform or --push not supported."),
        (
            &["--push", "true"][..],
            "--platform or --push not supported.",
        ),
        (
            &["--output", "type=tar,dest=out.tar"][..],
            "--output not supported.",
        ),
        (
            &["--cache-to", "type=local,dest=cache"][..],
            "--cache-to not supported.",
        ),
        // The Compose refusal comes before the BuildKit gate, as in the reference.
        (
            &["--buildkit", "never", "--platform", "linux/amd64"][..],
            "--platform or --push not supported.",
        ),
    ] {
        let mut args = vec!["--workspace-folder", ws];
        args.extend_from_slice(flags);
        assert_refused(root.path(), &args, message);
    }
}

/// `--push true` with `--output` is refused in the reference's sentence, and
/// `--push true` parses: the reference's `--push` is a yargs boolean.
#[test]
fn push_with_output_uses_the_reference_sentence() {
    let root = TempDir::new().expect("temp dir");
    let ws = dockerfile_workspace(root.path());
    for push in [&["--push"][..], &["--push", "true"][..]] {
        let mut args = vec!["--workspace-folder", ws.as_str()];
        args.extend_from_slice(push);
        args.extend_from_slice(&["--output", "type=oci,dest=output.tar"]);
        assert_refused(
            root.path(),
            &args,
            "--push true cannot be used with --output.",
        );
    }
    assert!(
        !root.path().join("output.tar").exists(),
        "the refusal wrote the export"
    );
}

/// `--push false` is a push that is off, so it does not conflict with `--output`.
#[test]
fn push_false_is_not_a_push() {
    let root = TempDir::new().expect("temp dir");
    let ws = dockerfile_workspace(root.path());
    let (_, doc) = build(
        root.path(),
        &[
            "--workspace-folder",
            &ws,
            "--push",
            "false",
            "--output",
            "type=oci,dest=output.tar",
        ],
    );
    assert_ne!(
        doc["message"], "--push true cannot be used with --output.",
        "--push false was read as a push: {doc}"
    );
}

/// `--buildkit never` with `--platform` says the reference's sentence
/// (`singleContainer.ts:181`), and the description still names the switch
/// (#592).
#[test]
fn buildkit_never_platform_uses_the_reference_sentence() {
    let root = TempDir::new().expect("temp dir");
    let ws = dockerfile_workspace(root.path());
    let (code, doc) = build(
        root.path(),
        &[
            "--workspace-folder",
            &ws,
            "--buildkit",
            "never",
            "--platform",
            "linux/amd64",
        ],
    );
    assert_eq!(code, Some(1), "{doc}");
    assert_eq!(
        doc["message"], "--platform or --push require BuildKit enabled.",
        "{doc}"
    );
    assert_eq!(
        doc["description"], "--buildkit never disables BuildKit; remove it or remove --platform",
        "{doc}"
    );
}

/// The sentence the reference's not-found tests match on, with the path
/// normalized so the assertion holds on Windows.
fn assert_not_found_sentence(said: &str, path_suffix: &str) {
    let said = said.replace('\\', "/");
    assert!(
        said.contains("Dev container config (")
            && said.contains(&format!("{path_suffix}) not found.")),
        "expected `Dev container config (…{path_suffix}) not found.`, got:\n{said}"
    );
    assert!(
        !said.contains("Configuration error: Dev container config"),
        "the sentence must be reported bare:\n{said}"
    );
}

/// A `--workspace-folder` that does not exist, a workspace with no
/// configuration, and a `--config` that does not exist all fail `build` with
/// the reference's sentence, naming the document looked for (#988).
#[test]
fn build_missing_config_uses_the_reference_sentence() {
    let root = TempDir::new().expect("temp dir");
    std::fs::create_dir_all(root.path().join("empty")).expect("create empty");
    let empty = root.path().join("empty").to_string_lossy().into_owned();
    let missing = root
        .path()
        .join("path-that-does-not-exist")
        .to_string_lossy()
        .into_owned();
    let ws = dockerfile_workspace(root.path());
    let absent_config = root
        .path()
        .join("absent.json")
        .to_string_lossy()
        .into_owned();
    for (args, suffix) in [
        (
            vec!["--workspace-folder", missing.as_str()],
            "path-that-does-not-exist/.devcontainer/devcontainer.json",
        ),
        (
            vec!["--workspace-folder", empty.as_str()],
            "empty/.devcontainer/devcontainer.json",
        ),
        (
            vec![
                "--workspace-folder",
                ws.as_str(),
                "--config",
                absent_config.as_str(),
            ],
            "absent.json",
        ),
        // A missing configuration is reported whatever the flags, as in the
        // reference, where the flag refusals follow the configuration load.
        (
            vec![
                "--workspace-folder",
                missing.as_str(),
                "--push",
                "true",
                "--output",
                "type=tar,dest=x.tar",
            ],
            "path-that-does-not-exist/.devcontainer/devcontainer.json",
        ),
    ] {
        let (code, doc) = build(root.path(), &args);
        assert_eq!(code, Some(1), "build {args:?}: {doc}");
        assert_eq!(doc["outcome"], "error", "build {args:?}: {doc}");
        let message = doc["message"].as_str().unwrap_or_default();
        assert_not_found_sentence(message, suffix);
        assert!(
            message.starts_with("Dev container config ("),
            "the message is the bare sentence: {message}"
        );
    }
}

/// `exec` against a `--workspace-folder` that does not exist says the same
/// sentence on stderr, where the reference's test reads it (#988).
#[test]
fn exec_missing_workspace_uses_the_reference_sentence() {
    let root = TempDir::new().expect("temp dir");
    let output = run(
        root.path(),
        &[
            "exec",
            "--workspace-folder",
            "path-that-does-not-exist",
            "echo",
            "hi",
        ],
    );
    assert_eq!(output.status.code(), Some(1));
    assert_not_found_sentence(
        &String::from_utf8_lossy(&output.stderr),
        "path-that-does-not-exist/.devcontainer/devcontainer.json",
    );
}
