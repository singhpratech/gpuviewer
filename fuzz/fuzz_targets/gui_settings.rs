//! The GUI's settings (`gpuviewer_ipc::gui_settings`: the `gui_*` keys of `config.toml`).
//! Any text parses (a hand-edited file can never stop the GUI), the scale stays inside
//! the range the Settings screen can show, the interval keeps its floor, and what
//! `render` writes reads back as the same settings.
#![no_main]

use libfuzzer_sys::fuzz_target;

use gpuviewer_ipc::gui_settings::Settings;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let s = Settings::parse(&text);
    assert!(
        (50..=300).contains(&s.ui_scale_pct),
        "ui_scale {} escaped its range",
        s.ui_scale_pct
    );
    assert!(
        s.interval_ms >= 100,
        "interval {} under its floor",
        s.interval_ms
    );
    assert_eq!(
        Settings::parse(&s.render()),
        s,
        "render → parse is not the identity"
    );
});
