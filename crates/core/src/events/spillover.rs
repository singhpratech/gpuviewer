//! CpuSpillover (Likely): a new large holder whose device stays idle while its CPU runs hot.
//!
//! One detector of [`super::EventEngine::observe`] (split out of `events.rs`, one file
//! per detector; the derivation ORDER stays in `observe`).

use super::*;

/// `CpuSpillover` — a freshly-loaded model whose GPU stays idle while its process burns
/// CPU: the signature of a partial CPU offload (the model did not fit in VRAM).
///
/// We open a fixed `SPILLOVER_WINDOW_MS` assessment when a *new* process attaches holding
/// ≥ 2 GiB, then judge at window close: narrate only if the GPU averaged near-idle while the
/// process averaged multiple busy cores, with enough CPU samples to mean it. The assessment
/// is cancelled silently — never narrated — if the process exits mid-window, the GPU shows
/// real use at any point, or (honesty rule) we never once saw its CPU: with no CPU
/// visibility we cannot claim it is "burning CPU", so we say nothing rather than guess.
/// The same honesty rule covers the GPU side: util must have been observed on at least
/// half the window's ticks, else "the GPU is ~idle" would rest on no observation at all.
pub(super) fn spillover_events(
    st: &mut DevState,
    device: &DeviceId,
    name: &str,
    sample: &DynamicSample,
    processes: &[ProcessSample],
    out: &mut Vec<Event>,
) {
    let now: HashMap<u32, &ProcessSample> = processes.iter().map(|p| (p.pid, p)).collect();

    // Open a window for each newly-attached big-memory holder. Skip the first observation:
    // those processes were already resident, not freshly loaded, so they are no story.
    if st.seen_first_procs {
        for (pid, p) in &now {
            if st.procs.contains_key(pid) || st.spillovers.contains_key(pid) {
                continue;
            }
            // A graphics-only client (a browser GPU process, a game) is not a compute
            // job that "fell back to the CPU"; only compute-capable holders qualify.
            if p.kind != ProcessKind::Graphics
                && p.mem_bytes.unwrap_or(0) >= SPILLOVER_HOLDER_MIN_BYTES
            {
                st.spillovers.insert(
                    *pid,
                    Spillover {
                        name: p.name.clone(),
                        mem_bytes: p.mem_bytes.unwrap_or(0),
                        start_ms: sample.ts_ms,
                        util_sum: 0.0,
                        util_n: 0,
                        cpu_sum: 0.0,
                        cpu_n: 0,
                        tick_n: 0,
                    },
                );
            }
        }
    }

    if st.spillovers.is_empty() {
        return;
    }

    // A device showing real use cancels every open assessment at once: the premise of the
    // whole inference is that the GPU is idle, and one busy reading refutes it.
    let gpu_busy = sample
        .util_pct
        .map(|u| u >= SPILLOVER_BUSY_UTIL_PCT)
        .unwrap_or(false);

    let mut to_emit: Vec<Event> = Vec::new();
    st.spillovers.retain(|pid, sp| {
        if gpu_busy {
            return false;
        }
        let Some(p) = now.get(pid) else {
            // Exited mid-window: cancelled silently (its `process_exited` fact stands).
            return false;
        };
        sp.tick_n += 1;
        if let Some(u) = sample.util_pct {
            sp.util_sum += u as f64;
            sp.util_n += 1;
        }
        if let Some(c) = p.cpu_pct {
            sp.cpu_sum += c as f64;
            sp.cpu_n += 1;
        }

        if sample.ts_ms.saturating_sub(sp.start_ms) < SPILLOVER_WINDOW_MS {
            return true; // window still open
        }

        // Window closed — judge. Means require samples; no CPU sample at all means no CPU
        // visibility, and we refuse to claim a CPU burn we never observed. Symmetrically,
        // util must have been *observed* on at least half the window's ticks: a blind
        // window (util None throughout) would otherwise mean 0% and fabricate "the GPU
        // is ~idle" with zero actual GPU evidence.
        let util_grounded =
            sp.util_n > 0 && sp.util_n * 100 >= sp.tick_n * SPILLOVER_MIN_UTIL_COVERAGE_PCT;
        let mean_util = sp.util_sum / sp.util_n.max(1) as f64;
        let mean_cpu = sp.cpu_sum / sp.cpu_n.max(1) as f64;
        if util_grounded
            && sp.cpu_n >= SPILLOVER_MIN_CPU_SAMPLES
            && mean_util < SPILLOVER_MAX_MEAN_UTIL_PCT
            && mean_cpu >= SPILLOVER_MIN_MEAN_CPU_PCT
        {
            let span = fmt_dur_ms(sample.ts_ms.saturating_sub(sp.start_ms));
            to_emit.push(Event {
                ts_ms: sample.ts_ms,
                device: device.clone(),
                kind: EventKind::CpuSpillover,
                severity: Severity::Warning,
                confidence: Confidence::Likely,
                title: format!(
                    "{} (pid {pid}) loaded {} but {name} is ~idle while its CPU runs hot \
                     — likely partial CPU offload (model may not fit in VRAM)",
                    sp.name,
                    fmt_bytes(sp.mem_bytes),
                ),
                evidence: format!(
                    "over {span} ({}..{} ms): {name} util mean {mean_util:.1}%, \
                     {} (pid {pid}) CPU mean {mean_cpu:.0}% of one core ({} samples)",
                    sp.start_ms, sample.ts_ms, sp.name, sp.cpu_n,
                ),
            });
        }
        false // window done either way
    });
    out.extend(to_emit);
}
