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

    // Test invalid enum value
    let mut cmd = Command::cargo_bin("deacon")?;
    cmd.args([
        "templates",
        "apply",
        template_dir.to_str().unwrap(),
        "--output",
        workspace_dir.to_str().unwrap(),
        "--option",
        "mode=invalid",
    ]);

    let output = cmd.output()?;
    assert!(!output.status.success());

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Invalid value"));
    assert!(stderr.contains("Valid choices"));

    Ok(())
}

#[tokio::test]
async fn test_template_apply_missing_required_option() -> anyhow::Result<()> {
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

    let output = cmd.output()?;
    assert!(!output.status.success());

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("Missing required option"));
    assert!(stderr.contains("requiredOption"));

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
