//! `config.toml` (`crates/tui/src/config.rs`, hand-parsed flat `key = value`): a config
//! file can NEVER stop startup — any text parses to a Config plus warnings.
//!
//! The tui is a binary crate, so its module is compiled in here by path; the shim mirrors
//! the two enums it names from `crate::app` (a drifted shim fails this build, loudly).
#![no_main]
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../crates/tui/src/config.rs"]
mod config;

mod app {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ChartStyle {
        Braille,
        Solid,
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum StoryFilter {
        All,
        Warnings,
        Facts,
    }
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (cfg, _warnings) = config::parse(&text);
    if let Some(ms) = cfg.interval_ms {
        std::hint::black_box(ms);
    }
});
