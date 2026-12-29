//! Integration tests for template application workflow
//!
//! Tests the template apply command with option resolution, file materialization,
//! and variable substitution

use assert_cmd::prelude::*;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

#[tokio::test]
async fn test_template_apply_with_options() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;

    // Create template directory structure
    let template_dir = temp_dir.path().join("test_template");
    fs::create_dir_all(&template_dir)?;
    fs::create_dir_all(template_dir.join("src"))?;

    // Create template metadata
    let metadata = serde_json::json!({
        "id": "test-template",
        "name": "Test Template",
        "description": "A test template with options",
        "options": {
            "projectName": {
                "type": "string",
                "default": "my-project",
                "description": "Name of the project"
            },
            "enableDebug": {
                "type": "boolean",
                "default": false,
                "description": "Enable debug mode"
            },
            "version": {
                "type": "string",
                "enum": ["v1", "v2", "v3"],
                "default": "v2",
                "description": "Version to use"
            }
        }
    });
    fs::write(
        template_dir.join("devcontainer-template.json"),
        serde_json::to_string_pretty(&metadata)?,
    )?;

    // Create template files with templateOption variables
    fs::write(
        template_dir.join("src").join("info.txt"),
        "# ${templateOption:projectName}\n\nDebug: ${templateOption:enableDebug}\nVersion: ${templateOption:version}\nWorkspace: ${localWorkspaceFolder}",
    )?;
    // The template's own root README.md documents the template and is not applied,
    // as in the reference CLI (#908).
    fs::write(template_dir.join("README.md"), "# About this template")?;

    fs::write(
        template_dir.join("src").join("config.json"),
        r#"{"name": "${templateOption:projectName}", "debug": ${templateOption:enableDebug}, "version": "${templateOption:version}"}"#,
    )?;

    // Create workspace directory
    let workspace_dir = temp_dir.path().join("workspace");
    fs::create_dir_all(&workspace_dir)?;

    // Test template application with options
    let mut cmd = Command::cargo_bin("deacon")?;
    cmd.args([
        "templates",
        "apply",
        template_dir.to_str().unwrap(),
        "--output",
        workspace_dir.to_str().unwrap(),
        "--option",
        "projectName=awesome-app",
        "--option",
        "enableDebug=true",
        "--option",
        "version=v3",
    ]);

    let output = cmd.output()?;

    // Check command succeeded
    if !output.status.success() {
        panic!(
            "Command failed with exit code {:?}:\nstdout: {}\nstderr: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    // The reference CLI's result document lists every file written, in path order.
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim_end(),
        r#"{"files":["./src/config.json","./src/info.txt"]}"#
    );

    // Verify files were created; the template's root README.md was not applied
    assert!(!workspace_dir.join("README.md").exists());
    assert!(workspace_dir.join("src").join("config.json").exists());

    // Only `${templateOption:…}` is substituted: `${localWorkspaceFolder}` stays as
    // written, for whatever later reads the configuration to resolve (#908).
    let info_content = fs::read_to_string(workspace_dir.join("src").join("info.txt"))?;
    assert_eq!(
        info_content,
        "# awesome-app\n\nDebug: true\nVersion: v3\nWorkspace: ${localWorkspaceFolder}"
    );

    let config_content = fs::read_to_string(workspace_dir.join("src").join("config.json"))?;
    assert!(config_content.contains(r#""name": "awesome-app""#));
    assert!(config_content.contains(r#""debug": true"#));
    assert!(config_content.contains(r#""version": "v3""#));

    Ok(())
}

#[tokio::test]
async fn test_template_apply_dry_run() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;

    // Create minimal template
    let template_dir = temp_dir.path().join("test_template");
    fs::create_dir_all(&template_dir)?;

    let metadata = serde_json::json!({
        "id": "test-template",
        "name": "Test Template"
    });
    fs::write(
        template_dir.join("devcontainer-template.json"),
        serde_json::to_string_pretty(&metadata)?,
    )?;

    fs::write(template_dir.join("test.txt"), "Hello World")?;

    let workspace_dir = temp_dir.path().join("workspace");
    fs::create_dir_all(&workspace_dir)?;

    // Test dry run mode
    let mut cmd = Command::cargo_bin("deacon")?;
    cmd.args([
        "templates",
        "apply",
        template_dir.to_str().unwrap(),
        "--output",
        workspace_dir.to_str().unwrap(),
        "--dry-run",
    ]);

    let output = cmd.output()?;
    assert!(output.status.success());

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    // Check for dry run indicators in either stdout or stderr
    let combined_output = format!("{}{}", stdout, stderr);
    assert!(
        combined_output.contains("DRY RUN") || combined_output.contains("Would copy"),
        "Expected dry run output but got:\nstdout: {}\nstderr: {}",
        stdout,
        stderr
    );

    // Verify no files were actually created
    assert!(!workspace_dir.join("test.txt").exists());

    Ok(())
}

#[tokio::test]
async fn test_template_apply_option_validation() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;

    // Create template with enum option
    let template_dir = temp_dir.path().join("test_template");
    fs::create_dir_all(&template_dir)?;

    let metadata = serde_json::json!({
        "id": "test-template",
        "name": "Test Template",
        "options": {
            "mode": {
                "type": "string",
                "enum": ["dev", "prod"],
                "default": "dev"
            }
        }
    });
    fs::write(
        template_dir.join("devcontainer-template.json"),
        serde_json::to_string_pretty(&metadata)?,
    )?;

    fs::write(
        template_dir.join("config.txt"),
        "mode: ${templateOption:mode}",
    )?;

    let workspace_dir = temp_dir.path().join("workspace");
    fs::create_dir_all(&workspace_dir)?;

    // A value outside the `enum`: the reference substitutes it as given (#1036);
    // deacon does too, with a warning. Under `--strict` it is refused, as the spec's
    // `optionId.enum` allows no free-form value.
    let mut cmd = Command::cargo_bin("deacon")?;
    cmd.env_remove("DEACON_STRICT").args([
        "templates",
        "apply",
        template_dir.to_str().unwrap(),
        "--output",
        workspace_dir.to_str().unwrap(),
        "--option",
        "mode=invalid",
    ]);

    let output = cmd.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("Valid choices"), "{stderr}");
    assert_eq!(
        fs::read_to_string(workspace_dir.join("config.txt"))?,
        "mode: invalid"
    );

    let strict_workspace = temp_dir.path().join("strict-workspace");
    let mut cmd = Command::cargo_bin("deacon")?;
    cmd.env_remove("DEACON_STRICT").args([
        "--strict",
        "templates",
        "apply",
        template_dir.to_str().unwrap(),
        "--output",
        strict_workspace.to_str().unwrap(),
        "--option",
        "mode=invalid",
    ]);
    let output = cmd.output()?;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Invalid value"), "{stderr}");
    assert!(stderr.contains("Valid choices"), "{stderr}");
    assert!(!strict_workspace.join("config.txt").exists());

    Ok(())
}

#[tokio::test]
async fn test_template_apply_option_with_no_value_is_empty() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;

    // Create template with required option (no default)
    let template_dir = temp_dir.path().join("test_template");
    fs::create_dir_all(&template_dir)?;

    let metadata = serde_json::json!({
        "id": "test-template",
        "name": "Test Template",
        "options": {
            "requiredOption": {
                "type": "string",
                "description": "This is required"
                // No default value
            },
            "optionalOption": {
                "type": "string",
                "default": "default-value",
                "description": "This is optional"
            }
        }
    });
    fs::write(
        template_dir.join("devcontainer-template.json"),
        serde_json::to_string_pretty(&metadata)?,
    )?;

    fs::write(
        template_dir.join("config.txt"),
        "required: ${templateOption:requiredOption}",
    )?;

    let workspace_dir = temp_dir.path().join("workspace");
    fs::create_dir_all(&workspace_dir)?;

    // Test missing required option
    let mut cmd = Command::cargo_bin("deacon")?;
    cmd.args([
        "templates",
        "apply",
        template_dir.to_str().unwrap(),
        "--output",
        workspace_dir.to_str().unwrap(),
        // Not providing requiredOption
        "--option",
        "optionalOption=custom-value",
    ]);

    // No value and no default: the reference substitutes the empty string (#1036), in
    // both modes — no spec sentence makes an option required.
    let output = cmd.output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(stderr.contains("replaced with an empty string"), "{stderr}");
    assert_eq!(
        fs::read_to_string(workspace_dir.join("config.txt"))?,
        "required: "
    );

    Ok(())
}

// -- The reference CLI's flags (#899) -------------------------------------------------

/// A template shaped like the published ones: a string option, a boolean option whose
/// `default` is the spec's STRING form, and a `devcontainer.json` that bundles a Feature.
fn reference_shaped_template(root: &std::path::Path) -> anyhow::Result<std::path::PathBuf> {
    let template_dir = root.join("template");
    fs::create_dir_all(template_dir.join(".devcontainer"))?;
    fs::write(
        template_dir.join("devcontainer-template.json"),
        r#"{
    "id": "reference-shaped",
    "options": {
        "imageVariant": { "type": "string", "proposals": ["3.19", "3.20"], "default": "3.19" },
        "installZsh": { "type": "boolean", "default": "true" }
    }
}"#,
    )?;
    fs::write(
        template_dir.join(".devcontainer").join("devcontainer.json"),
        "// scaffolded\n{\n\t\"image\": \"alpine:${templateOption:imageVariant}\",\n\t\"features\": {\n\t\t\"ghcr.io/devcontainers/features/common-utils:2\": {\n\t\t\t\"installZsh\": \"${templateOption:installZsh}\"\n\t\t}\n\t}\n}\n",
    )?;
    Ok(template_dir)
}

/// The reference CLI's own invocation shape — `--template-id`, `--workspace-folder`,
/// `--template-args`, `--features` — applies the template, substitutes the JSON options and
/// adds the Feature after the template's own, keeping the template's comment.
#[test]
fn reference_flags_apply_a_template_and_add_features() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;
    let template_dir = reference_shaped_template(temp_dir.path())?;
    let target = temp_dir.path().join("target");

    let output = Command::cargo_bin("deacon")?
        .args([
            "templates",
            "apply",
            "--workspace-folder",
            target.to_str().unwrap(),
            "--template-id",
            template_dir.to_str().unwrap(),
            "--template-args",
            r#"{ "imageVariant": "3.20", "installZsh": "false" }"#,
            "--features",
            r#"[{ "id": "ghcr.io/devcontainers/features/azure-cli:1", "options": { "version": "1" } }]"#,
        ])
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let applied = fs::read_to_string(target.join(".devcontainer").join("devcontainer.json"))?;
    assert_eq!(
        applied,
        "// scaffolded\n{\n\t\"image\": \"alpine:3.20\",\n\t\"features\": {\n\t\t\"ghcr.io/devcontainers/features/common-utils:2\": {\n\t\t\t\"installZsh\": \"false\"\n\t\t},\n\t\t\"ghcr.io/devcontainers/features/azure-cli:1\": {\n\t\t\t\"version\": \"1\"\n\t\t}\n\t}\n}\n"
    );
    Ok(())
}

/// The short flags, with the spec's string boolean default applied when no value is given.
#[test]
fn reference_short_flags_apply_a_template() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;
    let template_dir = reference_shaped_template(temp_dir.path())?;
    let target = temp_dir.path().join("target");

    let output = Command::cargo_bin("deacon")?
        .args([
            "templates",
            "apply",
            "-w",
            target.to_str().unwrap(),
            "-t",
            template_dir.to_str().unwrap(),
            "-a",
            r#"{"imageVariant": "3.20"}"#,
        ])
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let applied = fs::read_to_string(target.join(".devcontainer").join("devcontainer.json"))?;
    assert!(applied.contains("\"image\": \"alpine:3.20\""), "{applied}");
    assert!(applied.contains("\"installZsh\": \"true\""), "{applied}");
    Ok(())
}

/// A malformed `--template-args` or `--features` is refused before anything is fetched or
/// written: the target folder is not even created.
#[test]
fn malformed_reference_json_flags_write_nothing() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;
    let template_dir = reference_shaped_template(temp_dir.path())?;
    for (flag, value, needle) in [
        ("--template-args", "[1]", "expected a JSON object"),
        (
            "--template-args",
            r#"{"imageVariant": 3}"#,
            "must be a string",
        ),
        ("--features", "{}", "expected a JSON array"),
        ("--features", r#"[{"options": {}}]"#, "\"id\""),
    ] {
        let target = temp_dir.path().join("never-created");
        let output = Command::cargo_bin("deacon")?
            .args([
                "templates",
                "apply",
                "-t",
                template_dir.to_str().unwrap(),
                "-w",
                target.to_str().unwrap(),
                flag,
                value,
            ])
            .output()?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{flag} {value}: {stderr}");
        assert!(stderr.contains(needle), "{flag} {value}: {stderr}");
        assert!(!target.exists(), "{flag} {value} created the target folder");
    }
    Ok(())
}

/// `--features` edits only a `devcontainer.json` this run wrote. One that already existed
/// and was kept (no `--force`) is the user's file and is left byte-for-byte alone.
#[test]
fn features_do_not_edit_a_kept_devcontainer_json() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;
    let template_dir = reference_shaped_template(temp_dir.path())?;
    let target = temp_dir.path().join("target");
    fs::create_dir_all(target.join(".devcontainer"))?;
    let existing = "{ \"image\": \"mine\" }\n";
    fs::write(
        target.join(".devcontainer").join("devcontainer.json"),
        existing,
    )?;

    let output = Command::cargo_bin("deacon")?
        .args([
            "templates",
            "apply",
            "-t",
            template_dir.to_str().unwrap(),
            "-w",
            target.to_str().unwrap(),
            "-f",
            r#"[{"id": "ghcr.io/devcontainers/features/git:1"}]"#,
        ])
        .output()?;
    assert!(output.status.success());
    assert_eq!(
        fs::read_to_string(target.join(".devcontainer").join("devcontainer.json"))?,
        existing
    );
    Ok(())
}

/// `--dry-run --features` previews the edit on stdout and writes nothing.
#[test]
fn dry_run_previews_the_features_edit() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;
    let template_dir = reference_shaped_template(temp_dir.path())?;
    let target = temp_dir.path().join("target");
    fs::create_dir_all(&target)?;

    let output = Command::cargo_bin("deacon")?
        .args([
            "templates",
            "apply",
            "-t",
            template_dir.to_str().unwrap(),
            "-w",
            target.to_str().unwrap(),
            "--dry-run",
            "-f",
            r#"[{"id": "ghcr.io/devcontainers/features/git:1"}]"#,
        ])
        .output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Would add 1 Features to"), "{stdout}");
    assert!(!target.join(".devcontainer").exists());
    Ok(())
}

/// `DEACON_WORKSPACE_FOLDER` never redirected `templates apply`, and reading the typed
/// `--workspace-folder` as the target (#899) must not start: with only the variable set,
/// the template lands in the current directory.
#[test]
fn the_workspace_folder_variable_does_not_redirect_apply() -> anyhow::Result<()> {
    let temp_dir = TempDir::new()?;
    let template_dir = reference_shaped_template(temp_dir.path())?;
    let cwd = temp_dir.path().join("cwd");
    let elsewhere = temp_dir.path().join("elsewhere");
    fs::create_dir_all(&cwd)?;

    let output = Command::cargo_bin("deacon")?
        .current_dir(&cwd)
        .env("DEACON_WORKSPACE_FOLDER", &elsewhere)
        .args(["templates", "apply", template_dir.to_str().unwrap()])
        .output()?;
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(cwd.join(".devcontainer").join("devcontainer.json").exists());
    assert!(!elsewhere.exists());
    Ok(())
}

/// The ownership half of #969, end to end: a registry template whose archive records a
/// uid/gid other than the invoking user's, applied over loopback from the harness's local
/// registry.
///
/// Which half of the behavior is asserted depends on who runs the test, and BOTH halves
/// assert — nothing is skipped:
///
/// - **as root** (this repository's dev container): the default mode gives the target
///   folder, the archive's directories and every written file the archive's uid/gid and
///   prints the warning; `--strict` leaves everything root's and prints nothing.
/// - **as any other user** (a GitHub runner): `chown` is impossible, so neither mode
///   changes an owner or warns — the two CLIs already agree there.
#[cfg(unix)]
mod archive_ownership {
    use super::*;
    use parity_harness::local_registry::{
        LocalRegistry, PackagedFeature, RegistryContent, package_template, sha256_digest,
    };
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};

    const ARCHIVE_UID: u32 = 4242;
    const ARCHIVE_GID: u32 = 4343;

    const WARNING_PREFIX: &str = "templates apply ran as root, so the applied files were \
                                  given the owner recorded in the template archive";

    /// The template's files, also written to disk so `package_template` can build the
    /// manifest around them.
    const FILES: [(&str, &str); 4] = [
        (
            "devcontainer-template.json",
            r#"{"id": "owned", "version": "1.0.0", "name": "Owned"}"#,
        ),
        ("README.md", "# About\n"),
        (
            ".devcontainer/devcontainer.json",
            r#"{"image": "alpine:3.20"}"#,
        ),
        (".github/dependabot.yml", "version: 2\n"),
    ];

    /// A layer like the published templates': a `./` entry, one entry per directory,
    /// then the files — every entry recording `uid`/`gid`.
    fn layer_owned_by(uid: u32, gid: u32) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for dir in ["./", "./.devcontainer/", "./.github/"] {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_path(dir).unwrap();
            header.set_size(0);
            header.set_mode(0o755);
            header.set_uid(uid.into());
            header.set_gid(gid.into());
            header.set_cksum();
            builder.append(&header, std::io::empty()).unwrap();
        }
        for (path, content) in FILES {
            let mut header = tar::Header::new_gnu();
            header.set_path(format!("./{path}")).unwrap();
            header.set_size(content.len() as u64);
            header.set_mode(0o644);
            header.set_uid(uid.into());
            header.set_gid(gid.into());
            header.set_cksum();
            builder.append(&header, content.as_bytes()).unwrap();
        }
        builder.into_inner().unwrap()
    }

    /// The template packaged as the harness packages one, with its layer swapped for
    /// [`layer_owned_by`] (the harness's own layers always record uid/gid 0).
    fn packaged(root: &Path) -> PackagedFeature {
        let dir = root.join("template-src");
        for (path, content) in FILES {
            let file = dir.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, content).unwrap();
        }
        let mut packaged = package_template(&dir).unwrap();
        let layer = layer_owned_by(ARCHIVE_UID, ARCHIVE_GID);
        let layer_digest = sha256_digest(&layer);
        let mut manifest: serde_json::Value = serde_json::from_slice(&packaged.manifest).unwrap();
        manifest["layers"][0]["digest"] = serde_json::json!(layer_digest);
        manifest["layers"][0]["size"] = serde_json::json!(layer.len());
        packaged.manifest = serde_json::to_vec(&manifest).unwrap();
        packaged.manifest_digest = sha256_digest(&packaged.manifest);
        packaged.layer = layer;
        packaged.layer_digest = layer_digest;
        packaged
    }

    /// Who this process writes files as — read from a file it just created, so the test
    /// needs no uid API.
    fn invoking_ids(root: &Path) -> (u32, u32) {
        let probe = root.join("whoami");
        fs::write(&probe, "").unwrap();
        let meta = fs::metadata(&probe).unwrap();
        (meta.uid(), meta.gid())
    }

    fn owner(path: &Path) -> (u32, u32) {
        let meta = fs::symlink_metadata(path).unwrap();
        (meta.uid(), meta.gid())
    }

    /// Run `templates apply` against the local registry into `root/<name>`, with a cache
    /// of its own. Returns the target folder and stderr.
    fn apply(registry: &LocalRegistry, root: &Path, name: &str, strict: bool) -> (PathBuf, String) {
        let target = root.join(name);
        let mut cmd = Command::cargo_bin("deacon").unwrap();
        cmd.env_remove("DEACON_STRICT")
            .env("DEACON_LOG", "warn")
            .env("NO_PROXY", "localhost,127.0.0.1")
            .env("no_proxy", "localhost,127.0.0.1");
        if strict {
            cmd.arg("--strict");
        }
        let output = cmd
            .args([
                "templates",
                "apply",
                &format!("{}/ns/owned:1.0.0", registry.host()),
                "-w",
                target.to_str().unwrap(),
                "--tmp-dir",
                root.join(format!("{name}-cache")).to_str().unwrap(),
            ])
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "apply failed: {stderr}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.trim(),
            r#"{"files":["./.devcontainer/devcontainer.json","./.github/dependabot.yml"]}"#
        );
        (target, stderr)
    }

    /// Every path the reference's extraction would chown: the target folder, the archive's
    /// directories and the written files. (`README.md` and the metadata are not applied.)
    fn applied_paths(target: &Path) -> Vec<PathBuf> {
        vec![
            target.to_path_buf(),
            target.join(".devcontainer"),
            target.join(".github"),
            target.join(".devcontainer/devcontainer.json"),
            target.join(".github/dependabot.yml"),
        ]
    }

    #[test]
    fn templates_apply_copies_archive_ownership_only_as_root_and_not_under_strict() {
        let temp = TempDir::new().unwrap();
        let root = temp.path();
        let mut content = RegistryContent::default();
        content.publish("ns/owned", &packaged(root));
        let registry = LocalRegistry::start(content).unwrap();
        let me = invoking_ids(root);
        assert_ne!(
            me,
            (ARCHIVE_UID, ARCHIVE_GID),
            "the archive's owner must differ from the invoking user for this test to mean anything"
        );

        let (default_target, default_stderr) = apply(&registry, root, "default", false);
        let (strict_target, strict_stderr) = apply(&registry, root, "strict", true);

        // Strict mode never copies ownership or warns, whoever runs it.
        for path in applied_paths(&strict_target) {
            assert_eq!(
                owner(&path),
                me,
                "--strict changed the owner of {}",
                path.display()
            );
        }
        assert!(
            !strict_stderr.contains(WARNING_PREFIX),
            "--strict warned: {strict_stderr}"
        );

        if me.0 == 0 {
            eprintln!("running as root: asserting the reference's ownership and the warning");
            for path in applied_paths(&default_target) {
                assert_eq!(
                    owner(&path),
                    (ARCHIVE_UID, ARCHIVE_GID),
                    "{} did not get the archive's owner",
                    path.display()
                );
            }
            let expected = format!(
                "{WARNING_PREFIX}, as the reference CLI does: uid {ARCHIVE_UID} gid \
                 {ARCHIVE_GID} (5 paths), including the target folder {}. Any host account \
                 with uid {ARCHIVE_UID} can now edit the applied devcontainer.json, whose \
                 initializeCommand runs on this host. Use --strict (or DEACON_STRICT=1) to \
                 keep the files owned by the invoking user.",
                default_target.display()
            );
            assert!(
                default_stderr.contains(&expected),
                "expected warning {expected:?} in: {default_stderr}"
            );
            assert_eq!(
                default_stderr.matches(WARNING_PREFIX).count(),
                1,
                "the warning is printed once per run: {default_stderr}"
            );
        } else {
            // Not root: nothing may be chowned, and nothing may warn.
            for path in applied_paths(&default_target) {
                assert_eq!(owner(&path), me, "{} changed owner", path.display());
            }
            assert!(
                !default_stderr.contains(WARNING_PREFIX),
                "warned without chowning: {default_stderr}"
            );
        }
    }
}
