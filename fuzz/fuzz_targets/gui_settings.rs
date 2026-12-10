//! The GUI's settings file (`crates/gui/src/settings.rs`, compiled in by path; the shims
//! mirror the three enums it names from `crate::fmt` / `crate::theme` — a drifted shim
//! fails this build, loudly). Any text parses (a hand-edited file can never stop the GUI),
//! the scale stays inside the range the Settings screen can show, the interval keeps its
//! floor, and what `render` writes reads back as the same settings.
#![no_main]
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../crates/gui/src/settings.rs"]
mod settings;

mod fmt {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum MemUnits {
        #[default]
        Binary,
        Decimal,
    }
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum TempUnits {
        #[default]
        Celsius,
        Fahrenheit,
    }
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct Units {
        pub mem: MemUnits,
        pub temp: TempUnits,
    }
}

/// `settings::refit_window` names the default window size from the GUI's crate root.
const WINDOW_SIZE: (f32, f32) = (1440.0, 940.0);

mod theme {
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub enum ThemePref {
        #[default]
        Auto,
        Dark,
        Light,
    }
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let s = settings::Settings::parse(&text);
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
        settings::Settings::parse(&s.render()),
        s,
        "render → parse is not the identity"
    );
});
