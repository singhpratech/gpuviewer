//! IdleGap (Likely): a busy device going idle while a sizeable holder stays attached, narrated at recovery.
//!
//! One detector of [`super::EventEngine::observe`] (split out of `events.rs`, one file
//! per detector; the derivation ORDER stays in `observe`).

use super::*;

pub(super) fn idle_gap_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    out: &mut Vec<Event>,
) {
    let Some(util) = sample.util_pct else {
        // Utilization went unavailable: we can no longer see activity or idleness, so
        // any gap claim from here on would be guesswork. Drop all tracking instead.
        st.active_since = None;
        st.idle_eligible = false;
        st.idle_gap = None;
        return;
    };

    if let Some(mut gap) = st.idle_gap.take() {
        // Holders must stay attached for the WHOLE gap; one that exits mid-gap is
        // already narrated by process_exited — an idle_gap on top would double-count.
        let before = gap.holders.len();
        gap.holders.retain(|pid, _| st.procs.contains_key(pid));
        gap.holder_left |= gap.holders.len() < before;

        if util < IDLE_ACTIVE_UTIL_PCT {
            gap.util_sum += util as f64;
            gap.util_n += 1;
            st.idle_gap = Some(gap);
            return;
        }

        // Gap over — its duration is finally known, so decide whether it narrates.
        let dur_ms = sample.ts_ms.saturating_sub(gap.start_ms);
        let mut holders: Vec<(u32, String, u64, Option<f32>)> = gap
            .holders
            .iter()
            .map(|(pid, (n, mem, peak))| (*pid, n.clone(), *mem, *peak))
            .collect();
        // Largest first; pid breaks ties so the wording is deterministic.
        holders.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        // Unattributed and a holder left mid-gap: the one that left may have been the
        // stalled job and the ones still here bystanders — refuse to name anyone.
        let ambiguous = !gap.attributed && gap.holder_left;
        if dur_ms >= IDLE_GAP_MIN_MS && !gap.hang_narrated && !ambiguous && !holders.is_empty() {
            let dur = fmt_dur_ms(dur_ms);
            let mean_util = gap.util_sum / gap.util_n.max(1) as f64;
            let who = if holders.len() == 1 || gap.attributed {
                let (pid, pname, _, _) = &holders[0];
                format!("{pname} (pid {pid}) stayed attached")
            } else {
                // No per-process util: every holder is equally (un)implicated, so none
                // is singled out as the stalled job.
                let names: Vec<String> = holders
                    .iter()
                    .map(|(pid, n, _, _)| format!("{n} (pid {pid})"))
                    .collect();
                format!(
                    "{} processes stayed attached ({})",
                    names.len(),
                    names.join(", ")
                )
            };
            let held: Vec<String> = holders
                .iter()
                .map(|(pid, n, mem, peak)| {
                    format!(
                        "{n} (pid {pid}) held {}{}",
                        fmt_bytes(*mem),
                        own_util_note(*peak)
                    )
                })
                .collect();
            out.push(Event {
                ts_ms: sample.ts_ms,
                device: device.clone(),
                kind: EventKind::IdleGap,
                severity: Severity::Info,
                confidence: Confidence::Likely,
                title: format!(
                    "{name} sat idle {dur} while {who} — likely a dataloader or checkpoint \
                     stall"
                ),
                evidence: format!(
                    "util {:.0}% → mean {mean_util:.1}% over {dur} ({}..{} ms); {} for the \
                     whole gap",
                    gap.pre_util_pct,
                    gap.start_ms,
                    sample.ts_ms,
                    held.join("; "),
                ),
            });
        }
        // Recovery starts a fresh activity clock: the next gap only narrates after the
        // device has re-earned IDLE_ACTIVE_MIN_MS of sustained work.
        st.active_since = Some(sample.ts_ms);
        st.idle_eligible = false;
        st.run_proc_util.clear();
        st.run_attributed = false;
        return;
    }

    // No gap open: remember each process's own util peak over this run of work.
    if util >= IDLE_ACTIVE_UTIL_PCT && st.active_since.is_none() {
        // A new run begins: what processes did in an earlier one is not this run's.
        st.run_proc_util.clear();
        st.run_attributed = false;
    }
    for p in st.procs.values() {
        if let Some(u) = p.util_pct.filter(|u| u.is_finite()) {
            st.run_attributed = true;
            let peak = st.run_proc_util.entry(p.pid).or_insert(u);
            *peak = peak.max(u);
        }
    }

    if util >= IDLE_ACTIVE_UTIL_PCT {
        let since = *st.active_since.get_or_insert(sample.ts_ms);
        if sample.ts_ms.saturating_sub(since) >= IDLE_ACTIVE_MIN_MS {
            st.idle_eligible = true;
        }
        return;
    }

    st.active_since = None;
    if util >= IDLE_GAP_UTIL_PCT || !st.idle_eligible {
        return;
    }
    // Gap opens. Capture who is attached with a real allocation right now; only they
    // can anchor the "stayed attached" claim when the gap ends. A GRAPHICS-only holder
    // (the compositor, Xorg, a browser's GPU process) never anchors it: those hold VRAM
    // for the whole session and idle whenever the screen is still, so a "dataloader or
    // checkpoint stall" blamed on gnome-shell is confidently wrong. Compute, C+G and
    // Unknown (fdinfo sources that cannot tell) still qualify.
    //
    // Where the source attributes util per process, only a holder that was itself
    // WORKING in the run before the gap can anchor it: a co-resident bystander (a
    // Jupyter kernel, another idle CUDA process, gpuviewer-gui's own context) holds
    // memory but never ran — blaming it for the stall is confidently wrong.
    let attributed = st.run_attributed;
    let holders: HashMap<u32, (String, u64, Option<f32>)> = st
        .procs
        .values()
        .filter(|p| p.kind != ProcessKind::Graphics)
        .filter_map(|p| {
            let mem = p.mem_bytes?;
            let peak = st.run_proc_util.get(&p.pid).copied();
            let active = !attributed || peak.is_some_and(|u| u >= IDLE_PROC_ACTIVE_PCT);
            (mem >= IDLE_HOLDER_MIN_BYTES && active).then(|| (p.pid, (p.name.clone(), mem, peak)))
        })
        .collect();
    st.idle_gap = Some(IdleGap {
        start_ms: sample.ts_ms,
        pre_util_pct: st.prev.as_ref().and_then(|p| p.util_pct).unwrap_or(util),
        util_sum: util as f64,
        util_n: 1,
        holders,
        attributed,
        holder_left: false,
        hang_narrated: false,
    });
}
