//! gpuviewer's terminal-app library half: the pure parsers and preference model the
//! `gpuviewer` binary (src/main.rs) uses — `config.toml`, the setup screen's column and
//! panel lists, the `--since`/`--until` time specs, and the doctor's readers of OS
//! version text. They live in a library so the cargo-fuzz targets (`fuzz/`) call the
//! same code the binary runs, never a `#[path]` copy of it.
//!
//! Not a stable API: the binary is the product; this crate's surface follows it.
#![deny(clippy::undocumented_unsafe_blocks)]

pub mod config;
pub mod doctor_parse;
pub mod prefs;
pub mod setup;
pub mod timespec;
