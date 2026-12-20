// `println!`/`print!` panic when stdout is a closed pipe (Rust ignores
// SIGPIPE), and `eprintln!`/`eprint!` likewise on a closed stderr. Runtime
// stdout goes through fallible writers instead (#867), runtime stderr through
// `deacon_core::io::write_stderr_{line,text}` (#869); the macros are listed in clippy.toml's `disallowed-macros` and the lint is raised
// to `deny` here (the workspace default is `allow`, so tests may print). A
// `#[cfg(test)]` module in this crate that must print opts out with
// `#[allow(clippy::disallowed_macros)]`.
#![deny(clippy::disallowed_macros)]

pub mod cli;
#[doc(hidden)]
pub mod cli_reference;
pub mod commands;
pub mod runtime_utils;
pub mod ui;
