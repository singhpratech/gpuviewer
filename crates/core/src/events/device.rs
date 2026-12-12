//! Device-only checks: power-limit changes and ECC errors (Fact), and a PCIe link held below its maximum generation under load (Likely).
//!
//! One detector of [`super::EventEngine::observe`] (split out of `events.rs`, one file
//! per detector; the derivation ORDER stays in `observe`).

use super::*;

/// Smallest power-limit change narrated, milliwatts — below this is rounding between
/// driver reads, not somebody moving the cap.
const POWER_LIMIT_MIN_DELTA_MW: u32 = 1_000;

pub(super) fn power_limit_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(now) = sample.power_limit_mw else {
        return; // unobservable this tick: keep the last observed value, claim nothing
    };
    if let Some(prev) = st.last_power_limit_mw {
        if prev.abs_diff(now) >= POWER_LIMIT_MIN_DELTA_MW {
            let lowered = now < prev;
            out.push(Event {
                ts_ms: sample.ts_ms,
                device: device.clone(),
                kind: EventKind::PowerLimitChanged,
                severity: if lowered {
                    Severity::Warning
                } else {
                    Severity::Info
                },
                confidence: Confidence::Fact,
                title: format!(
                    "{name} power limit {} {}→{} W",
                    if lowered { "lowered" } else { "raised" },
                    fmt_watts(prev),
                    fmt_watts(now)
                ),
                evidence: format!(
                    "enforced power limit read {prev} mW, now {now} mW{}",
                    match sample.power_mw {
                        Some(p) => format!("; drawing {} W at the change", fmt_watts(p)),
                        None => String::new(),
                    }
                ),
            });
        }
    }
    st.last_power_limit_mw = Some(now);
}

pub(super) fn ecc_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(now) = sample.ecc_uncorrected else {
        return; // no ECC on this part, ECC disabled, or a blind tick — never "zero"
    };
    match st.last_ecc {
        Some(prev) if now > prev => out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::EccError,
            severity: Severity::Critical,
            confidence: Confidence::Fact,
            title: format!(
                "{name} reported {} new uncorrectable ECC memory error{} ({now} since driver load)",
                now - prev,
                if now - prev == 1 { "" } else { "s" }
            ),
            evidence: format!(
                "volatile uncorrected ECC counter {prev} → {now}; uncorrectable errors \
                 corrupt the data a kernel reads and usually precede an Xid or a job abort"
            ),
        }),
        None if now > 0 => out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::EccError,
            severity: Severity::Warning,
            confidence: Confidence::Fact,
            title: format!(
                "{name} already has {now} uncorrectable ECC memory error{} since driver load",
                if now == 1 { "" } else { "s" }
            ),
            evidence: format!(
                "volatile uncorrected ECC counter read {now} at the first observation of \
                 this session; when they occurred is not knowable from the counter"
            ),
        }),
        // Equal, or lower (a driver reload resets the volatile counter): nothing new.
        _ => {}
    }
    st.last_ecc = Some(now);
}

/// Device util that counts as "busy" for the degraded-link check: the link trains up to
/// its full generation under real load, so a low generation is only a story while the GPU
/// is working.
pub const PCIE_BUSY_UTIL_PCT: f32 = 50.0;
/// How long the busy-and-below-max pattern must hold, unbroken, before it is narrated.
pub const PCIE_DEGRADED_MIN_MS: u64 = 60_000;

/// Only the link GENERATION is judged; the width never is. Measured on a laptop RTX 4090
/// (driver 580): NVML's "max link width" reads x16 while the board runs x8 under load by
/// design — the "device and system" maximum is in practice the GPU's own capability, so a
/// width comparison would narrate "likely degraded" on healthy x8-wired laptops. The
/// generation, by contrast, trained to its maximum (Gen4) under load on the same machine:
/// a busy GPU stuck below its max generation is the riser/seat/signal-integrity story.
/// The width still rides in the narration and evidence as context.
pub(super) fn pcie_link_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    max: Option<(u32, u32)>,
    out: &mut Vec<Event>,
) {
    // The run (unbroken: below the max generation AND busy, every tick) is
    // `session::PcieRun` — the same code the GUI's banner runs over its series.
    let step = st.pcie.observe(sample, max.map(|(g, _)| g));
    if step == crate::session::PcieStep::AtMax {
        // Observed at full generation: the episode (and the narrated latch) are over.
        st.pcie_narrated = false;
    }
    if step != crate::session::PcieStep::Running || st.pcie_narrated {
        return;
    }
    let Some((max_gen, max_width)) = max else {
        return;
    };
    let Some(held) = st
        .pcie
        .degraded_since(sample.ts_ms)
        .map(|t| sample.ts_ms.saturating_sub(t))
    else {
        return;
    };
    let ep = &st.pcie;
    let mean = ep.mean_util();
    let width_note = if ep.min_width() > 0 {
        format!(" x{}", ep.min_width())
    } else {
        String::new()
    };
    out.push(Event {
        ts_ms: sample.ts_ms,
        device: device.clone(),
        kind: EventKind::PcieLinkDegraded,
        severity: Severity::Warning,
        confidence: Confidence::Likely,
        title: format!(
            "{name} PCIe link likely degraded — Gen{}{width_note} under load for {} (supports Gen{max_gen})",
            ep.min_gen(),
            fmt_dur_ms(held)
        ),
        evidence: format!(
            "link generation at or below Gen{} for {} while device util averaged {mean:.0}% \
             (≥{PCIE_BUSY_UTIL_PCT:.0}% every tick); reported maximum Gen{max_gen} \
             (width x{max_width} reported max, not judged). Links slow down at idle by \
             design, so only a busy GPU is judged; a riser, a loose seat, or signal \
             integrity are common causes",
            ep.min_gen(),
            fmt_dur_ms(held)
        ),
    });
    st.pcie = crate::session::PcieRun::default();
    st.pcie_narrated = true;
}
