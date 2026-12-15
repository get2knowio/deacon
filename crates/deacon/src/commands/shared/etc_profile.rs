//! The reference CLI's one-time `/etc/profile` patch (#844).
//!
//! The user-env probe runs the remote user's shell as a LOGIN shell, and a login shell
//! sources `/etc/profile`. On Debian and Ubuntu that file ASSIGNS `PATH`
//! (`/usr/local/bin:/usr/bin:/bin:/usr/local/games:/usr/games` for a uid other than 0),
//! and on Alpine it assigns `/usr/local/sbin:…:/bin` for everyone, so whatever `PATH` the
//! container was started with — the image's `ENV PATH`, `containerEnv` — is discarded,
//! and the probe reports the distribution's default instead.
//!
//! The reference fixes this at the source. Once per container, as root, it rewrites every
//! `PATH=<literal>` assignment in `/etc/profile` into `PATH=${PATH:-<literal>}`, so a login
//! shell keeps the `PATH` it inherited and only falls back to the distribution default when
//! it inherited none. Its probe then reports the container's own `PATH` and it never has
//! to reconstruct one. deacon does the same, at the same points (`up`, both the
//! single-container and the Compose flow, and `set-up`), with the same marker, so a
//! container either CLI set up is one the other recognizes as already patched.
//!
//! Measured against `@devcontainers/cli` 0.92.0 (its `patchEtcProfile`, compiled into
//! `devContainersSpecCLI.js`):
//!
//! - the marker is `<containerSystemDataFolder>/.patchEtcProfileMarker`, the folder
//!   defaulting to `/var/devcontainer` (`--container-system-data-folder`);
//! - the marker is created atomically (`set -o noclobber`) BEFORE the edit, and the edit
//!   runs only if this invocation created it — so it runs once per container, however many
//!   times `up` reattaches to it, and two racing invocations cannot both edit;
//! - the edit is the `sed` in [`ETC_PROFILE_SED`], verbatim, and its failure is ignored
//!   (`|| true`): an image with no `/etc/profile`, or one whose assignments already
//!   reference a variable, is simply left as it is;
//! - it runs as root, and before the user-env probe and every lifecycle hook.
//!
//! `exec` and `run-user-commands` do NOT patch, in the reference or here: they run against
//! a container `up` (or `set-up`) already patched, and they report the probe's `PATH` as
//! the login shell produced it.

use anyhow::{Context, Result};
use deacon_core::docker::{Docker, ExecConfig};
use std::collections::HashMap;
use std::path::Path;
use tracing::{debug, warn};

/// Default location for root-owned marker files inside the container. The reference's
/// default for `--container-system-data-folder`.
pub const DEFAULT_CONTAINER_SYSTEM_DATA_FOLDER: &str = "/var/devcontainer";

/// File name of the marker that records that `/etc/profile` has been patched.
pub const ETC_PROFILE_MARKER: &str = ".patchEtcProfileMarker";

/// The edit itself, byte for byte the reference's.
///
/// `((^|\s)PATH=)([^\$]*)$` matches a `PATH=` assignment at the start of a line or after
/// whitespace (`export PATH=…`, an indented `PATH=…` inside an `if`) whose right-hand side
/// runs to the end of the line WITHOUT a `$` — a literal default, not an extension of the
/// inherited value. It becomes `PATH=${PATH:-<literal>}`. An assignment that already
/// mentions a variable (`PATH="$PATH:/x"`) is not touched.
pub const ETC_PROFILE_SED: &str =
    r#"sed -i -E 's/((^|\s)PATH=)([^\$]*)$/\1${PATH:-\3}/g' /etc/profile || true"#;

/// The container system data folder as a POSIX string: the user's
/// `--container-system-data-folder`, else [`DEFAULT_CONTAINER_SYSTEM_DATA_FOLDER`].
///
/// A path inside the container, so it is spelled with `/` whatever the host is; a trailing
/// `/` is dropped so the marker path joins cleanly.
pub fn system_data_folder(configured: Option<&Path>) -> String {
    let folder = configured
        .map(|path| path.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|| DEFAULT_CONTAINER_SYSTEM_DATA_FOLDER.to_string());
    let trimmed = folder.trim_end_matches('/');
    if trimmed.is_empty() {
        // `--container-system-data-folder /` — keep the root rather than an empty string.
        "/".to_string()
    } else {
        trimmed.to_string()
    }
}

/// The marker path for a container system data folder.
pub fn marker_path(system_data_folder: &str) -> String {
    if system_data_folder == "/" {
        format!("/{ETC_PROFILE_MARKER}")
    } else {
        format!("{system_data_folder}/{ETC_PROFILE_MARKER}")
    }
}

/// Quote a string for a POSIX shell as one single-quoted word.
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'\''"#))
}

/// Build the root shell script that patches `/etc/profile` once per container.
///
/// The condition is the reference's marker creation (`test ! -f M && set -o noclobber &&
/// mkdir -p <dir> && { > M ; } 2> /dev/null`): it succeeds only for the invocation that
/// created the marker, and that invocation alone runs [`ETC_PROFILE_SED`]. The `if` makes
/// the "already patched" outcome exit 0, so a non-zero exit from this script always means
/// something actually went wrong.
pub fn build_etc_profile_patch_script(system_data_folder: &str) -> String {
    let marker = sh_quote(&marker_path(system_data_folder));
    let folder = sh_quote(system_data_folder);
    format!(
        "if test ! -f {marker} && set -o noclobber && mkdir -p {folder} && {{ > {marker} ; }} 2> /dev/null; then {ETC_PROFILE_SED}; fi"
    )
}

/// Patch the container's `/etc/profile` the way the reference does, at most once per
/// container (see the module docs).
///
/// Returns `Err` only when the root shell could not be run or failed outright. The
/// callers treat that as best-effort — the reference ignores a failed marker creation and
/// a failed edit alike — and warn rather than abort; [`patch_etc_profile_best_effort`] is
/// that wrapper.
pub async fn patch_etc_profile<D: Docker>(
    docker: &D,
    container_id: &str,
    configured_system_data_folder: Option<&Path>,
) -> Result<()> {
    let folder = system_data_folder(configured_system_data_folder);
    let script = build_etc_profile_patch_script(&folder);
    let exec_config = ExecConfig {
        user: Some("root".to_string()),
        working_dir: None,
        env: HashMap::new(),
        tty: false,
        interactive: false,
        detach: false,
        // Internal plumbing: nothing it prints belongs on deacon's stdout or stderr.
        silent: true,
        stdout_to_stderr: true,
        terminal_size: None,
    };
    let result = docker
        .exec(
            container_id,
            &["/bin/sh".to_string(), "-c".to_string(), script],
            exec_config,
        )
        .await
        .with_context(|| {
            format!(
                "could not run a root shell in container '{container_id}' to patch /etc/profile"
            )
        })?;
    if !result.success {
        anyhow::bail!(
            "the /etc/profile patch exited {} in container '{}' (stderr: {})",
            result.exit_code,
            container_id,
            result.stderr.trim()
        );
    }
    debug!(
        container_id,
        marker = %marker_path(&folder),
        "ensured /etc/profile keeps the container's PATH in login shells"
    );
    Ok(())
}

/// [`patch_etc_profile`], with a failure reported as a warning instead of an error.
///
/// The patch is a fidelity measure, not a precondition: a container whose `/etc` is
/// read-only, or that has no `/bin/sh`, is still usable, only with the login shell's
/// `PATH` — which is exactly what the reference leaves behind in that case.
pub async fn patch_etc_profile_best_effort<D: Docker>(
    docker: &D,
    container_id: &str,
    configured_system_data_folder: Option<&Path>,
) {
    if let Err(error) = patch_etc_profile(docker, container_id, configured_system_data_folder).await
    {
        warn!(
            container_id,
            error = %format!("{error:#}"),
            "could not patch /etc/profile; login shells in this container may replace the container's PATH"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_sed_is_the_reference_s_byte_for_byte() {
        // Copied from @devcontainers/cli 0.92.0 `devContainersSpecCLI.js`, where it is the
        // JS string "sed -i -E 's/((^|\\s)PATH=)([^\\$]*)$/\\1${PATH:-\\3}/g' /etc/profile || true".
        assert_eq!(
            ETC_PROFILE_SED,
            "sed -i -E 's/((^|\\s)PATH=)([^\\$]*)$/\\1${PATH:-\\3}/g' /etc/profile || true"
        );
    }

    #[test]
    fn the_default_folder_is_var_devcontainer() {
        assert_eq!(system_data_folder(None), "/var/devcontainer");
        assert_eq!(
            marker_path(&system_data_folder(None)),
            "/var/devcontainer/.patchEtcProfileMarker"
        );
    }

    #[test]
    fn a_configured_folder_is_used_and_joined_cleanly() {
        let configured = PathBuf::from("/opt/sys-data/");
        let folder = system_data_folder(Some(&configured));
        assert_eq!(folder, "/opt/sys-data");
        assert_eq!(marker_path(&folder), "/opt/sys-data/.patchEtcProfileMarker");
        assert_eq!(system_data_folder(Some(Path::new("/"))), "/");
        assert_eq!(marker_path("/"), "/.patchEtcProfileMarker");
    }

    #[test]
    fn the_script_creates_the_marker_before_editing_and_only_edits_if_it_created_it() {
        let script = build_etc_profile_patch_script("/var/devcontainer");
        assert_eq!(
            script,
            "if test ! -f '/var/devcontainer/.patchEtcProfileMarker' && set -o noclobber \
             && mkdir -p '/var/devcontainer' && { > '/var/devcontainer/.patchEtcProfileMarker' ; } \
             2> /dev/null; then sed -i -E 's/((^|\\s)PATH=)([^\\$]*)$/\\1${PATH:-\\3}/g' \
             /etc/profile || true; fi"
        );
    }

    #[test]
    fn a_folder_with_a_quote_stays_one_shell_word() {
        let script = build_etc_profile_patch_script("/tmp/it's");
        assert!(script.contains(r#"mkdir -p '/tmp/it'\''s'"#), "{script}");
    }

    /// Runs the script under a real `/bin/sh` against a scratch copy of Debian's
    /// `/etc/profile`, rewritten to the scratch path: the edit must produce the
    /// reference's text, and a second run must change nothing. Linux only: the edit is a
    /// GNU `sed -i -E` (BSD `sed` reads `-E` as `-i`'s backup suffix), which is what a
    /// container ships and not what a macOS host does.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_script_patches_debian_s_profile_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profile = dir.path().join("profile");
        let debian = "if [ \"$(id -u)\" -eq 0 ]; then\n  PATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"\nelse\n  PATH=\"/usr/local/bin:/usr/bin:/bin:/usr/local/games:/usr/games\"\nfi\nexport PATH\n";
        std::fs::write(&profile, debian).expect("write profile");
        let folder = dir.path().join("sys").to_string_lossy().to_string();
        let script = build_etc_profile_patch_script(&folder)
            .replace("/etc/profile", &profile.to_string_lossy());

        let run = || {
            let status = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&script)
                .status()
                .expect("run sh");
            assert!(status.success(), "script must exit 0 on every run");
            std::fs::read_to_string(&profile).expect("read profile")
        };

        let first = run();
        assert_eq!(
            first,
            "if [ \"$(id -u)\" -eq 0 ]; then\n  PATH=${PATH:-\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"}\nelse\n  PATH=${PATH:-\"/usr/local/bin:/usr/bin:/bin:/usr/local/games:/usr/games\"}\nfi\nexport PATH\n"
        );
        assert!(Path::new(&marker_path(&folder)).is_file());

        // Simulate an image that re-ships an unpatched file under the same marker: the
        // marker, not the file's content, decides, so a second run leaves it alone.
        std::fs::write(&profile, debian).expect("rewrite profile");
        assert_eq!(run(), debian, "the marker must make the patch run once");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn alpine_s_export_assignment_is_patched_and_an_extension_is_not() {
        let dir = tempfile::tempdir().expect("tempdir");
        let profile = dir.path().join("profile");
        std::fs::write(
            &profile,
            "export PATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"\nPATH=\"$PATH:/opt/x\"\n",
        )
        .expect("write profile");
        let folder = dir.path().join("sys").to_string_lossy().to_string();
        let script = build_etc_profile_patch_script(&folder)
            .replace("/etc/profile", &profile.to_string_lossy());
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .status()
            .expect("run sh");
        assert!(status.success());
        assert_eq!(
            std::fs::read_to_string(&profile).expect("read profile"),
            "export PATH=${PATH:-\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"}\nPATH=\"$PATH:/opt/x\"\n"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_missing_profile_is_not_an_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let folder = dir.path().join("sys").to_string_lossy().to_string();
        let script = build_etc_profile_patch_script(&folder)
            .replace("/etc/profile", &dir.path().join("absent").to_string_lossy());
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .status()
            .expect("run sh");
        assert!(status.success(), "the reference ignores a failed edit");
    }
}
