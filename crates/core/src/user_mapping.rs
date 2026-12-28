//! `updateRemoteUserUID`: give the container's remote user the host user's UID/GID.
//!
//! The spec puts this BEFORE the container exists: "an image update should be made
//! prior to creating the container to set the specified user's UID and GID to match
//! the current local user's UID/GID" (`parity/spec/c95ffeed/devcontainer-reference.md:225`).
//! The reference CLI does exactly that (`updateRemoteUserUID`,
//! `src/spec-node/containerFeatures.ts` at 0.93.0): it builds `<image>-uid` from its
//! own `scripts/updateUID.Dockerfile` and creates the container from that image. Every
//! edit — the `/etc/passwd` and `/etc/group` rewrites and the `chown -R` of the home
//! folder — is an image layer, made before any mount exists (#1044).
//!
//! deacon used to edit the RUNNING container instead, after it had been created with
//! its mounts in place. `chown -R` does not stop at a mount point, so a host directory
//! bind-mounted under the remote user's home (`~/.ssh`, `~/.aws`) was re-owned on the
//! host. This module now carries only what the build needs:
//!
//! - [`UPDATE_UID_DOCKERFILE`]: the reference's Dockerfile, embedded byte for byte. It
//!   decides everything about the remap (missing user, same ids, uid taken, gid taken)
//!   and prints the reference's own messages, so none of that is re-implemented here.
//! - [`remap_requested`]: whether the remap applies at all (flag × configuration ×
//!   platform).
//! - [`remap_target_user`]: which user the remap targets, and the root/numeric skip.
//! - [`plan_uid_image`] / [`UidImageBuild`]: the image name and the build's arguments.
//!
//! The build itself is [`crate::docker::CliRuntime::build_update_uid_image`].

use std::path::Path;
use std::str::FromStr;

use crate::errors::{DeaconError, Result};
use tracing::debug;

/// The reference CLI's `scripts/updateUID.Dockerfile` (0.93.0), embedded unchanged.
///
/// Its bytes are pinned by a test against the sha256 of the reference's own file, and
/// `.gitattributes` keeps git from translating its line endings (a CRLF would end every
/// `\` continuation of its `RUN` instruction with a stray `\r`).
pub const UPDATE_UID_DOCKERFILE: &str = include_str!("../assets/updateUID.Dockerfile");

/// File name the Dockerfile is written under for the build.
pub const UPDATE_UID_DOCKERFILE_NAME: &str = "updateUID.Dockerfile";

/// `--update-remote-user-uid-default`: the reference's `never | on | off`, default `on`
/// (`src/spec-node/devContainersSpecCLI.ts:154`).
///
/// `on` and `off` are DEFAULTS: an authored `updateRemoteUserUID` overrides either.
/// `never` is not a default: it disables the remap whatever the configuration says
/// (#1046).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateRemoteUserUidDefault {
    /// Never remap, even when the configuration sets `updateRemoteUserUID: true`.
    Never,
    /// Remap unless the configuration sets `updateRemoteUserUID: false`.
    #[default]
    On,
    /// Do not remap unless the configuration sets `updateRemoteUserUID: true`.
    Off,
}

impl UpdateRemoteUserUidDefault {
    /// The flag's accepted values, in the reference's order.
    pub const VALUES: [&'static str; 3] = ["never", "on", "off"];
}

impl FromStr for UpdateRemoteUserUidDefault {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "never" => Ok(Self::Never),
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            other => Err(format!(
                "invalid --update-remote-user-uid-default '{other}' (expected never, on or off)"
            )),
        }
    }
}

/// Whether `updateRemoteUserUID` applies, before anything is inspected.
///
/// The reference's guard, `containerFeatures.ts:436`:
///
/// ```text
/// updateRemoteUserUIDDefault === 'never'
///   || !(typeof updateRemoteUserUID === 'boolean' ? updateRemoteUserUID : updateRemoteUserUIDDefault === 'on')
///   || !(platform === 'linux' || updateRemoteUserUIDOnMacOS && platform === 'darwin')
/// ```
///
/// `updateRemoteUserUIDOnMacOS` is hard-coded `false` for the CLI
/// (`devContainers.ts:253`), so off Linux the answer is always no (#1047), matching the
/// spec's "UID/GID sync'ing is an optional task for Linux (only)".
///
/// `config_value` is the MERGED configuration's value — devcontainer.json over the
/// image's `devcontainer.metadata` — exactly as the reference reads `mergedConfig`.
pub fn remap_requested(
    default: UpdateRemoteUserUidDefault,
    config_value: Option<bool>,
    host_is_linux: bool,
) -> bool {
    if default == UpdateRemoteUserUidDefault::Never {
        return false;
    }
    let wanted = config_value.unwrap_or(default == UpdateRemoteUserUidDefault::On);
    wanted && host_is_linux
}

/// The reference's skip for a user that is never remapped: `root`, or any name made of
/// digits only (`/^\d+$/`, so `"0"` and `"1000"`, but not `""` or `"1000:1000"`) (#1042).
pub fn is_root_or_numeric(user: &str) -> bool {
    user == "root" || (!user.is_empty() && user.bytes().all(|b| b.is_ascii_digit()))
}

/// The user the remap targets, or `None` when it is skipped.
///
/// The reference's `mergedConfig.remoteUser || runArgsUser || imageUser`, where
/// `imageUser` is `Config.User || 'root'` (`containerFeatures.ts:439-444`), followed by
/// the [`is_root_or_numeric`] skip. `run_args_user` is, for a single container, the last
/// `-u`/`--user` in `runArgs` else `containerUser`; for Compose, the service's `user:`.
/// An empty string counts as unset, as it does under JavaScript's `||`.
pub fn remap_target_user(
    remote_user: Option<&str>,
    run_args_user: Option<&str>,
    image_user: Option<&str>,
) -> Option<String> {
    let user = [remote_user, run_args_user, image_user]
        .into_iter()
        .flatten()
        .find(|u| !u.is_empty())
        .unwrap_or("root");
    if is_root_or_numeric(user) {
        None
    } else {
        Some(user.to_string())
    }
}

/// The user named by the LAST `-u`/`--user` in `runArgs`, in either the split
/// (`--user`, `<value>`) or the joined (`--user=<value>`) form.
///
/// A port of the reference's `findUserArg` (`singleContainer.ts:273`), which scans from
/// the end because a later `--user` overrides an earlier one in `docker run`.
pub fn find_user_arg(run_args: &[String]) -> Option<String> {
    for i in (0..run_args.len()).rev() {
        let arg = run_args[i].as_str();
        if (arg == "-u" || arg == "--user") && i + 1 < run_args.len() {
            return Some(run_args[i + 1].clone());
        }
        if let Some(value) = arg
            .strip_prefix("-u=")
            .or_else(|| arg.strip_prefix("--user="))
        {
            return Some(value.to_string());
        }
    }
    None
}

/// The name of the image the remap builds.
///
/// The reference's `${imageName.startsWith(folderImageName) ? imageName : folderImageName}-uid`
/// (`containerFeatures.ts:445-446`), where `folderImageName` is the workspace's
/// `vsc-<folder>-<sha256>` ([`crate::reference_image_name::workspace_image_name`]). So an
/// image the reference named after the workspace keeps its name with `-uid` appended,
/// and any other image (a pulled `alpine:3.20`, a deacon-built tag) becomes
/// `vsc-<folder>-<sha256>-uid`.
pub fn uid_image_name(image_name: &str, folder_image_name: &str) -> String {
    let base = if image_name.starts_with(folder_image_name) {
        image_name
    } else {
        folder_image_name
    };
    format!("{base}-uid")
}

/// The `--platform` the remap builds for: the image's `Os/Architecture/Variant`, the
/// parts that are present joined with `/` (`containerFeatures.ts:452`). `None` when the
/// inspect reported none of them, in which case no `--platform` is passed.
pub fn image_platform(
    os: Option<&str>,
    architecture: Option<&str>,
    variant: Option<&str>,
) -> Option<String> {
    let parts: Vec<&str> = [os, architecture, variant]
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// One build of the `-uid` image: everything its arguments are made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UidImageBuild {
    /// The tag the build produces (see [`uid_image_name`]); the container is created
    /// from it.
    pub image_name: String,
    /// `BASE_IMAGE`: the image the remap is applied to.
    pub base_image: String,
    /// `REMOTE_USER`: the user whose ids move (see [`remap_target_user`]).
    pub remote_user: String,
    /// `IMAGE_USER`: the base image's `Config.User`, else `root`. The Dockerfile
    /// switches to root for the edit and back to this user at the end.
    pub image_user: String,
    /// `NEW_UID`: the host user's uid.
    pub new_uid: u32,
    /// `NEW_GID`: the host user's gid.
    pub new_gid: u32,
    /// `--platform`, from the base image (see [`image_platform`]).
    pub platform: Option<String>,
}

impl UidImageBuild {
    /// The `<runtime>` argv of the build, in the reference's order: `build -f <file>
    /// -t <name> [--platform <p>] --build-arg BASE_IMAGE=… REMOTE_USER=… NEW_UID=…
    /// NEW_GID=… IMAGE_USER=… <empty context>` (`containerFeatures.ts:476-490`).
    ///
    /// `docker build`, not `docker buildx build`, as the reference runs it: the base is a
    /// daemon-local image (a Feature or Dockerfile build deacon has just loaded), which a
    /// builder isolated from the daemon's image store could not resolve (#595).
    pub fn build_args(&self, dockerfile: &Path, context: &Path) -> Vec<String> {
        let mut args = vec![
            "build".to_string(),
            "-f".to_string(),
            dockerfile.display().to_string(),
            "-t".to_string(),
            self.image_name.clone(),
        ];
        if let Some(platform) = &self.platform {
            args.push("--platform".to_string());
            args.push(platform.clone());
        }
        for (key, value) in [
            ("BASE_IMAGE", self.base_image.clone()),
            ("REMOTE_USER", self.remote_user.clone()),
            ("NEW_UID", self.new_uid.to_string()),
            ("NEW_GID", self.new_gid.to_string()),
            ("IMAGE_USER", self.image_user.clone()),
        ] {
            args.push("--build-arg".to_string());
            args.push(format!("{key}={value}"));
        }
        args.push(context.display().to_string());
        args
    }
}

/// The messages the Dockerfile's `RUN` prints, in the reference's words.
const SCRIPT_MESSAGES: [&str; 5] = [
    "Remote user not found in /etc/passwd (",
    "UIDs and GIDs are the same (",
    "User with UID exists (",
    "Group with GID exists (",
    "Updating UID:GID from ",
];

/// The lines of a build log that are the remap script's own messages, with whatever
/// the builder prefixed them with (BuildKit's `#5 0.147 `) cut off.
///
/// The build's echoed command line contains the same words as `echo "…"` literals; a
/// line is taken only when the message is not inside such a literal, so the command
/// line is not mistaken for its output.
pub fn script_messages(build_log: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in build_log.lines() {
        if line.contains("echo \"") {
            continue;
        }
        if let Some(start) = SCRIPT_MESSAGES.iter().filter_map(|m| line.find(m)).min() {
            found.push(line[start..].trim_end().to_string());
        }
    }
    found
}

/// The inputs [`plan_uid_image`] decides from, once [`remap_requested`] has said yes.
#[derive(Debug, Clone, Copy)]
pub struct UidRemapInputs<'a> {
    /// The image the container would otherwise be created from.
    pub image_name: &'a str,
    /// The workspace's `vsc-<folder>-<sha256>` name.
    pub folder_image_name: &'a str,
    /// The merged configuration's `remoteUser`.
    pub remote_user: Option<&'a str>,
    /// The run user: last `runArgs` `--user` else `containerUser` (single container),
    /// or the service's `user:` (Compose).
    pub run_args_user: Option<&'a str>,
    /// The image's `Config.User` (`None` or empty when it declares none).
    pub image_user: Option<&'a str>,
    /// The image's platform, see [`image_platform`].
    pub image_platform: Option<&'a str>,
    /// The host user's uid.
    pub host_uid: u32,
    /// The host user's gid.
    pub host_gid: u32,
}

/// What `updateRemoteUserUID` does for one container, once it is requested.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UidRemapPlan {
    /// No build: the target is `root` or a numeric user, as in the reference.
    Skip(&'static str),
    /// Build this image and create the container from it.
    Build(UidImageBuild),
}

/// Decide the remap build for one container.
///
/// The reference's rule, for any host uid: a root or numeric target builds nothing,
/// anything else builds the `-uid` image with the process's own uid and gid
/// (`containerFeatures.ts`, which passes `process.getuid()` unconditionally). That
/// includes a root host user, whose build gets `NEW_UID=0`. On a Debian-style
/// `/etc/passwd` the script's "User with UID exists (root=0)" guard then changes
/// nothing; on an Alpine-style one (`sync`/`shutdown`/`halt` carry gid 0) the
/// `EXISTING_USER` lookup's unanchored `sed` match breaks its `eval`, the guard does
/// not fire, and the remote user is rewritten to uid 0 (measured with the 0.93.0
/// script on `alpine:3.20`: `target:x:0:2345`). deacon does the same, on purpose.
pub fn plan_uid_image(inputs: &UidRemapInputs<'_>) -> UidRemapPlan {
    let Some(remote_user) =
        remap_target_user(inputs.remote_user, inputs.run_args_user, inputs.image_user)
    else {
        return UidRemapPlan::Skip("the remap target is root or a numeric user");
    };
    UidRemapPlan::Build(UidImageBuild {
        image_name: uid_image_name(inputs.image_name, inputs.folder_image_name),
        base_image: inputs.image_name.to_string(),
        remote_user,
        image_user: inputs
            .image_user
            .filter(|u| !u.is_empty())
            .unwrap_or("root")
            .to_string(),
        new_uid: inputs.host_uid,
        new_gid: inputs.host_gid,
        platform: inputs.image_platform.map(str::to_string),
    })
}

/// Get the current host user UID and GID.
///
/// The `UID`/`GID` environment variables win when `UID` parses as a number; otherwise
/// `id -u` / `id -g`. The environment override is a known difference from the
/// reference, which reads the process's real ids (#1043); the Docker-gated tests use it
/// to force a non-zero remap target on a root runner.
#[cfg(unix)]
pub async fn get_host_user_info() -> Result<(u32, u32)> {
    // Try environment variables first (fast path, no process spawn)
    if let Ok(uid_str) = std::env::var("UID") {
        if let Ok(uid) = uid_str.parse::<u32>() {
            let gid = std::env::var("GID")
                .ok()
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(uid);

            debug!("Host user info from environment: UID={}, GID={}", uid, gid);
            return Ok((uid, gid));
        }
    }

    // Fallback: use async tokio::process::Command to get UID/GID
    use tokio::process::Command;

    let output =
        Command::new("id")
            .arg("-u")
            .output()
            .await
            .map_err(|e| DeaconError::NotImplemented {
                feature: format!("Failed to get host UID: {}", e),
            })?;

    let uid_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let uid = uid_str
        .parse::<u32>()
        .map_err(|e| DeaconError::NotImplemented {
            feature: format!("Failed to parse UID '{}': {}", uid_str, e),
        })?;

    let output =
        Command::new("id")
            .arg("-g")
            .output()
            .await
            .map_err(|e| DeaconError::NotImplemented {
                feature: format!("Failed to get host GID: {}", e),
            })?;

    let gid_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let gid = gid_str
        .parse::<u32>()
        .map_err(|e| DeaconError::NotImplemented {
            feature: format!("Failed to parse GID '{}': {}", gid_str, e),
        })?;

    debug!("Host user info from id command: UID={}, GID={}", uid, gid);
    Ok((uid, gid))
}

/// Get the current host user UID and GID (non-Unix stub).
///
/// Unreachable from `up`, which asks only on Linux ([`remap_requested`]).
#[cfg(not(unix))]
pub async fn get_host_user_info() -> Result<(u32, u32)> {
    Err(DeaconError::NotImplemented {
        feature: "Host user UID/GID detection on non-Unix systems".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    use UpdateRemoteUserUidDefault::{Never, Off, On};

    /// sha256 of `scripts/updateUID.Dockerfile` in the reference CLI at 0.93.0
    /// (`2e62051d`), measured from its checkout.
    const REFERENCE_DOCKERFILE_SHA256: &str =
        "d77fd5cd5efdc70aadcf2e9006c2914526f4945b0c892fb62a7a8097e5f64b98";

    #[test]
    fn the_embedded_dockerfile_is_the_references_byte_for_byte() {
        let digest = crate::hex::lower_hex(Sha256::digest(UPDATE_UID_DOCKERFILE.as_bytes()));
        assert_eq!(digest, REFERENCE_DOCKERFILE_SHA256);
        assert!(!UPDATE_UID_DOCKERFILE.contains('\r'));
        for message in [
            "Remote user not found in /etc/passwd ($REMOTE_USER).",
            "UIDs and GIDs are the same ($NEW_UID:$NEW_GID).",
            "User with UID exists ($EXISTING_USER=$NEW_UID).",
            "Group with GID exists ($EXISTING_GROUP=$NEW_GID).",
            "chown -R $NEW_UID:$NEW_GID $HOME_FOLDER;",
        ] {
            assert!(UPDATE_UID_DOCKERFILE.contains(message), "{message}");
        }
    }

    #[test]
    fn the_scripts_messages_are_picked_out_of_a_build_log() {
        let log = "#5 [2/2] RUN eval $(sed …); if [ -z \"$OLD_UID\" ]; then echo \"Remote user not found in /etc/passwd ($REMOTE_USER).\"; fi\n\
                   #5 0.146 /bin/sh: eval: line 0: sync:EXISTING_USER=x: not found\n\
                   #5 0.147 Group with GID exists (root=0).\n\
                   #5 0.147 Updating UID:GID from 2345:2345 to 0:2345.\n\
                   Remote user not found in /etc/passwd (vscode).\n\
                   #6 DONE 0.1s\n";
        assert_eq!(
            script_messages(log),
            [
                "Group with GID exists (root=0).",
                "Updating UID:GID from 2345:2345 to 0:2345.",
                "Remote user not found in /etc/passwd (vscode).",
            ]
        );
    }

    #[test]
    fn the_flag_parses_the_references_three_values_only() {
        assert_eq!("never".parse(), Ok(Never));
        assert_eq!("on".parse(), Ok(On));
        assert_eq!("off".parse(), Ok(Off));
        assert!("ON".parse::<UpdateRemoteUserUidDefault>().is_err());
        assert!("true".parse::<UpdateRemoteUserUidDefault>().is_err());
        assert_eq!(UpdateRemoteUserUidDefault::default(), On);
    }

    /// The 3×3 table of flag × authored value (#1046), on Linux.
    #[test]
    fn the_flag_is_a_default_except_never() {
        let table = [
            (Never, Some(true), false),
            (Never, Some(false), false),
            (Never, None, false),
            (On, Some(true), true),
            (On, Some(false), false),
            (On, None, true),
            (Off, Some(true), true),
            (Off, Some(false), false),
            (Off, None, false),
        ];
        for (default, config, want) in table {
            assert_eq!(
                remap_requested(default, config, true),
                want,
                "{default:?} × {config:?}"
            );
        }
    }

    /// Off Linux nothing is remapped, whatever the flag or the configuration (#1047).
    #[test]
    fn off_linux_nothing_is_remapped() {
        for default in [Never, On, Off] {
            for config in [Some(true), Some(false), None] {
                assert!(!remap_requested(default, config, false));
            }
        }
    }

    #[test]
    fn root_and_numeric_users_are_skipped() {
        for user in ["root", "0", "1000", "007"] {
            assert!(is_root_or_numeric(user), "{user}");
        }
        for user in ["vscode", "user1", "1000:1000", "", "Root", "1a"] {
            assert!(!is_root_or_numeric(user), "{user}");
        }
    }

    #[test]
    fn the_target_falls_back_remote_user_then_run_user_then_image_user() {
        assert_eq!(
            remap_target_user(Some("node"), Some("other"), Some("img")).as_deref(),
            Some("node")
        );
        assert_eq!(
            remap_target_user(None, Some("other"), Some("img")).as_deref(),
            Some("other")
        );
        assert_eq!(
            remap_target_user(Some(""), None, Some("img")).as_deref(),
            Some("img")
        );
        // Nothing anywhere: root, which is skipped.
        assert_eq!(remap_target_user(None, None, None), None);
        assert_eq!(remap_target_user(None, None, Some("")), None);
        // The skip applies to whichever rung was picked.
        assert_eq!(remap_target_user(Some("1000"), Some("vscode"), None), None);
        assert_eq!(remap_target_user(None, Some("root"), Some("vscode")), None);
    }

    #[test]
    fn the_last_user_run_arg_wins() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(find_user_arg(&args(&["--cap-add", "X"])), None);
        assert_eq!(
            find_user_arg(&args(&["-u", "a", "--user=b"])).as_deref(),
            Some("b")
        );
        assert_eq!(
            find_user_arg(&args(&["--user=b", "--user", "c"])).as_deref(),
            Some("c")
        );
        assert_eq!(find_user_arg(&args(&["-u=d"])).as_deref(), Some("d"));
        // A trailing flag with no value names nothing; an earlier one still counts.
        assert_eq!(
            find_user_arg(&args(&["-u", "e", "-u"])).as_deref(),
            Some("e")
        );
    }

    #[test]
    fn an_image_named_after_the_workspace_keeps_its_name() {
        let folder = "vsc-ws-abc";
        assert_eq!(uid_image_name("vsc-ws-abc", folder), "vsc-ws-abc-uid");
        assert_eq!(
            uid_image_name("vsc-ws-abc-features", folder),
            "vsc-ws-abc-features-uid"
        );
        assert_eq!(uid_image_name("alpine:3.20", folder), "vsc-ws-abc-uid");
        assert_eq!(
            uid_image_name("deacon-devcontainer-features:1234", folder),
            "vsc-ws-abc-uid"
        );
    }

    #[test]
    fn the_platform_joins_what_the_image_reports() {
        assert_eq!(
            image_platform(Some("linux"), Some("arm64"), Some("v8")).as_deref(),
            Some("linux/arm64/v8")
        );
        assert_eq!(
            image_platform(Some("linux"), Some("amd64"), None).as_deref(),
            Some("linux/amd64")
        );
        assert_eq!(
            image_platform(Some("linux"), Some("amd64"), Some("")).as_deref(),
            Some("linux/amd64")
        );
        assert_eq!(image_platform(None, None, None), None);
    }

    fn inputs<'a>() -> UidRemapInputs<'a> {
        UidRemapInputs {
            image_name: "alpine:3.20",
            folder_image_name: "vsc-ws-abc",
            remote_user: Some("vscode"),
            run_args_user: None,
            image_user: None,
            image_platform: Some("linux/amd64"),
            host_uid: 1000,
            host_gid: 1001,
        }
    }

    #[test]
    fn the_build_carries_the_references_arguments_in_its_order() {
        let UidRemapPlan::Build(build) = plan_uid_image(&inputs()) else {
            panic!("expected a build");
        };
        let dockerfile = Path::new("x").join(UPDATE_UID_DOCKERFILE_NAME);
        let context = Path::new("x").join("empty-folder");
        let args = build.build_args(&dockerfile, &context);
        let want: Vec<String> = [
            "build",
            "-f",
            &dockerfile.display().to_string(),
            "-t",
            "vsc-ws-abc-uid",
            "--platform",
            "linux/amd64",
            "--build-arg",
            "BASE_IMAGE=alpine:3.20",
            "--build-arg",
            "REMOTE_USER=vscode",
            "--build-arg",
            "NEW_UID=1000",
            "--build-arg",
            "NEW_GID=1001",
            "--build-arg",
            "IMAGE_USER=root",
            &context.display().to_string(),
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(args, want);
    }

    #[test]
    fn the_image_user_is_restored_and_no_platform_means_no_flag() {
        let UidRemapPlan::Build(build) = plan_uid_image(&UidRemapInputs {
            image_user: Some("node"),
            image_platform: None,
            remote_user: None,
            ..inputs()
        }) else {
            panic!("expected a build");
        };
        assert_eq!(build.remote_user, "node");
        assert_eq!(build.image_user, "node");
        let args = build.build_args(Path::new("f"), Path::new("c"));
        assert!(!args.iter().any(|a| a == "--platform"));
        assert!(args.iter().any(|a| a == "IMAGE_USER=node"));
    }

    #[test]
    fn root_and_numeric_targets_build_nothing() {
        for skipped in [
            UidRemapInputs {
                remote_user: Some("root"),
                ..inputs()
            },
            UidRemapInputs {
                remote_user: Some("1000"),
                ..inputs()
            },
            UidRemapInputs {
                remote_user: None,
                run_args_user: Some("0"),
                ..inputs()
            },
        ] {
            assert!(
                matches!(plan_uid_image(&skipped), UidRemapPlan::Skip(_)),
                "{skipped:?}"
            );
        }
    }

    /// The reference passes the process's real uid whatever it is, so a root host user
    /// builds the `-uid` image with `NEW_UID=0` (#1044).
    #[test]
    fn a_root_host_builds_the_uid_image_with_new_uid_0() {
        let UidRemapPlan::Build(build) = plan_uid_image(&UidRemapInputs {
            host_uid: 0,
            host_gid: 0,
            ..inputs()
        }) else {
            panic!("a root host must build the -uid image, as the reference does");
        };
        assert_eq!(build.new_uid, 0);
        assert_eq!(build.new_gid, 0);
        assert_eq!(build.remote_user, "vscode");
        assert_eq!(build.image_name, "vsc-ws-abc-uid");
        let args = build.build_args(Path::new("f"), Path::new("c"));
        assert!(args.iter().any(|a| a == "NEW_UID=0"), "{args:?}");
        assert!(args.iter().any(|a| a == "NEW_GID=0"), "{args:?}");
    }
}
