//! The reference CLI's one-time `/etc/environment` patch (#965), and the one root shell
//! that applies it together with the `/etc/profile` patch (`shared::etc_profile`, #844).
//!
//! `/etc/environment` is read by PAM, so it decides what an SSH or `su -` session into the
//! container starts with. Once per container, as root, the reference appends the
//! container's OWN environment to it: the `Config.Env` that `docker inspect` reports, which
//! is the image's `ENV` (with `PATH`) plus whatever the container was created with
//! (`containerEnv`, `-e`). It never writes `remoteEnv` or `--remote-env` there. deacon does
//! the same, at the same points (`up`, both the single-container and the Compose flow, and
//! `set-up`), with the same marker, so a container either CLI set up is one the other
//! recognizes as already patched.
//!
//! Measured against `@devcontainers/cli` 0.93.0 (`patchEtcEnvironment`, compiled into
//! `dist/spec-node/devContainersSpecCLI.js`, the function that takes
//! `.patchEtcEnvironmentMarker`):
//!
//! - the marker is `<containerSystemDataFolder>/.patchEtcEnvironmentMarker`, the folder
//!   defaulting to `/var/devcontainer` (`--container-system-data-folder`);
//! - the marker is created atomically (`set -o noclobber`) BEFORE the write, and the write
//!   runs only if this invocation created it. Once marked, a container is never written to
//!   again, whatever its `Config.Env` is now;
//! - a failed marker creation (a read-only root filesystem, say) is ignored: nothing is
//!   written and the run goes on;
//! - the write is `cat >> /etc/environment` with a quoted heredoc, so it APPENDS, and the
//!   appended text is a newline followed by one `KEY="VALUE"` line per variable, the value
//!   copied byte for byte: no escaping, and no expansion (see
//!   [`etc_environment_append_text`]);
//! - a failed write after the marker was created FAILS the run (`up` and `set-up` both exit
//!   1 with `Command in container failed: cat >> /etc/environment …`), which is what a
//!   read-only `/etc` beside a writable system data folder does;
//! - it runs as root whoever the remote user is, before the `/etc/profile` patch, the
//!   user-env probe and every lifecycle hook — and in `set-up` even with
//!   `--skip-post-create`;
//! - `exec` and `run-user-commands` do not patch.
//!
//! This patch carries no secret the container does not already expose: `Config.Env` is
//! what `docker inspect` and `/proc/1/environ` show anyway. `remoteEnv` — where users put
//! `${localEnv:TOKEN}`-style secrets because it is NOT baked into the container — never
//! reaches the file. deacon's `set-up` used to write it there (#965).

use anyhow::{Context, Result};
use deacon_core::docker::{Docker, ExecConfig};
use std::collections::HashMap;
use std::path::Path;
use tracing::{debug, warn};

use super::etc_profile::{build_etc_profile_patch_script, system_data_folder};

/// File name of the marker that records that `/etc/environment` has been patched.
pub const ETC_ENVIRONMENT_MARKER: &str = ".patchEtcEnvironmentMarker";

/// The heredoc delimiter, the reference's own.
const HEREDOC_DELIMITER: &str = "etcEnvironmentEOF";

/// The `/etc/environment` marker path for a container system data folder.
pub fn marker_path(system_data_folder: &str) -> String {
    if system_data_folder == "/" {
        format!("/{ETC_ENVIRONMENT_MARKER}")
    } else {
        format!("{system_data_folder}/{ETC_ENVIRONMENT_MARKER}")
    }
}

/// Quote a string for a POSIX shell as one single-quoted word.
fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r#"'\''"#))
}

/// Whether `key` is what JavaScript calls an array index: the canonical decimal spelling
/// of an integer below 2^32 - 1. An object lists such keys first, in numeric order,
/// whatever order they were inserted in.
fn is_js_array_index(key: &str) -> bool {
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    if key.len() > 1 && key.starts_with('0') {
        return false;
    }
    key.parse::<u64>().is_ok_and(|n| n < u64::from(u32::MAX))
}

/// `Config.Env` reduced the way the reference reduces it before writing it out.
///
/// The reference folds the `KEY=VALUE` strings into a JavaScript object (split at the
/// FIRST `=`, an entry without one dropped) and writes `Object.keys` of it. That makes a
/// repeated key keep its FIRST position and its LAST value, and puts any array-index key
/// (`"0"`, `"42"`) ahead of the rest in numeric order — both reproduced here so the file
/// is the same byte for byte.
pub fn reference_env_order(config_env: &[String]) -> Vec<(String, String)> {
    let mut ordered: Vec<(String, String)> = Vec::new();
    let mut position: HashMap<String, usize> = HashMap::new();
    for entry in config_env {
        let Some((key, value)) = entry.split_once('=') else {
            continue;
        };
        match position.get(key) {
            Some(&index) => ordered[index].1 = value.to_string(),
            None => {
                position.insert(key.to_string(), ordered.len());
                ordered.push((key.to_string(), value.to_string()));
            }
        }
    }
    let (mut indices, rest): (Vec<_>, Vec<_>) = ordered
        .into_iter()
        .partition(|(key, _)| is_js_array_index(key));
    indices.sort_by_key(|(key, _)| key.parse::<u64>().unwrap_or(u64::MAX));
    indices.extend(rest);
    indices
}

/// The text the reference appends to `/etc/environment`: a newline, then `KEY="VALUE"` and
/// a newline for each variable.
///
/// The value is NOT escaped. The reference interpolates it into the heredoc as it is, so a
/// `"` in a value stays a bare `"` and a `$` stays a `$` (the heredoc is quoted, so the
/// shell expands nothing). Escaping here would be kinder to PAM and would make the file
/// differ from the reference's.
pub fn etc_environment_append_text(env: &[(String, String)]) -> String {
    let mut text = String::new();
    for (key, value) in env {
        text.push('\n');
        text.push_str(key);
        text.push_str("=\"");
        text.push_str(value);
        text.push('"');
    }
    text.push('\n');
    text
}

/// Build the root shell script that patches `/etc/environment` once per container.
///
/// The condition is the reference's marker creation (`test ! -f M && set -o noclobber &&
/// mkdir -p <dir> && { > M ; } 2> /dev/null`), and the body is its write, verbatim:
/// `cat >> /etc/environment <<'etcEnvironmentEOF'` followed by
/// [`etc_environment_append_text`] and the delimiter. The `if` makes "already patched" and
/// "could not create the marker" exit 0, so the script's status is the write's.
pub fn build_etc_environment_patch_script(
    system_data_folder: &str,
    env: &[(String, String)],
) -> String {
    let marker = sh_quote(&marker_path(system_data_folder));
    let folder = sh_quote(system_data_folder);
    let text = etc_environment_append_text(env);
    format!(
        "if test ! -f {marker} && set -o noclobber && mkdir -p {folder} && {{ > {marker} ; }} 2> /dev/null; then cat >> /etc/environment <<'{HEREDOC_DELIMITER}'\n{text}{HEREDOC_DELIMITER}\nfi"
    )
}

/// The one root script `up` and `set-up` run: the `/etc/environment` patch, then the
/// `/etc/profile` patch (the reference's order), exiting with the `/etc/environment`
/// write's status. The `/etc/profile` edit ignores its own failure, as the reference's does.
///
/// One `docker exec` for both, so the patches cost a warm `up` no more engine calls than
/// the `/etc/profile` patch alone did.
pub fn build_etc_patches_script(system_data_folder: &str, config_env: &[String]) -> String {
    let env = reference_env_order(config_env);
    format!(
        "{}\n__deacon_etc_environment_status=$?\n{}\nexit $__deacon_etc_environment_status\n",
        build_etc_environment_patch_script(system_data_folder, &env),
        build_etc_profile_patch_script(system_data_folder),
    )
}

/// Apply the reference's `/etc/environment` and `/etc/profile` patches to a container, as
/// root, at most once each per container (see the module docs).
///
/// `config_env` is the container's `Config.Env` as the runtime reports it
/// (`ContainerInfo::env_list`), in that order.
///
/// Returns `Err` when the `/etc/environment` write itself failed — the marker was created,
/// the append was not — because the reference fails the run there. A root shell that could
/// not be run at all is only warned about: the patches are a fidelity measure, and an image
/// with no `/bin/sh` is still usable through `docker exec` without them.
pub async fn apply_etc_patches<D: Docker>(
    docker: &D,
    container_id: &str,
    configured_system_data_folder: Option<&Path>,
    config_env: &[String],
) -> Result<()> {
    let folder = system_data_folder(configured_system_data_folder);
    let script = build_etc_patches_script(&folder, config_env);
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
    let result = match docker
        .exec(
            container_id,
            &["/bin/sh".to_string(), "-c".to_string(), script],
            exec_config,
        )
        .await
    {
        Ok(result) => result,
        Err(error) => {
            warn!(
                container_id,
                error = %format!("{error:#}"),
                "could not run a root shell to patch /etc/environment and /etc/profile; \
                 login shells in this container may not see the container's environment"
            );
            return Ok(());
        }
    };
    // 126 and 127 are the runtime's own "could not run /bin/sh"; the script cannot exit
    // with either (its status is `cat`'s, and a missing `cat` beside a working `sh` is not
    // an image anyone ships).
    if result.exit_code == 126 || result.exit_code == 127 {
        warn!(
            container_id,
            exit_code = result.exit_code,
            stderr = %result.stderr.trim(),
            "no root shell to patch /etc/environment and /etc/profile with; skipping both"
        );
        return Ok(());
    }
    if !result.success {
        anyhow::bail!(
            "could not append the container's environment to /etc/environment in container \
             '{}' (exit {}): {}",
            container_id,
            result.exit_code,
            result.stderr.trim()
        );
    }
    debug!(
        container_id,
        environment_marker = %marker_path(&folder),
        profile_marker = %super::etc_profile::marker_path(&folder),
        "ensured /etc/environment and /etc/profile carry the container's environment"
    );
    Ok(())
}

/// [`apply_etc_patches`] for a container that has to be inspected first, with the
/// inspect's failure carried as context.
pub async fn inspect_and_apply_etc_patches<D: Docker>(
    docker: &D,
    container_id: &str,
    configured_system_data_folder: Option<&Path>,
) -> Result<Option<deacon_core::docker::ContainerInfo>> {
    let inspect = docker
        .inspect_container(container_id)
        .await
        .with_context(|| format!("could not inspect container '{container_id}'"))?;
    let config_env = inspect
        .as_ref()
        .map(|info| info.env_list.as_slice())
        .unwrap_or_default();
    apply_etc_patches(
        docker,
        container_id,
        configured_system_data_folder,
        config_env,
    )
    .await?;
    Ok(inspect)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_marker_is_the_reference_s() {
        assert_eq!(
            marker_path("/var/devcontainer"),
            "/var/devcontainer/.patchEtcEnvironmentMarker"
        );
        assert_eq!(marker_path("/"), "/.patchEtcEnvironmentMarker");
    }

    #[test]
    fn the_appended_text_is_a_blank_line_then_one_quoted_line_per_variable() {
        // MEASURED at oracle 0.93.0 on `alpine:3.20` with `containerEnv.CE` (`cat -A`):
        // `$`, `CE="ce"$`, `PATH="/usr/local/sbin:…:/bin"$`.
        let env = reference_env_order(&strings(&[
            "CE=ce",
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        ]));
        assert_eq!(
            etc_environment_append_text(&env),
            "\nCE=\"ce\"\nPATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"\n"
        );
    }

    #[test]
    fn an_empty_environment_still_appends_the_newline() {
        assert_eq!(etc_environment_append_text(&[]), "\n");
    }

    #[test]
    fn values_are_copied_verbatim_without_escaping() {
        // MEASURED at oracle 0.93.0: `containerEnv.QUO = a"b c$HOME\x` lands as
        // `QUO="a"b c$HOME\x"` — no escaping, no expansion.
        let env = reference_env_order(&strings(&[r#"QUO=a"b c$HOME\x"#]));
        assert_eq!(
            etc_environment_append_text(&env),
            "\nQUO=\"a\"b c$HOME\\x\"\n"
        );
    }

    #[test]
    fn a_value_is_split_at_the_first_equals_sign() {
        let env = reference_env_order(&strings(&["OPTS=a=b=c", "EMPTY="]));
        assert_eq!(
            env,
            vec![
                ("OPTS".to_string(), "a=b=c".to_string()),
                ("EMPTY".to_string(), String::new()),
            ]
        );
    }

    #[test]
    fn an_entry_without_an_equals_sign_is_dropped() {
        let env = reference_env_order(&strings(&["NOEQUALS", "A=1"]));
        assert_eq!(env, vec![("A".to_string(), "1".to_string())]);
    }

    #[test]
    fn a_repeated_key_keeps_its_first_position_and_its_last_value() {
        let env = reference_env_order(&strings(&["A=1", "B=2", "A=3"]));
        assert_eq!(
            env,
            vec![
                ("A".to_string(), "3".to_string()),
                ("B".to_string(), "2".to_string()),
            ]
        );
    }

    #[test]
    fn array_index_keys_come_first_in_numeric_order_as_in_a_javascript_object() {
        let env = reference_env_order(&strings(&["Z=z", "10=ten", "01=lead", "2=two", "A=a"]));
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["2", "10", "Z", "01", "A"]);
        assert!(!is_js_array_index("4294967295"));
        assert!(is_js_array_index("4294967294"));
        assert!(is_js_array_index("0"));
    }

    #[test]
    fn the_environment_script_is_the_reference_s_marker_then_its_heredoc() {
        let env = reference_env_order(&strings(&["FOO=bar"]));
        assert_eq!(
            build_etc_environment_patch_script("/var/devcontainer", &env),
            "if test ! -f '/var/devcontainer/.patchEtcEnvironmentMarker' && set -o noclobber \
             && mkdir -p '/var/devcontainer' && { > '/var/devcontainer/.patchEtcEnvironmentMarker' ; } \
             2> /dev/null; then cat >> /etc/environment <<'etcEnvironmentEOF'\n\nFOO=\"bar\"\netcEnvironmentEOF\nfi"
        );
    }

    #[test]
    fn the_combined_script_patches_environment_before_profile_and_exits_with_the_write() {
        let script = build_etc_patches_script("/var/devcontainer", &strings(&["A=1"]));
        let environment = script
            .find(".patchEtcEnvironmentMarker")
            .expect("environment marker");
        let profile = script
            .find(".patchEtcProfileMarker")
            .expect("profile marker");
        assert!(environment < profile, "{script}");
        assert!(
            script.ends_with("exit $__deacon_etc_environment_status\n"),
            "{script}"
        );
    }

    #[test]
    fn a_folder_with_a_quote_stays_one_shell_word() {
        let script = build_etc_environment_patch_script("/tmp/it's", &[]);
        assert!(script.contains(r#"mkdir -p '/tmp/it'\''s'"#), "{script}");
    }

    /// Run the combined script under a real `/bin/sh` against scratch files: the first run
    /// appends the reference's text after the existing content, a second run (marker
    /// present) changes nothing, and nothing that is not in `Config.Env` is written.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_script_appends_once_and_only_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let environment = dir.path().join("environment");
        let profile = dir.path().join("profile");
        std::fs::write(&environment, "EXISTING=1").expect("write environment");
        std::fs::write(&profile, "export PATH=\"/bin\"\n").expect("write profile");
        let folder = dir.path().join("sys").to_string_lossy().to_string();
        let script = build_etc_patches_script(
            &folder,
            &strings(&["FOO=bar", "PATH=/usr/bin:/bin", "Q=a\"b$HOME"]),
        )
        .replace("/etc/environment", &environment.to_string_lossy())
        .replace("/etc/profile", &profile.to_string_lossy());
        let run = || {
            let status = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&script)
                .status()
                .expect("run sh");
            assert!(status.success(), "script must exit 0 on every run");
            std::fs::read_to_string(&environment).expect("read environment")
        };
        let expected = "EXISTING=1\nFOO=\"bar\"\nPATH=\"/usr/bin:/bin\"\nQ=\"a\"b$HOME\"\n";
        assert_eq!(run(), expected);
        assert!(Path::new(&marker_path(&folder)).is_file());
        assert_eq!(
            std::fs::read_to_string(&profile).expect("read profile"),
            "export PATH=${PATH:-\"/bin\"}\n",
            "the same script must also apply the /etc/profile patch"
        );
        assert_eq!(run(), expected, "the marker must make the write run once");
    }

    /// A system data folder that cannot be created means no marker and no write, and the
    /// script still succeeds: the reference ignores a failed marker creation.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_uncreatable_marker_skips_the_write_quietly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let environment = dir.path().join("environment");
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, "a file, not a directory").expect("write blocker");
        let folder = blocker.join("sys").to_string_lossy().to_string();
        let script = build_etc_patches_script(&folder, &strings(&["FOO=bar"]))
            .replace("/etc/environment", &environment.to_string_lossy())
            .replace(
                "/etc/profile",
                &dir.path().join("profile").to_string_lossy(),
            );
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .status()
            .expect("run sh");
        assert!(status.success());
        assert!(
            !environment.exists(),
            "nothing may be written without a marker"
        );
    }

    /// The marker was created but the write failed: the script fails, as the reference's
    /// `up` and `set-up` do.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_failed_write_after_the_marker_fails_the_script() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A directory where the file should be: `cat >>` cannot open it, even as root.
        let environment = dir.path().join("environment");
        std::fs::create_dir(&environment).expect("mkdir");
        let folder = dir.path().join("sys").to_string_lossy().to_string();
        let script = build_etc_patches_script(&folder, &strings(&["FOO=bar"]))
            .replace("/etc/environment", &environment.to_string_lossy())
            .replace(
                "/etc/profile",
                &dir.path().join("profile").to_string_lossy(),
            );
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .stderr(std::process::Stdio::null())
            .status()
            .expect("run sh");
        assert!(!status.success());
        assert!(Path::new(&marker_path(&folder)).is_file());
    }
}
