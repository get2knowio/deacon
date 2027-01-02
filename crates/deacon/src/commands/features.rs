//! `features` subcommand group: consumer-side Feature inspection.
//!
//! Only `features resolve-dependencies` lives here. It reads a configuration,
//! resolves its Feature dependency graph and install order, and prints them,
//! matching the reference CLI's `src/spec-node/featuresCLI/resolveDependencies.ts`
//! (#1000). It inspects a consumer's configuration the way `read-configuration`
//! does and never writes a lockfile. Feature AUTHORING (`features test`, `info`,
//! `package`, `publish`, `generate-docs`) stays out of scope.
//!
//! What it prints on stdout, as the reference does:
//!
//! 1. A Mermaid `flowchart` of the dependency graph, one root per declared
//!    Feature, `-->` for a `dependsOn` edge and `-.->` for an `installsAfter`
//!    edge, followed by a blank line.
//! 2. The JSON document `{"installOrder": [{"id", "options"}, …]}`, pretty-printed
//!    with two-space indentation. A local Feature's `id` is the id as written; an
//!    OCI Feature's is `<registry>/<repository>@<manifest digest>`, at the digest
//!    the lockfile pins when it pins one. `options` is the value exactly as
//!    authored (`true`, `"1.2"`, or an object).
//!
//! The Mermaid node names are `<hash>[<id><br/><priority><br>aliases: …]`. The
//! reference's six-hex `hash` is a SHA-256 of its in-memory graph node, which
//! carries internal state deacon does not model; deacon hashes its own stable
//! description of the node instead. The hashes are opaque node keys, so they
//! differ between the two CLIs while the graph they draw is the same.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

use deacon_core::config::ConfigLoader;
use deacon_core::errors::{ConfigError, DeaconError};
use deacon_core::feature_ref::canonicalize_user_feature_id;
use deacon_core::features::{OptionSetKey, ResolvedFeature, canonical_feature_id};
use deacon_core::lockfile::{LockfilePins, get_lockfile_path};
use deacon_core::oci::{FeatureFetcher, FeatureRef, HttpClient};
use deacon_core::registry_parser::parse_registry_reference;

use crate::cli::FeaturesCommands;
use crate::commands::shared::feature_resolver::resolve_features_ordered;
use crate::commands::shared::lockfile::check_lockfile_shape;
use crate::commands::shared::stdout_document::write_stdout_text;

/// Inputs to the `features` group, resolved at the CLI tier.
#[derive(Debug)]
pub struct FeaturesArgs {
    pub command: FeaturesCommands,
    pub workspace_folder: Option<PathBuf>,
    pub config_path: Option<PathBuf>,
    pub strictness: deacon_core::strict::Strictness,
}

/// Dispatch a `features` subcommand.
pub async fn execute_features(args: FeaturesArgs) -> Result<()> {
    match args.command {
        FeaturesCommands::ResolveDependencies {} => {
            resolve_dependencies(
                args.workspace_folder.as_deref(),
                args.config_path.as_deref(),
                args.strictness,
            )
            .await
        }
    }
}

/// The configuration `resolve-dependencies` reads: `--config` when given, else
/// the reference's own detection, which tries `<workspace>/.devcontainer.json`
/// FIRST and falls back to `<workspace>/.devcontainer/devcontainer.json`
/// (`resolveDependencies.ts`; note the order is the reverse of the other
/// commands' discovery).
fn config_path_for(workspace: &Path, config: Option<&Path>) -> PathBuf {
    if let Some(config) = config {
        return deacon_core::workspace::absolutize(config);
    }
    let root = workspace.join(".devcontainer.json");
    if root.is_file() {
        root
    } else {
        workspace.join(".devcontainer").join("devcontainer.json")
    }
}

#[tracing::instrument(level = "info", skip_all, name = "features.resolve_dependencies")]
async fn resolve_dependencies(
    workspace_folder: Option<&Path>,
    config: Option<&Path>,
    strictness: deacon_core::strict::Strictness,
) -> Result<()> {
    let workspace = match workspace_folder {
        Some(folder) => deacon_core::workspace::absolutize(folder),
        None => std::env::current_dir().context("Failed to read the current directory")?,
    };
    let config_path = config_path_for(&workspace, config);
    let not_found = || {
        anyhow::anyhow!(
            "Dev container config ({}) not found.",
            config_path.display()
        )
    };
    if !config_path.is_file() {
        return Err(not_found());
    }
    let config = match ConfigLoader::load_with_extends(&config_path, strictness).await {
        Ok(config) => config,
        Err(DeaconError::Config(ConfigError::NotFound { .. })) => return Err(not_found()),
        Err(e) => return Err(e.into()),
    };
    // The post-substitution checks every command that loads a configuration runs
    // (#1116 follow-up).
    ConfigLoader::validate_loaded(&config, &config_path, &workspace, strictness)?;

    // The reference's `userFeaturesToArray` returns `undefined` for an absent or
    // empty `features` object, and the command exits 1 on it.
    let declared: Vec<(String, serde_json::Value)> = match config.features().as_object() {
        Some(map) if !map.is_empty() => map.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        _ => anyhow::bail!(
            "Could not parse features object in configuration '{}'",
            config_path.display()
        ),
    };

    let config_dir = config_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| workspace.clone());
    // READ the lockfile for its pins, as the reference's `readLockfile` does; never write it.
    // Read before anything is fetched, and held to the spec's shape the way `up`,
    // `build` and `outdated` hold it (#1029): one warning by default, exit 1 under
    // `--strict`, the pins unchanged either way.
    let lockfile_path = get_lockfile_path(&config_path);
    let pins = check_lockfile_shape(
        &lockfile_path,
        strictness,
        &format!("Failed to read lockfile at '{}'", lockfile_path.display()),
    )
    .await?;

    let fetcher =
        deacon_core::oci::default_fetcher().context("Failed to initialize OCI feature fetcher")?;
    let resolved = resolve_features_ordered(&config, &config_dir, &workspace, &fetcher).await?;

    let ids = install_order_ids(&resolved, &pins, &fetcher).await?;

    let graph = Graph::new(
        &declared,
        &resolved,
        config.override_feature_install_order.as_deref(),
    );
    let output = render(&graph, &ids)?;
    write_stdout_text(&output).context("Failed to write the resolved dependencies to stdout")
}

/// The `id` each install-order entry reports: the local id as written, or
/// `<registry>/<repository>@<manifest digest>` for an OCI Feature. The digest is
/// the one the lockfile pins when it pins one, fetched by digest exactly as the
/// install path does, so a pin the registry no longer serves fails here too.
async fn install_order_ids<C: HttpClient>(
    resolved: &[ResolvedFeature],
    pins: &LockfilePins,
    fetcher: &FeatureFetcher<C>,
) -> Result<Vec<String>> {
    let mut ids = Vec::with_capacity(resolved.len());
    for feature in resolved {
        let Some(feature_ref) = oci_ref(&feature.source) else {
            ids.push(feature.source.clone());
            continue;
        };
        let pin = pins
            .pin_for(&feature.source)
            .or_else(|| pins.pin_for(&canonical_feature_id(&feature.source)));
        let downloaded = fetcher
            .fetch_feature_pinned(&feature_ref, pin)
            .await
            .with_context(|| format!("Failed to fetch feature '{}'", feature.source))?;
        ids.push(format!(
            "{}/{}@{}",
            feature_ref.registry,
            feature_ref.repository(),
            downloaded.manifest_digest
        ));
    }
    Ok(ids)
}

fn is_local(id: &str) -> bool {
    id.starts_with("./") || id.starts_with("../") || id.starts_with('/')
}

/// Parse an OCI Feature id into its reference; `None` for a local or GitHub Releases id.
fn oci_ref(id: &str) -> Option<FeatureRef> {
    // A GitHub Releases id reports `userFeatureId`, as the reference's `default` arm (#1012).
    if is_local(id)
        || deacon_core::feature_ref::is_github_release_feature_id(id)
        || deacon_core::feature_ref::is_direct_tarball_feature_id(id)
    {
        return None;
    }
    let canonical = canonicalize_user_feature_id(id).ok()?;
    let (registry, namespace, name, tag) = parse_registry_reference(&canonical).ok()?;
    Some(FeatureRef::new(registry, namespace, name, tag))
}

/// The key `resolve_features_ordered` stores a Feature's `source` under: the id
/// as written for a local Feature, the canonical tag-bearing reference for OCI.
fn source_key(id: &str) -> String {
    oci_ref(id)
        .map(|r| r.reference())
        .unwrap_or_else(|| id.to_string())
}

/// One node of the dependency graph, as the reference's `FNode` names it.
struct Node<'a> {
    /// The id as first written, in `features` or in the `dependsOn` that pulled it in.
    user_feature_id: String,
    /// The options exactly as authored.
    options: serde_json::Value,
    /// `overrideFeatureInstallOrder` priority: N for the first entry, 1 for the last.
    round_priority: usize,
    feature: &'a ResolvedFeature,
}

struct Graph<'a> {
    /// Install-ordered, parallel to the resolver's output.
    nodes: Vec<Node<'a>>,
    /// Index into `nodes` of each declared Feature, in declaration order.
    roots: Vec<usize>,
}

impl<'a> Graph<'a> {
    fn new(
        declared: &[(String, serde_json::Value)],
        resolved: &'a [ResolvedFeature],
        override_order: Option<&[String]>,
    ) -> Self {
        // Every authored reference, in the order the reference's worklist meets
        // them: the declared Features, then each resolved Feature's `dependsOn`.
        let mut authored: Vec<(String, serde_json::Value)> = declared.to_vec();
        for feature in resolved {
            let mut deps: Vec<_> = feature.metadata.depends_on.iter().collect();
            deps.sort_by(|a, b| a.0.cmp(b.0));
            authored.extend(deps.into_iter().map(|(k, v)| (k.clone(), v.clone())));
        }

        let nodes = resolved
            .iter()
            .map(|feature| {
                let (user_feature_id, options) = authored
                    .iter()
                    .find(|(id, value)| matches(feature, id, value))
                    .cloned()
                    .unwrap_or_else(|| {
                        (
                            feature.source.clone(),
                            serde_json::to_value(&feature.options).unwrap_or_default(),
                        )
                    });
                let round_priority = override_order
                    .map(|order| {
                        order
                            .iter()
                            .enumerate()
                            .filter(|(_, id)| satisfies_soft_dependency(feature, id))
                            .map(|(i, _)| order.len() - i)
                            .max()
                            .unwrap_or(0)
                    })
                    .unwrap_or(0);
                Node {
                    user_feature_id,
                    options,
                    round_priority,
                    feature,
                }
            })
            .collect::<Vec<_>>();

        let roots = declared
            .iter()
            .filter_map(|(id, value)| nodes.iter().position(|n| matches(n.feature, id, value)))
            .collect();
        Graph { nodes, roots }
    }

    /// The Mermaid flowchart: per root, its node, then its subtree's edges.
    fn mermaid(&self) -> String {
        let mut out = String::from("flowchart\n");
        for &root in &self.roots {
            out.push_str(&self.node_label(root));
            out.push('\n');
            let mut edges = Vec::new();
            self.subtree(root, &mut vec![root], &mut edges);
            for edge in edges {
                out.push_str(&edge);
                out.push('\n');
            }
        }
        out
    }

    /// `generateMermaidSubtree`: a `-->` edge to every node equal to each
    /// `dependsOn` target and a `-.->` edge to every node satisfying each
    /// `installsAfter` entry, recursing through the hard dependencies. `path`
    /// stops a cycle from recursing forever; the resolver rejects cycles anyway.
    fn subtree(&self, current: usize, path: &mut Vec<usize>, acc: &mut Vec<String>) {
        let feature = self.nodes[current].feature;
        let mut deps: Vec<_> = feature.metadata.depends_on.iter().collect();
        deps.sort_by(|a, b| a.0.cmp(b.0));
        for (dep_id, dep_value) in deps {
            let targets: Vec<usize> = (0..self.nodes.len())
                .filter(|&w| matches(self.nodes[w].feature, dep_id, dep_value))
                .collect();
            for &w in &targets {
                acc.push(format!(
                    "{} --> {}",
                    self.node_label(current),
                    self.node_label(w)
                ));
            }
            if let Some(&child) = targets.first() {
                if !path.contains(&child) {
                    path.push(child);
                    self.subtree(child, path, acc);
                    path.pop();
                }
            }
        }
        for soft in &feature.metadata.installs_after {
            for w in 0..self.nodes.len() {
                if satisfies_soft_dependency(self.nodes[w].feature, soft) {
                    acc.push(format!(
                        "{} -.-> {}",
                        self.node_label(current),
                        self.node_label(w)
                    ));
                }
            }
        }
    }

    /// `<hash>[<id><br/><priority><br>aliases: <id>]`.
    fn node_label(&self, index: usize) -> String {
        let node = &self.nodes[index];
        let aliases = if node.feature.metadata.id.is_empty() {
            String::new()
        } else {
            format!("<br>aliases: {}", node.feature.metadata.id)
        };
        let description = serde_json::json!({
            "userFeatureId": node.user_feature_id,
            "options": node.options,
            "roundPriority": node.round_priority,
            "source": node.feature.id,
        });
        let digest = Sha256::digest(description.to_string().as_bytes());
        let hash: String = digest.iter().take(3).map(|b| format!("{b:02x}")).collect();
        format!(
            "{hash}[{}<br/><{}>{aliases}]",
            node.user_feature_id, node.round_priority
        )
    }
}

/// Is `feature` the instance the authored reference `id: value` names? Same
/// resolved source and the same option set, authored type included (`false` is
/// not `{}`, #1006) — the spec's Feature Equality.
fn matches(feature: &ResolvedFeature, id: &str, value: &serde_json::Value) -> bool {
    source_key(id) == feature.source && OptionSetKey::of_json(value) == feature.option_set()
}

/// The reference's `satisfiesSoftDependency`: the same resource, tag ignored.
fn satisfies_soft_dependency(feature: &ResolvedFeature, id: &str) -> bool {
    canonical_feature_id(&source_key(id)) == canonical_feature_id(&feature.source)
}

#[derive(Serialize)]
struct InstallOrderEntry<'a> {
    id: &'a str,
    options: &'a serde_json::Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ResolveDependenciesOutput<'a> {
    install_order: Vec<InstallOrderEntry<'a>>,
}

/// stdout: the flowchart, a blank line (the reference `console.log`s a string
/// that already ends in a newline), then the JSON document and a newline.
fn render(graph: &Graph<'_>, ids: &[String]) -> Result<String> {
    let document = ResolveDependenciesOutput {
        install_order: graph
            .nodes
            .iter()
            .zip(ids)
            .map(|(node, id)| InstallOrderEntry {
                id,
                options: &node.options,
            })
            .collect(),
    };
    let json =
        serde_json::to_string_pretty(&document).context("Failed to serialize the install order")?;
    Ok(format!("{}\n{json}\n", graph.mermaid()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use deacon_core::config::DevContainerConfig;
    use deacon_core::oci::default_fetcher;

    fn write_feature(workspace: &Path, name: &str, body: &str) {
        let dir = workspace.join(".devcontainer").join("features").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("devcontainer-feature.json"), body).unwrap();
        std::fs::write(dir.join("install.sh"), "#!/bin/sh\ntrue\n").unwrap();
    }

    async fn run(workspace: &Path, config: serde_json::Value) -> String {
        let declared: Vec<(String, serde_json::Value)> = config["features"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let config: DevContainerConfig = serde_json::from_value(config).unwrap();
        let fetcher = default_fetcher().unwrap();
        let config_dir = workspace.join(".devcontainer");
        let resolved = resolve_features_ordered(&config, &config_dir, workspace, &fetcher)
            .await
            .unwrap();
        let ids = install_order_ids(&resolved, &LockfilePins::default(), &fetcher)
            .await
            .unwrap();
        let graph = Graph::new(
            &declared,
            &resolved,
            config.override_feature_install_order.as_deref(),
        );
        render(&graph, &ids).unwrap()
    }

    /// Drop the opaque six-hex node hashes, which are deacon's own.
    fn without_hashes(text: &str) -> String {
        let re = regex::Regex::new(r"\b[0-9a-f]{6}\[").unwrap();
        re.replace_all(text, "#[").into_owned()
    }

    fn json_part(output: &str) -> serde_json::Value {
        let start = output.find("\n{").expect("JSON document") + 1;
        serde_json::from_str(&output[start..]).unwrap()
    }

    /// Measured against the reference CLI 0.93.0 on the same layout: `app`
    /// hard-depends on `lib`, `soft` installs after `app`.
    #[tokio::test]
    async fn matches_the_reference_on_local_depends_on_and_installs_after() {
        let dir = tempfile::tempdir().unwrap();
        write_feature(
            dir.path(),
            "lib",
            r#"{"id":"lib","version":"1.0.0","name":"Lib"}"#,
        );
        write_feature(
            dir.path(),
            "app",
            r#"{"id":"app","version":"1.0.0","name":"App","options":{"greeting":{"type":"string","default":"hi"}},"dependsOn":{"./features/lib":{}}}"#,
        );
        write_feature(
            dir.path(),
            "soft",
            r#"{"id":"soft","version":"1.0.0","name":"Soft","installsAfter":["./features/app"]}"#,
        );
        let output = run(
            dir.path(),
            serde_json::json!({
                "image": "alpine:3.18",
                "features": {"./features/app": {"greeting": "hey"}, "./features/soft": true}
            }),
        )
        .await;

        assert_eq!(
            without_hashes(&output),
            "flowchart\n\
             #[./features/app<br/><0><br>aliases: app]\n\
             #[./features/app<br/><0><br>aliases: app] --> #[./features/lib<br/><0><br>aliases: lib]\n\
             #[./features/soft<br/><0><br>aliases: soft]\n\
             #[./features/soft<br/><0><br>aliases: soft] -.-> #[./features/app<br/><0><br>aliases: app]\n\
             \n\
             {\n  \"installOrder\": [\n    {\n      \"id\": \"./features/lib\",\n      \"options\": {}\n    },\n    {\n      \"id\": \"./features/app\",\n      \"options\": {\n        \"greeting\": \"hey\"\n      }\n    },\n    {\n      \"id\": \"./features/soft\",\n      \"options\": true\n    }\n  ]\n}\n"
        );
    }

    /// `overrideFeatureInstallOrder` raises the node's round priority (N for the
    /// first entry) and moves it first, as measured on the reference.
    #[tokio::test]
    async fn override_install_order_sets_round_priority() {
        let dir = tempfile::tempdir().unwrap();
        write_feature(dir.path(), "lib", r#"{"id":"lib","version":"1.0.0"}"#);
        write_feature(dir.path(), "soft", r#"{"id":"soft","version":"1.0.0"}"#);
        let output = run(
            dir.path(),
            serde_json::json!({
                "image": "alpine:3.18",
                "features": {"./features/lib": {}, "./features/soft": {}},
                "overrideFeatureInstallOrder": ["./features/soft"]
            }),
        )
        .await;
        assert!(
            without_hashes(&output).starts_with(
                "flowchart\n#[./features/lib<br/><0><br>aliases: lib]\n\
                 #[./features/soft<br/><1><br>aliases: soft]\n\n"
            ),
            "{output}"
        );
        assert_eq!(
            json_part(&output),
            serde_json::json!({"installOrder": [
                {"id": "./features/soft", "options": {}},
                {"id": "./features/lib", "options": {}}
            ]})
        );
    }

    /// A string value is echoed as authored, not as the `{"version": …}` map the
    /// resolver turns it into.
    #[tokio::test]
    async fn options_are_echoed_as_authored() {
        let dir = tempfile::tempdir().unwrap();
        write_feature(dir.path(), "app", r#"{"id":"app","version":"1.0.0"}"#);
        let output = run(
            dir.path(),
            serde_json::json!({"image": "alpine:3.18", "features": {"./features/app": "2.0"}}),
        )
        .await;
        assert_eq!(
            json_part(&output),
            serde_json::json!({"installOrder": [{"id": "./features/app", "options": "2.0"}]})
        );
    }

    #[test]
    fn root_devcontainer_json_is_detected_first() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".devcontainer")).unwrap();
        std::fs::write(dir.path().join(".devcontainer/devcontainer.json"), "{}").unwrap();
        assert_eq!(
            config_path_for(dir.path(), None),
            dir.path().join(".devcontainer/devcontainer.json")
        );
        std::fs::write(dir.path().join(".devcontainer.json"), "{}").unwrap();
        assert_eq!(
            config_path_for(dir.path(), None),
            dir.path().join(".devcontainer.json")
        );
    }
}
