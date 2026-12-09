//! GUI preferences, persisted as flat `key = value` lines in `gui.conf` beside the TUI's
//! `config.toml` (same env-var-only directory chain, so tests and CI can redirect it).
//! Like the TUI's config, a bad file can never stop startup: unknown keys and bad values
//! are ignored with defaults kept.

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
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: ThemePref::Auto,
            units: Units::default(),
            interval_ms: 1000,
            keep_tray: true,
        }
    }
}

/// `$XDG_CONFIG_HOME/gpuviewer` else `~/.config/gpuviewer` (Linux); Application Support
/// (macOS); `%APPDATA%\gpuviewer` else `%USERPROFILE%\AppData\Roaming\gpuviewer`
/// (Windows). Empty variables count as unset.
pub fn config_dir_from(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |k: &str| get(k).filter(|v| !v.is_empty());
    if cfg!(windows) {
        var("APPDATA")
            .map(|v| PathBuf::from(v).join("gpuviewer"))
            .or_else(|| {
                var("USERPROFILE").map(|v| {
                    PathBuf::from(v)
                        .join("AppData")
                        .join("Roaming")
                        .join("gpuviewer")
                })
            })
    } else if cfg!(target_os = "macos") {
        var("HOME").map(|v| PathBuf::from(v).join("Library/Application Support/gpuviewer"))
    } else {
        var("XDG_CONFIG_HOME")
            .map(|v| PathBuf::from(v).join("gpuviewer"))
            .or_else(|| var("HOME").map(|v| PathBuf::from(v).join(".config/gpuviewer")))
    }
}

pub fn default_path() -> Option<PathBuf> {
    config_dir_from(|k| std::env::var_os(k)).map(|d| d.join("gui.conf"))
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
             keep_recording_in_tray = {}\n",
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
            self.keep_tray
        )
    }

    pub fn load() -> Settings {
        default_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| Settings::parse(&t))
            .unwrap_or_default()
    }

    pub fn save(&self) -> Result<(), String> {
        let p = default_path().ok_or("no config directory ($HOME unset)")?;
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
        }
        std::fs::write(&p, self.render()).map_err(|e| format!("{}: {e}", p.display()))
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
        };
        assert_eq!(Settings::parse(&s.render()), s);
        let junk = Settings::parse("what\ntheme = neon\ninterval_ms = soon\n= =\nfoo = 1");
        assert_eq!(junk, Settings::default());
        assert_eq!(
            Settings::parse("interval_ms = 5").interval_ms,
            100,
            "clamped"
        );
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
