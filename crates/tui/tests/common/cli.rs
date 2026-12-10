//! Shared helpers for the CLI suites that run the real built binary hermetically.
#![allow(dead_code)] // each test target uses a different subset

use std::path::{Path, PathBuf};
use std::process::Command;

pub fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_gpuviewer"))
}

/// The binary with EVERY per-OS data-dir and config root redirected to `dir` on the child
/// process only (XDG_DATA_HOME/HOME/LOCALAPPDATA/USERPROFILE + XDG_CONFIG_HOME/APPDATA), so
/// a developer's real history and config can never be read or written.
pub fn bin_hermetic(dir: &Path) -> Command {
    let mut cmd = bin();
    cmd.env("XDG_DATA_HOME", dir)
        .env("HOME", dir)
        .env("LOCALAPPDATA", dir)
        .env("USERPROFILE", dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("APPDATA", dir);
    cmd
}

/// A unique scratch directory per test under the OS temp dir.
pub fn scratch_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("gpuviewer-cli-{tag}-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
