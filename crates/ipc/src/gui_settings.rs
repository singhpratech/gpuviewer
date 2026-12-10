//! The desktop GUI's preferences model — the `gui_*` keys of the ONE `config.toml` the
//! TUI uses too — and the units formatting it selects. It lives here, in a library, so
//! the cargo-fuzz `gui_settings` target calls the same parser the window runs (the GUI
//! re-exports everything from `gpuviewer-gui`'s `settings`/`fmt`/`theme` modules; its
//! window geometry helpers stay there).
//!
//! The file is edited in place through [`crate::config`], so the TUI's keys and the
//! user's comments survive every save. The pre-0.3 `gui.conf` is migrated into it once
//! (and renamed `gui.conf.migrated`). [`Settings::parse`]/[`Settings::render`] keep
//! speaking the unprefixed `key = value` text; the prefix is added and stripped at the
//! file boundary. Like the TUI's config, a bad file can never stop startup: unknown keys
//! and bad values are ignored with defaults kept.

use std::ffi::OsString;
use std::path::PathBuf;

/// The placeholder for an absent reading.
pub const NA: &str = "—";

/// User preference (Settings → Theme). `Auto` follows the OS color scheme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ThemePref {
    #[default]
    Auto,
    Dark,
    Light,
}

/// Memory units (Settings → Units).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MemUnits {
    /// GiB / MiB (powers of two — what drivers and nvidia-smi report).
    #[default]
    Binary,
    /// GB / MB (powers of ten).
    Decimal,
}

/// Temperature units (Settings → Units).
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

impl Units {
    fn base(self) -> (f64, f64, &'static str, &'static str) {
        match self.mem {
            MemUnits::Binary => (1024.0 * 1024.0 * 1024.0, 1024.0 * 1024.0, "GiB", "MiB"),
            MemUnits::Decimal => (1e9, 1e6, "GB", "MB"),
        }
    }

    /// `14.1 GiB`, `402 MiB`.
    pub fn bytes(self, b: u64) -> String {
        let (g, m, gs, ms) = self.base();
        let b = b as f64;
        if b >= g {
            format!("{:.1} {gs}", b / g)
        } else {
            format!("{:.0} {ms}", b / m)
        }
    }

    pub fn bytes_opt(self, b: Option<u64>) -> String {
        b.map_or_else(|| NA.to_string(), |b| self.bytes(b))
    }

    /// The bare number in the larger unit plus the unit (`("14.1", "GiB")`) for tiles
    /// that typeset them separately.
    pub fn gib_value(self, b: u64) -> f64 {
        b as f64 / self.base().0
    }

    pub fn big_unit(self) -> &'static str {
        self.base().2
    }

    /// `14.1 / 16 GiB` — used against total, in the total's unit.
    pub fn used_of(self, used: Option<u64>, total: Option<u64>) -> String {
        match (used, total) {
            (Some(u), Some(t)) => {
                let (g, _, gs, _) = self.base();
                format!("{:.1} / {} {gs}", u as f64 / g, trim_num(t as f64 / g))
            }
            (Some(u), None) => format!("{} of unknown total", self.bytes(u)),
            (None, Some(t)) => format!("{NA} / {}", self.bytes(t)),
            (None, None) => NA.to_string(),
        }
    }

    /// `83 °C` / `181 °F`.
    pub fn temp(self, c: f32) -> String {
        match self.temp {
            TempUnits::Celsius => format!("{c:.0} °C"),
            TempUnits::Fahrenheit => format!("{:.0} °F", c * 9.0 / 5.0 + 32.0),
        }
    }

    pub fn temp_opt(self, c: Option<f32>) -> String {
        c.map_or_else(|| NA.to_string(), |c| self.temp(c))
    }

    /// A temperature as a bare number in the chosen unit (chart axes).
    pub fn temp_value(self, c: f64) -> f64 {
        match self.temp {
            TempUnits::Celsius => c,
            TempUnits::Fahrenheit => c * 9.0 / 5.0 + 32.0,
        }
    }
}

/// `16` rather than `16.0`, `15.9` otherwise.
pub fn trim_num(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{:.0}", v.round())
    } else {
        format!("{v:.1}")
    }
}

/// Refresh intervals offered in Settings (ms).
pub const INTERVALS: [u64; 4] = [500, 1000, 2000, 5000];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub theme: ThemePref,
    pub units: Units,
    pub interval_ms: u64,
    /// Recording lives in the tray (default). Off = this window's child records, and
    /// recording stops with the window.
    pub keep_tray: bool,
    /// The dashboard's device rail is collapsed to index chips (the chevron toggles it).
    /// A narrow window collapses it regardless — see [`rail_collapsed`].
    pub rail_collapsed: bool,
    /// The "Processes & events" drawer under the main chart is open.
    pub drawer_open: bool,
    /// Interface scale, percent of the OS's own scaling (100 = as the OS draws it). On
    /// top of — never instead of — the display's DPI factor.
    pub ui_scale_pct: u16,
    /// Scale up automatically on a high-density monitor the OS reports at scale 1 (see
    /// [`auto_factor`]). Multiplies with `ui_scale_pct`.
    pub auto_dpi: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePref::Auto,
            units: Units::default(),
            interval_ms: 1000,
            keep_tray: true,
            rail_collapsed: false,
            drawer_open: true,
            ui_scale_pct: 100,
            auto_dpi: true,
        }
    }
}

/// `$XDG_CONFIG_HOME/gpuviewer` else `~/.config/gpuviewer` (Linux); Application Support
/// (macOS); `%APPDATA%\gpuviewer` else `%USERPROFILE%\AppData\Roaming\gpuviewer`
/// (Windows). Empty variables count as unset. One copy, shared with the TUI.
pub fn config_dir_from(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    crate::config::config_dir_from(get)
}

/// The shared `config.toml` (the GUI's keys are its `gui_*` lines).
pub fn default_path() -> Option<PathBuf> {
    crate::config::config_path()
}

impl Settings {
    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let v = v.trim().trim_matches('"');
            match k.trim() {
                "theme" => {
                    s.theme = match v {
                        "dark" => ThemePref::Dark,
                        "light" => ThemePref::Light,
                        _ => ThemePref::Auto,
                    }
                }
                "memory_units" => {
                    s.units.mem = if v == "decimal" {
                        MemUnits::Decimal
                    } else {
                        MemUnits::Binary
                    }
                }
                "temperature_units" => {
                    s.units.temp = if v == "fahrenheit" {
                        TempUnits::Fahrenheit
                    } else {
                        TempUnits::Celsius
                    }
                }
                "interval_ms" => {
                    if let Ok(ms) = v.parse::<u64>() {
                        s.interval_ms = ms.max(100);
                    }
                }
                "keep_recording_in_tray" => s.keep_tray = v != "false",
                "device_rail" => s.rail_collapsed = v == "collapsed",
                "drawer" => s.drawer_open = v != "closed",
                // Out-of-range or junk keeps 100%: a hand-edited file can never make the
                // window unreadably tiny or huge.
                "auto_dpi" => s.auto_dpi = v != "false",
                "ui_scale" => {
                    if let Ok(p) = v.trim_end_matches('%').parse::<u16>() {
                        if (50..=300).contains(&p) {
                            s.ui_scale_pct = p;
                        }
                    }
                }
                _ => {}
            }
        }
        s
    }

    pub fn render(&self) -> String {
        format!(
            "# gpuviewer-gui settings (written by the Settings screen)\n\
             theme = {}\n\
             memory_units = {}\n\
             temperature_units = {}\n\
             interval_ms = {}\n\
             keep_recording_in_tray = {}\n\
             device_rail = {}\n\
             drawer = {}\n\
             ui_scale = {}\n\
             auto_dpi = {}\n",
            match self.theme {
                ThemePref::Auto => "auto",
                ThemePref::Dark => "dark",
                ThemePref::Light => "light",
            },
            match self.units.mem {
                MemUnits::Binary => "binary",
                MemUnits::Decimal => "decimal",
            },
            match self.units.temp {
                TempUnits::Celsius => "celsius",
                TempUnits::Fahrenheit => "fahrenheit",
            },
            self.interval_ms,
            self.keep_tray,
            if self.rail_collapsed {
                "collapsed"
            } else {
                "expanded"
            },
            if self.drawer_open { "open" } else { "closed" },
            self.ui_scale_pct,
            self.auto_dpi,
        )
    }

    pub fn load() -> Settings {
        let Some(dir) = config_dir_from(|k| std::env::var_os(k)) else {
            return Settings::default();
        };
        let (text, note) = crate::config::load_gui_text(&dir);
        if let Some(n) = note {
            eprintln!("gpuviewer-gui: settings: {n}");
        }
        Settings::parse(&text)
    }

    /// Write this window's keys into the shared `config.toml` (as `gui_*`), leaving
    /// every other line — the TUI's keys, comments — as it was.
    pub fn save(&self) -> Result<(), String> {
        let p = default_path().ok_or("no config directory ($HOME unset)")?;
        let text = self.render();
        crate::config::update_file(&p, |doc| crate::config::set_gui_section(doc, &text))
            .map_err(|e| format!("{}: {e}", p.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_junk() {
        let s = Settings {
            theme: ThemePref::Light,
            units: Units {
                mem: MemUnits::Decimal,
                temp: TempUnits::Fahrenheit,
            },
            interval_ms: 2000,
            keep_tray: false,
            rail_collapsed: true,
            drawer_open: false,
            ui_scale_pct: 150,
            auto_dpi: false,
        };
        assert_eq!(Settings::parse(&s.render()), s);
        // The scale is bounded: junk or extremes keep 100%.
        for bad in ["ui_scale = 5", "ui_scale = 900", "ui_scale = big"] {
            assert_eq!(Settings::parse(bad).ui_scale_pct, 100, "{bad}");
        }
        assert_eq!(Settings::parse("ui_scale = 125%").ui_scale_pct, 125);
        let junk = Settings::parse("what\ntheme = neon\ninterval_ms = soon\n= =\nfoo = 1");
        assert_eq!(junk, Settings::default());
        assert_eq!(
            Settings::parse("interval_ms = 5").interval_ms,
            100,
            "clamped"
        );
    }

    /// The settings survive the trip through the SHARED file: rendered, written as
    /// `gui_*` beside the TUI's keys (which stay untouched), and read back.
    #[test]
    fn settings_round_trip_through_the_shared_config_file() {
        use crate::config::{gui_section, set_gui_section, Doc};
        let s = Settings {
            theme: ThemePref::Dark,
            interval_ms: 5000,
            drawer_open: false,
            ..Settings::default()
        };
        let mut doc = Doc::parse("# tui\ncolor = \"never\"   # mine\n");
        set_gui_section(&mut doc, &s.render());
        let text = doc.to_text();
        assert!(
            text.starts_with("# tui\ncolor = \"never\"   # mine\n"),
            "{text}"
        );
        assert!(text.contains("gui_theme = dark\n"), "{text}");
        assert!(!text.contains("\ntheme ="), "always prefixed: {text}");
        let back = Settings::parse(&gui_section(&Doc::parse(&text)));
        assert_eq!(back, s);
    }

    #[test]
    fn config_dir_honors_env_and_treats_empty_as_unset() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| OsString::from(*v))
            }
        };
        if cfg!(all(unix, not(target_os = "macos"))) {
            assert_eq!(
                config_dir_from(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")])),
                Some(PathBuf::from("/x/gpuviewer"))
            );
            assert_eq!(
                config_dir_from(env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")])),
                Some(PathBuf::from("/h/.config/gpuviewer"))
            );
        }
        assert_eq!(config_dir_from(env(&[("HOME", ""), ("APPDATA", "")])), None);
    }

    /// Break-it: garbage and mutated gui.conf text never panics, never yields an interval
    /// under the 100 ms floor, and whatever parses round-trips through `render`.
    #[test]
    fn settings_parser_survives_garbage_and_round_trips() {
        let base = Settings::default().render();
        let tokens = [
            "=",
            "\"",
            "#",
            "\n",
            "18446744073709551616",
            "-5",
            "日本",
            "\0",
            "dark",
        ];
        let mut x: u64 = 0x5E77;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..if cfg!(miri) { 200 } else { 20_000 } {
            let mut t: Vec<char> = base.chars().collect();
            for _ in 0..=(next() % 6) {
                let at = if t.is_empty() {
                    0
                } else {
                    (next() as usize) % t.len()
                };
                match next() % 3 {
                    0 if !t.is_empty() => {
                        t.remove(at);
                    }
                    1 => t.truncate(at),
                    _ => {
                        for (k, c) in tokens[(next() as usize) % tokens.len()].chars().enumerate() {
                            t.insert(at + k, c);
                        }
                    }
                }
            }
            let text: String = t.into_iter().collect();
            let s = Settings::parse(&text);
            assert!(s.interval_ms >= 100, "{text:?}");
            assert_eq!(Settings::parse(&s.render()).render(), s.render());
        }
    }
}
