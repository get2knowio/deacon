//! Core library for the DevContainer CLI
//!
//! This crate contains shared logic for configuration resolution, Docker integration,
//! feature system, template system, lifecycle execution, logging, and error handling.

// `println!`/`print!` panic when stdout is a closed pipe (Rust ignores
// SIGPIPE), and `eprintln!`/`eprint!` likewise on a closed stderr. Runtime
// stdout goes through fallible writers instead (#867), runtime stderr through
// `deacon_core::io::write_stderr_{line,text}` (#869); the macros are listed in clippy.toml's `disallowed-macros` and the lint is raised
// to `deny` here (the workspace default is `allow`, so tests may print). A
// `#[cfg(test)]` module in this crate that must print opts out with
// `#[allow(clippy::disallowed_macros)]`.
#![deny(clippy::disallowed_macros)]

pub mod browser;
pub mod build;
pub mod build_platform;
pub mod cache;
pub mod cleanup;
pub mod compose;
pub mod compose_overrides;
pub mod config;
pub mod config_schema;
pub mod container;
pub mod container_env_probe;
pub mod container_lifecycle;
pub mod container_markers;
pub mod control_manifest;
pub mod docker;
pub mod docker_retry;
pub mod dockerfile_generator;
pub mod dockerfile_utils;
pub mod doctor;
pub mod dotfiles;
pub mod entrypoint;
pub mod env_probe;
pub mod errors;
pub mod feature_ref;
pub mod feature_strict;
pub mod feature_syntax_directive;
pub mod features;
pub mod gpu;
pub(crate) mod hex;
pub mod host_ca;
pub mod host_requirements;
pub mod io;
pub mod jsonc;
pub mod jsonc_recover;
pub mod keepalive;
pub mod label_path;
pub mod lifecycle;
pub mod lockfile;
pub mod logging;
pub mod mount;
pub mod observability;
pub mod oci;
/// Feature version tracking and outdated detection.
/// Provides functionality for checking feature versions against registries.
pub mod outdated;
pub mod platform;
pub mod plugins;
pub mod port_forward;
pub mod ports;
pub mod progress;
pub mod redaction;
pub mod reference_image_name;
pub mod reference_merge;
pub mod registry_parser;
pub mod retry;
pub mod runtime;
pub mod runtime_cli;
pub mod secrets;
pub mod security;
pub mod semver_utils;
pub mod settings;
pub mod shell_session;
pub mod start_event;
pub mod state;
pub mod strict;
pub mod templates;
pub mod text;
pub mod trust;
pub mod user_mapping;
pub mod variable;
pub mod workspace;

// Re-export IndexMap for use by dependent crates (preserves insertion order for ordered maps)
pub use indexmap::IndexMap;

/// Get the version of the core library
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_version() {
        let version = version();
        assert!(!version.is_empty());
        assert!(version.contains('.'));
    }
}
