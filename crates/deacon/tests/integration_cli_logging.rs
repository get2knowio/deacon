//! CLI-level logging and redaction tests: these spawn the `deacon` binary.
//!
//! They lived in `crates/core/tests/`, where `assert_cmd` could only find the
//! binary by walking up from the test executable to `target/debug/`. Cargo
//! 1.100's build-dir layout moved test executables to
//! `target/debug/build/<pkg>/<hash>/out/`, so that walk no longer lands on
//! `target/debug/` and every one of them panicked with
//! "`CARGO_BIN_EXE_deacon` is unset". Cargo only sets `CARGO_BIN_EXE_<bin>`
//! for integration tests of the package that owns the binary, so they live here.

use assert_cmd::Command;

/// Test the JSON logging output using our CLI binary
#[test]
fn test_json_logging_output_schema() {
    use serde_json::Value;

    let mut cmd = Command::cargo_bin("deacon").expect("deacon binary");
    let output = cmd
        .args(["--log-format", "json", "--log-level", "debug", "--help"])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);

    // Parse each line of stderr as JSON
    for line in stderr.lines() {
        if line.trim().is_empty() {
            continue;
        }

        // Each line should be valid JSON
        let json: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("Failed to parse JSON line: {}\nError: {}", line, e));

        // Verify required fields according to our schema
        assert!(
            json["timestamp"].is_string(),
            "timestamp field should be a string"
        );
        assert!(json["level"].is_string(), "level field should be a string");
        assert!(
            json["target"].is_string(),
            "target field should be a string"
        );
        assert!(json["fields"].is_object(), "fields should be an object");
        assert!(
            json["fields"]["message"].is_string(),
            "message should be present in fields"
        );

        // Verify timestamp format (ISO 8601)
        let timestamp = json["timestamp"].as_str().unwrap();
        assert!(
            timestamp.contains('T'),
            "timestamp should be in ISO 8601 format"
        );
        assert!(timestamp.contains('Z'), "timestamp should include timezone");

        // Verify level is valid
        let level = json["level"].as_str().unwrap();
        assert!(
            matches!(level, "TRACE" | "DEBUG" | "INFO" | "WARN" | "ERROR"),
            "level should be a valid log level, got: {}",
            level
        );

        // If span information is present, validate it
        if let Some(span) = json.get("span") {
            assert!(span["name"].is_string(), "span name should be a string");
        }

        if let Some(spans) = json.get("spans") {
            assert!(spans.is_array(), "spans should be an array");
        }
    }
}

/// Test text logging format produces readable output
#[test]
fn test_text_logging_output_format() {
    let mut cmd = Command::cargo_bin("deacon").expect("deacon binary");
    let output = cmd
        .args(["--log-format", "text", "--log-level", "info", "--help"])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);

    // Either stderr should have log output, or the command should succeed
    let has_output = !stderr.is_empty() || !stdout.is_empty();
    assert!(has_output, "Should have some output (stdout or stderr)");

    // If there are log lines in stderr, verify timestamp format
    let lines: Vec<&str> = stderr
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    if !lines.is_empty() {
        if let Some(first_line) = lines.first() {
            // Should start with a timestamp if it's a log line
            if first_line.starts_with("20") {
                assert!(
                    first_line.contains("T"),
                    "Should contain ISO 8601 T separator"
                );
                assert!(
                    first_line.contains("Z"),
                    "Should contain timezone indicator"
                );
            }
        }
    }
}

#[test]
fn test_no_redact_cli_flag() {
    let mut cmd = Command::cargo_bin("deacon").expect("deacon binary");
    cmd.arg("--no-redact").arg("--help");

    // The command should succeed and show help
    cmd.assert().success();
}

#[test]
fn test_integration_cli_debug_logging() {
    // This test runs the CLI binary with RUST_LOG=debug to ensure
    // debug logging works end-to-end as required by the issue
    let mut cmd = Command::cargo_bin("deacon").expect("Failed to find deacon binary");

    // Set debug logging environment variable
    cmd.env("RUST_LOG", "debug");

    // Run the command - it should work and produce debug output
    let _output = cmd.assert().success();

    // The command should succeed (even though it's just a placeholder)
    // Debug logs would be visible in real usage but not easily captured here
}

/// Test environment variable support for log level
#[test]
fn test_environment_variable_support() {
    let mut cmd = Command::cargo_bin("deacon").expect("deacon binary");
    let output = cmd
        .env("RUST_LOG", "debug")
        .args(["--log-format", "json"])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);

    // Should have log output - the CLI always produces some logging
    assert!(
        !stderr.is_empty() || !output.stdout.is_empty(),
        "Should have some output with RUST_LOG set"
    );

    // If there's stderr output, verify JSON structure is maintained
    for line in stderr.lines() {
        if line.trim().is_empty() {
            continue;
        }

        let _: serde_json::Value = serde_json::from_str(line).unwrap_or_else(|e| {
            panic!(
                "Failed to parse JSON line with RUST_LOG: {}\nError: {}",
                line, e
            )
        });
    }
}
