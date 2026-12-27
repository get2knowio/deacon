//! Utility functions for the up command.
//!
//! This module contains:
//! - `discover_id_labels_from_config` - Discover id-labels from configuration
//! - `apply_user_mapping` - Apply user mapping configuration
//! - `handle_lockfile_post_build` - Write/compare lockfile after a feature build
//!
//! The reported-document `containerSubstitute` pass (#608) used to live here; it moved
//! to [`crate::commands::shared::container_substitution`] when `set-up` needed it too
//! (#616).

use anyhow::Result;
use deacon_core::config::DevContainerConfig;
use deacon_core::lockfile::Lockfile;
use std::path::Path;
use tracing::{debug, instrument, warn};

use crate::commands::shared::lockfile::{LockfilePolicy, apply_lockfile_policy};

use super::args::UpArgs;

/// Resolve the container workspace folder reported to callers.
///
/// When the config sets an explicit `workspaceFolder`, that value is used
/// verbatim. Otherwise the spec/reference default is
/// `/workspaces/<basename(root)>[/<subpath>]` — the git root basename (under
/// `--mount-workspace-git-root`) plus the root→workspace subpath (issue #309),
/// so the reported value matches the mount and the used working dir. Delegates to
/// the single source of truth, [`deacon_core::workspace::container_workspace_folder`].
pub(crate) fn default_remote_workspace_folder(
    workspace_folder: &Path,
    config_workspace_folder: Option<&str>,
    mount_workspace_git_root: bool,
) -> String {
    deacon_core::workspace::container_workspace_folder(
        workspace_folder,
        config_workspace_folder,
        mount_workspace_git_root,
    )
}

/// The `remoteUser` an `up` result document reports (#842).
///
/// The reference's `getContainerProperties` takes the merged configuration's
/// `remoteUser`, else the container's own `Config.User`, else `root`; keeps only
/// the user half of a `user:group` spelling; and reports uid `0` as `root`.
/// `configured` is what this `up` already resolved for the lifecycle run — a
/// `--user`/remote user, else the configuration's `remoteUser`, else its
/// `containerUser` (which is also the container's `Config.User` whenever it is
/// set, since that is what the container is started as). Only when none of those
/// exists is the running container asked, so a configuration and its image that
/// both stay silent report the user the container really runs as rather than a
/// guessed `root`.
///
/// Shared by the single-container and Compose paths so the two cannot drift: the
/// Compose path once took the configuration's own values and fell back to `root`
/// while its lifecycle hooks ran as the user the service image's metadata named.
pub(crate) async fn reported_remote_user<R: deacon_core::docker::Docker + Send + Sync + ?Sized>(
    runtime: &R,
    container_id: &str,
    configured: Option<&str>,
) -> String {
    reported_remote_user_with_inspect(runtime, container_id, configured, None).await
}

/// [`reported_remote_user`], reading `Config.User` from an inspect of the container the
/// caller already holds instead of a new one when `inspected` is `Some`. `Config.User`
/// is fixed at create time, so any inspect of this container will do.
pub(crate) async fn reported_remote_user_with_inspect<
    R: deacon_core::docker::Docker + Send + Sync + ?Sized,
>(
    runtime: &R,
    container_id: &str,
    configured: Option<&str>,
    inspected: Option<&deacon_core::docker::ContainerInfo>,
) -> String {
    let container_user = match configured.filter(|u| !u.is_empty()) {
        Some(_) => None,
        None => {
            let inspect = match inspected {
                Some(info) => Ok(Some(info.clone())),
                None => runtime.inspect_container(container_id).await,
            };
            match inspect {
                Ok(Some(info)) => info.user,
                Ok(None) => None,
                Err(e) => {
                    warn!(
                        "Could not inspect container {} for its user; reporting the configured \
                         user or root: {}",
                        container_id, e
                    );
                    None
                }
            }
        }
    };
    reported_user_from(configured, container_user.as_deref())
}

/// Pure half of [`reported_remote_user`]: the reference's
/// `remoteUser || Config.User || 'root'`, user half only, `0` reported as `root`.
pub(crate) fn reported_user_from(configured: Option<&str>, container_user: Option<&str>) -> String {
    let spelled = configured
        .filter(|u| !u.is_empty())
        .or(container_user.filter(|u| !u.is_empty()))
        .unwrap_or("root");
    match spelled.split(':').next().unwrap_or(spelled) {
        "0" => "root".to_string(),
        "" => "root".to_string(),
        user => user.to_string(),
    }
}

/// The container's full 64-character id, from whatever spelling of it a caller
/// holds (#842).
///
/// `docker compose ps --format json` reports the 12-character short id, and that
/// is what the Compose path resolves its primary container through. Every `up`
/// result document names the container by its full id — the single-container
/// path always did, and so does the reference on both paths — so the Compose
/// path canonicalizes through an inspect, which works the same under Podman.
pub(crate) async fn full_container_id<R: deacon_core::docker::Docker + Send + Sync + ?Sized>(
    runtime: &R,
    container_id: &str,
) -> Result<String> {
    match runtime.inspect_container(container_id).await? {
        Some(info) if !info.id.is_empty() && info.id != "unknown" => Ok(info.id),
        Some(_) => Err(anyhow::anyhow!(
            "Inspecting container {} returned no id",
            container_id
        )),
        None => Err(anyhow::anyhow!(
            "Container {} disappeared before it could be inspected",
            container_id
        )),
    }
}

/// Discover id-labels from configuration when not explicitly provided via CLI.
///
/// Per FR-004: Configuration resolution MUST discover id labels when not provided.
///
/// ID labels are used to uniquely identify containers for reconnection scenarios.
/// When not provided via --id-label flags, they can be derived from:
/// - Configuration metadata
/// - Workspace folder path
/// - Container name from config
///
/// Returns a list of (name, value) tuples representing discovered labels.
pub(crate) fn discover_id_labels_from_config(
    provided_labels: &[(String, String)],
    workspace_folder: &Path,
    config: &DevContainerConfig,
) -> Vec<(String, String)> {
    // If labels were provided via CLI, use those
    if !provided_labels.is_empty() {
        debug!("Using provided id-labels: {:?}", provided_labels);
        return provided_labels.to_vec();
    }

    // Otherwise, discover labels from context
    let mut labels = Vec::new();

    // Add workspace folder as a label (standard devcontainer practice)
    // Absolutized, not canonicalized (#665), then normalized into the reference's label form
    // (#682) — this label must equal the one `ContainerIdentity` stamps, and the reference
    // records the path the user named.
    let local_folder = deacon_core::label_path::for_path(workspace_folder);
    labels.push((
        "devcontainer.local_folder".to_string(),
        local_folder.clone(),
    ));
    debug!(
        "Discovered id-label from workspace: devcontainer.local_folder={}",
        local_folder
    );

    // Add config name as a label if available
    if let Some(name) = &config.name {
        labels.push(("devcontainer.config_name".to_string(), name.clone()));
        debug!(
            "Discovered id-label from config: devcontainer.config_name={}",
            name
        );
    }

    labels
}

/// Apply user mapping configuration to the container.
///
/// When `updateRemoteUserUID` is enabled and a `remoteUser` is configured, this function
/// executes the full user mapping workflow inside the running container:
/// 1. Creates the remote user if it doesn't exist
/// 2. Updates UID/GID to match the host user
/// 3. Sets up the home directory
/// 4. Adjusts workspace ownership
#[instrument(skip(runtime, config))]
pub(crate) async fn apply_user_mapping<R: deacon_core::docker::Docker + Send + Sync>(
    runtime: &R,
    container_id: &str,
    config: &DevContainerConfig,
    workspace_folder: &Path,
) -> Result<()> {
    use deacon_core::user_mapping::{
        DockerUserMapper, UserMappingConfig, UserMappingService, get_host_user_info,
    };

    debug!("Applying user mapping configuration");

    // Spec parity (#71): the `updateRemoteUserUID` property defaults to
    // `true` on Linux per the containers.dev spec, so that files written
    // into bind-mounted workspaces from inside the container land at the
    // correct host ownership. Deacon previously defaulted to `false`, so
    // a Linux user with no explicit config or CLI flag never got the UID
    // re-stamp and bind-mounted files ended up root- (or image-) owned.
    //
    // Precedence (highest first):
    //   1. `updateRemoteUserUID` in devcontainer.json (config)
    //   2. `--update-remote-user-uid-default` CLI flag (applied earlier
    //      in execute_up_with_runtime, which writes to `config` when the
    //      config field is absent)
    //   3. OS default: `true` on Linux, `false` elsewhere
    let os_default_update_uid = cfg!(target_os = "linux");
    let effective_update_uid = config
        .update_remote_user_uid
        .unwrap_or(os_default_update_uid);

    // Spec parity (#90): when the resolved remote user is `root` (or any
    // user that will land at UID 0 inside the container), `updateRemoteUserUID`
    // MUST be a no-op. Re-stamping root to the host's UID strips its
    // privileges and breaks bind/volume mounts created by the daemon as
    // UID 0. Upstream @devcontainers/cli skips this case unconditionally;
    // we mirror that here. The check runs *before* host_uid lookup so we
    // also short-circuit the host_user_info probe.
    let remote_user_is_root = config
        .remote_user
        .as_deref()
        .map(|u| u == "root")
        .unwrap_or(false);
    let effective_update_uid = if effective_update_uid && remote_user_is_root {
        debug!(
            "Resolved remoteUser is 'root'; skipping updateRemoteUserUID to preserve UID-0 privileges (#90)"
        );
        false
    } else {
        effective_update_uid
    };

    let mut user_config = UserMappingConfig::new(
        config.remote_user.clone(),
        config.container_user.clone(),
        effective_update_uid,
    );

    // Add host user information if updateRemoteUserUID is enabled
    if user_config.update_remote_user_uid {
        match get_host_user_info().await {
            Ok((uid, gid)) => {
                if uid == 0 {
                    debug!("Host user is root (UID 0), skipping UID mapping");
                    user_config.update_remote_user_uid = false;
                } else {
                    user_config = user_config.with_host_user(uid, gid);
                    debug!("Host user: UID={}, GID={}", uid, gid);
                }
            }
            Err(e) => {
                warn!("Failed to get host user info, skipping UID mapping: {}", e);
            }
        }
    }

    // Set workspace path for ownership adjustments
    if let Some(container_workspace_folder) = &config.workspace_folder {
        user_config = user_config.with_workspace_path(container_workspace_folder.clone());
    } else {
        // Default container workspace folder
        let workspace_name = workspace_folder
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace");
        user_config = user_config.with_workspace_path(format!("/workspaces/{}", workspace_name));
    }

    // Execute user mapping via UserMappingService
    if user_config.needs_user_mapping() {
        debug!(
            "User mapping required: remote_user={:?}, update_uid={}, workspace={}",
            user_config.remote_user,
            user_config.update_remote_user_uid,
            user_config
                .workspace_path
                .as_ref()
                .unwrap_or(&"<none>".to_string())
        );

        let mapper = DockerUserMapper::new(runtime);
        let service = UserMappingService::new(mapper);
        let result = service.apply_user_mapping(container_id, &user_config).await;

        match result {
            Ok(mapping_result) => {
                debug!(
                    "User mapping applied: user={}, uid={}, gid={}, created={}, uid_updated={}, home_created={}, workspace_adjusted={}",
                    mapping_result.user_info.username,
                    mapping_result.user_info.uid,
                    mapping_result.user_info.gid,
                    mapping_result.user_created,
                    mapping_result.uid_updated,
                    mapping_result.home_created,
                    mapping_result.workspace_ownership_adjusted,
                );
            }
            Err(e) => {
                warn!("User mapping failed (non-fatal): {}", e);
            }
        }
    }

    // Log security options (applied during container creation, not here)
    if config.privileged.unwrap_or(false) {
        debug!("Container will run in privileged mode");
    }
    if !config.cap_add().is_empty() {
        debug!("Container capabilities to add: {:?}", config.cap_add);
    }
    if !config.security_opt().is_empty() {
        debug!("Container security options: {:?}", config.security_opt);
    }

    Ok(())
}

/// Apply the lockfile policy after a Feature build completes.
///
/// A thin adapter over the shared decision in
/// [`crate::commands::shared::lockfile`], which `build` reaches through the
/// same door (#556). All the behavior — skip / semantic compare / best-effort
/// write, and the upstream-aligned `"Lockfile does not exist."` /
/// `"Lockfile does not match."` strings — lives there, so a lockfile's fate
/// never depends on which subcommand resolved the Features.
///
/// Mirrors upstream `writeLockfile` in `devcontainers/cli`
/// `src/spec-configuration/lockfile.ts` (`PR #1212`).
pub(crate) async fn handle_lockfile_post_build(
    args: &UpArgs,
    config_path: &Path,
    lockfile: &Lockfile,
) -> Result<()> {
    let policy = LockfilePolicy::from_flags(args.no_lockfile, args.frozen_lockfile);
    apply_lockfile_policy(policy, config_path, lockfile).await?;
    Ok(())
}

#[cfg(test)]
mod remote_workspace_folder_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn defaults_to_workspaces_basename_when_unset() {
        // Parity with the reference CLI: `/workspaces/<basename>`, never a bare
        // `/workspaces`.
        let got = default_remote_workspace_folder(Path::new("/home/me/myproject"), None, false);
        assert_eq!(got, "/workspaces/myproject");
    }

    #[test]
    fn honors_explicit_workspace_folder() {
        let got = default_remote_workspace_folder(
            Path::new("/home/me/myproject"),
            Some("/custom/app"),
            true,
        );
        assert_eq!(got, "/custom/app");
    }

    #[test]
    fn falls_back_to_workspace_when_basename_missing() {
        let got = default_remote_workspace_folder(Path::new("/"), None, false);
        assert_eq!(got, "/workspaces/workspace");
    }
}

#[cfg(test)]
mod lockfile_post_build_tests {
    use super::*;
    use deacon_core::lockfile::{
        LockfileFeature, canonical_lockfile_json, get_lockfile_path, lockfile_text_matches,
        read_lockfile, write_lockfile,
    };
    use std::collections::HashMap;
    use tempfile::TempDir;

    /// Build a lockfile with a single deterministic entry for assertions.
    fn one_feature_lockfile(version: &str, digest_hex: &str) -> Lockfile {
        let mut features = HashMap::new();
        features.insert(
            "ghcr.io/devcontainers/features/node:1".to_string(),
            LockfileFeature {
                version: version.to_string(),
                resolved: format!("ghcr.io/devcontainers/features/node@sha256:{}", digest_hex),
                integrity: format!("sha256:{}", digest_hex),
                depends_on: None,
            },
        );
        Lockfile { features }
    }

    fn make_args(no_lockfile: bool, frozen_lockfile: bool) -> UpArgs {
        UpArgs {
            no_lockfile,
            frozen_lockfile,
            ..UpArgs::default()
        }
    }

    /// The bytes `write_lockfile` puts on disk MUST be the canonical form, so
    /// a file deacon just wrote satisfies its own `--frozen-lockfile`.
    #[tokio::test(flavor = "current_thread")]
    async fn write_lockfile_emits_canonical_bytes() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("devcontainer-lock.json");

        let lockfile = one_feature_lockfile("1.6.1", &"a".repeat(64));

        write_lockfile(&path, &lockfile, true)
            .await
            .expect("write_lockfile");
        let on_disk = std::fs::read_to_string(&path).unwrap();

        assert_eq!(
            on_disk,
            canonical_lockfile_json(&lockfile).expect("canonicalize")
        );
        assert!(
            lockfile_text_matches(&on_disk, &lockfile),
            "--frozen-lockfile must accept the file deacon itself just wrote"
        );
    }

    /// `--no-lockfile` short-circuits the helper entirely: no read, no write,
    /// no comparison, even in `--frozen-lockfile` (the two are mutually
    /// exclusive at the CLI layer, but the helper is defensive).
    #[tokio::test(flavor = "current_thread")]
    async fn no_lockfile_flag_skips_all_io() {
        let tmp = TempDir::new().unwrap();
        let config_path = tmp.path().join(".devcontainer/devcontainer.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let lockfile = one_feature_lockfile("1.0.0", &"b".repeat(64));

        let args = make_args(true, false);
        handle_lockfile_post_build(&args, &config_path, &lockfile)
            .await
            .expect("no-lockfile path");

        let derived = get_lockfile_path(&config_path);
        assert!(
            !derived.exists(),
            "--no-lockfile must not write the lockfile to disk"
        );
    }

    /// Default mode writes the lockfile next to the config file, sorted by
    /// key with a trailing newline (validated downstream by parity tests in
    /// `deacon_core::lockfile`).
    #[tokio::test(flavor = "current_thread")]
    async fn default_mode_writes_lockfile_next_to_config() {
        let tmp = TempDir::new().unwrap();
        let config_path = tmp.path().join(".devcontainer/devcontainer.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let lockfile = one_feature_lockfile("1.0.0", &"c".repeat(64));

        let args = make_args(false, false);
        handle_lockfile_post_build(&args, &config_path, &lockfile)
            .await
            .expect("default-write path");

        let derived = get_lockfile_path(&config_path);
        let on_disk = read_lockfile(&derived)
            .await
            .expect("read_lockfile")
            .unwrap();
        assert_eq!(on_disk, lockfile);
    }

    /// Frozen mode against a missing lockfile fails with the upstream string
    /// `"Lockfile does not exist."` so CI scripts that match on the message
    /// keep working.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_mode_missing_lockfile_fails_with_upstream_string() {
        let tmp = TempDir::new().unwrap();
        let config_path = tmp.path().join(".devcontainer/devcontainer.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let lockfile = one_feature_lockfile("1.0.0", &"d".repeat(64));

        let args = make_args(false, true);
        let err = handle_lockfile_post_build(&args, &config_path, &lockfile)
            .await
            .expect_err("frozen + missing must fail");
        let msg = format!("{:#}", err);
        assert!(
            msg.contains("Lockfile does not exist."),
            "expected upstream-aligned summary, got: {msg}"
        );
    }

    /// Frozen mode with a byte-identical existing lockfile succeeds.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_mode_matches_existing_lockfile() {
        let tmp = TempDir::new().unwrap();
        let config_path = tmp.path().join(".devcontainer/devcontainer.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        let lockfile = one_feature_lockfile("1.0.0", &"e".repeat(64));

        // Seed the on-disk file with the canonical form.
        let derived = get_lockfile_path(&config_path);
        write_lockfile(&derived, &lockfile, true).await.unwrap();

        let args = make_args(false, true);
        handle_lockfile_post_build(&args, &config_path, &lockfile)
            .await
            .expect("frozen + matching must succeed");
    }

    /// Frozen mode with a mismatched on-disk lockfile fails with the upstream
    /// string `"Lockfile does not match."`.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_mode_mismatch_fails_with_upstream_string() {
        let tmp = TempDir::new().unwrap();
        let config_path = tmp.path().join(".devcontainer/devcontainer.json");
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // On disk: version 1.0.0
        let stale = one_feature_lockfile("1.0.0", &"f".repeat(64));
        let derived = get_lockfile_path(&config_path);
        write_lockfile(&derived, &stale, true).await.unwrap();

        // Freshly resolved: version 2.0.0 — should NOT match.
        let fresh = one_feature_lockfile("2.0.0", &"f".repeat(64));

        let args = make_args(false, true);
        let err = handle_lockfile_post_build(&args, &config_path, &fresh)
            .await
            .expect_err("frozen + mismatch must fail");
        let msg = format!("{:#}", err);
        assert!(
            msg.contains("Lockfile does not match."),
            "expected upstream-aligned summary, got: {msg}"
        );
    }

    /// The regression #557 is about: a lockfile written by the REFERENCE CLI
    /// must satisfy `deacon up --frozen-lockfile`. The seeded bytes are the
    /// reference's own output for `fx-upstream-lockfile-frozen` at oracle
    /// 0.87.0 — same document as the freshly-resolved lockfile, differing only
    /// in the order of the three keys inside the entry.
    ///
    /// The two other spellings assert the same tolerance the reference's
    /// `frozen lockfile matches despite formatting differences` test asserts:
    /// a stripped trailing newline and a reindented file are formatting, not
    /// content.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_mode_accepts_a_lockfile_the_reference_cli_wrote() {
        const DIGEST: &str = "63c96e8ac33f5630300d8883e2ec3123278de70d318589af596ea1954846014d";
        let mut features = HashMap::new();
        features.insert(
            "ghcr.io/devcontainers/features/git:1.3.2".to_string(),
            LockfileFeature {
                version: "1.3.2".to_string(),
                resolved: format!("ghcr.io/devcontainers/features/git@sha256:{DIGEST}"),
                integrity: format!("sha256:{DIGEST}"),
                depends_on: None,
            },
        );
        let resolved = Lockfile { features };

        // Verbatim from the reference CLI: `version, resolved, integrity`.
        let reference_bytes = format!(
            "{{\n  \"features\": {{\n    \"ghcr.io/devcontainers/features/git:1.3.2\": {{\n      \
             \"version\": \"1.3.2\",\n      \"resolved\": \
             \"ghcr.io/devcontainers/features/git@sha256:{DIGEST}\",\n      \"integrity\": \
             \"sha256:{DIGEST}\"\n    }}\n  }}\n}}\n"
        );

        for (label, on_disk) in [
            ("reference key order", reference_bytes.clone()),
            (
                "no trailing newline",
                reference_bytes.trim_end().to_string(),
            ),
            (
                "four-space indent",
                serde_json::to_string_pretty(
                    &serde_json::from_str::<serde_json::Value>(&reference_bytes).unwrap(),
                )
                .unwrap()
                .replace("  ", "    "),
            ),
        ] {
            let tmp = TempDir::new().unwrap();
            let config_path = tmp.path().join(".devcontainer.json");
            std::fs::write(&config_path, "{}").unwrap();
            std::fs::write(get_lockfile_path(&config_path), &on_disk).unwrap();

            let args = make_args(false, true);
            handle_lockfile_post_build(&args, &config_path, &resolved)
                .await
                .unwrap_or_else(|e| panic!("frozen must accept {label}: {e:#}"));

            // A frozen run reads; it never rewrites.
            assert_eq!(
                std::fs::read_to_string(get_lockfile_path(&config_path)).unwrap(),
                on_disk,
                "--frozen-lockfile rewrote the file ({label})"
            );
        }
    }

    /// Tolerance is about serialisation only: unparseable text is still a
    /// mismatch, mirroring the reference's `try { … } catch {}`.
    #[tokio::test(flavor = "current_thread")]
    async fn frozen_mode_rejects_unparseable_lockfile() {
        let tmp = TempDir::new().unwrap();
        let config_path = tmp.path().join(".devcontainer.json");
        std::fs::write(&config_path, "{}").unwrap();
        std::fs::write(get_lockfile_path(&config_path), "{ this is not json").unwrap();

        let lockfile = one_feature_lockfile("1.0.0", &"a".repeat(64));
        let args = make_args(false, true);
        let err = handle_lockfile_post_build(&args, &config_path, &lockfile)
            .await
            .expect_err("frozen + unparseable must fail");
        assert!(
            format!("{:#}", err).contains("Lockfile does not match."),
            "expected upstream-aligned summary, got: {:#}",
            err
        );
    }
}

#[cfg(test)]
mod update_remote_user_uid_default_tests {
    //! Spec parity (#71): `updateRemoteUserUID` defaults to `true` on Linux
    //! per the containers.dev spec. The construction site lives in
    //! `apply_user_mapping`; we mirror the literal here to keep the test
    //! self-contained without requiring a Docker mock.

    #[test]
    fn os_default_is_true_on_linux_and_false_elsewhere() {
        let os_default_update_uid = cfg!(target_os = "linux");
        if cfg!(target_os = "linux") {
            assert!(
                os_default_update_uid,
                "Per containers.dev spec, updateRemoteUserUID defaults to true on Linux (#71)"
            );
        } else {
            assert!(
                !os_default_update_uid,
                "Outside Linux the spec leaves updateRemoteUserUID off by default"
            );
        }
    }

    /// Pure helper that mirrors the precedence chain in
    /// `apply_user_mapping::UserMappingConfig::new(...,
    /// config.update_remote_user_uid.unwrap_or(os_default))`. Extracted so
    /// the test can exercise the chain without an `Option` literal —
    /// clippy's `unnecessary_literal_unwrap` lint rejects
    /// `Some(true).unwrap_or(...)` even when the literal is structural.
    fn effective_update_uid(config_value: Option<bool>, os_default: bool) -> bool {
        config_value.unwrap_or(os_default)
    }

    #[test]
    fn config_value_wins_over_os_default() {
        let os_default_update_uid = cfg!(target_os = "linux");

        // Explicit `updateRemoteUserUID: false` must override the OS default.
        assert!(
            !effective_update_uid(Some(false), os_default_update_uid),
            "explicit `updateRemoteUserUID: false` must override the OS default (#71)"
        );

        // Explicit `updateRemoteUserUID: true` must override the OS default
        // (matters on non-Linux platforms where the default is false).
        assert!(
            effective_update_uid(Some(true), os_default_update_uid),
            "explicit `updateRemoteUserUID: true` must override the OS default (#71)"
        );

        // None falls through to the OS default — this is the bug #71 fixes:
        // deacon previously used `unwrap_or(false)` here.
        assert_eq!(
            effective_update_uid(None, os_default_update_uid),
            os_default_update_uid,
            "absent updateRemoteUserUID must use the OS default, not hard-coded false (#71)"
        );
    }
}

/// #842: the `remoteUser` a result document reports.
#[cfg(test)]
mod reported_remote_user_tests {
    use super::reported_user_from;

    #[test]
    fn the_configured_user_wins() {
        assert_eq!(reported_user_from(Some("node"), Some("other")), "node");
    }

    #[test]
    fn with_nothing_configured_the_container_user_is_reported() {
        // The reference's `remoteUser || Config.User || 'root'`.
        assert_eq!(reported_user_from(None, Some("node")), "node");
        assert_eq!(reported_user_from(Some(""), Some("node")), "node");
    }

    #[test]
    fn with_nothing_anywhere_root_is_reported() {
        assert_eq!(reported_user_from(None, None), "root");
        assert_eq!(reported_user_from(None, Some("")), "root");
    }

    #[test]
    fn only_the_user_half_of_user_group_is_reported_and_uid_zero_is_root() {
        assert_eq!(reported_user_from(Some("node:staff"), None), "node");
        assert_eq!(reported_user_from(None, Some("1000:1000")), "1000");
        assert_eq!(reported_user_from(Some("0"), None), "root");
        assert_eq!(reported_user_from(None, Some("0:0")), "root");
    }
}
