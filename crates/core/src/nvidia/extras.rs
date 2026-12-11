//! NVML readings nvml-wrapper 0.12 does not wrap (the JPEG / OFA engine utilization, the
//! thermal margin and the remapped rows), called through the wrapper's own loaded symbol
//! table — so a driver without the entry point is `FailedToLoadSymbol` (an
//! older driver → `None` with that cause), never a panic: the generated `NvmlLib`
//! methods `expect` the symbol and are NOT used. Plus the clocks-event bits named in the
//! driver's own terms (`throttle_detail`).

use std::os::raw::{c_int, c_uint};

use nvml_wrapper::bitmasks::device::ThrottleReasons as NvmlThrottle;
use nvml_wrapper::error::{nvml_try, NvmlError};
use nvml_wrapper::Nvml;

use crate::model::RemappedRows;

/// `nvmlMarginTemperature_v1_t` as nvml.h declares it: `{ unsigned version; int
/// marginTemperature; }`.
#[repr(C)]
struct MarginTemperatureV1 {
    version: c_uint,
    margin: c_int,
}

/// `NVML_STRUCT_VERSION(MarginTemperature, 1)`: the struct size with the version in the
/// top byte, as nvml.h's macro builds it.
const MARGIN_TEMPERATURE_V1: c_uint =
    (std::mem::size_of::<MarginTemperatureV1>() as c_uint) | (1 << 24);

fn missing(e: &impl std::fmt::Display) -> NvmlError {
    NvmlError::FailedToLoadSymbol(e.to_string())
}

/// NVML's thermal margin (distance to the driver's current thermal limit — not
/// necessarily the slowdown threshold), °C
/// (`nvmlDeviceGetMarginTemperature`, R555+ — nvidia-smi's "GPU T.Limit Temp"). A value
/// outside any physical range (a filler, a garbage read) is no reading.
pub(super) fn margin_temperature_c(
    nvml: &Nvml,
    d: &nvml_wrapper::Device,
) -> Result<Option<f32>, NvmlError> {
    let sym = nvml
        .lib()
        .nvmlDeviceGetMarginTemperature
        .as_ref()
        .map_err(missing)?;
    let mut m = MarginTemperatureV1 {
        version: MARGIN_TEMPERATURE_V1,
        margin: 0,
    };
    // SAFETY: `d.handle()` is a live device handle owned by `nvml` (which outlives this
    // call); the out-pointer is a distinct, initialized local laid out as
    // nvmlMarginTemperature_v1_t, which the call writes once.
    let ret = unsafe { sym(d.handle(), (&mut m as *mut MarginTemperatureV1).cast()) };
    nvml_try(ret)?;
    Ok(margin_c(m.margin))
}

/// A margin as NVML reports it: negative past the threshold, but never beyond what a GPU
/// could physically read (a garbage value is no reading, not a 4-billion-degree margin).
pub(super) fn margin_c(m: c_int) -> Option<f32> {
    (-100..=150).contains(&m).then_some(m as f32)
}

/// Which engine [`engine_util_pct`] reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Engine {
    /// `nvmlDeviceGetJpgUtilization` — the NVJPG decoder engines.
    Jpeg,
    /// `nvmlDeviceGetOfaUtilization` — the optical-flow accelerator.
    Ofa,
}

impl Engine {
    /// The engine's name as `engines[].name` carries it.
    pub(super) fn name(self) -> &'static str {
        match self {
            Engine::Jpeg => "JPEG",
            Engine::Ofa => "OFA",
        }
    }
}

/// One engine's busy share over NVML's own sampling period, % (0..=100; anything else is
/// no reading).
pub(super) fn engine_util_pct(
    nvml: &Nvml,
    d: &nvml_wrapper::Device,
    e: Engine,
) -> Result<Option<f32>, NvmlError> {
    let lib = nvml.lib();
    let sym = match e {
        Engine::Jpeg => lib.nvmlDeviceGetJpgUtilization.as_ref(),
        Engine::Ofa => lib.nvmlDeviceGetOfaUtilization.as_ref(),
    }
    .map_err(missing)?;
    let (mut util, mut period): (c_uint, c_uint) = (0, 0);
    // SAFETY: `d.handle()` is a live device handle owned by `nvml`; both out-pointers are
    // distinct, initialized locals the call writes once.
    let ret = unsafe { sym(d.handle(), &mut util, &mut period) };
    nvml_try(ret)?;
    Ok((util <= 100).then_some(util as f32))
}

/// The clocks-event bits active in `bits`, in NVML's own terms — finer than the
/// [`crate::ThrottleReasons`] buckets (which fold the two configuration limiters and any
/// unknown bit into `other`). GPU idle is not a limiter and is not listed; an unknown bit
/// is named by its value rather than dropped.
pub(super) fn throttle_names(bits: NvmlThrottle) -> Vec<String> {
    const NAMED: [(NvmlThrottle, &str); 8] = [
        (NvmlThrottle::SW_POWER_CAP, "SW power cap"),
        (NvmlThrottle::SW_THERMAL_SLOWDOWN, "SW thermal slowdown"),
        (NvmlThrottle::HW_THERMAL_SLOWDOWN, "HW thermal slowdown"),
        (NvmlThrottle::HW_POWER_BRAKE_SLOWDOWN, "HW power brake"),
        (NvmlThrottle::HW_SLOWDOWN, "HW slowdown"),
        (NvmlThrottle::SYNC_BOOST, "sync boost"),
        (
            NvmlThrottle::APPLICATIONS_CLOCKS_SETTING,
            "applications clocks setting",
        ),
        (NvmlThrottle::DISPLAY_CLOCK_SETTING, "display clock setting"),
    ];
    let mut out: Vec<String> = NAMED
        .iter()
        .filter(|(b, _)| bits.contains(*b))
        .map(|(_, n)| (*n).to_string())
        .collect();
    let known = NAMED
        .iter()
        .fold(NvmlThrottle::GPU_IDLE | NvmlThrottle::NONE, |a, (b, _)| {
            a | *b
        });
    let unknown = (bits - known).bits();
    if unknown != 0 {
        out.push(format!("unrecognized bits {unknown:#x}"));
    }
    out
}

/// `nvmlDeviceGetRemappedRows` (Ampere+ datacenter), which nvml-wrapper 0.12 does not
/// wrap: called through the wrapper's own loaded symbol table, so a driver without the
/// entry point is `FailedToLoadSymbol` (→ `None`), never a panic — the generated
/// `NvmlLib::nvmlDeviceGetRemappedRows` method `expect`s the symbol, so it is NOT used.
pub(super) fn remapped_rows(
    nvml: &Nvml,
    d: &nvml_wrapper::Device,
) -> Result<RemappedRows, NvmlError> {
    let sym = nvml
        .lib()
        .nvmlDeviceGetRemappedRows
        .as_ref()
        .map_err(missing)?;
    let (mut corr, mut unc, mut pending, mut failed) = (0, 0, 0, 0);
    // SAFETY: `d.handle()` is a live device handle owned by `nvml` (which outlives this
    // call); the four out-pointers are distinct, initialized locals the call writes once.
    let ret = unsafe { sym(d.handle(), &mut corr, &mut unc, &mut pending, &mut failed) };
    nvml_try(ret)?;
    Ok(RemappedRows {
        correctable: corr,
        uncorrectable: unc,
        pending: pending != 0,
        failed: failed != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn margin_struct_version_matches_nvml_h() {
        // sizeof(nvmlMarginTemperature_v1_t) == 8 → 0x0100_0008.
        assert_eq!(MARGIN_TEMPERATURE_V1, 0x0100_0008);
        assert_eq!(margin_c(21), Some(21.0));
        assert_eq!(margin_c(-3), Some(-3.0), "past the threshold is a reading");
        assert_eq!(margin_c(i32::MIN), None);
        assert_eq!(margin_c(4_000), None);
    }

    /// The two configuration limiters and an unknown bit are NAMED, never "other".
    #[test]
    fn throttle_names_keep_the_drivers_terms() {
        let bits = NvmlThrottle::SW_POWER_CAP
            | NvmlThrottle::APPLICATIONS_CLOCKS_SETTING
            | NvmlThrottle::GPU_IDLE;
        assert_eq!(
            throttle_names(bits),
            ["SW power cap", "applications clocks setting"]
        );
        assert!(
            throttle_names(NvmlThrottle::GPU_IDLE).is_empty(),
            "idle is no limiter"
        );
        let odd = NvmlThrottle::from_bits_retain(1 << 40);
        assert_eq!(throttle_names(odd), ["unrecognized bits 0x10000000000"]);
    }
}
