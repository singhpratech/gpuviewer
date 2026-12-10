//! HangSuspected (Likely): a near-idle device with an idle ≥1 GiB holder, unbroken for the window.
//!
//! One detector of [`super::EventEngine::observe`] (split out of `events.rs`, one file
//! per detector; the derivation ORDER stays in `observe`).

use super::*;

/// `HangSuspected` — VRAM held, engines flat-dead, holder alive: the job has likely hung.
///
/// An inference of the riskiest kind, so the gate is steep: the device must be effectively
/// idle (`≤ HANG_DEVICE_UTIL_PCT`), a holder must be sitting on ≥ 1 GiB while its *own*
/// engine activity is also flat (or unreported), and that exact pattern must survive a full
/// `HANG_MIN_MS` without a break before we narrate. We anchor to the largest qualifying
/// holder at episode start and never re-anchor: the claim is that *this* allocation went
/// quiet. The episode is dropped (never narrated) the instant any premise stops holding —
/// the device wakes up, the holder exits, util goes unobservable, or even a sub-throttle
/// flicker of activity — because a hang we cannot stand fully behind is worse than silence.
pub(super) fn hang_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(util) = sample.util_pct else {
        // Util unobservable: we cannot see "zero engine activity", so we cannot claim a
        // hang. Drop the episode rather than freeze a stale window across the blind spot.
        st.hang = None;
        return;
    };

    // The largest holder that is itself quiet: ≥ 1 GiB resident with its own util flat or
    // simply not reported (a hung kernel reports no per-process util — absence is expected).
    let candidate = st
        .procs
        .values()
        // Graphics-only holders (compositor, display server) sit idle on a still screen
        // by design — "likely hung" about gnome-shell would be confidently wrong.
        .filter(|p| p.kind != ProcessKind::Graphics)
        .filter(|p| p.mem_bytes.unwrap_or(0) >= HANG_HOLDER_MIN_BYTES)
        .filter(|p| p.util_pct.map(|u| u <= HANG_PROC_UTIL_PCT).unwrap_or(true))
        .max_by_key(|p| p.mem_bytes.unwrap_or(0));
    let condition = util <= HANG_DEVICE_UTIL_PCT && candidate.is_some();

    if let Some(mut ep) = st.hang.take() {
        // The anchored holder must still be alive; if it exited, `process_exited` already
        // told the story and the premise ("process still alive") is gone.
        let holder_alive = st.procs.contains_key(&ep.holder_pid);
        if util > HANG_RESET_UTIL_PCT || !holder_alive || !condition {
            // Any break ends the episode silently — continuity is the whole claim.
            return;
        }
        ep.util_sum += util as f64;
        ep.util_n += 1;
        let elapsed = sample.ts_ms.saturating_sub(ep.start_ms);
        if elapsed >= HANG_MIN_MS && !ep.fired {
            ep.fired = true;
            let mean_util = ep.util_sum / ep.util_n.max(1) as f64;
            let dur = fmt_dur_ms(elapsed);
            out.push(Event {
                ts_ms: sample.ts_ms,
                device: device.clone(),
                kind: EventKind::HangSuspected,
                severity: Severity::Warning,
                confidence: Confidence::Likely,
                title: format!(
                    "{name}: {} (pid {}) likely hung — held {} for {dur} with zero GPU \
                     activity, process still alive",
                    ep.holder_name,
                    ep.holder_pid,
                    fmt_bytes(ep.holder_mem),
                ),
                evidence: format!(
                    "device util mean {mean_util:.1}% over {dur} ({}..{} ms); \
                     {} (pid {}) held {} throughout while its own engine activity stayed flat",
                    ep.start_ms,
                    sample.ts_ms,
                    ep.holder_name,
                    ep.holder_pid,
                    fmt_bytes(ep.holder_mem),
                ),
            });
            // A hang is an idle gap that lasted too long to look alive; if a gap is still
            // open over this same trough, mute it so one incident is narrated once.
            if let Some(gap) = st.idle_gap.as_mut() {
                gap.hang_narrated = true;
            }
        }
        st.hang = Some(ep);
        return;
    }

    if condition {
        let holder = candidate.expect("condition implies a candidate");
        st.hang = Some(HangEpisode {
            start_ms: sample.ts_ms,
            holder_pid: holder.pid,
            holder_name: holder.name.clone(),
            holder_mem: holder.mem_bytes.unwrap_or(0),
            util_sum: util as f64,
            util_n: 1,
            fired: false,
        });
    }
}
