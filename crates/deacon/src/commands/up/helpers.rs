//! Utility functions for the up command.
//!
//! This module contains:
//! - `discover_id_labels_from_config` - Discover id-labels from configuration
//! - `update_remote_user_uid` - Build the `updateRemoteUserUID` image
//! - `handle_lockfile_post_build` - Write/compare lockfile after a feature build
//!
//! The reported-document `containerSubstitute` pass (#608) used to live here; it moved
//! to [`crate::commands::shared::container_substitution`] when `set-up` needed it too
//! (#616).

use anyhow::Result;
use deacon_core::config::DevContainerConfig;
use deacon_core::lockfile::Lockfile;
use std::path::Path;
use tracing::{debug, info, instrument, warn};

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
/// exists does the container's own `Config.User` decide, so a configuration and its
/// image that both stay silent report the user the container really runs as rather
/// than a guessed `root`. `Config.User` is fixed at create time, so it is read from the
/// inspect of the container the caller already holds, never from a new one.
///
/// Shared by the single-container and Compose paths so the two cannot drift: the
/// Compose path once took the configuration's own values and fell back to `root`
/// while its lifecycle hooks ran as the user the service image's metadata named.
pub(crate) fn reported_remote_user(
    configured: Option<&str>,
    inspected: &deacon_core::docker::ContainerInfo,
) -> String {
    reported_user_from(configured, inspected.user.as_deref())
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
///
/// The whole inspect is returned, its `id` the full id, so a caller that goes on to
/// read anything else about the container (its labels, `Config.Env`, `Config.User`,
/// mounts, `State.StartedAt`) reads it from here instead of inspecting again.
pub(crate) async fn inspect_full_container<
    R: deacon_core::docker::Docker + Send + Sync + ?Sized,
>(
    runtime: &R,
    container_id: &str,
) -> Result<deacon_core::docker::ContainerInfo> {
    match runtime.inspect_container(container_id).await? {
        Some(info) if !info.id.is_empty() && info.id != "unknown" => Ok(info),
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

/// `updateRemoteUserUID`: build the derived `-uid` image the container is created from,
/// and return its name, or `None` when no remap applies (#1044).
///
/// The reference's `updateRemoteUserUID` (`containerFeatures.ts:456`), called at the same
/// point: the image the container would be created from is final (base, Dockerfile and
/// Features built, its `devcontainer.metadata` merged into `config`), and nothing has been
/// created yet. Every edit the remap makes is a layer of that image, so it never sees a
/// mount: the developer's bind-mounted home folders (`~/.ssh`, `~/.aws`) and workspace are
/// never re-owned, and every process the container starts runs with the remapped ids.
///
/// - `config` is the MERGED configuration; its `updateRemoteUserUID` and `remoteUser`
///   include what the image's metadata contributes, as the reference's `mergedConfig`.
/// - `image_info` is the inspect of `image_name` when the caller already has one.
/// - `run_args_user` is the reference's `runArgsUser`: the last `runArgs` `--user` else
///   `containerUser` for a single container, the service's `user:` for Compose.
///
/// Off Linux, under `--update-remote-user-uid-default never`, or with the configuration's
/// `updateRemoteUserUID: false`, nothing is inspected or built (#1046, #1047). A remote user
/// that is root or numeric is skipped (#1042); a root host user is NOT, and builds the
/// image with `NEW_UID=0` as the reference does (see
/// [`deacon_core::user_mapping::plan_uid_image`]). A user the image does not have is
/// NOT created: the script reports "Remote user not found in /etc/passwd" and changes
/// nothing (#1040). Any failure — the host lookup, the inspect, the build — fails `up`
/// before a container exists (#1041).
///
/// Under `--strict` two spec checks are added, and nothing else changes: with neither
/// `containerUser` nor `remoteUser` in the merged configuration nothing is remapped and a
/// note says so (#1049, [`deacon_core::user_mapping::select_remap_target`]); and a remap
/// the image cannot honour, because another entry already owns the host uid or gid, fails
/// `up` before anything is built (#1048,
/// [`deacon_core::user_mapping::refuse_id_collision`]).
#[instrument(skip_all, fields(image = %image_name))]
pub(crate) async fn update_remote_user_uid(
    cli: &deacon_core::docker::CliRuntime,
    config: &DevContainerConfig,
    args: &UpArgs,
    image_name: &str,
    image_info: Option<&deacon_core::docker::ImageInfo>,
    run_args_user: Option<&str>,
    workspace_folder: &Path,
) -> Result<Option<String>> {
    use anyhow::Context;
    use deacon_core::docker::Docker;
    use deacon_core::user_mapping::{
        UidRemapInputs, UidRemapPlan, get_host_user_info, plan_uid_image, remap_requested,
    };

    if !remap_requested(
        args.update_remote_user_uid_default,
        config.update_remote_user_uid,
        cfg!(target_os = "linux"),
    ) {
        debug!(
            default = ?args.update_remote_user_uid_default,
            configured = ?config.update_remote_user_uid,
            linux = cfg!(target_os = "linux"),
            "updateRemoteUserUID does not apply"
        );
        return Ok(None);
    }

    // Errors are flattened into the message rather than `.context()`-ed: the error
    // document is built from the innermost `DeaconError` when there is one, and would then
    // drop the part that says the remap failed.
    let inspected;
    let image = match image_info {
        Some(info) => info,
        None => {
            inspected = cli
                .inspect_image(image_name)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "updateRemoteUserUID: failed to inspect image '{image_name}': {e:#}"
                    )
                })?
                .with_context(|| {
                    format!(
                        "updateRemoteUserUID: image '{image_name}' is not in the local image store"
                    )
                })?;
            &inspected
        }
    };
    // The target first, as the reference does: a root or numeric target builds nothing,
    // so the host's ids are not even asked for. Under `--strict` the spec's gate comes
    // with it: no remap unless `containerUser` or `remoteUser` is configured (#1049).
    // A set-aside `remoteUser` / `containerUser` counts as the reference reads it (#1120).
    let remote_user = config.effective_remote_user();
    let container_user = config.effective_container_user();
    let target = deacon_core::user_mapping::select_remap_target(
        args.strictness,
        &deacon_core::user_mapping::RemapUsers {
            remote_user: remote_user.as_deref(),
            container_user: container_user.as_deref(),
            run_args_user,
            image_user: image.user.as_deref(),
        },
    );
    if let Some(note) = target.unconfigured_note() {
        warn!("{note}");
        return Ok(None);
    }
    if target.user().is_none() {
        debug!("updateRemoteUserUID skipped: the remap target is root or a numeric user");
        return Ok(None);
    }
    let (host_uid, host_gid) = get_host_user_info().await.map_err(|e| {
        anyhow::anyhow!("updateRemoteUserUID: failed to read the host user's uid and gid: {e:#}")
    })?;
    let folder_image_name =
        deacon_core::reference_image_name::workspace_image_name(workspace_folder);

    let mut build = match plan_uid_image(&UidRemapInputs {
        image_name,
        folder_image_name: &folder_image_name,
        remote_user: remote_user.as_deref(),
        run_args_user,
        image_user: image.user.as_deref(),
        image_platform: image.platform.as_deref(),
        host_uid,
        host_gid,
    }) {
        UidRemapPlan::Skip(why) => {
            debug!("updateRemoteUserUID skipped: {why}");
            return Ok(None);
        }
        UidRemapPlan::Build(build) => build,
    };
    build
        .labels
        .push(deacon_core::container::image_local_folder_label(
            workspace_folder,
        ));

    // Under `--strict`, refuse before anything is built a remap the image cannot honour:
    // the script only echoes "User with UID exists" / "Group with GID exists" and carries
    // on, so the image's own `/etc/passwd` and `/etc/group` are read first (#1048). The
    // default mode makes no such call.
    if args.strictness.is_strict() {
        let (passwd, group) = cli
            .read_image_passwd_and_group(image_name, build.platform.as_deref())
            .await
            .map_err(|e| {
                anyhow::anyhow!(
                    "updateRemoteUserUID: failed to read the users of image '{image_name}': {e:#}"
                )
            })?;
        let collision = deacon_core::user_mapping::find_id_collision(
            &passwd,
            &group,
            &build.remote_user,
            build.new_uid,
            build.new_gid,
        );
        deacon_core::user_mapping::refuse_id_collision(
            args.strictness,
            collision.as_ref(),
            &build.remote_user,
            image_name,
        )
        .map_err(|violation| anyhow::anyhow!("{violation}"))?;
    }

    info!(
        image = %build.image_name,
        user = %build.remote_user,
        uid = build.new_uid,
        gid = build.new_gid,
        "Building the updateRemoteUserUID image"
    );
    let messages = {
        let _pause = crate::commands::shared::progress::SpinnerPause::new(&args.progress_tracker);
        let output_mode = super::args::build_options_from_args(args).output_mode;
        let renderer =
            crate::ui::build_render::BuildRenderer::for_mode(output_mode, Vec::<&str>::new());
        let result = cli
            .build_update_uid_image(&build, crate::ui::build_render::io_for(&renderer))
            .await;
        if let Some(r) = &renderer {
            r.finish(result.is_ok());
        }
        result.map_err(|e| {
            anyhow::anyhow!(
                "updateRemoteUserUID failed for '{}': building '{}' from '{}' failed: {e:#}",
                build.remote_user,
                build.image_name,
                image_name
            )
        })?
    };
    // The script's refusals leave the remote user at ids that differ from the host's,
    // which is what the configuration asked to avoid, so they are warnings; a remap that
    // happened, or was not needed, is not.
    for message in messages {
        if message.starts_with("Updating UID:GID")
            || message.starts_with("UIDs and GIDs are the same")
        {
            info!("{message}");
        } else {
            warn!("{message}");
        }
    }
    Ok(Some(build.image_name))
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
