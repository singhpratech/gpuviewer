//! Human formatting. Every function that takes an `Option` renders `None` as the em dash
//! — "not reported here" — and never as zero.

use chrono::{Local, TimeZone};

/// The placeholder for an absent reading.
pub const NA: &str = "—";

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

pub fn pct(v: f32) -> String {
    format!("{v:.0}%")
}

pub fn pct_opt(v: Option<f32>) -> String {
    v.map_or_else(|| NA.to_string(), pct)
}

pub fn watts(mw: u32) -> String {
    format!("{:.0} W", mw as f64 / 1000.0)
}

pub fn watts_opt(mw: Option<u32>) -> String {
    mw.map_or_else(|| NA.to_string(), watts)
}

/// Compact duration: `4h 16m`, `22m`, `45s`, `3d 2h`.
pub fn dur(ms: u64) -> String {
    let s = ms / 1000;
    let (d, h, m) = (s / 86_400, (s % 86_400) / 3600, (s % 3600) / 60);
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        format!("{s}s")
    }
}

/// Energy in the friendliest unit: `0.86 kWh`, `412 Wh`, `3.1 Wh`.
pub fn energy_wh(wh: f64) -> String {
    if wh >= 1000.0 {
        format!("{:.2} kWh", wh / 1000.0)
    } else if wh >= 100.0 {
        format!("{wh:.0} Wh")
    } else if wh >= 1.0 {
        format!("{wh:.1} Wh")
    } else {
        format!("{:.0} mWh", wh * 1000.0)
    }
}

/// Local wall-clock `HH:MM:SS`.
pub fn clock(ts_ms: u64) -> String {
    local(ts_ms).map_or_else(|| NA.into(), |t| t.format("%H:%M:%S").to_string())
}

/// Local wall-clock `HH:MM`.
pub fn hm(ts_ms: u64) -> String {
    local(ts_ms).map_or_else(|| NA.into(), |t| t.format("%H:%M").to_string())
}

/// Local `Tue 02:14:31` — for replay labels where the day matters.
pub fn day_clock(ts_ms: u64) -> String {
    local(ts_ms).map_or_else(|| NA.into(), |t| t.format("%a %H:%M:%S").to_string())
}

/// Local `Dec 08 02:14` — timeline axes at multi-day zoom.
pub fn date_hm(ts_ms: u64) -> String {
    local(ts_ms).map_or_else(|| NA.into(), |t| t.format("%b %d %H:%M").to_string())
}

/// File-name-safe local stamp: `20261208-021431`.
pub fn file_stamp(ts_ms: u64) -> String {
    local(ts_ms).map_or_else(|| "0".into(), |t| t.format("%Y%m%d-%H%M%S").to_string())
}

fn local(ts_ms: u64) -> Option<chrono::DateTime<Local>> {
    Local.timestamp_millis_opt(ts_ms as i64).single()
}

/// Shorten to `max` chars with an ellipsis.
pub fn ellipsize(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn none_renders_as_dash_never_zero() {
        let u = Units::default();
        assert_eq!(u.bytes_opt(None), NA);
        assert_eq!(u.temp_opt(None), NA);
        assert_eq!(pct_opt(None), NA);
        assert_eq!(watts_opt(None), NA);
        assert_eq!(u.used_of(None, None), NA);
        assert_eq!(u.used_of(None, Some(1 << 30)), "— / 1.0 GiB");
    }

    #[test]
    fn units_switch_scale_and_label() {
        let gib = 14_u64 * 1024 * 1024 * 1024 + 100 * 1024 * 1024;
        let b = Units::default();
        assert_eq!(b.bytes(gib), "14.1 GiB");
        assert_eq!(b.bytes(402 * 1024 * 1024), "402 MiB");
        assert_eq!(b.used_of(Some(gib), Some(16 << 30)), "14.1 / 16 GiB");
        let d = Units {
            mem: MemUnits::Decimal,
            temp: TempUnits::Fahrenheit,
        };
        assert_eq!(d.bytes(2_000_000_000), "2.0 GB");
        assert_eq!(d.temp(100.0), "212 °F");
        assert!((d.temp_value(0.0) - 32.0).abs() < 1e-9);
    }

    #[test]
    fn durations_and_energy_are_compact() {
        assert_eq!(dur(45_000), "45s");
        assert_eq!(dur(22 * 60_000), "22m");
        assert_eq!(dur((4 * 3600 + 16 * 60) * 1000), "4h 16m");
        assert_eq!(dur((3 * 86_400 + 2 * 3600) * 1000), "3d 2h");
        assert_eq!(energy_wh(860.0), "860 Wh");
        assert_eq!(energy_wh(1234.0), "1.23 kWh");
        assert_eq!(energy_wh(2.94), "2.9 Wh");
        assert_eq!(energy_wh(0.5), "500 mWh");
        assert_eq!(ellipsize("abcdef", 4), "abc…");
        assert_eq!(ellipsize("abc", 4), "abc");
    }
}
