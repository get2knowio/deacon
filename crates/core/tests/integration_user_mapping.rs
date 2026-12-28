//! Integration tests for user mapping functionality
//!
//! These tests verify that the user mapping configuration parses, and that the
//! embedded copy of the reference's `updateUID.Dockerfile` decides the remap the
//! way the reference's own script does (run under the host's `sh`, against a temp
//! `/etc/passwd` and `/etc/group`).

use deacon_core::config::{ConfigLoader, DevContainerConfig};
use tempfile::TempDir;

#[tokio::test]
async fn test_user_mapping_config_parsing() -> anyhow::Result<()> {
    let config_content = r#"{
        "name": "User Mapping Test",
        "image": "alpine:3.19",
        "containerUser": "1000",
        "remoteUser": "vscode",
        "updateRemoteUserUID": true,
        "workspaceFolder": "/workspace"
    }"#;

    // A test-owned TempDir, not NamedTempFile::new(): `.tmpXXXXXX` names in the
    // shared %TEMP% root can collide with a sibling test's delete-pending file on
    // Windows, which surfaces as PermissionDenied (os error 5) that the tempfile
    // crate does not retry (#540).
    let temp_dir = TempDir::new()?;
    let config_path = temp_dir.path().join("devcontainer.json");
    std::fs::write(&config_path, config_content)?;

    let config =
        ConfigLoader::load_from_path(&config_path, deacon_core::strict::Strictness::Strict).await?;

    assert_eq!(config.name, Some("User Mapping Test".to_string()));
    assert_eq!(config.image, Some("alpine:3.19".to_string()));
    assert_eq!(config.container_user, Some("1000".to_string()));
    assert_eq!(config.remote_user, Some("vscode".to_string()));
    assert_eq!(config.update_remote_user_uid, Some(true));
    assert_eq!(config.workspace_folder, Some("/workspace".to_string()));

    Ok(())
}

#[test]
fn test_devcontainer_config_user_fields_default() {
    let config = DevContainerConfig::default();

    assert_eq!(config.container_user, None);
    assert_eq!(config.remote_user, None);
    assert_eq!(config.update_remote_user_uid, None);
}

#[tokio::test]
async fn test_config_with_minimal_user_mapping() -> anyhow::Result<()> {
    let config_content = r#"{
        "name": "Minimal User Test",
        "image": "ubuntu:20.04",
        "remoteUser": "vscode"
    }"#;

    let temp_dir = TempDir::new()?;
    let config_path = temp_dir.path().join("devcontainer.json");
    std::fs::write(&config_path, config_content)?;

    let config =
        ConfigLoader::load_from_path(&config_path, deacon_core::strict::Strictness::Strict).await?;

    assert_eq!(config.name, Some("Minimal User Test".to_string()));
    assert_eq!(config.remote_user, Some("vscode".to_string()));
    assert_eq!(config.container_user, None);
    assert_eq!(config.update_remote_user_uid, None); // Should default to None

    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn test_get_host_user_info() {
    // This should work on Unix systems
    let result = deacon_core::user_mapping::get_host_user_info().await;

    match result {
        Ok((uid, gid)) => {
            // UID and GID should be reasonable values
            assert!(uid < 65536);
            assert!(gid < 65536);
            println!("Host user: UID={}, GID={}", uid, gid);
        }
        Err(e) => {
            // This might fail in some test environments, which is okay
            println!("Could not get host user info: {}", e);
        }
    }
}

#[cfg(not(unix))]
#[tokio::test]
async fn test_get_host_user_info_not_supported() {
    // On non-Unix systems, this should return a NotImplemented error
    let result = deacon_core::user_mapping::get_host_user_info().await;
    assert!(result.is_err());

    let error = result.unwrap_err();
    match error {
        deacon_core::errors::DeaconError::NotImplemented { .. } => {
            // Expected behavior
        }
        _ => panic!("Expected NotImplemented error on non-Unix systems"),
    }
}

/// The `RUN` script of the embedded `updateUID.Dockerfile`, with its `/etc/passwd` and
/// `/etc/group` pointed at `passwd`/`group` and its `chown -R` replaced by an `echo`, so
/// it can run on the host. The echoed messages are left exactly as the script has them.
#[cfg(target_os = "linux")]
fn host_runnable_script(passwd: &std::path::Path, group: &std::path::Path) -> String {
    let dockerfile = deacon_core::user_mapping::UPDATE_UID_DOCKERFILE;
    let start = dockerfile.find("RUN ").expect("the Dockerfile has a RUN") + "RUN ".len();
    let end = dockerfile[start..]
        .find("\nARG IMAGE_USER")
        .expect("IMAGE_USER follows the RUN")
        + start;
    let body: String = dockerfile[start..end]
        .lines()
        .map(|l| l.trim().trim_end_matches('\\').to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let p = passwd.display().to_string();
    let g = group.display().to_string();
    body.replace(" /etc/passwd)", &format!(" {p})"))
        .replace(" /etc/passwd;", &format!(" {p};"))
        .replace(" /etc/group)", &format!(" {g})"))
        .replace(" /etc/group;", &format!(" {g};"))
        .replace("chown -R ", "echo CHOWN ")
}

/// Run the script for `user` → `uid:gid` over the given files; (stdout, passwd, group).
#[cfg(target_os = "linux")]
fn run_script(
    passwd: &str,
    group: &str,
    user: &str,
    uid: u32,
    gid: u32,
) -> (String, String, String) {
    let dir = TempDir::new().unwrap();
    let passwd_path = dir.path().join("passwd");
    let group_path = dir.path().join("group");
    std::fs::write(&passwd_path, passwd).unwrap();
    std::fs::write(&group_path, group).unwrap();
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(host_runnable_script(&passwd_path, &group_path))
        .env("REMOTE_USER", user)
        .env("NEW_UID", uid.to_string())
        .env("NEW_GID", gid.to_string())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        std::fs::read_to_string(&passwd_path).unwrap(),
        std::fs::read_to_string(&group_path).unwrap(),
    )
}

#[cfg(target_os = "linux")]
const PASSWD: &str = "root:x:0:0:root:/root:/bin/sh\n\
                      decoy:x:1500:1500::/home/decoy:/bin/sh\n\
                      target:x:2345:2345::/home/target:/bin/sh\n";
#[cfg(target_os = "linux")]
const GROUP: &str = "root:x:0:\ndecoy:x:1500:\nother:x:1600:\ntarget:x:2345:\n";

/// #1040: a user the image does not have is reported, not created.
#[cfg(target_os = "linux")]
#[test]
fn the_script_reports_a_missing_user_and_changes_nothing() {
    let (out, passwd, group) = run_script(PASSWD, GROUP, "ghost", 1000, 1000);
    assert_eq!(out.trim(), "Remote user not found in /etc/passwd (ghost).");
    assert_eq!((passwd.as_str(), group.as_str()), (PASSWD, GROUP));
}

#[cfg(target_os = "linux")]
#[test]
fn the_script_leaves_a_user_that_already_has_the_ids() {
    let (out, passwd, _) = run_script(PASSWD, GROUP, "target", 2345, 2345);
    assert_eq!(out.trim(), "UIDs and GIDs are the same (2345:2345).");
    assert_eq!(passwd, PASSWD);
}

/// #618: a uid another user owns is not taken.
#[cfg(target_os = "linux")]
#[test]
fn the_script_refuses_a_uid_another_user_owns() {
    let (out, passwd, _) = run_script(PASSWD, GROUP, "target", 1500, 1000);
    assert_eq!(out.trim(), "User with UID exists (decoy=1500).");
    assert_eq!(passwd, PASSWD);
}

/// A gid another group owns keeps the old gid and moves the uid only.
#[cfg(target_os = "linux")]
#[test]
fn the_script_keeps_the_old_gid_when_the_new_one_is_taken() {
    let (out, passwd, group) = run_script(PASSWD, GROUP, "target", 1000, 1600);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            "Group with GID exists (other=1600).",
            "Updating UID:GID from 2345:2345 to 1000:2345.",
            "CHOWN 1000:2345 /home/target",
        ]
    );
    assert!(passwd.contains("\ntarget:x:1000:2345::/home/target:/bin/sh\n"));
    assert_eq!(group, GROUP);
}

#[cfg(target_os = "linux")]
#[test]
fn the_script_remaps_passwd_group_and_the_home_folder() {
    let (out, passwd, group) = run_script(PASSWD, GROUP, "target", 1000, 1001);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [
            "Updating UID:GID from 2345:2345 to 1000:1001.",
            "CHOWN 1000:1001 /home/target",
        ]
    );
    assert!(passwd.contains("\ntarget:x:1000:1001::/home/target:/bin/sh\n"));
    assert!(group.contains("\ntarget:x:1001:\n"));
    assert!(passwd.contains("decoy:x:1500:1500:"));
}
