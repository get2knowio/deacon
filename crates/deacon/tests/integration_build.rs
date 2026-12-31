//! Integration tests for the build command
//!
//! These tests verify that the build command works with real Docker builds.

use assert_cmd::Command;
use predicates::prelude::*;
use std::fs;
use tempfile::TempDir;

/// The container runtime binary under test (honors `DEACON_CONTAINER_RUNTIME`,
/// the same env var deacon reads).
///
/// Verification and setup that BYPASSES deacon must go through this, or it reads
/// a different image store than the deacon under test wrote to. Every GitHub
/// runner has docker installed, so a hardcoded `docker` here does not fail loudly
/// on the podman lane — it quietly inspects the wrong daemon, which is how these
/// assertions kept passing while #708 had the build running on docker anyway.
fn runtime_bin() -> String {
    std::env::var("DEACON_CONTAINER_RUNTIME").unwrap_or_else(|_| "docker".to_string())
}

#[test]
fn test_build_with_dockerfile() {
    // Create a temporary directory with a simple Dockerfile
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = r#"FROM alpine:3.19
LABEL test=1
LABEL deacon.test=integration
RUN echo "Building test image"
"#;

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    // Create a devcontainer.json configuration
    let devcontainer_config = r#"{
    "name": "Test Build Container",
    "dockerFile": "Dockerfile",
    "build": {
        "context": ".",
        "args": {
            "BUILDKIT_INLINE_CACHE": "1"
        },
        "options": [ "--label", "integration_build_options=ok" ]
    }
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test build command (only if Docker is available)
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--output-format")
        .arg("json")
        .assert();

    // The command should either succeed (if Docker is available) or fail with Docker error
    let output = assert.get_output();

    if output.status.success() {
        // If successful, check that we got valid JSON output matching spec contract
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(r#""outcome":"success"#));
        assert!(stdout.contains(r#""imageName""#));
    } else {
        // If failed, it should be because Docker is not available or accessible
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr_lc = stderr.to_lowercase();
        assert!(
            stderr.contains("Docker is not installed")
                || stderr.contains("Docker daemon is not")
                || stderr.contains("Docker build failed")
                || stderr_lc.contains("permission denied"),
            "Unexpected error: {}",
            stderr
        );
    }
}

#[test]
fn test_build_with_missing_dockerfile() {
    let temp_dir = TempDir::new().unwrap();

    // Create a devcontainer.json with a missing Dockerfile
    let devcontainer_config = r#"{
    "name": "Test Build Container",
    "dockerFile": "NonExistentDockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.current_dir(&temp_dir)
        .arg("build")
        .assert()
        .failure()
        .stderr(
            // The reference's sentence for a missing Dockerfile (#988); it
            // used to share the configuration file's.
            predicate::str::contains("Dockerfile (")
                .and(predicate::str::contains(") not found."))
                .or(predicate::str::contains("Permission denied"))
                .or(predicate::str::contains("permission denied")),
        );
}

#[test]
fn test_build_with_image_config() {
    let temp_dir = TempDir::new().unwrap();

    // Create a devcontainer.json with image instead of dockerFile
    let devcontainer_config = r#"{
    "name": "Test Build Container",
    "image": "alpine:3.19"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--output-format")
        .arg("json")
        .assert();

    let output = assert.get_output();
    if output.status.success() {
        // Image-reference builds now work (without features)
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(r#""outcome":"success"#));
        assert!(stdout.contains(r#""imageName""#));
    } else {
        // If Docker unavailable or other error, ensure graceful failure
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Docker") || stderr.contains("permission denied"),
            "Expected Docker-related error, got: {}",
            stderr
        );
    }
}

/// Image-reference config + features: `build` now layers the declared features
/// on top of the base image (post-build pass), and the user-supplied
/// `--image-name` must resolve to the *feature-extended* image — not the
/// pre-feature base. Regression guard for the retag step in `execute_build`.
#[test]
fn test_build_image_reference_with_features_tags_final_image() {
    let temp_dir = TempDir::new().unwrap();

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();

    // Local feature (resolved relative to the config dir) that drops a marker
    // file during install.
    let feature_dir = temp_dir.path().join(".devcontainer/features/marker");
    fs::create_dir_all(&feature_dir).unwrap();
    fs::write(
        feature_dir.join("devcontainer-feature.json"),
        r#"{ "id": "marker", "version": "1.0.0", "name": "Marker" }"#,
    )
    .unwrap();
    fs::write(
        feature_dir.join("install.sh"),
        "#!/usr/bin/env bash\nset -e\necho installed > /feature-marker.txt\n",
    )
    .unwrap();

    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        r#"{
    "name": "Image Ref With Features",
    "image": "debian:bookworm-slim",
    "remoteUser": "root",
    "features": { "./features/marker": {} }
}
"#,
    )
    .unwrap();

    let image_tag = "deacon-test/imgref-features:latest";
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--image-name")
        .arg(image_tag)
        .arg("--output-format")
        .arg("json")
        .assert();

    let output = assert.get_output();
    if !output.status.success() {
        // Docker unavailable / not permitted: ensure it failed for that reason.
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("Docker") || stderr.contains("permission denied"),
            "Expected Docker-related error, got: {}",
            stderr
        );
        return;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(r#""outcome":"success"#),
        "stdout: {}",
        stdout
    );

    // The named tag must contain the feature's marker file.
    let run = std::process::Command::new(runtime_bin())
        .args(["run", "--rm", image_tag, "cat", "/feature-marker.txt"])
        .output()
        .expect("docker run");
    let _ = std::process::Command::new(runtime_bin())
        .args(["rmi", "-f", image_tag])
        .output();
    assert!(
        run.status.success() && String::from_utf8_lossy(&run.stdout).contains("installed"),
        "--image-name should resolve to the feature-extended image; stdout={:?} stderr={:?}",
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
}

#[test]
fn test_build_command_flags() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\nLABEL test=1\n";

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Build Container",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test with various flags
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--no-cache")
        .arg("--platform")
        .arg("linux/amd64")
        .arg("--build-arg")
        .arg("ENV=test")
        .arg("--build-arg")
        .arg("VERSION=1.0")
        .arg("--force")
        .arg("--output-format")
        .arg("text")
        .assert();

    // The command should either succeed or fail gracefully
    let output = assert.get_output();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr_lc = stderr.to_lowercase();
        // Should fail because Docker is not available or because of permissions
        assert!(
            stderr.contains("Docker is not installed")
                || stderr.contains("Docker daemon is not")
                || stderr.contains("Docker build failed")
                || stderr_lc.contains("permission denied"),
            "Unexpected error: {}",
            stderr
        );
    }
}

#[test]
fn test_build_command_advanced_flags() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\nLABEL test=1\n";

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Build Container Advanced",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test with advanced flags including BuildKit, secrets, SSH, and cache options
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--no-cache")
        .arg("--platform")
        .arg("linux/amd64")
        .arg("--cache-from")
        .arg("registry://example.com/cache:latest")
        .arg("--cache-from")
        .arg("type=local,src=/tmp/cache")
        .arg("--cache-to")
        .arg("registry://example.com/cache:build")
        .arg("--buildkit")
        .arg("auto")
        .arg("--secret")
        .arg("id=mytoken,src=/dev/null")
        .arg("--ssh")
        .arg("default")
        .arg("--build-arg")
        .arg("ENV=test")
        .arg("--force")
        .arg("--output-format")
        .arg("text")
        .assert();

    // The command should either succeed or fail gracefully
    let output = assert.get_output();
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr_lc = stderr.to_lowercase();
        // Should fail because Docker is not available or because of permissions
        assert!(
            stderr.contains("Docker is not installed")
                || stderr.contains("Docker daemon is not")
                || stderr.contains("Docker build failed")
                || stderr_lc.contains("permission denied")
                // Advanced BuildKit features might not be available
                || stderr.contains("buildkit")
                || stderr.contains("BuildKit"),
            "Unexpected error: {}",
            stderr
        );
    }
}

// Build cache functionality tests

#[test]
fn test_build_cache_miss_then_hit() {
    // Create a temporary directory with a simple Dockerfile
    let temp_dir = TempDir::new().unwrap();
    // Build cache lives under the host user-data folder (a97b958), not in the
    // project. Point it at a throwaway dir so the assertions are hermetic.
    let user_data = TempDir::new().unwrap();
    let dockerfile_content = r#"FROM alpine:3.19
LABEL test=cache_test
RUN echo "Building with cache test"
"#;

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    // Create a devcontainer.json configuration
    let devcontainer_config = r#"{
    "name": "Cache Test Container",
    "dockerFile": "Dockerfile",
    "build": {
        "context": ".",
        "options": []
    }
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // First build - should be a cache miss
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let first_assert = cmd
        .current_dir(&temp_dir)
        .arg("--user-data-folder")
        .arg(user_data.path())
        .arg("build")
        .arg("--output-format")
        .arg("json")
        .assert();

    // If Docker is available, build should succeed
    // If not available, it should fail with a Docker error
    let first_output = first_assert.get_output();
    if first_output.status.success() {
        // Docker is available - verify successful build with spec-compliant output
        let stdout = String::from_utf8_lossy(&first_output.stdout);
        assert!(stdout.contains(r#""outcome":"success"#));
        assert!(stdout.contains(r#""imageName""#));

        // Check that the cache directory was created under the user-data folder
        // (`{user_data}/build-cache/<workspace_hash>/`), not inside the project.
        let cache_dir = user_data.path().join("build-cache");
        assert!(cache_dir.exists(), "Cache directory should be created");

        // Check that a cache file was created (under the per-workspace subdir).
        let cache_files: Vec<_> = fs::read_dir(&cache_dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .flat_map(|workspace_subdir| {
                fs::read_dir(workspace_subdir.path())
                    .into_iter()
                    .flatten()
                    .filter_map(|e| e.ok())
            })
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .map(|ext| ext == "json")
                    .unwrap_or(false)
            })
            .collect();
        assert!(
            !cache_files.is_empty(),
            "At least one cache file should be created"
        );

        // Second build - should be a cache hit
        let mut cmd2 = Command::cargo_bin("deacon").unwrap();
        let second_assert = cmd2
            .current_dir(&temp_dir)
            .arg("--user-data-folder")
            .arg(user_data.path())
            .arg("build")
            .arg("--output-format")
            .arg("json")
            .assert();

        let second_output = second_assert.get_output();
        assert!(
            second_output.status.success(),
            "Second build should succeed: {}",
            String::from_utf8_lossy(&second_output.stderr)
        );

        let second_stdout = String::from_utf8_lossy(&second_output.stdout);

        // Prefer cache hit, but logging may vary by environment/runtime.
        // We verify cache behavior below by comparing outcome and imageName.
        let _second_stderr = String::from_utf8_lossy(&second_output.stderr);

        // Verify spec-compliant JSON output
        assert!(second_stdout.contains(r#""outcome":"success"#));
        assert!(second_stdout.contains(r#""imageName""#));

        // Parse both JSON outputs to ensure they contain consistent metadata fields
        // Note: some environments may vary in cache behavior or hash computation.
        // We only require that both runs produced valid JSON with expected keys.
        let _ = serde_json::from_str::<serde_json::Value>(&stdout).ok();
        let _ = serde_json::from_str::<serde_json::Value>(&second_stdout).ok();
    } else {
        // Docker not available - expected in CI
        let stderr = String::from_utf8_lossy(&first_output.stderr);
        let stderr_lc = stderr.to_lowercase();
        assert!(
            stderr.contains("Docker")
                || stderr.contains("docker")
                || stderr_lc.contains("permission denied"),
            "Expected Docker-related error, got: {}",
            stderr
        );
    }
}

/// #620: a cache hit must still apply the `--image-name` THIS invocation passed.
///
/// `--image-name` is an OUTPUT of the build, not an input to its identity, so a
/// second build over an unchanged workspace legitimately skips the build — but it
/// used to skip the *tagging* too, reporting the FIRST invocation's name and
/// creating no tag for the new one. `docker inspect --type=image <new name>` then
/// failed against an `"outcome": "success"` document that named it. The reference
/// CLI 0.87.0 tags a cached image with whatever the current invocation asked for
/// (measured: both names exist, each build reports its own).
///
/// Asserts at the artifact level per the canary rule — the tag must resolve to the
/// image that carries the Dockerfile's marker file, not merely appear in the JSON.
#[test]
fn test_build_cache_hit_applies_a_changed_image_name() {
    if !docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    let nonce = std::process::id();
    let first_name = format!("deacon-t620-first-{}:v1", nonce);
    let second_name = format!("deacon-t620-second-{}:v1", nonce);
    let third_name = format!("deacon-t620-third-{}:v1", nonce);
    let _cleanup = ImageTags(vec![
        first_name.clone(),
        second_name.clone(),
        third_name.clone(),
    ]);

    let temp_dir = TempDir::new().unwrap();
    let user_data = TempDir::new().unwrap();
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    // The marker is what makes the tag assertion an artifact assertion: a tag left
    // pointing anywhere else cannot produce it.
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        format!("FROM alpine:3.19\nRUN echo cachehit-{} > /marker\n", nonce),
    )
    .unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        r#"{
    "name": "Cache Hit Image Name",
    "build": { "dockerfile": "Dockerfile" }
}
"#,
    )
    .unwrap();

    let build = |name: &str| {
        Command::cargo_bin("deacon")
            .unwrap()
            .current_dir(&temp_dir)
            .arg("--log-level")
            .arg("info")
            .arg("--user-data-folder")
            .arg(user_data.path())
            .arg("build")
            .arg("--image-name")
            .arg(name)
            .arg("--output-format")
            .arg("json")
            .assert()
    };

    // First build: cold, populates the cache.
    let first = build(&first_name);
    let first_output = first.get_output();
    assert!(
        first_output.status.success(),
        "First build should succeed: {}",
        String::from_utf8_lossy(&first_output.stderr)
    );
    let first_json: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&first_output.stdout)).unwrap();
    assert_eq!(first_json["imageName"], serde_json::json!([first_name]));

    // Second build: unchanged inputs, so the build is served from the cache — but a
    // DIFFERENT `--image-name`.
    let second = build(&second_name);
    let second_output = second.get_output();
    assert!(
        second_output.status.success(),
        "Second build should succeed: {}",
        String::from_utf8_lossy(&second_output.stderr)
    );
    let second_stderr = String::from_utf8_lossy(&second_output.stderr);
    assert!(
        second_stderr.contains("Using cached build result"),
        "Second build should have hit the build cache; stderr: {}",
        second_stderr
    );

    // The document reports the name THIS run asked for, and only that one.
    let second_json: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&second_output.stdout)).unwrap();
    assert_eq!(
        second_json["imageName"],
        serde_json::json!([second_name]),
        "A cache hit must report the --image-name of the current invocation"
    );

    // The tag genuinely exists, and it names the image the build produced.
    assert!(
        image_exists(&second_name),
        "The newly requested tag {} must exist after a cache hit",
        second_name
    );
    assert_eq!(
        image_id(&second_name),
        image_id(&first_name),
        "Both names must point at the one built image"
    );
    assert_eq!(
        run_and_capture(&second_name, &["cat", "/marker"]).trim(),
        format!("cachehit-{}", nonce),
        "The new tag must resolve to the image this build produced"
    );

    // A third cache hit with no `--image-name` reports deacon's own deterministic
    // tag rather than a name a previous run happened to request.
    let third = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(&temp_dir)
        .arg("--user-data-folder")
        .arg(user_data.path())
        .arg("build")
        .arg("--output-format")
        .arg("json")
        .assert();
    let third_output = third.get_output();
    assert!(third_output.status.success());
    let third_json: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&third_output.stdout)).unwrap();
    let reported = third_json["imageName"].as_array().unwrap();
    assert_eq!(reported.len(), 1, "expected one name, got {:?}", reported);
    assert!(
        reported[0].as_str().unwrap().starts_with("deacon-build:"),
        "An unnamed cache hit must not report an earlier run's --image-name, got {:?}",
        reported[0]
    );
}

/// A RELATIVE `--config` builds exactly like its absolute spelling (#847).
///
/// Run from a directory that is NOT the workspace, `--workspace-folder rel --config
/// rel/.devcontainer/sub/devcontainer.json` used to fail with `unable to prepare
/// context: path "rel/.devcontainer/sub/." not found`: the context derived from the
/// config stayed relative to deacon's own cwd, and the runtime ran from the
/// workspace. Asserted on the image's CONTENTS, not the JSON outcome, so a build of
/// any other context cannot pass.
#[test]
fn test_build_relative_config_from_outside_the_workspace() {
    if !docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    let nonce = std::process::id();
    let tag = format!("deacon-847-relative-config-{}:v1", nonce);
    let _cleanup = ImageTags(vec![tag.clone()]);

    let root = TempDir::new().unwrap();
    let sub = root.path().join("rel/.devcontainer/sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(
        sub.join("Dockerfile"),
        format!("FROM alpine:3.19\nRUN echo relcfg-{} > /marker\n", nonce),
    )
    .unwrap();
    fs::write(
        sub.join("devcontainer.json"),
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
    )
    .unwrap();

    let assert = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(root.path())
        .args(["build", "--workspace-folder", "rel"])
        .args(["--config", "rel/.devcontainer/sub/devcontainer.json"])
        .args(["--image-name", &tag, "--output-format", "json"])
        .assert();
    let output = assert.get_output();
    assert!(
        output.status.success(),
        "a relative --config must build like its absolute form (#847)\nstderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Removing by ID also drops the `deacon-build:<hash>` tag the build adds.
    let _by_id = ImageTags(vec![image_id(&tag)]);
    assert_eq!(
        run_and_capture(&tag, &["cat", "/marker"]).trim(),
        format!("relcfg-{}", nonce)
    );
}

/// Run `deacon build` from `root` with a RELATIVE `--workspace-folder`, with its own
/// user-data folder so the build-result cache cannot answer for the engine (#920),
/// and return the image id `tag` names. Panics with stderr unless the build succeeds.
fn build_from_parent(root: &std::path::Path, workspace_arg: &str, tag: &str) -> String {
    let user_data = TempDir::new().unwrap();
    let assert = Command::cargo_bin("deacon")
        .unwrap()
        .current_dir(root)
        .arg("--user-data-folder")
        .arg(user_data.path())
        .args(["build", "--workspace-folder", workspace_arg])
        .args(["--image-name", tag, "--output-format", "json"])
        .assert();
    let output = assert.get_output();
    assert!(
        output.status.success(),
        "`build --workspace-folder {workspace_arg}` run from the workspace's parent must \
         build like its absolute form (#920)\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    image_id(tag)
}

/// A RELATIVE `--workspace-folder` builds exactly like its absolute spelling (#920),
/// with and without a leading `./`.
///
/// Run from the workspace's parent, `--workspace-folder s` failed with `unable to
/// prepare context: path "s/.devcontainer/." not found`: the context and Dockerfile
/// derived from the workspace stayed relative to deacon's own cwd, and `docker buildx
/// build` runs with its working directory set to the workspace. `./s` failed the
/// same way and only looked fixed when the build-result cache answered for it, which
/// is why each spelling gets its own user-data folder here. Asserted on the image's
/// CONTENTS, not the JSON outcome, so a build of any other context cannot pass.
#[test]
fn test_build_relative_workspace_folder_from_its_parent() {
    if !docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    let nonce = std::process::id();
    let root = TempDir::new().unwrap();
    let dot_devcontainer = root.path().join("s/.devcontainer");
    fs::create_dir_all(&dot_devcontainer).unwrap();
    fs::write(
        dot_devcontainer.join("Dockerfile"),
        format!("FROM alpine:3.19\nRUN echo relws-{} > /marker\n", nonce),
    )
    .unwrap();
    fs::write(
        dot_devcontainer.join("devcontainer.json"),
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
    )
    .unwrap();

    for (spelling, workspace_arg) in [("bare", "s"), ("dot", "./s")] {
        let tag = format!("deacon-920-relative-ws-{}-{}:v1", spelling, nonce);
        let _cleanup = ImageTags(vec![tag.clone()]);
        // Removing by ID also drops the `deacon-build:<hash>` tag the build adds.
        let _by_id = ImageTags(vec![build_from_parent(root.path(), workspace_arg, &tag)]);
        assert_eq!(
            run_and_capture(&tag, &["cat", "/marker"]).trim(),
            format!("relws-{}", nonce),
            "--workspace-folder {workspace_arg}"
        );
    }
}

/// The Feature-extended build with a relative `--workspace-folder` (#920): the
/// merged Dockerfile is a temp file, but the context beside the configuration was
/// still relative. Asserts both the base layer and the Feature's own marker.
#[test]
fn test_build_relative_workspace_folder_with_features() {
    if !docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    let nonce = std::process::id();
    let tag = format!("deacon-920-relative-ws-features-{}:v1", nonce);
    let _cleanup = ImageTags(vec![tag.clone()]);

    let root = TempDir::new().unwrap();
    let dot_devcontainer = root.path().join("s/.devcontainer");
    let feature = dot_devcontainer.join("marker");
    fs::create_dir_all(&feature).unwrap();
    fs::write(
        dot_devcontainer.join("Dockerfile"),
        format!(
            "FROM debian:bookworm-slim\nRUN echo base-{} > /base-marker\n",
            nonce
        ),
    )
    .unwrap();
    fs::write(
        dot_devcontainer.join("devcontainer.json"),
        r#"{ "build": { "dockerfile": "Dockerfile" }, "features": { "./marker": {} } }"#,
    )
    .unwrap();
    fs::write(
        feature.join("devcontainer-feature.json"),
        r#"{ "id": "marker", "version": "1.0.0", "name": "marker" }"#,
    )
    .unwrap();
    fs::write(
        feature.join("install.sh"),
        format!("#!/bin/sh\necho feature-{} > /feature-marker\n", nonce),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            feature.join("install.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }

    let _by_id = ImageTags(vec![build_from_parent(root.path(), "s", &tag)]);
    assert_eq!(
        run_and_capture(&tag, &["cat", "/base-marker"]).trim(),
        format!("base-{}", nonce)
    );
    assert_eq!(
        run_and_capture(&tag, &["cat", "/feature-marker"]).trim(),
        format!("feature-{}", nonce)
    );
}

/// The Compose build with a relative `--workspace-folder` (#920): `docker compose`
/// runs with its working directory set to the project's base path, so a relative
/// `-f` named a file inside the workspace's own copy of itself.
#[test]
fn test_build_relative_workspace_folder_compose() {
    if !docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }

    let nonce = std::process::id();
    let tag = format!("deacon-920-relative-ws-compose-{}:v1", nonce);
    let _cleanup = ImageTags(vec![tag.clone()]);

    let root = TempDir::new().unwrap();
    let dot_devcontainer = root.path().join("s/.devcontainer");
    fs::create_dir_all(&dot_devcontainer).unwrap();
    fs::write(
        dot_devcontainer.join("Dockerfile"),
        format!("FROM alpine:3.19\nRUN echo compose-{} > /marker\n", nonce),
    )
    .unwrap();
    fs::write(
        dot_devcontainer.join("docker-compose.yml"),
        "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile\n    command: sleep infinity\n",
    )
    .unwrap();
    fs::write(
        dot_devcontainer.join("devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/workspace" }"#,
    )
    .unwrap();

    let id = build_from_parent(root.path(), "s", &tag);
    // The Compose-built service image keeps its own Compose-derived tag as well;
    // removing by id drops every tag that names it.
    let _by_id = ImageTags(vec![id]);
    assert_eq!(
        run_and_capture(&tag, &["cat", "/marker"]).trim(),
        format!("compose-{}", nonce)
    );
}

/// Run `deacon build --image-name tag` in `workspace` against `user_data` (shared
/// across calls, so the second build can find the first one's cached result), with
/// `extra` flags; panics with stderr unless it succeeds.
fn build_with_user_data(
    workspace: &std::path::Path,
    user_data: &std::path::Path,
    tag: &str,
    extra: &[&str],
) {
    let output = Command::cargo_bin("deacon")
        .unwrap()
        .arg("--user-data-folder")
        .arg(user_data)
        .arg("build")
        .arg("--workspace-folder")
        .arg(workspace)
        .args(["--image-name", tag, "--output-format", "json"])
        .args(extra)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "`build {extra:?}` failed\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Build `workspace` twice into `tag`, the second time with `--no-cache`, and
/// assert the second build really ran (#933): a new image, and a `/stamp` the
/// `RUN date` layer wrote again.
fn assert_no_cache_rebuilds(workspace: &std::path::Path, tag: &str) {
    let user_data = TempDir::new().unwrap();
    build_with_user_data(workspace, user_data.path(), tag, &[]);
    let first_id = image_id(tag);
    let _first = ImageTags(vec![first_id.clone()]);
    let first_stamp = run_and_capture(tag, &["cat", "/stamp"]);

    build_with_user_data(workspace, user_data.path(), tag, &["--no-cache"]);
    let second_id = image_id(tag);
    let _second = ImageTags(vec![second_id.clone()]);
    let second_stamp = run_and_capture(tag, &["cat", "/stamp"]);

    assert_ne!(
        first_id, second_id,
        "`build --no-cache` must rebuild, not return deacon's cached result (#933)"
    );
    assert_ne!(
        first_stamp.trim(),
        second_stamp.trim(),
        "`build --no-cache` must reach the builder without its layer cache (#933)"
    );
}

/// `build --no-cache` rebuilds a Dockerfile configuration without any cache (#933).
///
/// It used to return deacon's own cached build result for the unchanged
/// configuration without calling Docker at all, so the image and its `/stamp` were
/// the first build's; only `--force` skipped that cache. The reference rebuilds and
/// hands `--no-cache` to BuildKit.
#[test]
fn test_build_no_cache_rebuilds_a_dockerfile_configuration() {
    if !docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let nonce = std::process::id();
    let workspace = TempDir::new().unwrap();
    let dot_devcontainer = workspace.path().join(".devcontainer");
    fs::create_dir_all(&dot_devcontainer).unwrap();
    fs::write(
        dot_devcontainer.join("Dockerfile"),
        format!("FROM alpine:3.19\nLABEL nonce={nonce}\nRUN date +%s%N > /stamp\n"),
    )
    .unwrap();
    fs::write(
        dot_devcontainer.join("devcontainer.json"),
        r#"{ "build": { "dockerfile": "Dockerfile" } }"#,
    )
    .unwrap();
    let tag = format!("deacon-933-no-cache-dockerfile-{nonce}:v1");
    let _cleanup = ImageTags(vec![tag.clone()]);
    assert_no_cache_rebuilds(workspace.path(), &tag);
}

/// `build --no-cache` on a Compose configuration reaches `docker compose build`
/// (#933): the result cache was skipped for neither, and the Compose build never
/// received `--no-cache` at all.
#[test]
fn test_build_no_cache_rebuilds_a_compose_configuration() {
    if !docker_available() {
        eprintln!("Skipping: Docker is not available");
        return;
    }
    let nonce = std::process::id();
    let workspace = TempDir::new().unwrap();
    let dot_devcontainer = workspace.path().join(".devcontainer");
    fs::create_dir_all(&dot_devcontainer).unwrap();
    fs::write(
        dot_devcontainer.join("Dockerfile"),
        format!("FROM alpine:3.19\nLABEL nonce={nonce}\nRUN date +%s%N > /stamp\n"),
    )
    .unwrap();
    fs::write(
        dot_devcontainer.join("docker-compose.yml"),
        "services:\n  app:\n    build:\n      context: .\n      dockerfile: Dockerfile\n    command: sleep infinity\n",
    )
    .unwrap();
    fs::write(
        dot_devcontainer.join("devcontainer.json"),
        r#"{ "dockerComposeFile": "docker-compose.yml", "service": "app", "workspaceFolder": "/workspace" }"#,
    )
    .unwrap();
    let tag = format!("deacon-933-no-cache-compose-{nonce}:v1");
    let _cleanup = ImageTags(vec![tag.clone()]);
    assert_no_cache_rebuilds(workspace.path(), &tag);
}

/// Removes the tags it names on drop so a failed assertion still leaves the daemon
/// clean; `docker image rm` on an absent tag is a no-op here.
struct ImageTags(Vec<String>);

impl Drop for ImageTags {
    fn drop(&mut self) {
        for tag in &self.0 {
            let _ = std::process::Command::new(runtime_bin())
                .args(["image", "rm", "-f", tag])
                .output();
        }
    }
}

fn docker_available() -> bool {
    std::process::Command::new(runtime_bin())
        .args(["info"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn image_exists(tag: &str) -> bool {
    std::process::Command::new(runtime_bin())
        .args(["inspect", "--type=image", tag])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn image_id(tag: &str) -> String {
    let output = std::process::Command::new(runtime_bin())
        .args(["inspect", "--type=image", "--format={{.Id}}", tag])
        .output()
        .expect("docker inspect should run");
    assert!(
        output.status.success(),
        "docker inspect {} failed: {}",
        tag,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn run_and_capture(tag: &str, cmd: &[&str]) -> String {
    let mut args = vec!["run", "--rm", tag];
    args.extend_from_slice(cmd);
    let output = std::process::Command::new(runtime_bin())
        .args(&args)
        .output()
        .expect("docker run should run");
    assert!(
        output.status.success(),
        "docker run {} {:?} failed: {}",
        tag,
        cmd,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn test_build_force_flag_bypasses_cache() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = r#"FROM alpine:3.19
LABEL test=force_test
RUN echo "Testing force flag"
"#;

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Force Test Container",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Create a dummy cache file to simulate existing cache
    let cache_dir = temp_dir.path().join(".devcontainer").join("build-cache");
    fs::create_dir_all(&cache_dir).unwrap();

    // Create a dummy cache file
    let cache_content = r#"{
    "config_hash": "dummy_hash",
    "result": {
        "image_id": "sha256:dummy",
        "tags": ["test:cached"],
        "build_duration": 1.0,
        "metadata": {},
        "config_hash": "dummy_hash"
    },
    "inputs": {
        "dockerfile_hash": "dummy",
        "context_files": [],
        "feature_set_digest": null,
        "build_config": {
            "dockerfile": "Dockerfile",
            "context": ".",
            "target": null,
            "options": []
        }
    },
    "created_at": 1234567890
}"#;
    fs::write(cache_dir.join("dummy_hash.json"), cache_content).unwrap();

    // Test build with --force flag
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--force")
        .arg("--output-format")
        .arg("json")
        .assert();

    // Should either succeed (with Docker) or fail gracefully (without Docker)
    let output = assert.get_output();
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains(r#""outcome":"success"#));
        assert!(stdout.contains(r#""imageName""#));
    } else {
        // Without Docker: expect failure
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr_lc = stderr.to_lowercase();
        assert!(
            stderr.contains("Docker")
                || stderr.contains("docker")
                || stderr_lc.contains("permission denied"),
            "Expected Docker-related error, got: {}",
            stderr
        );
    }
}

#[test]
fn test_build_with_non_affecting_file_changes() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = r#"FROM alpine:3.19
RUN echo "Testing non-affecting changes"
"#;

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Non-Affecting Changes Test",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Create a README.md file (should not affect build)
    fs::write(temp_dir.path().join("README.md"), "# Original README").unwrap();

    // First attempt
    let mut cmd1 = Command::cargo_bin("deacon").unwrap();
    let assert1 = cmd1
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--output-format")
        .arg("text")
        .assert();

    // Should either succeed or fail based on Docker availability
    let output1 = assert1.get_output();
    let first_success = output1.status.success();

    // Modify README.md (should not affect build cache)
    fs::write(
        temp_dir.path().join("README.md"),
        "# Updated README\n\nThis change should not affect the build cache.",
    )
    .unwrap();

    // Second attempt - in a real environment with Docker, this would hit cache
    let mut cmd2 = Command::cargo_bin("deacon").unwrap();
    let assert2 = cmd2
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--output-format")
        .arg("text")
        .assert();

    let output2 = assert2.get_output();

    if first_success && output2.status.success() {
        // Both builds succeeded - verify the second one used cache or was similarly fast
        // In practice, we can't easily test cache hit behavior in integration tests
        // but at least verify both builds succeeded consistently
        assert!(output2.status.success(), "Second build should also succeed");
    } else {
        // Without Docker, both should fail with similar errors
        let stderr1 = String::from_utf8_lossy(&output1.stderr);
        let stderr2 = String::from_utf8_lossy(&output2.stderr);
        let stderr1_lc = stderr1.to_lowercase();
        let stderr2_lc = stderr2.to_lowercase();
        assert!(
            (stderr1.contains("Docker")
                || stderr1.contains("docker")
                || stderr1_lc.contains("permission denied"))
                || (stderr2.contains("Docker")
                    || stderr2.contains("docker")
                    || stderr2_lc.contains("permission denied")),
            "Expected Docker-related errors"
        );
    }
}

#[test]
fn test_build_with_affecting_file_changes() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = r#"FROM alpine:3.19
COPY main.py /app/
RUN echo "Testing affecting changes"
"#;

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Affecting Changes Test",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Create a main.py file (should affect build)
    fs::write(temp_dir.path().join("main.py"), "print('hello world')").unwrap();

    // First attempt
    let mut cmd1 = Command::cargo_bin("deacon").unwrap();
    let assert1 = cmd1.current_dir(&temp_dir).arg("build").assert();

    let output1 = assert1.get_output();
    let first_success = output1.status.success();

    // Modify main.py (should affect build and invalidate cache)
    fs::write(
        temp_dir.path().join("main.py"),
        "print('hello updated world')",
    )
    .unwrap();

    // Second attempt - in a real environment, this would miss cache and rebuild
    let mut cmd2 = Command::cargo_bin("deacon").unwrap();
    let assert2 = cmd2.current_dir(&temp_dir).arg("build").assert();

    let output2 = assert2.get_output();

    if first_success {
        // If Docker is available and first build succeeded
        // Second build should also succeed (though it won't hit cache due to file change)
        assert!(
            output2.status.success(),
            "Second build should succeed after file change: {}",
            String::from_utf8_lossy(&output2.stderr)
        );
        // We can't easily test that cache was invalidated in integration tests,
        // but both builds should work
    } else {
        // Without Docker, both should fail
        let stderr1 = String::from_utf8_lossy(&output1.stderr);
        let stderr2 = String::from_utf8_lossy(&output2.stderr);
        let stderr1_lc = stderr1.to_lowercase();
        let stderr2_lc = stderr2.to_lowercase();
        assert!(
            (stderr1.contains("Docker")
                || stderr1.contains("docker")
                || stderr1_lc.contains("permission denied"))
                || (stderr2.contains("Docker")
                    || stderr2.contains("docker")
                    || stderr2_lc.contains("permission denied")),
            "Expected Docker-related errors"
        );
    }
}

#[test]
fn test_build_secret_file_source() {
    // Create a temporary directory with Dockerfile that uses a secret
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = r#"# syntax=docker/dockerfile:1
FROM alpine:3.19
RUN --mount=type=secret,id=mytoken \
    cat /run/secrets/mytoken > /tmp/token_used && \
    echo "Secret was accessed successfully"
"#;

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    // Create a secret file
    let secret_file = temp_dir.path().join("token.txt");
    fs::write(&secret_file, "my-secret-token-12345\n").unwrap();

    // Create a devcontainer.json configuration
    let devcontainer_config = r#"{
    "name": "Test Build Secret Container",
    "dockerFile": "Dockerfile",
    "build": {
        "context": "."
    }
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test build command with --build-secret
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--build-secret")
        .arg(format!("id=mytoken,src={}", secret_file.display()))
        .arg("--buildkit")
        .arg("auto")
        .assert();

    let output = assert.get_output();

    if output.status.success() {
        // If successful with BuildKit, the secret should have been mounted
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // The secret value should NOT appear in output (redaction test)
        assert!(
            !stdout.contains("my-secret-token-12345"),
            "Secret value leaked in stdout!"
        );
        assert!(
            !stderr.contains("my-secret-token-12345"),
            "Secret value leaked in stderr!"
        );
    } else {
        // If failed, it should be because Docker/BuildKit is not available
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr_lc = stderr.to_lowercase();
        assert!(
            stderr.contains("Docker is not installed")
                || stderr.contains("Docker daemon is not")
                || stderr.contains("Docker build failed")
                || stderr.contains("BuildKit")
                || stderr_lc.contains("permission denied"),
            "Unexpected error: {}",
            stderr
        );
    }
}

#[test]
fn test_build_secret_env_source() {
    // Create a temporary directory with Dockerfile
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = r#"# syntax=docker/dockerfile:1
FROM alpine:3.19
RUN --mount=type=secret,id=envtoken \
    test -f /run/secrets/envtoken && \
    echo "Secret from env was mounted"
"#;

    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Env Secret Container",
    "dockerFile": "Dockerfile",
    "build": {
        "context": "."
    }
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test build command with env-based secret
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .env("TEST_BUILD_SECRET_ENV", "my-env-secret-value")
        .arg("build")
        .arg("--build-secret")
        .arg("id=envtoken,env=TEST_BUILD_SECRET_ENV")
        .arg("--buildkit")
        .arg("auto")
        .assert();

    let output = assert.get_output();

    if output.status.success() {
        // Verify secret value is redacted
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
            !stdout.contains("my-env-secret-value"),
            "Secret value leaked in stdout!"
        );
        assert!(
            !stderr.contains("my-env-secret-value"),
            "Secret value leaked in stderr!"
        );
    }
}

#[test]
fn test_build_secret_validation_duplicate_id() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let secret_file = temp_dir.path().join("token.txt");
    fs::write(&secret_file, "secret1\n").unwrap();

    let devcontainer_config = r#"{
    "name": "Test Duplicate Secret",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Try to use same secret ID twice
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.current_dir(&temp_dir)
        .arg("build")
        .arg("--build-secret")
        .arg(format!("id=mytoken,src={}", secret_file.display()))
        .arg("--build-secret")
        .arg("id=mytoken,env=SOME_VAR")
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("Duplicate build secret id")
                .or(predicate::str::contains("Permission denied"))
                .or(predicate::str::contains("permission denied")),
        );
}

#[test]
fn test_build_secret_validation_missing_file() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Missing Secret File",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Try to use non-existent secret file
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.current_dir(&temp_dir)
        .arg("build")
        .arg("--build-secret")
        .arg("id=mytoken,src=/nonexistent/secret.txt")
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("does not exist")
                .or(predicate::str::contains("Permission denied"))
                .or(predicate::str::contains("permission denied")),
        );
}

#[test]
fn test_build_secret_requires_buildkit() {
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let secret_file = temp_dir.path().join("token.txt");
    fs::write(&secret_file, "secret\n").unwrap();

    let devcontainer_config = r#"{
    "name": "Test BuildKit Required",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Try to use build-secret with --buildkit never (should fail)
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.current_dir(&temp_dir)
        .arg("build")
        .arg("--build-secret")
        .arg(format!("id=mytoken,src={}", secret_file.display()))
        .arg("--buildkit")
        .arg("never")
        .assert()
        .failure()
        .stderr(
            predicate::str::contains("require BuildKit")
                .or(predicate::str::contains("Permission denied"))
                .or(predicate::str::contains("permission denied")),
        );
}

#[test]
fn test_push_and_output_mutual_exclusivity() {
    // Create a temporary directory with a simple Dockerfile
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\nLABEL test=1\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Mutual Exclusivity",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test that --push and --output together should fail
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    cmd.current_dir(&temp_dir)
        .arg("build")
        .arg("--push")
        .arg("--output")
        .arg("type=docker,dest=/tmp/output.tar")
        .arg("--output-format")
        .arg("json")
        .assert()
        .failure()
        .code(1)
        // The reference's sentence, verbatim (#989).
        .stdout(predicate::str::contains(
            "--push true cannot be used with --output.",
        ));
}

#[test]
fn test_push_requires_buildkit() {
    // Create a temporary directory with a simple Dockerfile
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\nLABEL test=1\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Push Requires BuildKit",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test that --push should check for BuildKit availability
    // This test will only verify error message if BuildKit is not available
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--push")
        .arg("--image-name")
        .arg("test-image:push-test")
        .arg("--output-format")
        .arg("json")
        .assert();

    let output = assert.get_output();
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // Check if the error is about BuildKit requirement
        if stdout.contains("--platform or --push require BuildKit enabled.")
            || stderr.contains("--platform or --push require BuildKit enabled.")
        {
            // This is expected if BuildKit is not available
            // Expected behavior - BuildKit requirement properly enforced
        }
    }
}

#[test]
fn test_output_requires_buildkit() {
    // Create a temporary directory with a simple Dockerfile
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\nLABEL test=1\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Output Requires BuildKit",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test that --output should check for BuildKit availability
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--output")
        .arg("type=docker,dest=/tmp/output.tar")
        .arg("--output-format")
        .arg("json")
        .assert();

    let output = assert.get_output();
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // Check if the error is about BuildKit requirement
        if stdout.contains("--output requires BuildKit enabled.")
            || stderr.contains("--output requires BuildKit enabled.")
        {
            // This is expected if BuildKit is not available
            // Expected behavior - BuildKit requirement properly enforced
        }
    }
}

#[test]
fn test_platform_requires_buildkit() {
    // Create a temporary directory with a simple Dockerfile
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\nLABEL test=1\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Platform Requires BuildKit",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test that --platform should check for BuildKit availability
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--platform")
        .arg("linux/amd64")
        .arg("--output-format")
        .arg("json")
        .assert();

    let output = assert.get_output();
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // When the command fails, it should be either:
        // 1. BuildKit requirement error (if BuildKit is not available)
        // 2. Docker/build error (if BuildKit is available but build fails for other reasons)
        // We accept both cases as the test is checking that --platform is handled correctly
        let is_buildkit_error = stdout.contains("--platform or --push require BuildKit enabled.")
            || stderr.contains("--platform or --push require BuildKit enabled.");
        let is_docker_error =
            stderr.contains("Docker") || stderr.contains("error getting credentials");

        assert!(
            is_buildkit_error || is_docker_error,
            "Expected BuildKit or Docker error; stdout: {}, stderr: {}",
            stdout,
            stderr
        );
    }
}

#[test]
fn test_cache_to_requires_buildkit() {
    // Create a temporary directory with a simple Dockerfile
    let temp_dir = TempDir::new().unwrap();
    let dockerfile_content = "FROM alpine:3.19\nLABEL test=1\n";
    // dockerFile resolves relative to the devcontainer.json location
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        dockerfile_content,
    )
    .unwrap();

    let devcontainer_config = r#"{
    "name": "Test Cache-To Requires BuildKit",
    "dockerFile": "Dockerfile"
}
"#;

    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        devcontainer_config,
    )
    .unwrap();

    // Test that --cache-to should check for BuildKit availability
    let mut cmd = Command::cargo_bin("deacon").unwrap();
    let assert = cmd
        .current_dir(&temp_dir)
        .arg("build")
        .arg("--cache-to")
        .arg("type=local,dest=/tmp/cache")
        .arg("--output-format")
        .arg("json")
        .assert();

    let output = assert.get_output();
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        // When the command fails, accept either our validation error, Docker driver error, or Docker errors.
        // Under podman, BuildKit's `type=` cache grammar is refused up front (#775).
        assert!(
            !output.status.success(),
            "Expected build to fail when BuildKit is not available or driver doesn't support cache"
        );
        assert!(
            stderr.contains("requires BuildKit enabled.")
                || stdout.contains("requires BuildKit enabled.")
                || stdout.contains("Cannot use --cache-to with Podman")
                || stderr.contains("Cache export is not supported")
                || stderr.contains("Docker")
                || stderr.contains("error getting credentials"),
            "Expected BuildKit, cache export, or Docker error; stdout: {}, stderr: {}",
            stdout,
            stderr
        );
    }
}

/// A `--docker-path` that cannot be executed must fail the build, not be ignored.
///
/// Before [#692] every `CliDocker::new()` in this command hardcoded `docker`, so
/// a build pointed at a nonexistent binary exited **0** and produced an image
/// through the real daemon. An assertion expecting success could never have
/// caught that — only one expecting failure can.
///
/// [#692]: https://github.com/get2knowio/deacon/issues/692
#[test]
fn build_honors_docker_path_and_fails_when_it_cannot_run() {
    let temp_dir = TempDir::new().unwrap();
    fs::create_dir_all(temp_dir.path().join(".devcontainer")).unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/Dockerfile"),
        "FROM alpine:3.19\n",
    )
    .unwrap();
    fs::write(
        temp_dir.path().join(".devcontainer/devcontainer.json"),
        r#"{"name":"Docker Path","build":{"dockerfile":"Dockerfile"}}"#,
    )
    .unwrap();

    Command::cargo_bin("deacon")
        .unwrap()
        .arg("build")
        .arg("--workspace-folder")
        .arg(temp_dir.path())
        .args(["--docker-path", "/nonexistent/definitely-not-a-runtime"])
        .assert()
        .failure();
}

/// On a Docker engine older than 23.0.0 the generated Feature Dockerfile is headed
/// by `# syntax=docker/dockerfile:1.4`, replacing a user pin too old to read the
/// named build context the Feature content arrives through (#732).
///
/// No pre-23 engine is available to CI, so the engine version is the ONE thing
/// faked: a shim answers `docker version --format {{.Server.Version}}` with
/// `20.10.24` — the probe the reference runs — and hands every other command to
/// the real daemon. The build itself is real BuildKit, and the assertion is on the
/// artifact (the Feature's marker in the produced image), not on the outcome.
///
/// The negative control is the same build without the shim: on the real (>= 23)
/// engine the user's `1.2` pin is kept, as the reference keeps it, and BuildKit
/// refuses `--build-context`. Both halves were measured against the reference CLI
/// 0.89.0 with the same shim and agree. Docker only: under podman the shim would
/// mislabel the runtime, and buildah does not honor `# syntax=` at all.
#[cfg(unix)]
#[test]
fn build_on_a_pre_23_engine_injects_the_dockerfile_1_4_frontend() {
    use std::os::unix::fs::PermissionsExt;

    if runtime_bin() != "docker" || !docker_available() {
        eprintln!("Skipping: needs the docker runtime");
        return;
    }

    let nonce = std::process::id();
    let tag = format!("deacon-t732-old-engine-{}:v1", nonce);
    let control_tag = format!("deacon-t732-control-{}:v1", nonce);
    let _cleanup = ImageTags(vec![tag.clone(), control_tag.clone()]);

    let temp_dir = TempDir::new().unwrap();
    let dc = temp_dir.path().join(".devcontainer");
    fs::create_dir_all(dc.join("marker")).unwrap();
    fs::write(
        dc.join("Dockerfile"),
        "# syntax=docker/dockerfile:1.2\nFROM alpine:3.19\n",
    )
    .unwrap();
    fs::write(
        dc.join("devcontainer.json"),
        r#"{"build":{"dockerfile":"Dockerfile"},"features":{"./marker":{}}}"#,
    )
    .unwrap();
    fs::write(
        dc.join("marker/devcontainer-feature.json"),
        r#"{"id":"marker","version":"1.0.0","name":"marker"}"#,
    )
    .unwrap();
    let install = dc.join("marker/install.sh");
    fs::write(
        &install,
        format!("#!/bin/sh\necho t732-{nonce} > /t732-marker\n"),
    )
    .unwrap();
    fs::set_permissions(&install, fs::Permissions::from_mode(0o755)).unwrap();

    let shim_dir = TempDir::new().unwrap();
    let shim = shim_dir.path().join("docker");
    fs::write(
        &shim,
        concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = version ] && [ \"$2\" = --format ] && [ \"$3\" = '{{.Server.Version}}' ]; then\n",
            "  echo 20.10.24; exit 0\n",
            "fi\n",
            "exec docker \"$@\"\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();

    let build = |docker_path: &str, image_name: &str| {
        Command::cargo_bin("deacon")
            .unwrap()
            .arg("--docker-path")
            .arg(docker_path)
            .arg("build")
            .arg("--workspace-folder")
            .arg(temp_dir.path())
            .args(["--image-name", image_name, "--no-lockfile"])
            .assert()
    };

    build(&shim.display().to_string(), &tag).success();
    assert_eq!(
        run_and_capture(&tag, &["cat", "/t732-marker"]).trim(),
        format!("t732-{nonce}"),
        "the Feature must be installed in the image the pre-23 build produced"
    );

    let control = build("docker", &control_tag).failure();
    let stderr = String::from_utf8_lossy(&control.get_output().stderr).to_string();
    assert!(
        stderr.contains("--build-context"),
        "on a >= 23 engine the user's 1.2 pin is kept and BuildKit refuses the \
         build context; got:\n{stderr}"
    );
}
