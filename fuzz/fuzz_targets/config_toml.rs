//! `config.toml` (`gpuviewer_tui::config`, hand-parsed flat `key = value`): a config
//! file can NEVER stop startup — any text parses to a Config plus warnings. The setup
//! screen's column/panel lists (`gpuviewer_tui::setup`) are parsed on the way.
#![no_main]

use libfuzzer_sys::fuzz_target;

use gpuviewer_tui::config;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (cfg, _warnings) = config::parse(&text);
    if let Some(ms) = cfg.interval_ms {
        std::hint::black_box(ms);
    }
});
