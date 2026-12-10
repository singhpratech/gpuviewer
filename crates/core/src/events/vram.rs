//! VramPressure (Likely): VRAM high and climbing over the trend window.
//!
//! One detector of [`super::EventEngine::observe`] (split out of `events.rs`, one file
//! per detector; the derivation ORDER stays in `observe`).

use super::*;

pub(super) fn vram_pressure_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    mem_total: Option<u64>,
    out: &mut Vec<Event>,
) {
    let (Some(used), Some(total)) = (sample.mem_used_bytes, mem_total) else {
        return;
    };
    if total == 0 {
        return;
    }

    // A sharp drop (process exit, allocator reset) invalidates the trend: an endpoint
    // slope over a window straddling the old peak would understate the *current* climb
    // rate — wrong in the dangerous direction. Restart the window instead.
    if let Some(&(_, last_used)) = st.vram_window.back() {
        if last_used.saturating_sub(used) > total / 20 {
            st.vram_window.clear();
        }
    }

    st.vram_window.push_back((sample.ts_ms, used));
    while let Some(&(t0, _)) = st.vram_window.front() {
        if sample.ts_ms.saturating_sub(t0) > VRAM_WINDOW_MS {
            st.vram_window.pop_front();
        } else {
            break;
        }
    }

    let frac = used as f64 / total as f64;
    if frac < VRAM_PRESSURE_FRAC {
        return;
    }
    let (&(t0, b0), &(t1, b1)) = match (st.vram_window.front(), st.vram_window.back()) {
        (Some(a), Some(b)) if t_span(a, b) >= VRAM_MIN_SPAN_MS => (a, b),
        _ => return,
    };
    let span_min = (t1 - t0) as f64 / 60_000.0;
    let slope_per_min = (b1 as f64 - b0 as f64) / span_min;
    if slope_per_min < VRAM_MIN_SLOPE_BYTES_PER_MIN {
        return;
    }
    if let Some(last) = st.last_pressure_evt {
        if sample.ts_ms.saturating_sub(last) < VRAM_COOLDOWN_MS {
            return;
        }
    }
    st.last_pressure_evt = Some(sample.ts_ms);

    let headroom = total.saturating_sub(used) as f64;
    let eta_min = headroom / slope_per_min;
    // Only name a "largest holder" when at least one process has a *known* size —
    // with mem_bytes all-None (WSL2, unprivileged fdinfo) max_by_key would crown an
    // arbitrary process on zero evidence.
    let grower = st
        .procs
        .values()
        .filter(|p| p.mem_bytes.is_some())
        .max_by_key(|p| p.mem_bytes)
        .map(|p| format!(" (largest holder: {} pid {})", p.name, p.pid))
        .unwrap_or_default();

    out.push(Event {
        ts_ms: sample.ts_ms,
        device: device.clone(),
        kind: EventKind::VramPressure,
        severity: Severity::Warning,
        confidence: Confidence::Likely,
        title: format!(
            "{name} VRAM {:.0}% and climbing ~{}/min — likely full in ~{:.0} min{grower}",
            frac * 100.0,
            fmt_bytes(slope_per_min as u64),
            eta_min
        ),
        evidence: format!(
            "used {}/{} ({:.1}%); slope +{}/min over last {:.1} min (linear extrapolation)",
            fmt_bytes(used),
            fmt_bytes(total),
            frac * 100.0,
            fmt_bytes(slope_per_min as u64),
            span_min
        ),
    });
}
