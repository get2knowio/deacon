//! Canonical container-identity construction shared across subcommands.
//!
//! The `devcontainer.workspaceHash` + `devcontainer.configHash` labels that
//! `up` stamps on a container are how `exec`, `run-user-commands`, and `down`
//! find it again later (via [`ContainerIdentity::label_selector`]). For that
//! reconnection to work, every command MUST hash the **same** config.
//!
//! The single rule that keeps them in agreement (see issue #187): build the
//! identity from the configuration **exactly as loaded** — after extends
//! resolution, but BEFORE any of `up`'s runtime mutations (CLI `--mount` /
//! `--forward-ports`, image-metadata merge, feature merge, variable
//! substitution, and especially the Dockerfile build, which rewrites `build`
//! into a `deacon-build:<hash>` image). `exec`/`run-user-commands`/`down` never
//! replay those mutations, so a hash taken *after* them can never be
//! reproduced and reconnection silently breaks.
//!
//! Funnel reconnect-path identity construction through this helper so the
//! contract lives in one documented place and new call sites inherit it.

use std::collections::HashMap;
use std::path::Path;

use deacon_core::config::DevContainerConfig;
use deacon_core::container::{ContainerIdentity, LABEL_CONFIG_FILE, LABEL_LOCAL_FOLDER};

/// Build the canonical reconnect [`ContainerIdentity`] for a workspace.
///
/// `config` MUST be the configuration *as loaded* (see module docs). `up`
/// passes the snapshot it takes immediately after `load_config`; `exec`,
/// `run-user-commands`, and `down` pass their freshly-loaded config (which they
/// never mutate), so every path agrees on `workspaceHash` / `configHash`.
///
/// `container_name` sets the optional custom container name and `config_file`
/// sets the `devcontainer.config_file` label. Both affect only the labels a
/// *creating* command stamps — they do not change the `workspaceHash` /
/// `configHash` used by the label selector — so commands that merely *resolve*
/// a container (e.g. `exec`) may pass `None`.
pub fn canonical_reconnect_identity(
    workspace_folder: &Path,
    config: &DevContainerConfig,
    container_name: Option<String>,
    config_file: Option<&Path>,
) -> ContainerIdentity {
    let identity =
        ContainerIdentity::new_with_custom_name(workspace_folder, config, container_name);
    match config_file {
        Some(path) => identity.with_config_file(path),
        None => identity,
    }
}

/// The id-labels `${devcontainerId}` is computed from once a command has FOUND a running
/// container, or `None` when the token must stay literal (#938).
///
/// A port of the label set the reference's `findContainerAndIdLabels` (`ga` in the 0.93.0
/// bundle) returns, with one deliberate exception:
///
/// - `--id-label` given → **those pairs, and only those**, whatever the container carries.
/// - otherwise, with a workspace → `devcontainer.local_folder=<workspace>` plus
///   `devcontainer.config_file=<config>` — the pair `up` stamps and hashes — unless the
///   container carries no `devcontainer.config_file` label, in which case the reference
///   drops that half and so does this (a container from a CLI that predates the label).
///   Both values are built through [`deacon_core::label_path::for_path`], exactly as `up`
///   builds the labels it stamps, so the two hashes cannot disagree on a spelling.
/// - otherwise, with NO workspace (container-only `--container-id`, or `--container-id`
///   with only `--config`) → `None`. The reference hashes the string `undefined` in place
///   of the missing paths, which yields one constant for every container on the host;
///   `parity/spec/c95ffeed/devcontainer-id-variable.md` requires the id to be "unique
///   among other dev containers on the same Docker host", and a Feature that keys a
///   volume on it (docker-in-docker's `dind-var-lib-docker-${devcontainerId}`) would hand
///   every such container the SAME volume. deacon leaves the token literal instead, as
///   `run-user-commands --container-id` already does (#765).
///
/// `config_file` is `None` only when no document was resolved; the workspace label alone
/// is then the honest input, as it is for a container without the config-file label.
pub fn devcontainer_id_labels_for_found_container(
    cli_id_labels: &[(String, String)],
    workspace_folder: Option<&Path>,
    config_file: Option<&Path>,
    container_labels: &HashMap<String, String>,
) -> Option<Vec<(String, String)>> {
    if !cli_id_labels.is_empty() {
        return Some(cli_id_labels.to_vec());
    }
    let workspace_folder = workspace_folder?;
    let mut labels = vec![(
        LABEL_LOCAL_FOLDER.to_string(),
        deacon_core::label_path::for_path(workspace_folder),
    )];
    if let Some(config_file) = config_file {
        if container_labels.contains_key(LABEL_CONFIG_FILE) {
            labels.push((
                LABEL_CONFIG_FILE.to_string(),
                deacon_core::label_path::for_path(config_file),
            ));
        }
    }
    Some(labels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn sample_config() -> DevContainerConfig {
        serde_json::from_str(r#"{ "name": "demo", "image": "alpine:3.18" }"#).unwrap()
    }

    #[test]
    fn matches_plain_constructor_when_no_name_or_config_file() {
        let ws = Path::new("/tmp/demo-ws");
        let config = sample_config();

        let helper = canonical_reconnect_identity(ws, &config, None, None);
        let plain = ContainerIdentity::new(ws, &config);

        // The reconnect-critical fields must be identical: this is the whole
        // contract that lets exec/run-user-commands/down find up's container.
        assert_eq!(helper.workspace_hash, plain.workspace_hash);
        assert_eq!(helper.config_hash, plain.config_hash);
        assert_eq!(helper.label_selector(), plain.label_selector());
    }

    #[test]
    fn custom_name_and_config_file_do_not_perturb_the_selector() {
        let ws = Path::new("/tmp/demo-ws");
        let config = sample_config();

        let bare = canonical_reconnect_identity(ws, &config, None, None);
        let decorated = canonical_reconnect_identity(
            ws,
            &config,
            Some("my-name".to_string()),
            Some(Path::new("/tmp/demo-ws/.devcontainer/devcontainer.json")),
        );

        // Name + config_file change only the labels a creating command stamps;
        // the selector (source + workspaceHash + configHash) is unchanged, so a
        // resolver passing None still matches a creator passing Some.
        assert_eq!(bare.label_selector(), decorated.label_selector());
        assert_eq!(decorated.custom_name.as_deref(), Some("my-name"));
    }

    #[test]
    fn config_hash_is_shared_between_up_and_the_marker_writers() {
        // Lifecycle phase markers key on the workspace hash alone, so `up` and
        // `run-user-commands` write the SAME files and must stamp the SAME
        // `config_hash` or one erases the other's config-drift detection (#372).
        //
        // `up` builds its identity WITH a container name and a config-file path;
        // `run-user-commands` builds its own with neither. This pins the property
        // that makes the two hashes equal by construction, so the fix cannot be
        // undone by a future call site that starts passing (or stops passing)
        // those decorations.
        let ws = Path::new("/tmp/demo-ws");
        let config = sample_config();

        let up_side = canonical_reconnect_identity(
            ws,
            &config,
            Some("deacon-demo".to_string()),
            Some(Path::new("/tmp/demo-ws/.devcontainer/devcontainer.json")),
        );
        let run_user_commands_side = canonical_reconnect_identity(ws, &config, None, None);

        assert_eq!(up_side.config_hash, run_user_commands_side.config_hash);

        // ...and a genuinely different config must produce a different hash, or
        // the drift detection the markers feed would be vacuous.
        let drifted: DevContainerConfig =
            serde_json::from_str(r#"{ "name": "demo", "image": "alpine:3.19" }"#).unwrap();
        let drifted_side = canonical_reconnect_identity(ws, &drifted, None, None);
        assert_ne!(up_side.config_hash, drifted_side.config_hash);
    }

    /// The labels a container `up` created carries, as `docker inspect` reports them.
    fn labels_stamped_by_up(ws: &Path, cfg: &Path) -> HashMap<String, String> {
        canonical_reconnect_identity(ws, &sample_config(), None, Some(cfg)).labels()
    }

    fn sorted(mut labels: Vec<(String, String)>) -> Vec<(String, String)> {
        labels.sort();
        labels
    }

    /// #938: with a workspace, the id is computed from exactly the pair `up` hashed, so
    /// `read-configuration --container-id <id> --workspace-folder <ws>` reports the id the
    /// container's own `containerEnv` carries.
    #[test]
    fn found_container_with_a_workspace_hashes_the_pair_up_hashed() {
        let ws = Path::new("/tmp/demo-ws");
        let cfg = Path::new("/tmp/demo-ws/.devcontainer/devcontainer.json");
        let up_identity = canonical_reconnect_identity(ws, &sample_config(), None, Some(cfg));

        let labels = devcontainer_id_labels_for_found_container(
            &[],
            Some(ws),
            Some(cfg),
            &labels_stamped_by_up(ws, cfg),
        )
        .expect("a workspace was named, so the id resolves");

        assert_eq!(sorted(labels.clone()), sorted(up_identity.id_hash_labels()));
        assert_eq!(
            deacon_core::container::compute_dev_container_id(&labels),
            deacon_core::container::compute_dev_container_id(&up_identity.id_hash_labels()),
        );
        // Never the empty set the pre-#938 code hashed (`0h0jduhl…`).
        assert_ne!(
            deacon_core::container::compute_dev_container_id(&labels),
            deacon_core::container::compute_dev_container_id(&[]),
        );
    }

    /// The labels are built from the workspace, never copied off the container: every
    /// other label `up` stamps (`devcontainer.name`, the hashes, the metadata) is
    /// bookkeeping and would move the id.
    #[test]
    fn found_container_labels_are_built_from_the_workspace_not_the_container() {
        let ws = Path::new("/tmp/demo-ws");
        let cfg = Path::new("/tmp/demo-ws/.devcontainer/devcontainer.json");
        let mut container = labels_stamped_by_up(ws, cfg);
        container.insert("devcontainer.name".to_string(), "anything".to_string());
        container.insert("unrelated".to_string(), "label".to_string());

        let labels =
            devcontainer_id_labels_for_found_container(&[], Some(ws), Some(cfg), &container)
                .unwrap();

        assert_eq!(
            sorted(labels),
            sorted(vec![
                (
                    LABEL_LOCAL_FOLDER.to_string(),
                    deacon_core::label_path::for_path(ws)
                ),
                (
                    LABEL_CONFIG_FILE.to_string(),
                    deacon_core::label_path::for_path(cfg)
                ),
            ])
        );
    }

    /// A container without a `devcontainer.config_file` label gets the workspace label
    /// alone, which is the reference's `idLabels` for it.
    #[test]
    fn found_container_without_a_config_file_label_hashes_the_workspace_alone() {
        let ws = Path::new("/tmp/demo-ws");
        let cfg = Path::new("/tmp/demo-ws/.devcontainer/devcontainer.json");
        let container = HashMap::from([(
            LABEL_LOCAL_FOLDER.to_string(),
            deacon_core::label_path::for_path(ws),
        )]);

        let labels =
            devcontainer_id_labels_for_found_container(&[], Some(ws), Some(cfg), &container)
                .unwrap();

        assert_eq!(
            labels,
            vec![(
                LABEL_LOCAL_FOLDER.to_string(),
                deacon_core::label_path::for_path(ws)
            )]
        );
    }

    /// `--id-label` replaces the default set, whatever the workspace and container say.
    #[test]
    fn found_container_with_id_labels_hashes_the_callers_labels_only() {
        let ws = Path::new("/tmp/demo-ws");
        let cfg = Path::new("/tmp/demo-ws/.devcontainer/devcontainer.json");
        let given = vec![("probe".to_string(), "938".to_string())];

        for workspace in [Some(ws), None] {
            assert_eq!(
                devcontainer_id_labels_for_found_container(
                    &given,
                    workspace,
                    Some(cfg),
                    &labels_stamped_by_up(ws, cfg),
                ),
                Some(given.clone())
            );
        }
    }

    /// No workspace and no `--id-label`: the token stays literal. The reference hashes the
    /// string `undefined` here, one constant for every container on the host, which the
    /// spec's per-host uniqueness rules out (`devcontainer-id-variable.md`).
    #[test]
    fn found_container_without_a_workspace_leaves_the_id_unresolved() {
        let ws = Path::new("/tmp/demo-ws");
        let cfg = Path::new("/tmp/demo-ws/.devcontainer/devcontainer.json");

        for config_file in [Some(cfg), None] {
            assert_eq!(
                devcontainer_id_labels_for_found_container(
                    &[],
                    None,
                    config_file,
                    &labels_stamped_by_up(ws, cfg),
                ),
                None
            );
        }
    }
}
