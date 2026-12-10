//! GUI preferences, persisted in the ONE config file the TUI uses too — `config.toml`,
//! as `gui_*` keys (`gui_theme = dark`), through `gpuviewer_ipc::config`, which edits
//! the file in place so the TUI's keys and the user's comments survive every save. The
//! pre-0.3 `gui.conf` is migrated into it once (and renamed `gui.conf.migrated`).
//! [`Settings::parse`]/[`Settings::render`] keep speaking the unprefixed `key = value`
//! text; the prefix is added and stripped at the file boundary. Like the TUI's config, a
//! bad file can never stop startup: unknown keys and bad values are ignored with defaults
//! kept.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::fmt::{MemUnits, TempUnits, Units};
use crate::theme::ThemePref;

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
}

/// The UI-scale choices the Settings screen offers (percent).
pub const UI_SCALES: [u16; 5] = [80, 100, 125, 150, 200];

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
        }
    }
}

/// Below this window width the device rail collapses on its own: the hero chart needs
/// the room more than the full cards do.
pub const RAIL_AUTO_COLLAPSE_W: f32 = 900.0;

/// Whether the rail renders collapsed: the saved choice on a wide window; on a narrow one
/// collapsed unless the user opened it for this session (`narrow_open`).
pub fn rail_collapsed(saved: bool, width: f32, narrow_open: bool) -> bool {
    if width < RAIL_AUTO_COLLAPSE_W {
        !narrow_open
    } else {
        saved
    }
}

/// `$XDG_CONFIG_HOME/gpuviewer` else `~/.config/gpuviewer` (Linux); Application Support
/// (macOS); `%APPDATA%\gpuviewer` else `%USERPROFILE%\AppData\Roaming\gpuviewer`
/// (Windows). Empty variables count as unset. One copy, shared with the TUI.
pub fn config_dir_from(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    gpuviewer_ipc::config::config_dir_from(get)
}

/// The shared `config.toml` (the GUI's keys are its `gui_*` lines).
pub fn default_path() -> Option<PathBuf> {
    gpuviewer_ipc::config::config_path()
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
             ui_scale = {}\n",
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
        )
    }

    pub fn load() -> Settings {
        let Some(dir) = config_dir_from(|k| std::env::var_os(k)) else {
            return Settings::default();
        };
        let (text, note) = gpuviewer_ipc::config::load_gui_text(&dir);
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
        gpuviewer_ipc::config::update_file(&p, |doc| {
            gpuviewer_ipc::config::set_gui_section(doc, &text)
        })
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

    /// The rail: the saved choice rules a wide window; a narrow one collapses it unless
    /// the user opened it this session — and the saved choice survives either way.
    #[test]
    fn the_rail_auto_collapses_on_a_narrow_window() {
        assert!(!rail_collapsed(false, 1440.0, false));
        assert!(rail_collapsed(true, 1440.0, false));
        assert!(rail_collapsed(false, 800.0, false), "narrow: collapsed");
        assert!(
            !rail_collapsed(true, 800.0, true),
            "narrow but opened by hand"
        );
        assert!(rail_collapsed(false, RAIL_AUTO_COLLAPSE_W - 1.0, false));
        assert!(!rail_collapsed(false, RAIL_AUTO_COLLAPSE_W, false));
        let s = Settings::parse("device_rail = collapsed\ndrawer = closed\n");
        assert!(s.rail_collapsed && !s.drawer_open);
        let d = Settings::parse("");
        assert!(
            !d.rail_collapsed && d.drawer_open,
            "defaults: rail open, drawer open"
        );
    }

    /// The settings survive the trip through the SHARED file: rendered, written as
    /// `gui_*` beside the TUI's keys (which stay untouched), and read back.
    #[test]
    fn settings_round_trip_through_the_shared_config_file() {
        use gpuviewer_ipc::config::{gui_section, set_gui_section, Doc};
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
        for _ in 0..20_000 {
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
