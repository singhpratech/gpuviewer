//! The GT frequency table beyond RP0 and the measured clock: the hardware floor (RPn),
//! the efficient frequency (RP1 / RPe), the user-settable min/max caps, i915's boost
//! frequency, and the frequency the driver is requesting. All world-readable sysfs
//! (0444), both dialects:
//!
//! - i915: card-level `gt_RPn_freq_mhz`, `gt_RP1_freq_mhz`, `gt_min_freq_mhz`,
//!   `gt_max_freq_mhz`, `gt_boost_freq_mhz`, `gt_cur_freq_mhz` (requested).
//! - xe: `device/tile0/gt0/freq0/{rpn_freq, rpe_freq, min_freq, max_freq, cur_freq}`;
//!   xe has no boost file.
//!
//! A file that is absent or unparsable is `None` — its static reason names the file.
//! A 0 is no frequency (an unset slot), never "0 MHz".

use super::*;
use crate::model::DeviceLimits;

/// A frequency file's value, MHz; absent, unparsable or 0 → `None`.
fn mhz(path: &Path) -> Option<u32> {
    read_parse::<u32>(path).filter(|&m| m > 0)
}

impl IntelDevice {
    /// The per-dialect path of one frequency file (`None` where the dialect has none).
    fn freq_file(&self, which: FreqFile) -> Option<PathBuf> {
        let (i915, xe) = match which {
            FreqFile::Floor => ("gt_RPn_freq_mhz", Some("rpn_freq")),
            FreqFile::Efficient => ("gt_RP1_freq_mhz", Some("rpe_freq")),
            FreqFile::MinCap => ("gt_min_freq_mhz", Some("min_freq")),
            FreqFile::MaxCap => ("gt_max_freq_mhz", Some("max_freq")),
            FreqFile::Boost => ("gt_boost_freq_mhz", None),
            FreqFile::Requested => ("gt_cur_freq_mhz", Some("cur_freq")),
        };
        match self.dialect {
            Dialect::I915 => Some(self.card_path.join(i915)),
            Dialect::Xe => xe.map(|f| self.xe_freq().join(f)),
        }
    }

    fn freq(&self, which: FreqFile) -> Option<u32> {
        mhz(&self.freq_file(which)?)
    }

    /// The once-read frequency table as [`DeviceLimits`].
    pub(super) fn freq_limits(&self) -> DeviceLimits {
        DeviceLimits {
            clock_floor_mhz: self.freq(FreqFile::Floor),
            clock_efficient_mhz: self.freq(FreqFile::Efficient),
            clock_min_cap_mhz: self.freq(FreqFile::MinCap),
            clock_max_cap_mhz: self.freq(FreqFile::MaxCap),
            clock_boost_mhz: self.freq(FreqFile::Boost),
            ..Default::default()
        }
    }

    /// The frequency the driver is requesting, only while the GT is awake (`act` is a
    /// measured clock): a request to a power-gated GT is not a clock, and on a kernel
    /// without the actual-frequency file the requested one already stands in as the
    /// clock — repeating it here would show one reading twice under two names.
    pub(super) fn requested_freq(&self, act: ActFreq) -> Option<u32> {
        let act_file = match self.dialect {
            Dialect::I915 => self.card_path.join("gt_act_freq_mhz"),
            Dialect::Xe => self.xe_freq().join("act_freq"),
        };
        match act {
            // `act_freq` falls back to the requested file when the actual one is
            // absent: then `Mhz` IS the request, already shown as the clock.
            ActFreq::Mhz(_) if act_file.exists() => self.freq(FreqFile::Requested),
            ActFreq::Mhz(_) | ActFreq::Asleep | ActFreq::Absent => None,
        }
    }
}

#[derive(Clone, Copy)]
enum FreqFile {
    Floor,
    Efficient,
    MinCap,
    MaxCap,
    Boost,
    Requested,
}
