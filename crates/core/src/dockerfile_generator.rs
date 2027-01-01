//! Dockerfile generation for feature installation using BuildKit
//!
//! This module generates Dockerfiles that install DevContainer features during
//! the image build phase using Docker BuildKit's mount capabilities. This approach
//! provides proper layer caching and follows the DevContainer specification.

use crate::build::BuildOptions;
use crate::errors::{FeatureError, Result};
use crate::features::{InstallationPlan, OptionValue, ResolvedFeature};
use indexmap::IndexMap;
use std::collections::HashMap;
use std::path::Path;
use tracing::{debug, instrument};

/// Build context name for feature content source
/// This name is used in both the Dockerfile generation and build arguments
const FEATURE_CONTENT_SOURCE: &str = "dev_containers_feature_content_source";

/// Build context name carrying the corporate-CA bundle + install script for
/// build-time host-CA injection (016). Mirrors [`FEATURE_CONTENT_SOURCE`].
pub const HOST_CA_BUILD_CONTEXT: &str = "deacon_ca_source";

/// In-build mount target for [`HOST_CA_BUILD_CONTEXT`]. The context dir holds
/// `host-ca.crt` (the PEM bundle) and `install.sh` (the shared install script).
/// Public so the caller staging the context references the same path.
pub const HOST_CA_MOUNT_TARGET: &str = "/tmp/deacon-ca";

/// The deterministic CA-install `RUN` step emitted before the feature loop when
/// build-time host-CA injection is enabled. Byte-stable text; the per-build
/// determinism + cache-busting comes from the mounted bundle/script content
/// (BuildKit hashes the bind mount), exactly like the feature mounts.
fn host_ca_run_step() -> String {
    format!(
        "# Host-CA injection (016): install the corporate CA before any feature install.\n\
         RUN --mount=type=bind,from={ctx},target={target} \\\n    \
         sh {target}/install.sh\n\n",
        ctx = HOST_CA_BUILD_CONTEXT,
        target = HOST_CA_MOUNT_TARGET,
    )
}

/// How Feature content reaches the build.
///
/// deacon has always used a BuildKit additional build context, which is the only
/// mechanism the reference uses when BuildKit >= 0.8.0 is available. It is not the
/// only one the reference HAS: when build contexts are unavailable it stages the
/// same content through an ordinary image and `COPY --from=`, and two real
/// configurations reach that path (#719) — a Compose Feature build under podman,
/// which runs its provider with `DOCKER_BUILDKIT=0`, and `--buildkit never`.
///
/// The two modes differ in more than the copy verb, which is why this is an enum
/// rather than a bool on the call site: the image mode also emits a `FROM … AS
/// dev_containers_feature_content_source` stage and must NOT pass
/// `--build-context`, and the content survives into the image because there is no
/// bind mount to unmount.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FeatureContentSource {
    /// A BuildKit additional build context. Requires BuildKit >= 0.8.0.
    #[default]
    BuildContext,
    /// An image holding the content under `/tmp/build-features/`, referenced by
    /// `COPY --from=`. Works on the classic builder. The caller builds it.
    Image(String),
}

/// Configuration for Dockerfile generation
#[derive(Debug, Clone)]
pub struct DockerfileConfig {
    /// Base image to extend
    pub base_image: String,
    /// Target stage name
    pub target_stage: String,
    /// Directory where features are downloaded on the host
    pub features_source_dir: String,
    /// Spec-required env vars surfaced to every feature's `install.sh`
    /// (`_REMOTE_USER`, `_REMOTE_USER_HOME`, `_CONTAINER_USER`,
    /// `_CONTAINER_USER_HOME`). Populated by the caller from the resolved
    /// devcontainer.json. Per the [features spec](https://containers.dev/implementors/features/#installation-environment)
    /// these MUST be available; missing ones default to empty strings so
    /// install scripts can branch on `${_REMOTE_USER:-}` (#89).
    pub feature_install_env: FeatureInstallEnv,
    /// When `Some(dir)`, build-time host-CA injection is enabled (016): the
    /// generator emits a deterministic CA-install `RUN` step before the feature
    /// loop, and [`DockerfileGenerator::generate_build_args`] passes
    /// `--build-context deacon_ca_source=<dir>`. `dir` holds `host-ca.crt` and
    /// `install.sh`. `None` ⇒ no build-time injection (output unchanged).
    pub host_ca_build_context: Option<String>,
    /// The CONFIGURATION's own `containerEnv`, baked into the produced image as
    /// `ENV` lines emitted LAST — after every Feature's install `RUN` and after
    /// every Feature's own `containerEnv` (#641).
    ///
    /// Last is the whole point: it is what makes the configuration win where a
    /// Feature declares the same name. Without it a `build` hands out an image
    /// missing the variables its author configured and carrying a Feature's
    /// value for the ones they overrode — invisible in the result document,
    /// since `outcome: success` is unaffected.
    ///
    /// Authored order is preserved (`IndexMap`), matching the reference CLI's
    /// `Object.keys` iteration.
    pub config_container_env: IndexMap<String, String>,
    /// How Feature content reaches the build. See [`FeatureContentSource`].
    pub feature_content: FeatureContentSource,
}

/// The four well-known env vars the features spec guarantees to every
/// `install.sh`. See [`DockerfileConfig::feature_install_env`].
#[derive(Debug, Clone, Default)]
pub struct FeatureInstallEnv {
    /// `_REMOTE_USER` — the user lifecycle commands run as.
    pub remote_user: Option<String>,
    /// `_REMOTE_USER_HOME` — that user's home directory.
    pub remote_user_home: Option<String>,
    /// `_CONTAINER_USER` — the container's default user.
    pub container_user: Option<String>,
    /// `_CONTAINER_USER_HOME` — that user's home directory.
    pub container_user_home: Option<String>,
    /// The user the IMAGE itself runs as — the Dockerfile's own `USER`, else the
    /// base image's baked-in one. Distinct from [`Self::container_user`], which
    /// the configuration's `containerUser` can override: this is the user the
    /// Feature-install stage must RESTORE after doing its work as root, and the
    /// reference restores the image's user rather than the configured one
    /// (`_DEV_CONTAINERS_IMAGE_USER`, #685).
    pub image_user: Option<String>,
}

impl FeatureInstallEnv {
    /// Resolve the four env vars from the user-provided config values.
    ///
    /// Spec rules (mirrors upstream `@devcontainers/cli`):
    /// - `_REMOTE_USER` defaults to `_CONTAINER_USER` when not specified.
    /// - `_CONTAINER_USER` defaults to the image's `USER` (caller is
    ///   responsible for passing it in via `image_user`; we never assume
    ///   `"root"` here so callers that can't inspect the image surface
    ///   the gap rather than guessing).
    /// - `_*_HOME` defaults to `/root` for `root`, `/home/<user>`
    ///   otherwise. Callers that know the actual home dir from
    ///   `getent passwd` may pass it directly.
    pub fn resolve(
        remote_user: Option<&str>,
        container_user: Option<&str>,
        image_user: Option<&str>,
    ) -> Self {
        let container = container_user.or(image_user);
        let remote = remote_user.or(container);

        let home_for = |u: Option<&str>| -> Option<String> {
            u.map(|name| {
                if name == "root" {
                    "/root".to_string()
                } else {
                    format!("/home/{}", name)
                }
            })
        };

        Self {
            remote_user: remote.map(String::from),
            remote_user_home: home_for(remote),
            container_user: container.map(String::from),
            container_user_home: home_for(container),
            image_user: image_user.map(String::from),
        }
    }
}

impl Default for DockerfileConfig {
    fn default() -> Self {
        Self {
            base_image: String::new(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: String::new(),
            feature_install_env: FeatureInstallEnv::default(),
            host_ca_build_context: None,
            config_container_env: IndexMap::new(),
            feature_content: FeatureContentSource::default(),
        }
    }
}

/// A shell expression that resolves `user`'s home directory from the image's own
/// passwd database, for embedding in a `RUN`.
///
/// This is the reference's own construction (`containerFeatures.ts` at v0.87.0),
/// and its shape is load-bearing in two ways. It prefers `getent` but falls back
/// to reading `/etc/passwd`, because busybox images have no `getent` at all — the
/// case upstream's `getEntPasswd` tests pin first. And it matches a passwd line by
/// NAME or by UID, so a numeric `remoteUser` resolves too.
///
/// An unknown user yields the empty string, which is what the reference yields;
/// callers already emit empty values for the other spec variables rather than
/// omitting them, so `${_REMOTE_USER_HOME:-}` behaves consistently.
///
/// The user name is single-quoted with embedded quotes escaped: it comes from
/// configuration and reaches a shell.
fn passwd_home_lookup(user: Option<&str>) -> String {
    let Some(user) = user.filter(|u| !u.is_empty()) else {
        return String::new();
    };
    // Both halves are single-quoted with embedded quotes escaped: the name comes
    // from configuration and reaches a shell. The regex metacharacters a name
    // could still contain are NOT escaped, matching the reference exactly — the
    // pattern is its `^<user>|^[^:]*:[^:]*:<user>:` verbatim, and diverging here
    // would change which passwd lines match.
    let name = shell_single_quote(user);
    let pattern = shell_single_quote(&format!("^{user}|^[^:]*:[^:]*:{user}:"));
    format!(
        "$( (command -v getent >/dev/null 2>&1 && getent passwd {name} || grep -E {pattern} /etc/passwd || true) | cut -d: -f6)"
    )
}

/// Wrap `value` in single quotes, escaping any it contains, so it survives as one
/// shell word.
fn shell_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Generates a Dockerfile for installing features using BuildKit
#[derive(Debug)]
pub struct DockerfileGenerator {
    config: DockerfileConfig,
}

impl DockerfileGenerator {
    /// Create a new Dockerfile generator
    pub fn new(config: DockerfileConfig) -> Self {
        Self { config }
    }

    /// `FROM <content image> AS dev_containers_feature_content_source`, or empty.
    ///
    /// In image mode the stage the `COPY --from=` lines name has to exist in the
    /// same document. In build-context mode BuildKit supplies it and emitting a
    /// stage would shadow the context with an empty one.
    fn feature_content_stage(&self) -> String {
        match &self.config.feature_content {
            FeatureContentSource::BuildContext => String::new(),
            FeatureContentSource::Image(image) => {
                format!("FROM {} AS {}\n\n", image, FEATURE_CONTENT_SOURCE)
            }
        }
    }

    /// Generate a complete Dockerfile for feature installation
    #[instrument(skip(self, plan))]
    pub fn generate(&self, plan: &InstallationPlan) -> Result<String> {
        debug!(
            "Generating Dockerfile for {} features across {} levels",
            plan.len(),
            plan.levels.len()
        );

        let mut dockerfile = String::new();

        // Build argument for base image
        dockerfile.push_str(&format!(
            "ARG _DEV_CONTAINERS_BASE_IMAGE={}\n\n",
            self.config.base_image
        ));

        dockerfile.push_str(&self.feature_content_stage());

        // FROM stage
        dockerfile.push_str(&format!(
            "FROM ${{_DEV_CONTAINERS_BASE_IMAGE}} AS {}\n\n",
            self.config.target_stage
        ));

        dockerfile.push_str(&self.become_root_line());

        // Create temporary directory for features
        dockerfile.push_str("RUN mkdir -p /tmp/dev-container-features\n\n");

        // Host-CA injection (016, T037): install the corporate CA into the
        // distro trust store BEFORE any feature `install.sh` RUN-mount, so
        // feature network calls trust the proxy CA. Deterministic + cache-keyed
        // on the mounted bundle content (FR-017).
        if self.config.host_ca_build_context.is_some() {
            dockerfile.push_str(&host_ca_run_step());
        }

        // Install features level by level
        let mut install_index = 0usize;
        for (level_idx, level) in plan.levels.iter().enumerate() {
            dockerfile.push_str(&format!("# Level {}: Installing features\n", level_idx));

            for &feature_index in level {
                let feature =
                    plan.feature_at(feature_index)
                        .ok_or_else(|| FeatureError::NotFound {
                            path: format!("Feature #{} in installation plan", feature_index),
                        })?;

                dockerfile.push_str(&self.generate_feature_install_command(
                    feature,
                    level_idx,
                    install_index,
                )?);
                install_index += 1;
            }

            dockerfile.push('\n');
        }

        dockerfile.push_str(&self.config_container_env_lines());
        dockerfile.push_str(&self.restore_image_user_lines());

        Ok(dockerfile)
    }

    /// Generate just the feature-install body (no `FROM` line, no `ARG` line)
    /// targeting `target_stage`. Used by the compose `build:` flow where the
    /// caller has already produced the upstream stages from a user-authored
    /// Dockerfile and only needs the install layers appended.
    ///
    /// Emits a self-contained stage:
    /// ```dockerfile
    /// FROM <base_stage_name> AS <self.config.target_stage>
    /// RUN mkdir -p /tmp/dev-container-features
    /// # Level 0: ...
    /// RUN --mount=type=bind,from=dev_containers_feature_content_source,... ./install.sh
    /// ```
    ///
    /// Unlike [`generate`], this does NOT use an ARG-driven base image — the
    /// stage name is written literally so BuildKit can resolve it against an
    /// earlier stage in the same Dockerfile (ARG/build-arg substitution in
    /// FROM only works when the ARG is declared in the global preamble, which
    /// is not possible when we append to a user Dockerfile that has its own
    /// FROM stages first).
    #[instrument(skip(self, plan))]
    pub fn generate_install_stage_from(
        &self,
        plan: &InstallationPlan,
        base_stage_name: &str,
    ) -> Result<String> {
        let mut dockerfile = String::new();

        dockerfile.push_str(&self.feature_content_stage());

        dockerfile.push_str(&format!(
            "FROM {} AS {}\n\n",
            base_stage_name, self.config.target_stage
        ));

        dockerfile.push_str(&self.become_root_line());

        dockerfile.push_str("RUN mkdir -p /tmp/dev-container-features\n\n");

        // Host-CA injection (016, T037): install the corporate CA into the
        // distro trust store BEFORE any feature `install.sh` RUN-mount, so
        // feature network calls trust the proxy CA. Deterministic + cache-keyed
        // on the mounted bundle content (FR-017).
        if self.config.host_ca_build_context.is_some() {
            dockerfile.push_str(&host_ca_run_step());
        }

        let mut install_index = 0usize;
        for (level_idx, level) in plan.levels.iter().enumerate() {
            dockerfile.push_str(&format!("# Level {}: Installing features\n", level_idx));

            for &feature_index in level {
                let feature =
                    plan.feature_at(feature_index)
                        .ok_or_else(|| FeatureError::NotFound {
                            path: format!("Feature #{} in installation plan", feature_index),
                        })?;

                dockerfile.push_str(&self.generate_feature_install_command(
                    feature,
                    level_idx,
                    install_index,
                )?);
                install_index += 1;
            }

            dockerfile.push('\n');
        }

        dockerfile.push_str(&self.config_container_env_lines());
        dockerfile.push_str(&self.restore_image_user_lines());

        Ok(dockerfile)
    }

    /// Switch to `root` for the duration of the Feature installs.
    ///
    /// Not optional and not conditional on knowing who the base runs as: a
    /// Dockerfile ending in `USER vscode` — the shape almost every devcontainer
    /// base image and hand-written Dockerfile uses — otherwise runs every
    /// `install.sh` unprivileged, and they fail on the first write outside
    /// `$HOME`. Emitted unconditionally, exactly as the reference does (#685).
    fn become_root_line(&self) -> String {
        "USER root\n\n".to_string()
    }

    /// Restore the user the image ran as before we became root.
    ///
    /// The reference declares `ARG _DEV_CONTAINERS_IMAGE_USER=root` and passes
    /// the real value as a build arg. We bake the resolved value in as the ARG's
    /// default instead: this stage is also SPLICED into a user-authored
    /// Dockerfile (`generate_install_stage_from`), whose build is assembled by a
    /// different code path that would otherwise have to thread the same build arg
    /// twice. The emitted shape and the resulting `USER` are identical.
    fn restore_image_user_lines(&self) -> String {
        let image_user = self
            .config
            .feature_install_env
            .image_user
            .as_deref()
            .unwrap_or("root");
        format!(
            "\nARG _DEV_CONTAINERS_IMAGE_USER={}\nUSER $_DEV_CONTAINERS_IMAGE_USER\n",
            image_user
        )
    }

    /// The configuration's own `containerEnv` as `ENV` lines, emitted at the very
    /// end of the Feature-install stage by both entry points (#641).
    ///
    /// Position and escaping are both load-bearing, and they differ from the
    /// per-Feature `ENV` lines in [`Self::generate_feature_install_command`]:
    ///
    /// - **Last.** A Feature's `ENV` sits immediately after its own install
    ///   `RUN`, so it is visible to later installs. The configuration's comes
    ///   after all of them, which is what makes the configuration's value win
    ///   where both declare a name — the reference CLI orders its template the
    ///   same way, for the same reason.
    /// - **`$` is escaped here and deliberately is not there.** A Feature's
    ///   value legitimately self-references the environment it is extending
    ///   (`PATH="/usr/local/share/nvm/current/bin:${PATH}"`) and must go through
    ///   Docker's `ENV` expansion. A configuration's value is meant literally:
    ///   `"value with $dollar sign"` must reach the image with the `$` intact
    ///   rather than expanding to nothing.
    ///
    /// Emits an empty string when the configuration declares no `containerEnv`,
    /// so a build's Dockerfile is byte-identical to what it was before this
    /// existed.
    fn config_container_env_lines(&self) -> String {
        let mut lines = String::new();
        for (key, value) in &self.config.config_container_env {
            lines.push_str(&format!(
                "ENV {}\n",
                Self::format_env_var_literal(key, value)
            ));
        }
        lines
    }

    /// Generate the RUN command for installing a single feature.
    ///
    /// Feature option env vars are passed via `export KEY="value"` followed
    /// by `&& cd ... && ./install.sh`. The previous form (inline
    /// `KEY="value" cd …`) only exported the variables to `cd` itself —
    /// every subsequent `&&`-chained command (including `./install.sh`,
    /// which is what actually consumes the options) ran with empty env
    /// (#88). `export … &&` propagates the variables to every later
    /// command in the chain.
    fn generate_feature_install_command(
        &self,
        feature: &ResolvedFeature,
        level_idx: usize,
        install_index: usize,
    ) -> Result<String> {
        let feature_dir_name = Self::feature_staging_dir_name(feature, install_index);
        let mount_target = format!("/tmp/build-features-{}/{}", level_idx, feature_dir_name);

        let mut command = String::new();

        // The Feature's `containerEnv` becomes `ENV` lines BEFORE its own install
        // step, exactly where the reference CLI puts them (`getFeatureLayers`:
        // `result += generateContainerEnvs(feature.containerEnv)` ahead of the
        // `COPY`/`RUN`, on both its BuildKit and its COPY path) — #1013. Two things
        // depend on that placement:
        //
        // - The Feature's OWN `install.sh` sees it. `dotnet` declares
        //   `containerEnv.DOTNET_ROOT` and installs into `"$DOTNET_ROOT"`; emitted
        //   after the `RUN`, the variable was unset and the install failed with
        //   `mkdir: cannot create directory ''`.
        // - Every LATER Feature's install `RUN` and the final image see it too —
        //   `node` exposes `npm` only through `containerEnv.PATH`, and a later
        //   Feature's `install.sh` needs it. The `export … &&` chain below is
        //   scoped to one `RUN`; `ENV` crosses Feature boundaries.
        //
        // Values are emitted verbatim apart from `\`/`"` escaping (the reference's
        // `generateContainerEnvs` without `escapeDollar`), so Docker's own `ENV`
        // expansion resolves `${PATH}`-style self-references against the
        // accumulated environment. Keys go out in DECLARATION order, as the
        // reference's `Object.keys` does: `container_env` is an `IndexMap` and the
        // metadata is parsed with serde_json's `preserve_order`, so a later key
        // that refers to an earlier one (`PATH` using `DOTNET_ROOT`) resolves.
        for (key, value) in &feature.metadata.container_env {
            command.push_str(&format!("ENV {}\n", Self::format_env_var(key, value)));
        }

        // Two ways to put the Feature's content where its `install.sh` can run, and
        // which one is available is a property of the BUILDER, not of the Feature.
        //
        // BuildKit binds the content in for the duration of one `RUN` — nothing is
        // added to a layer, so the staging directory costs no image size. The
        // classic builder has no `--mount`, so the content is COPYed from a stage
        // instead and stays in the image, exactly as the reference's own non-BuildKit
        // path leaves it (`containerFeaturesConfiguration.ts:307`). Same source
        // directory name, same destination, same install invocation below — only the
        // verb that gets it there differs.
        match &self.config.feature_content {
            FeatureContentSource::BuildContext => {
                command.push_str(&format!(
                    "RUN --mount=type=bind,from={},source={},target={},rw \\\n",
                    FEATURE_CONTENT_SOURCE, feature_dir_name, mount_target
                ));
            }
            FeatureContentSource::Image(_) => {
                // `--chown=root:root` matches the reference: the install runs as root
                // (the stage has already become root), and content copied out of a
                // `FROM scratch` image would otherwise carry whatever ownership the
                // host files had.
                command.push_str(&format!(
                    "COPY --chown=root:root --from={} /tmp/build-features/{} {}\n",
                    FEATURE_CONTENT_SOURCE, feature_dir_name, mount_target
                ));
                command.push_str("RUN \\\n");
            }
        }

        // Export environment variables for feature options so they
        // propagate to the install script (and any other command in the
        // chain). Deterministic order: sort by sanitized key.
        let env_vars = Self::build_environment_variables(feature);
        if !env_vars.is_empty() {
            let mut sorted: Vec<(&String, &String)> = env_vars.iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(b.0));
            for (key, value) in sorted {
                command.push_str(&format!(
                    "    export {} && \\\n",
                    Self::format_env_var(key, value)
                ));
            }
        }

        // Spec-required env vars surfaced to every install.sh (#89). These
        // four are guaranteed by the features spec regardless of whether
        // the feature itself declares them in `options`. Use the same
        // `export … &&` form so they propagate through the chain alongside
        // the option env vars. Empty values are still emitted so
        // `${_REMOTE_USER:-}` in install.sh resolves to the empty string
        // rather than the literal `<unset>`.
        let install_env = &self.config.feature_install_env;
        for (key, value) in [
            ("_REMOTE_USER", install_env.remote_user.as_deref()),
            ("_CONTAINER_USER", install_env.container_user.as_deref()),
        ] {
            command.push_str(&format!(
                "    export {} && \\\n",
                Self::format_env_var(key, value.unwrap_or(""))
            ));
        }
        // The two HOME variables are LOOKED UP in the image rather than derived
        // from the user's name. Only the image knows where a user's home is, and
        // guessing `/home/<name>` hands every Feature a path that does not exist
        // whenever it is wrong — silently, since the build still succeeds (#695).
        for (key, user) in [
            ("_REMOTE_USER_HOME", install_env.remote_user.as_deref()),
            (
                "_CONTAINER_USER_HOME",
                install_env.container_user.as_deref(),
            ),
        ] {
            command.push_str(&format!(
                "    export {}=\"{}\" && \\\n",
                key,
                passwd_home_lookup(user)
            ));
        }

        // Execute the install script
        command.push_str(&format!(
            "    cd {} && chmod +x install.sh && ./install.sh\n",
            mount_target
        ));

        command.push('\n');

        Ok(command)
    }

    /// The directory name a feature's content is staged into, both on the host
    /// build context and as the BuildKit bind-mount `source=`.
    ///
    /// `<sanitized feature id>_<index>`, where `index` is the feature's position
    /// in the resolved INSTALL ORDER (`InstallationPlan::features`, which is the
    /// flattened `levels`). The index used to be the parallel LEVEL, which meant
    /// two features installed in the same round shared a suffix and the name
    /// carried no position information; a running index is unique by
    /// construction and is also what the reference CLI names its staged
    /// directories (`consecutiveId`), so `read-configuration` can report the
    /// path `up` will actually stage into.
    ///
    /// The id is the FEATURE'S OWN id from its `devcontainer-feature.json`
    /// (`go`, `common-utils`, `needs-node`) rather than `ResolvedFeature::id`,
    /// which is a per-command canonical form — the registry path in `up`/`build`
    /// and the short metadata id in `read-configuration`. Keying on the metadata
    /// id is what lets those two commands agree on one name. A feature whose
    /// metadata carries no id falls back to the canonical id rather than
    /// producing a bare `_<index>`.
    pub fn feature_staging_dir_name(feature: &ResolvedFeature, index: usize) -> String {
        let id = if feature.metadata.id.is_empty() {
            feature.id.as_str()
        } else {
            feature.metadata.id.as_str()
        };
        format!("{}_{}", Self::sanitize_feature_id(id), index)
    }

    /// Sanitize feature ID for use in file paths.
    ///
    /// Public so consumers that need to reverse-map a build-log mount marker
    /// (`source=<sanitized_id>_<index>`) back to a feature — e.g. the build
    /// progress parser in the `deacon` crate — can compute the same sanitized
    /// form instead of re-implementing (and drifting from) this scheme.
    pub fn sanitize_feature_id(id: &str) -> String {
        // Replace special characters with underscores
        id.chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    /// Build environment variables from feature options.
    ///
    /// Per the [features spec](https://containers.dev/implementors/features/#options-environment-vars),
    /// option ids are passed to `install.sh` as env vars. Shells reject env
    /// var names containing anything but `[A-Za-z_][A-Za-z0-9_]*`, so deacon
    /// MUST sanitize: uppercase the key, then replace every non-alphanumeric
    /// non-underscore character with `_`. Without this the BuildKit `RUN`
    /// step crashes on options like `another.weird-key`:
    ///
    /// ```text
    /// /bin/sh: ANOTHER.WEIRD-KEY=x/y/z: not found
    /// ```
    ///
    /// Option *values* are never sanitized — only keys (#88).
    fn build_environment_variables(feature: &ResolvedFeature) -> HashMap<String, String> {
        let mut env_vars = HashMap::new();

        // The Feature's own declared defaults first, then the options the user (or the
        // `dependsOn` entry) actually authored, which win.
        //
        // Defaults are materialized HERE rather than in `ResolvedFeature.options` because
        // that map is half the Feature's IDENTITY (#489): `feature-dependencies.md`
        // §Definition: Feature Equality compares the options a Feature "is executed with"
        // as AUTHORED, so pre-filling defaults there would make two differently-authored
        // instances compare equal (and would order them by their defaults).
        for (name, definition) in &feature.metadata.options {
            if let Some(default_value) = definition.default_value() {
                env_vars.insert(
                    Self::sanitize_option_key(name),
                    Self::option_value_to_string(&default_value),
                );
            }
        }

        for (key, value) in &feature.options {
            let env_key = Self::sanitize_option_key(key);
            let env_value = Self::option_value_to_string(value);
            env_vars.insert(env_key, env_value);
        }

        // A bare `true`/`false`/string authored in place of an object sets the
        // Feature's `version` option, when it declares one — the reference's
        // `getFeatureValueObject` (#1006). `"x": false` is NOT a request to skip the
        // Feature: the reference installs it, with `VERSION="false"`.
        if let Some(main_value) = feature.options_form.main_value() {
            if feature.metadata.options.contains_key("version") {
                env_vars.insert(Self::sanitize_option_key("version"), main_value);
            }
        }

        env_vars
    }

    /// Sanitize a feature option id into a valid POSIX shell env var name.
    ///
    /// - Uppercase per the spec.
    /// - Replace any `[^A-Z0-9_]` character with `_` so non-identifier
    ///   characters like `.` and `-` don't reach `/bin/sh`.
    /// - Leave purely numeric / empty keys to the caller — the dependency
    ///   resolver upstream guarantees ids are non-empty.
    fn sanitize_option_key(id: &str) -> String {
        id.to_uppercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    /// Convert OptionValue to string for environment variable
    fn option_value_to_string(value: &OptionValue) -> String {
        match value {
            OptionValue::Boolean(b) => b.to_string(),
            OptionValue::String(s) => s.clone(),
            OptionValue::Number(n) => n.to_string(),
            OptionValue::Array(a) => serde_json::to_string(a).unwrap_or_default(),
            OptionValue::Object(o) => serde_json::to_string(o).unwrap_or_default(),
            OptionValue::Null => String::new(),
        }
    }

    /// Format environment variable for Dockerfile
    fn format_env_var(key: &str, value: &str) -> String {
        // Escape special characters in value
        let escaped_value = value.replace('\\', "\\\\").replace('"', "\\\"");
        format!("{}=\"{}\"", key, escaped_value)
    }

    /// Like [`Self::format_env_var`] but also escapes `$`, so the value reaches
    /// the image LITERALLY instead of going through Docker's `ENV` expansion.
    ///
    /// Used for the configuration's own `containerEnv` (#641). `\` is escaped
    /// first so the backslashes this inserts are not themselves doubled.
    fn format_env_var_literal(key: &str, value: &str) -> String {
        let escaped_value = value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "\\$");
        format!("{}=\"{}\"", key, escaped_value)
    }

    /// Generate build context arguments for docker buildx build command
    ///
    /// When `build_options` is provided and not default, cache arguments are included
    /// in the generated command. This enables cache-from/cache-to/no-cache/builder
    /// options to propagate to feature builds.
    ///
    /// Per spec (data-model.md):
    /// - `cache_from`: ordered list of cache sources, preserved when invoking BuildKit/buildx
    /// - `cache_to`: optional cache destination
    /// - `builder`: optional buildx builder selection
    /// - When `build_options.is_default()` returns true, no extra arguments are added
    ///
    /// No builder is pinned here. [`DockerfileConfig::base_image`] on this path is the
    /// registry reference the configuration named, so the generated `FROM` resolves under
    /// any buildx driver and the builder the user selected is the one that runs (#595).
    /// deacon used to build a daemon-local intermediate tag and `FROM` it, which only a
    /// docker-driver builder could see — and pinning that driver to rescue the chain took
    /// OCI export, local cache export and multi-platform output away from every build.
    ///
    /// `extra_labels` are `key=value` pairs written onto the produced image — the
    /// `devcontainer.metadata` a caller computed ahead of the build, when it wants
    /// one recorded.
    pub fn generate_build_args(
        &self,
        dockerfile_path: &Path,
        image_tag: &str,
        build_options: Option<&BuildOptions>,
        extra_labels: &[String],
    ) -> Vec<String> {
        let mut args = vec![
            "buildx".to_string(),
            "build".to_string(),
            "--load".to_string(),
        ];

        // Add cache/builder arguments from BuildOptions if provided and not default
        if let Some(opts) = build_options {
            if !opts.is_default() {
                args.extend(opts.to_docker_args());
            }
        }

        // BuildKit feature builds request an inline cache layer. The classic
        // builder never reaches this function, so it does not get the arg.
        // An authored `BUILDKIT_INLINE_CACHE` is not forwarded here; the
        // Dockerfile and Compose builders push this default before the user's
        // own `--build-arg`s so the authored value wins.
        push_inline_cache_build_arg(
            &mut args,
            build_options.and_then(|opts| opts.cache_to.as_deref()),
        );

        // Build-time host-CA build context (016): provides the bundle + install
        // script the generated RUN step mounts. Only present when injection is on.
        if let Some(ref ca_dir) = self.config.host_ca_build_context {
            args.push("--build-context".to_string());
            args.push(format!("{}={}", HOST_CA_BUILD_CONTEXT, ca_dir));
        }

        for label in extra_labels {
            args.push("--label".to_string());
            args.push(label.clone());
        }

        // The Feature content context is passed ONLY in build-context mode. In image
        // mode the content arrives as a `FROM` stage in the document itself, and
        // passing the flag here would both be rejected by a builder that has no
        // build contexts and shadow the stage on one that does.
        if matches!(
            self.config.feature_content,
            FeatureContentSource::BuildContext
        ) {
            args.push("--build-context".to_string());
            args.push(format!(
                "{}={}",
                FEATURE_CONTENT_SOURCE, self.config.features_source_dir
            ));
        }

        // Add build context and other standard arguments
        args.extend(vec![
            "--build-arg".to_string(),
            format!("_DEV_CONTAINERS_BASE_IMAGE={}", self.config.base_image),
            "--target".to_string(),
            self.config.target_stage.clone(),
            "-f".to_string(),
            dockerfile_path.display().to_string(),
            "-t".to_string(),
            image_tag.to_string(),
            ".".to_string(),
        ]);

        args
    }
}

/// The reference's `isBuildxCacheToInline`: `/type\s*=\s*inline/i`.
pub(crate) fn cache_to_is_inline(cache_to: Option<&str>) -> bool {
    let Some(cache_to) = cache_to else {
        return false;
    };
    let lower = cache_to.to_ascii_lowercase();
    lower.match_indices("type").any(|(idx, _)| {
        let rest = lower[idx + "type".len()..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            return false;
        };
        rest.trim_start().starts_with("inline")
    })
}

/// Pull `--cache-to` values out of a docker argv fragment such as `build.options`.
///
/// Accepts both the split form (`--cache-to`, `type=inline`) and the joined
/// form (`--cache-to=type=inline`). Other flags are ignored.
pub fn cache_to_values_from_argv(argv: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if let Some(rest) = arg.strip_prefix("--cache-to=") {
            out.push(rest);
            i += 1;
        } else if arg == "--cache-to" {
            if let Some(value) = argv.get(i + 1) {
                out.push(value.as_str());
                i += 2;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Append `--build-arg BUILDKIT_INLINE_CACHE=1` unless any `--cache-to` is
/// `type=inline`.
///
/// The reference adds that build-arg on every BuildKit invocation that builds
/// a dev container (`containerFeatures.ts` `extendImage`, `singleContainer.ts`
/// `buildAndExtendImage`, and `dockerCompose.ts` when `buildKitVersion` is
/// set) and skips it when `isBuildxCacheToInline` matches, because BuildKit
/// rejects the combination. Callers on the classic `docker build` branch must
/// not call this. Callers that also forward the user's `--build-arg`s must
/// call this first: Docker keeps the last value for a repeated build-arg.
/// Callers that forward authored `build.options` must include those
/// `--cache-to` values in `cache_to` as well — BuildKit v0.24+ rejects a
/// duplicate inline export.
pub fn push_inline_cache_build_arg<'a>(
    args: &mut Vec<String>,
    cache_to: impl IntoIterator<Item = &'a str>,
) {
    if cache_to
        .into_iter()
        .any(|value| cache_to_is_inline(Some(value)))
    {
        return;
    }
    args.push("--build-arg".to_string());
    args.push("BUILDKIT_INLINE_CACHE=1".to_string());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::{FeatureMetadata, ResolvedFeature};

    fn create_test_feature(id: &str, options: HashMap<String, OptionValue>) -> ResolvedFeature {
        ResolvedFeature {
            id: id.to_string(),
            source: "ghcr.io/devcontainers/features".to_string(),
            options,
            metadata: FeatureMetadata {
                id: id.to_string(),
                name: Some(format!("Test {}", id)),
                version: Some("1.0.0".to_string()),
                description: None,
                documentation_url: None,
                license_url: None,
                options: Default::default(),
                container_env: Default::default(),
                customizations: None,
                mounts: Vec::new(),
                entrypoint: None,
                privileged: None,
                init: None,
                cap_add: Vec::new(),
                security_opt: Vec::new(),
                depends_on: Default::default(),
                installs_after: Vec::new(),
                on_create_command: None,
                update_content_command: None,
                post_create_command: None,
                post_start_command: None,
                post_attach_command: None,
            },
            options_form: Default::default(),
        }
    }

    fn create_test_feature_with_env(
        id: &str,
        options: HashMap<String, OptionValue>,
        container_env: IndexMap<String, String>,
    ) -> ResolvedFeature {
        let mut feature = create_test_feature(id, options);
        feature.metadata.container_env = container_env;
        feature
    }

    /// #1006 — the reference's `getFeatureValueObject`: a bare `true`/`false`/string in
    /// place of an options object sets the `version` option when the Feature declares
    /// one, and is dropped (defaults only) when it does not. MEASURED at oracle 0.93.0:
    /// `"./lib": false` installs with `VERSION="false"`, `true` with `VERSION="true"`,
    /// `"1.2"` with `VERSION="1.2"`.
    #[test]
    fn a_bare_authored_value_sets_the_version_option_only_when_declared() {
        use crate::features::{FeatureOption, OptionsForm};
        let with_version = |form: OptionsForm| {
            let mut f = create_test_feature("lib", HashMap::new());
            let version: FeatureOption =
                serde_json::from_value(serde_json::json!({ "type": "string", "default": "d" }))
                    .expect("option definition");
            f.metadata.options.insert("version".to_string(), version);
            f.options_form = form;
            DockerfileGenerator::build_environment_variables(&f)
        };
        for (form, expected) in [
            (OptionsForm::Boolean(false), "false"),
            (OptionsForm::Boolean(true), "true"),
            (OptionsForm::String("1.2".to_string()), "1.2"),
            (OptionsForm::Object, "d"),
        ] {
            assert_eq!(
                with_version(form.clone())
                    .get("VERSION")
                    .map(String::as_str),
                Some(expected),
                "{form:?}"
            );
        }

        let mut f = create_test_feature("app", HashMap::new());
        f.options_form = OptionsForm::String("zzz".to_string());
        assert!(
            !DockerfileGenerator::build_environment_variables(&f).contains_key("VERSION"),
            "no `version` option declared: the bare value sets nothing"
        );
    }

    /// A feature's `containerEnv` must be emitted as `ENV` lines BEFORE its own
    /// install step (#1013, the reference's `getFeatureLayers` placement), which
    /// also puts it before every subsequent feature's `RUN`, so later features
    /// (and the final image) inherit it. The later-feature half is the regression
    /// test for the `npm: command not found` failure when `ai-clis` installs
    /// after the `node` feature, whose nvm PATH lives only in `containerEnv`.
    ///
    /// This test used to assert "node's install RUN < node's ENV" — deacon's old
    /// order, which hid a Feature's `containerEnv` from its own `install.sh`.
    #[test]
    fn test_container_env_emitted_as_env_between_features() {
        let mut node_env = IndexMap::new();
        node_env.insert(
            "PATH".to_string(),
            "/usr/local/share/nvm/current/bin:${PATH}".to_string(),
        );
        node_env.insert("NVM_DIR".to_string(), "/usr/local/share/nvm".to_string());

        let node = create_test_feature_with_env("node", HashMap::new(), node_env);
        // A later feature with no containerEnv of its own.
        let ai = create_test_feature_with_env("ai-clis", HashMap::new(), IndexMap::new());
        let plan = InstallationPlan::new(vec![node, ai]);

        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };
        let dockerfile = DockerfileGenerator::new(config).generate(&plan).unwrap();

        // The nvm PATH is emitted verbatim (Docker expands `${PATH}` itself).
        let env_line = "ENV PATH=\"/usr/local/share/nvm/current/bin:${PATH}\"";
        assert!(
            dockerfile.contains(env_line),
            "expected node containerEnv PATH as an ENV line:\n{dockerfile}"
        );
        assert!(dockerfile.contains("ENV NVM_DIR=\"/usr/local/share/nvm\""));

        // Ordering: node's ENV < node's install RUN < ai-clis's install RUN.
        // The mount `source=` suffix is the INSTALL-ORDER index, so two features in
        // the same parallel level get `_0` and `_1` rather than colliding on `_0`.
        let env_pos = dockerfile.find(env_line).unwrap();
        let node_run = dockerfile.find("source=node_0").unwrap();
        let ai_run = dockerfile.find("source=ai-clis_1").unwrap();
        assert!(
            env_pos < node_run && node_run < ai_run,
            "containerEnv ENV must sit before node's RUN (and so before ai-clis's RUN):\n{dockerfile}"
        );

        // Declaration order, not sorted: `PATH` was declared before `NVM_DIR`.
        assert!(
            env_pos < dockerfile.find("ENV NVM_DIR=").unwrap(),
            "containerEnv keys must keep declaration order:\n{dockerfile}"
        );

        // A feature with an empty containerEnv emits no stray ENV line for it.
        // (Only the two node ENV lines exist in the whole file.)
        assert_eq!(dockerfile.matches("\nENV ").count(), 2);
    }

    /// #1013 — a Feature's `ENV` lines precede its OWN install step on every
    /// entry point and both content paths (BuildKit bind-mount and the classic
    /// builder's `COPY`), so its `install.sh` sees them: `dotnet` installs into
    /// `"$DOTNET_ROOT"`, which only its `containerEnv` defines. On the `COPY`
    /// path the `ENV` goes ahead of the `COPY`, where the reference puts it.
    #[test]
    fn feature_env_precedes_its_own_install_step() {
        let mut dotnet_env = IndexMap::new();
        dotnet_env.insert("DOTNET_ROOT".to_string(), "/usr/share/dotnet".to_string());
        dotnet_env.insert(
            "PATH".to_string(),
            "$PATH:$DOTNET_ROOT:~/.dotnet/tools".to_string(),
        );
        let plan = InstallationPlan::new(vec![create_test_feature_with_env(
            "dotnet",
            HashMap::new(),
            dotnet_env,
        )]);

        let env_line = "ENV DOTNET_ROOT=\"/usr/share/dotnet\"";
        for (mode, config) in [
            (
                "build-context",
                DockerfileConfig {
                    base_image: "debian:bookworm-slim".to_string(),
                    features_source_dir: "/tmp/features".to_string(),
                    ..Default::default()
                },
            ),
            ("image", image_mode_config("debian:bookworm-slim")),
        ] {
            let generator = DockerfileGenerator::new(config);
            for (which, dockerfile) in [
                ("generate", generator.generate(&plan).unwrap()),
                (
                    "generate_install_stage_from",
                    generator
                        .generate_install_stage_from(&plan, "base_stage")
                        .unwrap(),
                ),
            ] {
                let env_pos = dockerfile
                    .find(env_line)
                    .unwrap_or_else(|| panic!("{mode}/{which}: ENV missing:\n{dockerfile}"));
                let path_pos = dockerfile
                    .find("ENV PATH=\"$PATH:$DOTNET_ROOT:~/.dotnet/tools\"")
                    .unwrap_or_else(|| panic!("{mode}/{which}: PATH missing:\n{dockerfile}"));
                // The content verb (`RUN --mount` or `COPY`) names the staged dir.
                let content = dockerfile.find("dotnet_0").unwrap_or_else(|| {
                    panic!("{mode}/{which}: staging dir missing:\n{dockerfile}")
                });
                let install = dockerfile.find("./install.sh").unwrap();
                assert!(
                    env_pos < path_pos && path_pos < content && content < install,
                    "{mode}/{which}: the Feature's ENV must precede its own install, \
                     in declaration order:\n{dockerfile}"
                );
            }
        }
    }

    /// #641 — the CONFIGURATION's `containerEnv` is emitted after every Feature's,
    /// which is what makes it win where both declare a name. Asserted on BOTH
    /// entry points, because the reference has one template for all build shapes
    /// and covering only the one `build` happens to use would leave `up`'s
    /// `image:` shape and the Compose path silently divergent.
    #[test]
    fn config_container_env_is_emitted_after_every_feature_env() {
        let mut feature_env = IndexMap::new();
        feature_env.insert("FEATURE_VAR".to_string(), "from-feature".to_string());
        feature_env.insert("OVERRIDDEN_VAR".to_string(), "from-feature".to_string());
        let plan = InstallationPlan::new(vec![create_test_feature_with_env(
            "localfeat",
            HashMap::new(),
            feature_env,
        )]);

        let mut config_env = IndexMap::new();
        config_env.insert("OVERRIDDEN_VAR".to_string(), "from-config".to_string());
        config_env.insert("CONFIG_VAR".to_string(), "from-config".to_string());

        let config = DockerfileConfig {
            base_image: "debian:bookworm-slim".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            config_container_env: config_env,
            ..Default::default()
        };
        let generator = DockerfileGenerator::new(config);

        for (which, dockerfile) in [
            ("generate", generator.generate(&plan).unwrap()),
            (
                "generate_install_stage_from",
                generator
                    .generate_install_stage_from(&plan, "base_stage")
                    .unwrap(),
            ),
        ] {
            let feature_wins = dockerfile
                .find("ENV OVERRIDDEN_VAR=\"from-feature\"")
                .unwrap_or_else(|| panic!("{which}: feature ENV missing:\n{dockerfile}"));
            let config_wins = dockerfile
                .find("ENV OVERRIDDEN_VAR=\"from-config\"")
                .unwrap_or_else(|| panic!("{which}: config ENV missing:\n{dockerfile}"));
            assert!(
                feature_wins < config_wins,
                "{which}: the config's ENV must come LAST, or the Feature's value survives"
            );
            assert!(
                dockerfile.contains("ENV CONFIG_VAR=\"from-config\""),
                "{which}: a config-only variable must reach the image:\n{dockerfile}"
            );
            // Authored order, not sorted — `OVERRIDDEN_VAR` was written first.
            assert!(
                config_wins < dockerfile.find("ENV CONFIG_VAR=").unwrap(),
                "{which}: the config's authored order must be preserved"
            );
        }
    }

    /// #641 — a configuration's value is meant LITERALLY, so `$` is escaped along
    /// with `"` and `\`. Without the `$` escape, `value with $dollar sign` reaches
    /// the image as `value with ` — Docker expands the unset `$dollar` to nothing.
    /// The Feature half deliberately does NOT escape `$` (a Feature's
    /// `${PATH}` self-reference must still expand), so the two forms are asserted
    /// against each other rather than in isolation.
    #[test]
    fn config_container_env_values_reach_the_image_literally() {
        let awkward = [
            ("VAR_WITH_SPACES", "value with spaces", "value with spaces"),
            (
                "VAR_WITH_LOTS_OF_SPACES",
                "    value with lots of spaces.   ",
                "    value with lots of spaces.   ",
            ),
            (
                "VAR_WITH_QUOTES",
                "value with \"quotes\" we want to keep",
                "value with \\\"quotes\\\" we want to keep",
            ),
            (
                "VAR_WITH_DOLLAR_SIGN",
                "value with $dollar sign",
                "value with \\$dollar sign",
            ),
            (
                "VAR_WITH_BACK_SLASH",
                "value with \\back slash",
                "value with \\\\back slash",
            ),
            (
                "ENV_WITH_COMMAND",
                "bash -c 'echo -n \"Hello, World!\"'",
                "bash -c 'echo -n \\\"Hello, World!\\\"'",
            ),
        ];

        for (key, value, expected) in awkward {
            assert_eq!(
                DockerfileGenerator::format_env_var_literal(key, value),
                format!("{key}=\"{expected}\""),
            );
        }

        // The Feature form differs on exactly one character class.
        assert_eq!(
            DockerfileGenerator::format_env_var("PATH", "/nvm/bin:${PATH}"),
            "PATH=\"/nvm/bin:${PATH}\"",
            "a Feature's self-reference must stay expandable"
        );
    }

    /// #641 — a configuration that declares no `containerEnv` must produce the
    /// Dockerfile it produced before this existed. Both CLIs bake nothing in that
    /// case and that agreement is what must not break.
    #[test]
    fn no_config_container_env_emits_no_trailing_env_lines() {
        let plan = InstallationPlan::new(vec![create_test_feature("go", HashMap::new())]);
        let config = DockerfileConfig {
            base_image: "debian:bookworm-slim".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };
        let generator = DockerfileGenerator::new(config);
        assert_eq!(
            generator.generate(&plan).unwrap().matches("\nENV ").count(),
            0
        );
        assert_eq!(
            generator
                .generate_install_stage_from(&plan, "base_stage")
                .unwrap()
                .matches("\nENV ")
                .count(),
            0
        );
    }

    /// The staged directory name is keyed on the feature's OWN id and its position in
    /// the install order — the two properties `read-configuration` needs to report a
    /// `cachePath` that names the directory a build would really create.
    #[test]
    fn feature_staging_dir_name_uses_the_metadata_id_and_install_index() {
        // The canonical id differs per command (registry path in `up`, short id in
        // `read-configuration`); the metadata id is what both agree on.
        let mut feature = create_test_feature("go", HashMap::new());
        feature.id = "ghcr.io/devcontainers/features/go".to_string();
        assert_eq!(
            DockerfileGenerator::feature_staging_dir_name(&feature, 0),
            "go_0"
        );
        assert_eq!(
            DockerfileGenerator::feature_staging_dir_name(&feature, 3),
            "go_3"
        );

        // A local feature's canonical id is `local:<absolute path>`; the staged name
        // must not carry a host path.
        let mut local = create_test_feature("needs-node", HashMap::new());
        local.id = "local:/ws/.devcontainer/needs-node".to_string();
        assert_eq!(
            DockerfileGenerator::feature_staging_dir_name(&local, 1),
            "needs-node_1"
        );

        // No metadata id: fall back to the canonical id rather than emit a bare `_2`.
        let mut anonymous = create_test_feature("x", HashMap::new());
        anonymous.metadata.id = String::new();
        anonymous.id = "ghcr.io/o/n/x".to_string();
        assert_eq!(
            DockerfileGenerator::feature_staging_dir_name(&anonymous, 2),
            "ghcr_io_o_n_x_2"
        );
    }

    #[test]
    fn test_sanitize_feature_id() {
        assert_eq!(
            DockerfileGenerator::sanitize_feature_id("ghcr.io/devcontainers/features/node:1"),
            "ghcr_io_devcontainers_features_node_1"
        );
        assert_eq!(
            DockerfileGenerator::sanitize_feature_id("common-utils"),
            "common-utils"
        );
    }

    #[test]
    fn test_sanitize_option_key() {
        // Spec parity (#88): non-identifier characters in feature option
        // ids must be replaced with `_`, and the whole key uppercased,
        // before being passed to `install.sh` as a shell env var.
        assert_eq!(
            DockerfileGenerator::sanitize_option_key("my-string-option"),
            "MY_STRING_OPTION"
        );
        assert_eq!(
            DockerfileGenerator::sanitize_option_key("another.weird-key"),
            "ANOTHER_WEIRD_KEY"
        );
        assert_eq!(
            DockerfileGenerator::sanitize_option_key("flagOption"),
            "FLAGOPTION"
        );
        // Already-identifier keys are unaffected (except for uppercasing).
        assert_eq!(
            DockerfileGenerator::sanitize_option_key("version"),
            "VERSION"
        );
        // Underscores survive untouched.
        assert_eq!(
            DockerfileGenerator::sanitize_option_key("install_zsh"),
            "INSTALL_ZSH"
        );
    }

    #[test]
    fn test_option_value_to_string() {
        assert_eq!(
            DockerfileGenerator::option_value_to_string(&OptionValue::Boolean(true)),
            "true"
        );
        assert_eq!(
            DockerfileGenerator::option_value_to_string(&OptionValue::String("test".to_string())),
            "test"
        );
        assert_eq!(
            DockerfileGenerator::option_value_to_string(&OptionValue::Number(
                serde_json::Number::from(42)
            )),
            "42"
        );
    }

    #[test]
    fn test_format_env_var() {
        assert_eq!(
            DockerfileGenerator::format_env_var("VERSION", "1.0"),
            "VERSION=\"1.0\""
        );
        assert_eq!(
            DockerfileGenerator::format_env_var("PATH", "/usr/bin:/bin"),
            "PATH=\"/usr/bin:/bin\""
        );
        // Test escaping
        assert_eq!(
            DockerfileGenerator::format_env_var("VAR", "value with \"quotes\""),
            "VAR=\"value with \\\"quotes\\\"\""
        );
    }

    #[test]
    fn test_generate_simple_dockerfile() {
        let mut options = HashMap::new();
        options.insert("version".to_string(), OptionValue::String("20".to_string()));

        let feature = create_test_feature("node", options);
        let plan = InstallationPlan::new(vec![feature]);

        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };

        let generator = DockerfileGenerator::new(config);
        let dockerfile = generator.generate(&plan).unwrap();

        assert!(dockerfile.contains("ARG _DEV_CONTAINERS_BASE_IMAGE=ubuntu:22.04"));
        assert!(
            dockerfile
                .contains("FROM ${_DEV_CONTAINERS_BASE_IMAGE} AS dev_containers_target_stage")
        );
        assert!(dockerfile.contains("RUN mkdir -p /tmp/dev-container-features"));
        assert!(dockerfile.contains("RUN --mount=type=bind"));
        assert!(dockerfile.contains("VERSION=\"20\""));
        assert!(dockerfile.contains("./install.sh"));
    }

    /// Spec parity (#89): `FeatureInstallEnv::resolve` implements the
    /// `_REMOTE_USER` → `_CONTAINER_USER` → image `USER` fallback chain.
    #[test]
    fn test_feature_install_env_resolution_rules() {
        // remoteUser defaults to containerUser.
        let env = FeatureInstallEnv::resolve(None, Some("builder"), Some("root"));
        assert_eq!(env.remote_user.as_deref(), Some("builder"));
        assert_eq!(env.container_user.as_deref(), Some("builder"));

        // containerUser defaults to the image's USER.
        let env = FeatureInstallEnv::resolve(None, None, Some("node"));
        assert_eq!(env.remote_user.as_deref(), Some("node"));
        assert_eq!(env.container_user.as_deref(), Some("node"));

        // An explicit remoteUser does not leak into containerUser.
        let env = FeatureInstallEnv::resolve(Some("vscode"), None, Some("root"));
        assert_eq!(env.remote_user.as_deref(), Some("vscode"));
        assert_eq!(env.container_user.as_deref(), Some("root"));

        // Home dirs: root is /root, everyone else /home/<user>.
        assert_eq!(env.remote_user_home.as_deref(), Some("/home/vscode"));
        assert_eq!(env.container_user_home.as_deref(), Some("/root"));

        // Nothing known: stays None so the caller can surface the gap.
        let env = FeatureInstallEnv::resolve(None, None, None);
        assert_eq!(env.remote_user, None);
        assert_eq!(env.container_user_home, None);
    }

    /// Spec parity (#89): the resolved users must actually reach the generated
    /// `install.sh` invocation. Features commonly do `su - "$_REMOTE_USER" -c`,
    /// which fails outright on an empty value — so assert the exported values,
    /// not merely that the variable names appear.
    #[test]
    fn test_feature_install_env_is_exported_into_install_command() {
        let feature = create_test_feature("ai-clis", HashMap::new());
        let plan = InstallationPlan::new(vec![feature]);

        let config = DockerfileConfig {
            base_image: "mcr.microsoft.com/devcontainers/base:ubuntu-24.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            feature_install_env: FeatureInstallEnv::resolve(Some("vscode"), None, Some("root")),
            ..Default::default()
        };

        let dockerfile = DockerfileGenerator::new(config).generate(&plan).unwrap();

        assert!(
            dockerfile.contains(r#"export _REMOTE_USER="vscode""#),
            "resolved _REMOTE_USER must be exported, got:\n{}",
            dockerfile
        );
        assert!(dockerfile.contains(r#"export _CONTAINER_USER="root""#));

        // The two HOME variables are LOOKED UP in the image, not derived from the
        // name. This assertion used to read `export _REMOTE_USER_HOME="/home/vscode"`
        // — it was pinning the defect #695 fixed, where a user whose home is not
        // `/home/<name>` was handed a path that does not exist. MEASURED against the
        // reference on a `useradd -m -d /opt/custom-home devuser` image: the
        // reference reports `/opt/custom-home`, deacon reported `/home/devuser`.
        for (var, user) in [
            ("_REMOTE_USER_HOME", "vscode"),
            ("_CONTAINER_USER_HOME", "root"),
        ] {
            let expected = format!(
                "export {var}=\"$( (command -v getent >/dev/null 2>&1 && getent passwd '{user}'"
            );
            assert!(
                dockerfile.contains(&expected),
                "{var} must be resolved from the image's passwd DB, got:\n{dockerfile}"
            );
        }
        // The getent-less fallback is not optional: busybox images have no getent.
        assert!(dockerfile.contains("/etc/passwd"));
        assert!(
            !dockerfile.contains(r#"export _REMOTE_USER_HOME="/home/vscode""#),
            "the home must not be guessed from the user name"
        );
        assert!(
            !dockerfile.contains(r#"export _REMOTE_USER="""#),
            "an empty _REMOTE_USER breaks `su - \"$_REMOTE_USER\"` in feature install scripts"
        );
    }

    /// #685: the install stage MUST become root and MUST hand the image back to
    /// the user it was running as. Without the first, a base Dockerfile ending in
    /// `USER vscode` fails every `install.sh` on its first privileged write;
    /// without the second, the produced image silently runs as root.
    ///
    /// Both entry points are asserted: `generate` (ARG-driven base) and
    /// `generate_install_stage_from` (spliced into a user-authored Dockerfile).
    #[test]
    fn feature_stage_installs_as_root_and_restores_the_image_user() {
        let plan = InstallationPlan::new(vec![create_test_feature("node", HashMap::new())]);
        let config = DockerfileConfig {
            base_image: "debian:bookworm-slim".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            // containerUser is deliberately different from the image's user: the
            // restore follows the IMAGE, as the reference does.
            feature_install_env: FeatureInstallEnv::resolve(None, Some("someone"), Some("user2")),
            ..Default::default()
        };

        for (label, dockerfile) in [
            (
                "generate",
                DockerfileGenerator::new(config.clone())
                    .generate(&plan)
                    .unwrap(),
            ),
            (
                "generate_install_stage_from",
                DockerfileGenerator::new(config.clone())
                    .generate_install_stage_from(&plan, "user_stage")
                    .unwrap(),
            ),
        ] {
            let become_root = dockerfile
                .find("USER root")
                .unwrap_or_else(|| panic!("[{label}] must switch to root:\n{dockerfile}"));
            let install = dockerfile
                .find("RUN --mount=type=bind")
                .unwrap_or_else(|| panic!("[{label}] expected a feature install RUN"));
            let restore = dockerfile
                .find("USER $_DEV_CONTAINERS_IMAGE_USER")
                .unwrap_or_else(|| panic!("[{label}] must restore the image user:\n{dockerfile}"));

            assert!(
                become_root < install,
                "[{label}] must become root BEFORE installing:\n{dockerfile}"
            );
            assert!(
                install < restore,
                "[{label}] must restore the user AFTER installing:\n{dockerfile}"
            );
            assert!(
                dockerfile.contains("ARG _DEV_CONTAINERS_IMAGE_USER=user2"),
                "[{label}] restore must name the IMAGE's user, not containerUser:\n{dockerfile}"
            );
        }
    }

    /// With nothing known about the image, the restore defaults to `root` —
    /// the same default the reference's `ARG _DEV_CONTAINERS_IMAGE_USER=root`
    /// carries.
    #[test]
    fn image_user_restore_defaults_to_root_when_unknown() {
        let plan = InstallationPlan::new(vec![create_test_feature("node", HashMap::new())]);
        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            feature_install_env: FeatureInstallEnv::resolve(None, None, None),
            ..Default::default()
        };
        let dockerfile = DockerfileGenerator::new(config).generate(&plan).unwrap();
        assert!(dockerfile.contains("ARG _DEV_CONTAINERS_IMAGE_USER=root"));
    }

    /// The home lookup's SHAPE is the behavior: each half exists for a case
    /// upstream's `getEntPasswd` tests pin, and all three were verified against
    /// real images (#695).
    ///
    /// - `getent` first, `/etc/passwd` second — busybox has NO `getent` at all
    ///   (measured: `command -v getent` is empty there), and the fallback still
    ///   resolves `/home/foo` for a user created with `adduser -D -h /home/foo`.
    /// - The pattern matches by NAME or by UID, so a numeric user resolves too
    ///   (measured in busybox: uid 1000 → `/home/foo`).
    /// - `|| true` so a missing user yields empty rather than failing the build.
    #[test]
    fn home_is_looked_up_in_the_image_not_derived_from_the_name() {
        let expr = passwd_home_lookup(Some("devuser"));
        assert!(expr.contains("command -v getent"), "{expr}");
        assert!(expr.contains("getent passwd 'devuser'"), "{expr}");
        assert!(
            expr.contains("grep -E '^devuser|^[^:]*:[^:]*:devuser:' /etc/passwd"),
            "must match by name OR uid, and fall back for getent-less images: {expr}"
        );
        assert!(expr.contains("|| true"), "{expr}");
        assert!(expr.contains("cut -d: -f6"), "{expr}");
        // Never the guess.
        assert!(!expr.contains("/home/devuser"), "{expr}");

        // No user, no expression — the caller emits an empty value.
        assert_eq!(passwd_home_lookup(None), "");
        assert_eq!(passwd_home_lookup(Some("")), "");
    }

    /// The user name reaches a shell, so it is single-quoted with embedded
    /// quotes escaped — in BOTH halves, the `getent` argument and the grep
    /// pattern.
    #[test]
    fn a_user_name_containing_a_quote_cannot_break_out_of_the_lookup() {
        let expr = passwd_home_lookup(Some("ev'il"));
        assert!(
            !expr.contains("'ev'il'"),
            "an unescaped quote would end the quoted word: {expr}"
        );
        assert!(expr.contains(r"'ev'\''il'"), "{expr}");
        assert_eq!(shell_single_quote("plain"), "'plain'");
        assert_eq!(shell_single_quote("a'b"), r"'a'\''b'");
    }

    /// Unresolvable users still emit the variables (as empty strings) so that
    /// `${_REMOTE_USER:-}` resolves to "" rather than `<unset>`.
    #[test]
    fn test_unresolved_feature_install_env_still_exports_empty_values() {
        let feature = create_test_feature("node", HashMap::new());
        let plan = InstallationPlan::new(vec![feature]);

        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            feature_install_env: FeatureInstallEnv::resolve(None, None, None),
            ..Default::default()
        };

        let dockerfile = DockerfileGenerator::new(config).generate(&plan).unwrap();
        assert!(dockerfile.contains(r#"export _REMOTE_USER="""#));
        assert!(dockerfile.contains(r#"export _CONTAINER_USER="""#));
    }

    /// 016 / T034: the host-CA install RUN step is emitted after the features
    /// mkdir and BEFORE the first feature RUN-mount, only when injection is on,
    /// and is byte-stable for the same CA set (FR-017).
    #[test]
    fn test_host_ca_run_step_ordering_and_byte_stability() {
        let mut options = HashMap::new();
        options.insert("version".to_string(), OptionValue::String("20".to_string()));
        let feature = create_test_feature("node", options);
        let plan = InstallationPlan::new(vec![feature]);

        // Without injection: no CA step (default output unchanged).
        let off = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };
        let off_df = DockerfileGenerator::new(off).generate(&plan).unwrap();
        assert!(!off_df.contains("deacon_ca_source"));

        // With injection: CA step present, ordered correctly.
        let on = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            host_ca_build_context: Some("/tmp/deacon-ca-ctx".to_string()),
            ..Default::default()
        };
        let df1 = DockerfileGenerator::new(on.clone())
            .generate(&plan)
            .unwrap();
        let mkdir_pos = df1
            .find("RUN mkdir -p /tmp/dev-container-features")
            .unwrap();
        let ca_pos = df1
            .find("--mount=type=bind,from=deacon_ca_source")
            .expect("CA step present");
        let first_feature_pos = df1
            .find("--mount=type=bind,from=dev_containers_feature_content_source")
            .unwrap();
        assert!(
            mkdir_pos < ca_pos && ca_pos < first_feature_pos,
            "CA step must sit between mkdir and the first feature mount"
        );
        assert!(df1.contains("sh /tmp/deacon-ca/install.sh"));

        // Byte-stable: same CA set + image → identical Dockerfile text.
        let df2 = DockerfileGenerator::new(on).generate(&plan).unwrap();
        assert_eq!(df1, df2);

        // The build args carry the CA build context.
        let args = DockerfileGenerator::new(DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            host_ca_build_context: Some("/tmp/deacon-ca-ctx".to_string()),
            ..Default::default()
        })
        .generate_build_args(
            std::path::Path::new("/tmp/Dockerfile"),
            "img:tag",
            None,
            &[],
        );
        assert!(
            args.iter()
                .any(|a| a == "deacon_ca_source=/tmp/deacon-ca-ctx")
        );
    }

    /// Bead 14b: when extending a user-authored Dockerfile (compose `build:`
    /// shape) the install stage must use a literal `FROM <stage>` — never the
    /// ARG-driven `FROM ${...}` form — because global-ARG substitution in
    /// FROM only works when the ARG is declared before any FROM, which is
    /// impossible when we append after user stages.
    #[test]
    fn test_generate_install_stage_from_uses_literal_from_stage() {
        let mut options = HashMap::new();
        options.insert(
            "version".to_string(),
            OptionValue::String("latest".to_string()),
        );
        let feature = create_test_feature("hello", options);
        let plan = InstallationPlan::new(vec![feature]);

        let config = DockerfileConfig {
            base_image: "unused-for-this-path".to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };
        let generator = DockerfileGenerator::new(config);
        let stage = generator
            .generate_install_stage_from(&plan, "user_image")
            .expect("generation should succeed");

        // Literal FROM with the user's stage name, no ARG indirection.
        assert!(
            stage.contains("FROM user_image AS dev_containers_target_stage\n"),
            "expected literal FROM line; got:\n{}",
            stage
        );
        assert!(
            !stage.contains("ARG _DEV_CONTAINERS_BASE_IMAGE"),
            "install-stage variant must NOT emit the ARG indirection; got:\n{}",
            stage
        );
        assert!(!stage.contains("${_DEV_CONTAINERS_BASE_IMAGE}"));

        // The RUN-mount install line is still emitted.
        assert!(stage.contains("RUN --mount=type=bind"));
        assert!(stage.contains("./install.sh"));
        assert!(stage.contains("VERSION=\"latest\""));
    }

    #[test]
    fn test_generate_build_args() {
        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };

        let generator = DockerfileGenerator::new(config);
        let args = generator.generate_build_args(
            Path::new("/tmp/Dockerfile.extended"),
            "test:latest",
            None,
            &[],
        );

        assert!(args.contains(&"buildx".to_string()));
        assert!(args.contains(&"build".to_string()));
        assert!(args.contains(&"--load".to_string()));
        assert!(args.contains(&"--build-context".to_string()));
        assert!(args.contains(&"dev_containers_feature_content_source=/tmp/features".to_string()));
        assert!(args.contains(&"-t".to_string()));
        assert!(args.contains(&"test:latest".to_string()));
        // No cache arguments when build_options is None
        assert!(!args.contains(&"--cache-from".to_string()));
        assert!(!args.contains(&"--cache-to".to_string()));
        // The reference still requests an inline cache layer when nothing else
        // exported one.
        assert!(
            args.windows(2)
                .any(|w| w == ["--build-arg", "BUILDKIT_INLINE_CACHE=1"])
        );
    }

    #[test]
    fn inline_cache_build_arg_is_omitted_when_cache_to_is_inline() {
        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };
        let inline = BuildOptions {
            cache_to: Some("type=inline".to_string()),
            ..Default::default()
        };
        let generator = DockerfileGenerator::new(config);
        let args = generator.generate_build_args(
            Path::new("/tmp/Dockerfile.extended"),
            "test:latest",
            Some(&inline),
            &[],
        );
        assert!(args.windows(2).any(|w| w == ["--cache-to", "type=inline"]));
        assert!(
            !args
                .windows(2)
                .any(|w| w == ["--build-arg", "BUILDKIT_INLINE_CACHE=1"])
        );

        assert!(cache_to_is_inline(Some("type = INLINE")));
        assert!(cache_to_is_inline(Some(
            "mode=max,type=inline,compression=zstd"
        )));
        assert!(!cache_to_is_inline(Some("type=registry,ref=example")));
        assert!(!cache_to_is_inline(Some("inline")));
        assert!(!cache_to_is_inline(None));

        // `build.options` may carry `--cache-to` in either argv shape.
        let split = vec![
            "--label".to_string(),
            "x=y".to_string(),
            "--cache-to".to_string(),
            "type=inline".to_string(),
        ];
        assert_eq!(cache_to_values_from_argv(&split), vec!["type=inline"]);
        let joined = vec!["--cache-to=type=inline".to_string()];
        assert_eq!(cache_to_values_from_argv(&joined), vec!["type=inline"]);
        let mut from_options = Vec::new();
        push_inline_cache_build_arg(&mut from_options, cache_to_values_from_argv(&split));
        assert!(
            from_options.is_empty(),
            "an inline export in build.options must suppress the default: {from_options:?}"
        );
        let mut from_joined = Vec::new();
        push_inline_cache_build_arg(&mut from_joined, cache_to_values_from_argv(&joined));
        assert!(from_joined.is_empty());

        // Any one inline export suppresses the arg, including a later
        // `--cache-to`. A registry export does not.
        let mut suppressed = Vec::new();
        push_inline_cache_build_arg(
            &mut suppressed,
            ["type=registry,ref=example", "mode=max,type=inline"],
        );
        assert!(
            suppressed.is_empty(),
            "an inline export among several cache-to values must suppress the arg: {suppressed:?}"
        );
        let mut kept = Vec::new();
        push_inline_cache_build_arg(&mut kept, ["type=registry,ref=example"]);
        assert_eq!(
            kept,
            [
                "--build-arg".to_string(),
                "BUILDKIT_INLINE_CACHE=1".to_string()
            ]
        );
    }

    #[test]
    fn test_generate_build_args_with_cache_options() {
        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };

        let build_options = BuildOptions {
            no_cache: false,
            pull: false,
            cache_from: vec![
                "type=registry,ref=myrepo/cache:v1".to_string(),
                "type=local,src=/tmp/cache".to_string(),
            ],
            cache_to: Some("type=registry,ref=myrepo/cache:latest".to_string()),
            builder: Some("mybuilder".to_string()),
            platform: None,
            output_mode: crate::build::BuildOutputMode::default(),
            omit_syntax_directive: false,
        };

        let generator = DockerfileGenerator::new(config);
        let args = generator.generate_build_args(
            Path::new("/tmp/Dockerfile.extended"),
            "test:latest",
            Some(&build_options),
            &[],
        );

        // Standard args still present
        assert!(args.contains(&"buildx".to_string()));
        assert!(args.contains(&"build".to_string()));
        assert!(args.contains(&"--load".to_string()));

        // Cache args from BuildOptions
        assert!(args.contains(&"--cache-from".to_string()));
        assert!(args.contains(&"type=registry,ref=myrepo/cache:v1".to_string()));
        assert!(args.contains(&"type=local,src=/tmp/cache".to_string()));
        assert!(args.contains(&"--cache-to".to_string()));
        assert!(args.contains(&"type=registry,ref=myrepo/cache:latest".to_string()));
        assert!(args.contains(&"--builder".to_string()));
        assert!(args.contains(&"mybuilder".to_string()));
    }

    #[test]
    fn test_generate_build_args_with_default_options() {
        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };

        // Default options should not add any cache arguments
        let build_options = BuildOptions::default();
        assert!(build_options.is_default());

        let generator = DockerfileGenerator::new(config);
        let args = generator.generate_build_args(
            Path::new("/tmp/Dockerfile.extended"),
            "test:latest",
            Some(&build_options),
            &[],
        );

        // Standard args present
        assert!(args.contains(&"buildx".to_string()));
        assert!(args.contains(&"build".to_string()));

        // No cache arguments when build_options is default
        assert!(!args.contains(&"--cache-from".to_string()));
        assert!(!args.contains(&"--cache-to".to_string()));
        assert!(!args.contains(&"--no-cache".to_string()));

        // And no builder is named either. deacon used to pin `--builder default`
        // here because this build's `FROM` could name a daemon-local intermediate
        // tag; it no longer can, and pinning silently overrode the builder the
        // user selected, taking OCI export, cache export and multi-platform
        // output with it (#595).
        assert!(
            !args.contains(&"--builder".to_string()),
            "no builder may be pinned when none was requested: {args:?}"
        );
    }

    /// The only `--builder` that ever appears is one the caller asked for.
    ///
    /// This also keeps Podman honest: `--builder` is a Docker CLI flag that Podman's build
    /// path rejects rather than ignores, and nothing here emits one unprompted.
    #[test]
    fn test_generate_build_args_explicit_builder_wins() {
        let config = DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        };

        let build_options = BuildOptions {
            builder: Some("my-remote-builder".to_string()),
            ..Default::default()
        };

        let generator = DockerfileGenerator::new(config);
        let args = generator.generate_build_args(
            Path::new("/tmp/Dockerfile.extended"),
            "test:latest",
            Some(&build_options),
            &[],
        );

        let builders: Vec<&str> = args
            .windows(2)
            .filter(|w| w[0] == "--builder")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(
            builders,
            vec!["my-remote-builder"],
            "an explicit builder must be the only one requested: {args:?}"
        );
    }

    // ---- #719: staging Feature content without BuildKit build contexts ----

    fn image_mode_config(base: &str) -> DockerfileConfig {
        DockerfileConfig {
            base_image: base.to_string(),
            target_stage: "dev_containers_target_stage".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            feature_content: FeatureContentSource::Image(
                "dev_container_feature_content_temp".to_string(),
            ),
            ..Default::default()
        }
    }

    /// The mechanism the classic builder does not have must not appear, and the
    /// one it does have must. Both halves matter: asserting only the COPY would
    /// pass while a stray `RUN --mount` still broke the build.
    #[test]
    fn image_mode_copies_the_content_instead_of_mounting_it() {
        let plan = InstallationPlan::new(vec![create_test_feature("go", HashMap::new())]);
        let out = DockerfileGenerator::new(image_mode_config("ubuntu:22.04"))
            .generate(&plan)
            .unwrap();

        assert!(
            !out.contains("--mount=type=bind"),
            "the classic builder has no RUN --mount; got:\n{out}"
        );
        assert!(
            out.contains("COPY --chown=root:root --from=dev_containers_feature_content_source"),
            "content must be COPYed from the content stage; got:\n{out}"
        );
    }

    /// `COPY --from=<stage>` needs the stage to exist in the same document.
    /// BuildKit mode must NOT emit it — there the name resolves to the build
    /// context, and a `FROM` of the same name would shadow it with an empty stage.
    #[test]
    fn the_content_stage_exists_in_image_mode_and_only_there() {
        let plan = InstallationPlan::new(vec![create_test_feature("go", HashMap::new())]);
        let stage_line =
            "FROM dev_container_feature_content_temp AS dev_containers_feature_content_source";

        let image = DockerfileGenerator::new(image_mode_config("ubuntu:22.04"))
            .generate(&plan)
            .unwrap();
        assert!(image.contains(stage_line), "got:\n{image}");
        // Declared before the stage that copies from it.
        assert!(
            image.find(stage_line).unwrap() < image.find("COPY --chown=root:root --from=").unwrap(),
            "the content stage must precede the COPY that reads it; got:\n{image}"
        );

        let ctx = DockerfileGenerator::new(DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        })
        .generate(&plan)
        .unwrap();
        assert!(
            !ctx.contains("AS dev_containers_feature_content_source"),
            "build-context mode must not declare the stage; got:\n{ctx}"
        );
    }

    /// The same branch has to hold on the OTHER entry point. `generate` and
    /// `generate_install_stage_from` are separate emitters and have drifted
    /// before (#685 had to fix the root/USER switch on both).
    #[test]
    fn the_spliced_install_stage_branches_the_same_way() {
        let plan = InstallationPlan::new(vec![create_test_feature("go", HashMap::new())]);
        let out = DockerfileGenerator::new(image_mode_config("ubuntu:22.04"))
            .generate_install_stage_from(&plan, "base_stage")
            .unwrap();

        assert!(out.contains(
            "FROM dev_container_feature_content_temp AS dev_containers_feature_content_source"
        ));
        assert!(
            out.contains("COPY --chown=root:root --from=dev_containers_feature_content_source")
        );
        assert!(!out.contains("--mount=type=bind"), "got:\n{out}");
    }

    /// A builder without build contexts rejects the flag outright, so image mode
    /// must not pass it. The base-image build-arg and the target still must.
    #[test]
    fn image_mode_passes_no_feature_build_context() {
        let args = DockerfileGenerator::new(image_mode_config("ubuntu:22.04")).generate_build_args(
            Path::new("/tmp/Dockerfile.extended"),
            "test:latest",
            None,
            &[],
        );
        assert!(
            !args
                .iter()
                .any(|a| a.starts_with("dev_containers_feature_content_source=")),
            "got: {args:?}"
        );
        assert!(args.contains(&"_DEV_CONTAINERS_BASE_IMAGE=ubuntu:22.04".to_string()));
        assert!(args.contains(&"dev_containers_target_stage".to_string()));
    }

    /// The install invocation itself is the SAME in both modes — only the verb
    /// that stages the content differs. If this drifts, one mode silently stops
    /// exporting the spec's install environment.
    #[test]
    fn the_install_step_is_identical_in_both_modes() {
        let plan = InstallationPlan::new(vec![create_test_feature("go", HashMap::new())]);
        let image = DockerfileGenerator::new(image_mode_config("ubuntu:22.04"))
            .generate(&plan)
            .unwrap();
        let ctx = DockerfileGenerator::new(DockerfileConfig {
            base_image: "ubuntu:22.04".to_string(),
            features_source_dir: "/tmp/features".to_string(),
            ..Default::default()
        })
        .generate(&plan)
        .unwrap();

        for needle in [
            "export _REMOTE_USER=",
            "export _CONTAINER_USER=",
            "_REMOTE_USER_HOME=",
            "chmod +x install.sh && ./install.sh",
        ] {
            assert!(image.contains(needle), "image mode lost {needle}:\n{image}");
            assert!(ctx.contains(needle), "context mode lost {needle}:\n{ctx}");
        }
    }
}
