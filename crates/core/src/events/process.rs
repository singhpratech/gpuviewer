//! Process attach/exit (Fact) from consecutive successful process lists.
//!
//! One detector of [`super::EventEngine::observe`] (split out of `events.rs`, one file
//! per detector; the derivation ORDER stays in `observe`).

use super::*;

pub(super) fn process_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    ts_ms: u64,
    processes: &[ProcessSample],
    signals: &mut HashMap<u32, (Option<u64>, String, u64)>,
    out: &mut Vec<Event>,
) {
    let now: HashMap<u32, &ProcessSample> = processes.iter().map(|p| (p.pid, p)).collect();

    // Suppress the attach-flood on the very first observation: those processes were already
    // there; narrating them as new would be a lie.
    if st.seen_first_procs {
        for (pid, p) in &now {
            if !st.procs.contains_key(pid) {
                let mem = p
                    .mem_bytes
                    .map(|b| format!(", using {}", fmt_bytes(b)))
                    .unwrap_or_default();
                out.push(Event {
                    ts_ms,
                    device: device.clone(),
                    kind: EventKind::ProcessAttached,
                    severity: Severity::Info,
                    confidence: Confidence::Fact,
                    title: format!("{} (pid {}) attached to {name}{mem}", p.name, pid),
                    evidence: format!("new {} client in process list", p.kind.prose()),
                });
            }
        }
        let gone: Vec<ProcessSample> = st
            .procs
            .values()
            .filter(|p| !now.contains_key(&p.pid))
            .cloned()
            .collect();
        let mut stalled_out = false;
        // Holders that stay attached: a stall is narrated on the exit of the LAST one.
        let remaining_holders = st
            .idle_gap
            .as_ref()
            .map(|g| g.holders.keys().filter(|pid| now.contains_key(pid)).count());
        for p in gone {
            let freed = p
                .mem_bytes
                .map(|b| format!(", freeing {}", fmt_bytes(b)))
                .unwrap_or_default();
            let mut title = format!("{} (pid {}) left {name}{freed}", p.name, p.pid);
            let mut evidence = format!(
                "pid {} no longer in process list; last seen holding {}",
                p.pid,
                p.mem_bytes
                    .map(fmt_bytes)
                    .unwrap_or_else(|| "unknown memory".into())
            );
            // Sent from gpuviewer? A fact: the signal was delivered, then the pid left.
            // Only the SAME process (start time agrees, when both are known).
            if let Some((start, sig, sent)) = signals.get(&p.pid).cloned() {
                let same = match (start, p.start_ms) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                };
                if same && sent <= ts_ms.saturating_add(5_000) {
                    signals.remove(&p.pid);
                    title.push_str(&format!(" — after you sent {sig} from gpuviewer"));
                    evidence.push_str(&format!(
                        "; {sig} was delivered from gpuviewer {} before it left",
                        fmt_dur_ms(ts_ms.saturating_sub(sent))
                    ));
                }
            }
            // A stall that ended with the job dying: the gap never "recovers", so
            // idle_gap_events would drop it silently along with the holder (a real run:
            // 25 s at 0% with a 1.2 GiB holder after 45 s at 100%, then the exit, narrated
            // only "left GPU0"). When the LAST qualifying holder of an open, long-enough
            // gap exits, the gap is narrated HERE — as its own Likely idle_gap ending at
            // the exit — and consumed, so it can never be narrated twice. The exit itself
            // stays a plain fact.
            // With per-process attribution the exiting holder is KNOWN to have been
            // working before the gap, so its exit narrates the stall whoever else is
            // still attached (a bystander must neither hide the stall nor inherit it at
            // the next recovery). Without attribution, only the last holder's exit can.
            if let Some(gap) = st.idle_gap.as_ref() {
                let dur_ms = ts_ms.saturating_sub(gap.start_ms);
                if gap.holders.contains_key(&p.pid)
                    && (gap.attributed || remaining_holders == Some(0))
                    && dur_ms >= IDLE_GAP_MIN_MS
                    && !gap.hang_narrated
                {
                    let mean = gap.util_sum / gap.util_n.max(1) as f64;
                    let dur = fmt_dur_ms(dur_ms);
                    out.push(Event {
                        ts_ms,
                        device: device.clone(),
                        kind: EventKind::IdleGap,
                        severity: Severity::Info,
                        confidence: Confidence::Likely,
                        title: format!(
                            "{name} sat idle {dur} while {} (pid {}) stayed attached, then it \
                             exited — likely a stall before the job ended",
                            p.name, p.pid
                        ),
                        evidence: format!(
                            "util {:.0}% → mean {mean:.1}% over {dur} ({}..{ts_ms} ms); {} \
                             (pid {}) held {} for the whole gap and left without the device \
                             recovering{}",
                            gap.pre_util_pct,
                            gap.start_ms,
                            p.name,
                            p.pid,
                            fmt_bytes(gap.holders[&p.pid].1),
                            own_util_note(gap.holders[&p.pid].2),
                        ),
                    });
                    stalled_out = true;
                }
            }
            out.push(Event {
                ts_ms,
                device: device.clone(),
                kind: EventKind::ProcessExited,
                severity: Severity::Info,
                confidence: Confidence::Fact,
                title,
                evidence,
            });
        }
        if stalled_out {
            // Narrated; the gap is over (its holders are gone), and the next one must be
            // re-earned by sustained work.
            st.idle_gap = None;
            st.idle_eligible = false;
        }
    }
    st.seen_first_procs = true;
    st.procs = now.into_iter().map(|(k, v)| (k, v.clone())).collect();
}

/// "; its own util peaked at 87% before the gap" — the evidence that the anchored holder
/// was working, when the source attributes util per process.
pub(super) fn own_util_note(peak: Option<f32>) -> String {
    peak.map(|u| format!(" (its own util peaked at {u:.0}% before the gap)"))
        .unwrap_or_default()
}
