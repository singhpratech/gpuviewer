//! `config.toml` (`crates/tui/src/config.rs`, hand-parsed flat `key = value`): a config
//! file can NEVER stop startup — any text parses to a Config plus warnings.
//!
//! The tui is a binary crate, so its modules are compiled in here by path (`config.rs`
//! and the setup screen's `setup.rs`, whose column/panel list parsers it calls); the
//! shim mirrors the three enums they name from `crate::app` (a drifted shim fails this
//! build, loudly). The lexical layer comes from `gpuviewer_ipc::config`, a real dep.
#![no_main]
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../crates/tui/src/config.rs"]
mod config;
#[path = "../../crates/tui/src/setup.rs"]
mod setup;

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
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub enum ChartPanel {
        UtilVram,
        PowerTemp,
        ClocksFan,
        Engines,
    }
    impl ChartPanel {
        pub const ALL: [ChartPanel; 4] = [
            ChartPanel::UtilVram,
            ChartPanel::PowerTemp,
            ChartPanel::ClocksFan,
            ChartPanel::Engines,
        ];
        pub fn label(self) -> &'static str {
            match self {
                ChartPanel::UtilVram => "util·vram",
                ChartPanel::PowerTemp => "power·temp",
                ChartPanel::ClocksFan => "clocks·fan",
                ChartPanel::Engines => "engines",
            }
        }
    }
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (cfg, _warnings) = config::parse(&text);
    if let Some(ms) = cfg.interval_ms {
        std::hint::black_box(ms);
    }
});
