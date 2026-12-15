//! The BuildKit platform arguments a Dockerfile's `FROM` and `USER` resolve
//! against before anything is built (#812).
//!
//! BuildKit predefines `BUILDPLATFORM`, `BUILDOS`, `BUILDARCH`, `BUILDVARIANT`,
//! `TARGETPLATFORM`, `TARGETOS`, `TARGETARCH` and `TARGETVARIANT` in the global
//! scope, so `FROM base-${TARGETARCH}` names a real stage at build time. deacon
//! resolves the base image and the Dockerfile's user statically, BEFORE the
//! build — for `devcontainer.metadata` and the Feature-install users — and
//! without these the same line resolved to `base-`, a stage that does not exist.
//!
//! The map's keys and values are the reference's own, read from the compiled
//! `@devcontainers/cli` 0.92.0 bundle (`dist/spec-node/devContainersSpecCLI.js`,
//! `internalGetImageBuildInfoFromDockerfile`, since PR #1169 / v0.85.0):
//!
//! ```text
//! BUILDPLATFORM:  [build.os, build.arch, build.variant].filter(Boolean).join("/")
//! BUILDOS:        build.os          BUILDARCH: build.arch
//! BUILDVARIANT:   build.variant ?? ""
//! TARGETPLATFORM / TARGETOS / TARGETARCH / TARGETVARIANT: the same over target
//! ```
//!
//! The TARGET platform is the reference's too: `build --platform` split on its
//! first two `/` ([`PlatformInfo::from_buildx_platform`]), otherwise the build
//! platform.
//!
//! The BUILD platform is where deacon deliberately departs. The reference takes it
//! from the Node process — `{os: process.platform (win32→windows), arch:
//! process.arch (x64→amd64)}` — which is the CLI HOST, not the engine. On a local
//! Linux engine the two agree; on Docker Desktop for macOS the reference reports
//! `darwin` while BuildKit builds `linux`. deacon asks the SELECTED runtime's
//! engine ([`crate::docker::CliRuntime::engine_platform_output`]), so the values are
//! the ones BuildKit itself will use. A probe that cannot answer is an error, never
//! a guess from `std::env::consts`.

use crate::docker::CliRuntime;
use crate::errors::{DockerError, Result};
use std::collections::HashMap;
use tracing::debug;

/// One side of the platform pair: `os/arch[/variant]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformInfo {
    pub os: String,
    pub arch: String,
    pub variant: Option<String>,
}

impl PlatformInfo {
    /// Parse the engine's `<os>/<arch>` report
    /// ([`CliRuntime::engine_platform_output`]). Anything else — empty, a missing
    /// half, extra segments — is an error rather than a partial answer.
    pub fn from_engine_report(report: &str) -> Result<Self> {
        let report = report.trim();
        match report.split_once('/') {
            Some((os, arch)) if is_platform_word(os) && is_platform_word(arch) => Ok(Self {
                os: os.to_string(),
                arch: arch.to_string(),
                variant: None,
            }),
            _ => Err(DockerError::CLIError(format!(
                "Could not read the engine's build platform: expected `<os>/<arch>`, got `{report}`"
            ))
            .into()),
        }
    }

    /// The reference's split of `build --platform`, ported exactly: the text
    /// before the first `/` is the OS, up to the second `/` the architecture, and
    /// the rest the variant.
    ///
    /// It is a split, not a parser, and is kept one on purpose so the map matches
    /// what the reference builds. A multi-platform value (`linux/amd64,linux/arm64`)
    /// therefore yields arch `amd64,linux` and variant `arm64` there as here — a
    /// multi-platform build has no single `TARGETARCH` for a static resolution to
    /// use. A value with no `/` follows JavaScript's `slice(0, -1)`: the OS is the
    /// text minus its last character and the architecture is the whole text.
    pub fn from_buildx_platform(platform: &str) -> Self {
        let Some(first) = platform.find('/') else {
            let mut os = platform.chars();
            os.next_back();
            return Self {
                os: os.as_str().to_string(),
                arch: platform.to_string(),
                variant: None,
            };
        };
        let os = platform[..first].to_string();
        let rest = &platform[first + 1..];
        match rest.find('/') {
            Some(second) => Self {
                os,
                arch: rest[..second].to_string(),
                variant: Some(rest[second + 1..].to_string()),
            },
            None => Self {
                os,
                arch: rest.to_string(),
                variant: None,
            },
        }
    }

    /// `[os, arch, variant].filter(Boolean).join("/")`.
    fn joined(&self) -> String {
        [
            Some(self.os.as_str()),
            Some(self.arch.as_str()),
            self.variant.as_deref(),
        ]
        .into_iter()
        .flatten()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/")
    }
}

/// A GOOS/GOARCH word. Rejects the empty string, a further `/`, and the
/// `<no value>` a Go template prints for a field the engine did not report.
fn is_platform_word(word: &str) -> bool {
    !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// The eight global build arguments, keyed and valued as the reference builds
/// them from a build and a target platform.
pub fn global_buildx_args(build: &PlatformInfo, target: &PlatformInfo) -> HashMap<String, String> {
    let mut args = HashMap::with_capacity(8);
    for (prefix, platform) in [("BUILD", build), ("TARGET", target)] {
        args.insert(format!("{prefix}PLATFORM"), platform.joined());
        args.insert(format!("{prefix}OS"), platform.os.clone());
        args.insert(format!("{prefix}ARCH"), platform.arch.clone());
        args.insert(
            format!("{prefix}VARIANT"),
            platform.variant.clone().unwrap_or_default(),
        );
    }
    args
}

/// Ask the selected runtime's engine for its platform once, and build the map a
/// Dockerfile's `FROM` / `USER` resolve against. `buildx_platform` is the user's
/// `build --platform`, when there is one; it sets the TARGET side only.
pub async fn resolve_global_buildx_args(
    runtime: &CliRuntime,
    buildx_platform: Option<&str>,
) -> Result<HashMap<String, String>> {
    let report = runtime.engine_platform_output().await?;
    let build = PlatformInfo::from_engine_report(&report)?;
    let target = match buildx_platform {
        Some(platform) => PlatformInfo::from_buildx_platform(platform),
        None => build.clone(),
    };
    debug!(?build, ?target, "Resolved the BuildKit platform arguments");
    Ok(global_buildx_args(&build, &target))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(os: &str, arch: &str, variant: Option<&str>) -> PlatformInfo {
        PlatformInfo {
            os: os.into(),
            arch: arch.into(),
            variant: variant.map(Into::into),
        }
    }

    #[test]
    fn engine_reports_parse_as_os_and_arch() {
        // What `docker version --format '{{.Server.Os}}/{{.Server.Arch}}'` and
        // `podman info --format '{{.Host.OS}}/{{.Host.Arch}}'` print.
        assert_eq!(
            PlatformInfo::from_engine_report("linux/amd64\n").unwrap(),
            p("linux", "amd64", None)
        );
        assert_eq!(
            PlatformInfo::from_engine_report("linux/arm64").unwrap(),
            p("linux", "arm64", None)
        );
        assert_eq!(
            PlatformInfo::from_engine_report("windows/amd64\r\n").unwrap(),
            p("windows", "amd64", None)
        );
    }

    #[test]
    fn malformed_engine_reports_are_errors_not_guesses() {
        for bad in [
            "",
            "linux",
            "/amd64",
            "linux/",
            "linux/arm/v7",
            "<no value>/<no value>",
        ] {
            let err = PlatformInfo::from_engine_report(bad).unwrap_err();
            assert!(
                err.to_string().contains("build platform"),
                "{bad:?}: unexpected error {err}"
            );
        }
    }

    #[test]
    fn buildx_platform_splits_as_the_reference_does() {
        assert_eq!(
            PlatformInfo::from_buildx_platform("linux/arm64"),
            p("linux", "arm64", None)
        );
        assert_eq!(
            PlatformInfo::from_buildx_platform("linux/arm/v7"),
            p("linux", "arm", Some("v7"))
        );
        // The reference's degenerate cases, kept so the map is the one it builds.
        assert_eq!(
            PlatformInfo::from_buildx_platform("linux/amd64,linux/arm64"),
            p("linux", "amd64,linux", Some("arm64"))
        );
        assert_eq!(
            PlatformInfo::from_buildx_platform("linux"),
            p("linu", "linux", None)
        );
    }

    #[test]
    fn the_map_carries_the_reference_keys_and_values() {
        let args = global_buildx_args(&p("linux", "amd64", None), &p("linux", "arm", Some("v7")));
        let want: HashMap<String, String> = [
            ("BUILDPLATFORM", "linux/amd64"),
            ("BUILDOS", "linux"),
            ("BUILDARCH", "amd64"),
            ("BUILDVARIANT", ""),
            ("TARGETPLATFORM", "linux/arm/v7"),
            ("TARGETOS", "linux"),
            ("TARGETARCH", "arm"),
            ("TARGETVARIANT", "v7"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        assert_eq!(args, want);
    }

    #[test]
    fn an_empty_variant_is_dropped_from_the_platform_but_kept_as_the_variant() {
        // `filter(Boolean)` drops "", and `variant ?? ""` keeps it as "".
        let args = global_buildx_args(
            &p("linux", "amd64", None),
            &PlatformInfo::from_buildx_platform("linux/arm/"),
        );
        assert_eq!(args["TARGETPLATFORM"], "linux/arm");
        assert_eq!(args["TARGETVARIANT"], "");
    }

    /// Write a fake runtime that logs its argv and answers `answer` (or fails).
    #[cfg(unix)]
    fn fake_runtime(dir: &std::path::Path, answer: Option<&str>) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let log = dir.join("argv");
        let script = dir.join("fake-runtime");
        let tail = match answer {
            Some(a) => format!("printf '%s\\n' '{a}'\nexit 0\n"),
            None => "echo 'Cannot connect to the Docker daemon' >&2\nexit 1\n".to_string(),
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" > {}\n{tail}",
                log.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    /// The probe asks the SELECTED runtime with the command its flavor answers,
    /// and `--platform` sets the target side only.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_probe_asks_the_selected_runtime_and_platform_sets_only_the_target() {
        use crate::docker::RuntimeFlavor;
        let dir = tempfile::tempdir().unwrap();
        let script = fake_runtime(dir.path(), Some("linux/arm64"));
        let path = script.to_string_lossy().into_owned();

        let docker = CliRuntime::with_runtime_path_and_flavor(path.clone(), RuntimeFlavor::Docker);
        let args = resolve_global_buildx_args(&docker, Some("linux/amd64"))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("argv"))
                .unwrap()
                .trim(),
            "version --format {{.Server.Os}}/{{.Server.Arch}}"
        );
        assert_eq!(args["BUILDPLATFORM"], "linux/arm64");
        assert_eq!(args["TARGETPLATFORM"], "linux/amd64");
        assert_eq!(args["TARGETARCH"], "amd64");

        let podman = CliRuntime::with_runtime_path_and_flavor(path, RuntimeFlavor::Podman);
        let args = resolve_global_buildx_args(&podman, None).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("argv"))
                .unwrap()
                .trim(),
            "info --format {{.Host.OS}}/{{.Host.Arch}}"
        );
        assert_eq!(args["BUILDARCH"], "arm64");
        assert_eq!(
            args["TARGETARCH"], "arm64",
            "no --platform: target is the build platform"
        );
    }

    /// An engine that cannot answer is an error — never a guess from the host.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_engine_that_cannot_answer_fails_the_probe() {
        let dir = tempfile::tempdir().unwrap();
        let script = fake_runtime(dir.path(), None);
        let runtime = CliRuntime::with_runtime_path(script.to_string_lossy().into_owned());
        let err = resolve_global_buildx_args(&runtime, None)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("Cannot connect"),
            "unexpected error: {err}"
        );
    }
}
