//! Throttle start/end (Fact): the throttle bits set and cleared, with the clock drop as evidence.
//!
//! One detector of [`super::EventEngine::observe`] (split out of `events.rs`, one file
//! per detector; the derivation ORDER stays in `observe`).

use super::*;

pub(super) fn throttle_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    temp_slowdown_c: Option<f32>,
    out: &mut Vec<Event>,
) {
    // Throttle unobservable on this source (`None` ≠ "not throttling" — design §5.4):
    // neither a start nor an end can be asserted, so drop the open episode silently —
    // the same blind-spot rule util uses for idle gaps and hangs. Narrating an "end"
    // off a blind spot would be a fabricated fact.
    let Some(throttle) = sample.throttle else {
        st.throttle_since = None;
        st.pre_throttle_clock = None;
        st.throttle_peak_clock = None;
        return;
    };
    let prev_any = st
        .prev
        .as_ref()
        .and_then(|p| p.throttle)
        .map(|t| t.any())
        .unwrap_or(false);
    let now_any = throttle.any();

    if !prev_any && now_any {
        let labels = throttle.labels().join(", ");
        let pre_clock = st.prev.as_ref().and_then(|p| p.sm_clock_mhz);
        st.pre_throttle_clock = pre_clock;
        st.throttle_peak_clock = pre_clock.max(sample.sm_clock_mhz);
        st.throttle_since = Some(sample.ts_ms);

        let clocks = match (pre_clock, sample.sm_clock_mhz) {
            (Some(a), Some(b)) if b < a => format!(" — clocks {a}→{b} MHz"),
            _ => String::new(),
        };
        let temp_part = match (sample.temp_c, temp_slowdown_c) {
            (Some(t), Some(thr)) => format!("; {t:.0}°C vs {thr:.0}°C slowdown threshold"),
            (Some(t), None) => format!("; {t:.0}°C"),
            _ => String::new(),
        };
        out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::ThrottleStart,
            severity: severity_for(&throttle),
            confidence: Confidence::Fact,
            title: format!("{name} began throttling ({labels}){clocks}"),
            evidence: format!(
                "throttle bits: [{labels}]{}{temp_part}",
                detail_part(sample)
            ),
        });
    } else if prev_any && now_any {
        st.throttle_peak_clock = st.throttle_peak_clock.max(sample.sm_clock_mhz);
    } else if prev_any && !now_any {
        let dur = st
            .throttle_since
            .take()
            .map(|t0| format!(" after {}", fmt_dur_ms(sample.ts_ms.saturating_sub(t0))))
            .unwrap_or_default();
        // "Recovered" is a claim about performance coming back: only while the GPU is
        // still loaded, and only against the episode's PEAK clock (pre-throttle or in-
        // episode, whichever is higher) — never the pre-load idle clock. A throttle that
        // ends because the GPU went idle is not a recovery; it is stated as it is.
        let pre = st.pre_throttle_clock.take();
        let peak = st.throttle_peak_clock.take();
        let loaded = sample.util_pct.is_some_and(|u| u >= IDLE_ACTIVE_UTIL_PCT);
        let clocks = match (peak, sample.sm_clock_mhz) {
            (Some(a), Some(b)) if loaded && b as f64 >= a as f64 * 0.9 => {
                format!("; clocks recovered to {b} MHz under load")
            }
            (Some(_), Some(b)) if !loaded => match sample.util_pct {
                Some(u) => format!("; clocks now {b} MHz with the GPU idle ({u:.0}% util)"),
                None => format!("; clocks now {b} MHz (util unobserved)"),
            },
            (Some(a), Some(b)) => format!(
                "; clocks now {b} MHz ({} MHz at the episode's peak)",
                a.max(pre.unwrap_or(0))
            ),
            (None, Some(b)) => format!("; clocks now {b} MHz"),
            _ => String::new(),
        };
        out.push(Event {
            ts_ms: sample.ts_ms,
            device: device.clone(),
            kind: EventKind::ThrottleEnd,
            severity: Severity::Info,
            confidence: Confidence::Fact,
            title: format!("{name} stopped throttling{dur}"),
            evidence: format!("throttle bits cleared{clocks}"),
        });
    }
}

/// The limiters in the source's own terms (NVML clocks-event names, Intel reason files)
/// — finer than the model's buckets, which fold PL1/PL2/PL4 into "power cap" and RATL/VR
/// into "other". Empty when the source names none.
fn detail_part(sample: &DynamicSample) -> String {
    match sample.throttle_detail.as_deref() {
        Some(d) if !d.is_empty() => format!("; driver reasons: {}", d.join(", ")),
        _ => String::new(),
    }
}
