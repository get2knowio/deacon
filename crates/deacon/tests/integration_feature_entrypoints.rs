//! Integration tests for feature entrypoints
//!
//! Tests `build_entrypoint_chain()` and the keep-alive script the entrypoints run in
//! (`deacon_core::keepalive`) with realistic feature configurations. The reference CLI
//! writes each Feature entrypoint as its own line of the container's keep-alive script,
//! between the `trap` and `exec "$@"` (`singleContainer.ts` 0.93.0 :384-390), so these
//! check the order the chain collects them in and where the script places them.
//!
//! This is part of the "docker-shared" nextest group. These tests do NOT require
//! Docker -- they test library functions directly.
//!
//! Test Coverage:
//! - T039: Integration tests for entrypoint chaining behavior

use std::collections::HashMap;

use deacon_core::features::{
    EntrypointChain, FeatureMetadata, OptionValue, ResolvedFeature, build_entrypoint_chain,
};
use deacon_core::keepalive::single_container_cmd;

/// Helper to create a ResolvedFeature with an optional entrypoint.
///
/// All metadata fields that are not relevant to entrypoint chaining
/// are set to sensible defaults (empty collections, None values).
fn make_feature(id: &str, entrypoint: Option<&str>) -> ResolvedFeature {
    ResolvedFeature {
        options_form: Default::default(),
        id: id.to_string(),
        source: format!("ghcr.io/test/{}", id),
        options: HashMap::new(),
        metadata: FeatureMetadata {
            id: id.to_string(),
            version: Some("1.0.0".to_string()),
            name: Some(format!("Test Feature {}", id)),
            description: None,
            documentation_url: None,
            license_url: None,
            options: Default::default(),
            container_env: Default::default(),
            customizations: None,
            mounts: vec![],
            init: None,
            privileged: None,
            cap_add: vec![],
            security_opt: vec![],
            entrypoint: entrypoint.map(|s| s.to_string()),
            installs_after: vec![],
            depends_on: Default::default(),
            on_create_command: None,
            update_content_command: None,
            post_create_command: None,
            post_start_command: None,
            post_attach_command: None,
        },
    }
}

fn chain(eps: &[&str]) -> EntrypointChain {
    EntrypointChain::new(eps.iter().map(|s| s.to_string()).collect())
}

/// The keep-alive script a container with `chain` runs.
fn script(chain: &EntrypointChain) -> String {
    single_container_cmd(chain.entrypoints(), &[])[1].clone()
}

// ============================================================================
// build_entrypoint_chain tests
// ============================================================================

/// No features, no config entrypoint => empty
#[test]
fn test_entrypoint_chain_no_features_no_config() {
    let features: Vec<ResolvedFeature> = vec![];
    let chain = build_entrypoint_chain(&features, None);
    assert!(chain.is_empty());
}

/// No features, config entrypoint present => just the config entrypoint
#[test]
fn test_entrypoint_chain_no_features_with_config_entrypoint() {
    let features: Vec<ResolvedFeature> = vec![];
    let built = build_entrypoint_chain(&features, Some("/custom/init.sh"));
    assert_eq!(built, chain(&["/custom/init.sh"]));
}

/// Single feature with no entrypoint, no config entrypoint => empty
#[test]
fn test_entrypoint_chain_single_feature_no_entrypoint() {
    let features = vec![make_feature("node", None)];
    let built = build_entrypoint_chain(&features, None);
    assert!(built.is_empty());
}

/// Simulates docker-in-docker feature which needs an init script.
#[test]
fn test_entrypoint_chain_docker_in_docker_scenario() {
    let features = vec![make_feature(
        "docker-in-docker",
        Some("/usr/local/share/docker-init.sh"),
    )];
    let built = build_entrypoint_chain(&features, None);
    assert_eq!(built, chain(&["/usr/local/share/docker-init.sh"]));
}

/// Docker-in-docker + SSH agent both need initialization, in order.
#[test]
fn test_entrypoint_chain_multiple_features_with_init() {
    let features = vec![
        make_feature("docker-in-docker", Some("/usr/local/share/docker-init.sh")),
        make_feature("ssh-agent", Some("/usr/local/share/ssh-init.sh")),
    ];
    let built = build_entrypoint_chain(&features, None);
    assert_eq!(
        built,
        chain(&[
            "/usr/local/share/docker-init.sh",
            "/usr/local/share/ssh-init.sh"
        ])
    );
}

/// Only the feature with an entrypoint appears.
#[test]
fn test_entrypoint_chain_mixed_features_some_without_entrypoint() {
    let features = vec![
        make_feature("node", None),
        make_feature("docker-in-docker", Some("/usr/local/share/docker-init.sh")),
        make_feature("python", None),
    ];
    let built = build_entrypoint_chain(&features, None);
    assert_eq!(built, chain(&["/usr/local/share/docker-init.sh"]));
}

/// Feature entrypoint first, config entrypoint last.
#[test]
fn test_entrypoint_chain_with_config_entrypoint() {
    let features = vec![make_feature(
        "docker-in-docker",
        Some("/usr/local/share/docker-init.sh"),
    )];
    let built = build_entrypoint_chain(&features, Some("/custom/init.sh"));
    assert_eq!(
        built,
        chain(&["/usr/local/share/docker-init.sh", "/custom/init.sh"])
    );
}

/// Multiple features with entrypoints + config entrypoint => all three in order
#[test]
fn test_entrypoint_chain_multiple_features_plus_config() {
    let features = vec![
        make_feature("docker-in-docker", Some("/usr/local/share/docker-init.sh")),
        make_feature("ssh-agent", Some("/usr/local/share/ssh-init.sh")),
    ];
    let built = build_entrypoint_chain(&features, Some("/custom/init.sh"));
    assert_eq!(
        built,
        chain(&[
            "/usr/local/share/docker-init.sh",
            "/usr/local/share/ssh-init.sh",
            "/custom/init.sh"
        ])
    );
}

/// All features have no entrypoints, but config has one
#[test]
fn test_entrypoint_chain_all_features_no_entrypoint_config_has_one() {
    let features = vec![
        make_feature("node", None),
        make_feature("python", None),
        make_feature("go", None),
    ];
    let built = build_entrypoint_chain(&features, Some("/config/entrypoint.sh"));
    assert_eq!(built, chain(&["/config/entrypoint.sh"]));
}

/// Feature installation order is preserved in the chain.
#[test]
fn test_entrypoint_chain_preserves_installation_order() {
    let features = vec![
        make_feature("alpha", Some("/alpha/init.sh")),
        make_feature("beta", Some("/beta/init.sh")),
        make_feature("gamma", Some("/gamma/init.sh")),
    ];
    let built = build_entrypoint_chain(&features, None);
    assert_eq!(
        built,
        chain(&["/alpha/init.sh", "/beta/init.sh", "/gamma/init.sh"])
    );
}

// ============================================================================
// The keep-alive script the entrypoints run in
// ============================================================================

/// End to end: many features, only some with entrypoints, plus a config entrypoint. The
/// script runs each, one per line and verbatim, after the trap and before `exec "$@"`.
#[test]
fn test_end_to_end_chain_to_keepalive_script() {
    let features = vec![
        make_feature("node", None),
        make_feature("docker-in-docker", Some("/usr/local/share/docker-init.sh")),
        make_feature("python", None),
        make_feature("ssh-agent", Some("/usr/local/share/ssh-init.sh")),
        make_feature("go", None),
    ];
    let built = build_entrypoint_chain(&features, Some("/app/startup.sh"));
    assert_eq!(
        script(&built),
        "echo Container started\n\
         trap \"exit 0\" 15\n\
         /usr/local/share/docker-init.sh\n\
         /usr/local/share/ssh-init.sh\n\
         /app/startup.sh\n\
         exec \"$@\"\n\
         while sleep 1 & wait $!; do :; done"
    );
}

/// With no entrypoints their line is empty, as in the reference.
#[test]
fn test_keepalive_script_without_entrypoints() {
    assert_eq!(
        script(&EntrypointChain::default()),
        "echo Container started\ntrap \"exit 0\" 15\n\nexec \"$@\"\nwhile sleep 1 & wait $!; do :; done"
    );
}

/// Verify that OptionValue import compiles -- this ensures the test's import list is correct
/// even if OptionValue is not directly used in entrypoint chain tests.
#[test]
fn test_option_value_import_compiles() {
    let _option = OptionValue::Boolean(true);
    let _option_str = OptionValue::String("test".to_string());
}
