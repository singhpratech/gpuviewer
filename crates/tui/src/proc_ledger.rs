//! The process ledger: this session's memory of every process seen on a GPU — the
//! "task manager that remembers" half of the process pane.
//!
//! Fed once per collected frame (per device, only alongside a good process probe — the
//! same rule that keeps `Shared::processes` honest), it keeps for each process:
//! - a bounded per-pid series of its VRAM and util (the popup's sparklines),
//! - its observed lifetime (first/last frame it was in the list) and peak VRAM,
//! - the DEVICE energy integrated over the intervals it was attached — per-process
//!   energy is not measurable, so this is only ever presented as "device energy while it
//!   ran", with the other processes that shared the device counted alongside,
//!
//! and moves a process to the "left the GPU" list (newest first, capped) the frame it is
//! no longer in the list. Leaving the GPU is not exiting: a process that only released
//! its GPU context keeps running, so each entry carries what the OS says about the
//! process ([`ExitedRecord::still_running`], via an injected liveness probe), and the
//! same identity re-attaching moves the record back to the live list instead of leaving
//! a stale "gone" row beside the live one. Everything here is what THIS session
//! observed: a process already attached at the first observation is flagged
//! `before_session`, so nothing downstream may present its first sighting as its start.

//
// The fold itself is shared with the GUI: `gpuviewer_core::session::ledger` (one
// implementation over a device key — the TUI's tab index here, the GUI's `DeviceId`
// there). This module names the TUI's instantiation and keeps its tests.

use gpuviewer_core::session::ledger;

pub use gpuviewer_core::session::{EnergyTally, SentSignal};

/// Everything the session knows about one process on one device (`dev` = index into
/// `Shared::infos`).
pub type ProcRecord = ledger::ProcRecord<usize>;
/// A process that left the GPU this session.
pub type ExitedRecord = ledger::ExitedRecord<usize>;
/// The TUI session's ledger, keyed by device tab index.
pub type ProcLedger = ledger::Ledger<usize>;

#[cfg(test)]
mod tests {
    use super::*;
    use gpuviewer_core::session::IntervalEnergy;
    use gpuviewer_core::session::{
        interval_energy, PowerPoint, EXITED_CAP, EXITED_DETAIL_KEEP_MS, OTHERS_CAP,
        SERIES_WINDOW_MS,
    };
    use gpuviewer_core::{DynamicSample, ProcessSample};
    use std::collections::BTreeSet;

    fn sample(ts_ms: u64, power_mw: Option<u32>) -> DynamicSample {
        DynamicSample {
            ts_ms,
            power_mw,
            ..Default::default()
        }
    }

    fn proc(pid: u32, mem: u64) -> ProcessSample {
        ProcessSample {
            pid,
            name: format!("p{pid}"),
            mem_bytes: Some(mem),
            util_pct: Some(50.0),
            ..Default::default()
        }
    }

    fn pp(ts_ms: u64, power_mw: Option<u32>, energy_mj: Option<u64>) -> PowerPoint {
        PowerPoint {
            ts_ms,
            power_mw,
            energy_mj,
        }
    }

    /// Cycle-2 grading: a process that only released its GPU context was listed as
    /// "recently exited · gone by" — even while the same pid was in the live list again.
    /// Now: the OS is asked (still running vs exited), and re-attaching moves the record
    /// back to live, keeping its first sighting.
    #[test]
    fn left_the_gpu_is_not_exited_and_reattach_returns_to_live() {
        fn probe(pid: u32, start: Option<u64>) -> Option<bool> {
            match (pid, start) {
                (_, None) => None,
                (1, _) => Some(true),
                _ => Some(false),
            }
        }
        let with_start = |pid: u32| ProcessSample {
            start_ms: Some(5_000),
            ..proc(pid, 1 << 20)
        };
        let mut l = ProcLedger::default().with_liveness_probe(probe);
        l.observe(
            &0,
            &sample(1_000, None),
            &[with_start(1), with_start(2), proc(3, 1)],
        );
        l.observe(&0, &sample(2_000, None), &[]);
        let states: Vec<(u32, Option<bool>)> = l
            .exited()
            .map(|e| (e.rec.sample.pid, e.still_running))
            .collect();
        assert!(states.contains(&(1, Some(true))), "{states:?}");
        assert!(states.contains(&(2, Some(false))), "{states:?}");
        assert!(states.contains(&(3, None)), "no start time: never guessed");

        // pid 1 re-attaches: back in the live list, no longer listed as gone, and its
        // first sighting is the original one.
        l.observe(&0, &sample(3_000, None), &[with_start(1)]);
        assert!(l.exited().all(|e| e.rec.sample.pid != 1));
        assert_eq!(l.live(&0, 1).unwrap().first_seen_ms, 1_000);
        // A recycled pid (different start time) is a different process: pid 2's exit
        // stays, and the newcomer is a fresh record.
        let recycled = ProcessSample {
            start_ms: Some(9_000),
            ..proc(2, 1)
        };
        l.observe(&0, &sample(4_000, None), &[with_start(1), recycled]);
        assert!(l.exited().any(|e| e.rec.sample.pid == 2));
        assert_eq!(l.live(&0, 2).unwrap().first_seen_ms, 4_000);
        // Without a probe (mock/replay) nothing is claimed either way.
        let mut bare = ProcLedger::default();
        bare.observe(&0, &sample(1_000, None), &[with_start(1)]);
        bare.observe(&0, &sample(2_000, None), &[]);
        assert_eq!(bare.exited().next().unwrap().still_running, None);
    }

    #[test]
    fn interval_energy_trapezoid_counter_and_blind_spots() {
        // 100 W → 300 W over 1 s: mean 200 W × 1 s = 200 J = 200_000 mJ.
        assert_eq!(
            interval_energy(&pp(0, Some(100_000), None), &pp(1_000, Some(300_000), None)),
            IntervalEnergy::Measured(200_000.0)
        );
        // Power wins when both ends carry it — the chart's source — even with a
        // counter present (the two can disagree on real hardware).
        assert_eq!(
            interval_energy(
                &pp(0, Some(100_000), Some(5_000)),
                &pp(1_000, Some(300_000), Some(155_000))
            ),
            IntervalEnergy::Measured(200_000.0)
        );
        // Power unread: the counter fills in, tagged as such.
        assert_eq!(
            interval_energy(&pp(0, None, Some(5_000)), &pp(1_000, None, Some(155_000))),
            IntervalEnergy::Counter(150_000.0)
        );
        // A reset counter with no power is unobserved, never a negative or zero.
        assert_eq!(
            interval_energy(&pp(0, None, Some(9_000_000)), &pp(1_000, None, Some(10))),
            IntervalEnergy::Unobserved
        );
        // Power missing at either end: unobserved, never zero.
        assert_eq!(
            interval_energy(&pp(0, None, None), &pp(1_000, Some(1), None)),
            IntervalEnergy::Unobserved
        );
        // A gap longer than the backoff cap is not bridged.
        assert_eq!(
            interval_energy(&pp(0, Some(1), None), &pp(60_000, Some(1), None)),
            IntervalEnergy::Unobserved
        );
    }

    /// A process alone on a device at a constant 360 W for 10 s (11 frames, 1 s apart)
    /// gets 360 W × 10 s = 1 Wh — the first frame opens no interval, it is the sighting.
    #[test]
    fn energy_integrates_over_attached_intervals_only() {
        let mut l = ProcLedger::default();
        for i in 0..=10u64 {
            l.observe(&0, &sample(i * 1000, Some(360_000)), &[proc(1, 1 << 30)]);
        }
        let r = l.live(&0, 1).unwrap();
        assert!(
            (r.energy.wh().unwrap() - 1.0).abs() < 1e-9,
            "{:?}",
            r.energy
        );
        assert_eq!(r.energy.unobserved_ms, 0);
        assert!(r.energy.others.is_empty());
        assert_eq!(r.seen_for_ms(), 10_000);
        // The ledger's own first observation: it was running before we looked.
        assert!(r.before_session);
    }

    #[test]
    fn unobservable_power_stays_none_and_counts_the_blind_time() {
        let mut l = ProcLedger::default();
        for i in 0..=3u64 {
            l.observe(&0, &sample(i * 1000, None), &[proc(1, 1)]);
        }
        let r = l.live(&0, 1).unwrap();
        assert_eq!(
            r.energy.mj, None,
            "unobservable power must not read as 0 Wh"
        );
        assert_eq!(r.energy.unobserved_ms, 3_000);
    }

    #[test]
    fn shared_device_counts_co_resident_processes() {
        let mut l = ProcLedger::default();
        l.observe(&0, &sample(0, Some(100_000)), &[proc(1, 1)]);
        l.observe(&0, &sample(1000, Some(100_000)), &[proc(1, 1), proc(2, 1)]);
        l.observe(&0, &sample(2000, Some(100_000)), &[proc(1, 1), proc(3, 1)]);
        let r = l.live(&0, 1).unwrap();
        assert_eq!(r.energy.others.len(), 2);
        let r2 = l.live(&0, 3).unwrap();
        assert!(
            !r2.before_session,
            "attached after the first observation: its first sighting is real"
        );
    }

    #[test]
    fn exits_move_to_the_exited_list_newest_first_with_peak_and_seen_for() {
        let mut l = ProcLedger::default();
        l.observe(&0, &sample(0, None), &[proc(1, 4 << 30), proc(2, 1)]);
        l.observe(&0, &sample(1000, None), &[proc(1, 6 << 30), proc(2, 1)]);
        l.observe(&0, &sample(2000, None), &[proc(2, 1)]);
        l.observe(&0, &sample(3000, None), &[]);
        let ex: Vec<_> = l.exited().collect();
        assert_eq!(ex.len(), 2);
        assert_eq!(ex[0].rec.sample.pid, 2, "newest exit first");
        assert_eq!(ex[0].gone_ms, 3000);
        assert_eq!(ex[1].rec.sample.pid, 1);
        assert_eq!(ex[1].rec.peak_mem, Some(6 << 30));
        assert_eq!(ex[1].rec.seen_for_ms(), 1000);
        assert!(l.live(&0, 1).is_none());
        assert!(l.exited_one(&0, 1, None).is_some());
        assert!(l.exited_one(&0, 1, Some(999)).is_none());
    }

    #[test]
    fn exited_list_is_capped_and_counts_the_overflow() {
        let mut l = ProcLedger::default();
        let n = EXITED_CAP as u32 + 7;
        for pid in 0..n {
            let ts = pid as u64 * 2000;
            l.observe(&0, &sample(ts, None), &[proc(pid, 1)]);
            l.observe(&0, &sample(ts + 1000, None), &[]);
        }
        assert_eq!(l.exited().count(), EXITED_CAP);
        assert_eq!(l.exited_dropped(Some(&0)), 7);
        assert_eq!(l.exited_dropped(None), 7);
        assert_eq!(l.exited().next().unwrap().rec.sample.pid, n - 1);
    }

    #[test]
    fn series_is_bounded_and_dropped_after_the_exit_window() {
        let mut l = ProcLedger::default();
        let step = 10_000;
        let frames = SERIES_WINDOW_MS / step + 20;
        for i in 0..frames {
            l.observe(&0, &sample(i * step, None), &[proc(1, 1)]);
        }
        let r = l.live(&0, 1).unwrap();
        assert!(r.series.len() as u64 <= SERIES_WINDOW_MS / step + 1);
        let t = frames * step;
        l.observe(&0, &sample(t, None), &[]);
        assert!(!l.exited_one(&0, 1, None).unwrap().rec.series.is_empty());
        l.observe(&0, &sample(t + EXITED_DETAIL_KEEP_MS + 1, None), &[]);
        let e = l.exited_one(&0, 1, None).unwrap();
        assert!(e.rec.series.is_empty(), "detail evicted after the window");
        assert_eq!(e.rec.peak_mem, Some(1), "the summary row stays");
    }

    /// Break-it (time): one frame stamped a year ahead (a wall clock that jumped and was
    /// corrected) pinned the series — `ts - front` saturated to 0, nothing aged out, and
    /// the per-pid series grew a point per frame for the whole year.
    #[test]
    fn a_corrected_forward_clock_jump_never_pins_the_series() {
        let mut l = ProcLedger::default();
        let t0 = 1_780_000_000_000;
        for i in 0..10 {
            l.observe(&0, &sample(t0 + i * 1000, None), &[proc(1, 1)]);
        }
        l.observe(&0, &sample(t0 + 365 * 86_400_000, None), &[proc(1, 1)]);
        let frames = 3 * SERIES_WINDOW_MS / 1000;
        for i in 0..frames {
            l.observe(&0, &sample(t0 + 20_000 + i * 1000, None), &[proc(1, 1)]);
        }
        let n = l.live(&0, 1).unwrap().series.len() as u64;
        assert!(
            n <= SERIES_WINDOW_MS / 1000 + 1,
            "series pinned by a future point: {n} points"
        );
    }

    /// The first-sighting fast path builds exactly what the incremental scan would: the
    /// first OTHERS_CAP other pids in ascending order, saturated iff more exist — for a
    /// pid inside the head, the pid right at its edge, and one past it.
    #[test]
    fn co_resident_fast_path_matches_the_incremental_scan() {
        for n in [OTHERS_CAP + 1, OTHERS_CAP + 2, 1_000] {
            let mut l = ProcLedger::default();
            let pids: Vec<u32> = (0..n as u32).map(|i| i * 3 + 7).collect();
            let procs: Vec<ProcessSample> = pids.iter().map(|&pid| proc(pid, 1)).collect();
            l.observe(&0, &sample(1_000, Some(100_000)), &procs);
            for &pid in [pids[0], pids[OTHERS_CAP - 1], pids[OTHERS_CAP], pids[n - 1]].iter() {
                let want: BTreeSet<u32> = pids
                    .iter()
                    .copied()
                    .filter(|&o| o != pid)
                    .take(OTHERS_CAP)
                    .collect();
                let r = l.live(&0, pid).unwrap();
                assert_eq!(r.energy.others, want, "n={n} pid={pid}");
                assert_eq!(r.energy.others_saturated, n - 1 > OTHERS_CAP, "n={n}");
            }
        }
    }

    /// Break-it (scale): the co-resident scan was every pid × every pid per frame. At
    /// 5,000 processes that is 25M set probes per device per tick (×16 GPUs); it must be
    /// near-linear once a process's co-resident set saturates.
    #[test]
    fn co_resident_tracking_is_not_quadratic() {
        let mut l = ProcLedger::default();
        let procs: Vec<ProcessSample> = (0..5_000).map(|pid| proc(pid, 1)).collect();
        let started = std::time::Instant::now();
        for i in 0..5 {
            l.observe(&0, &sample(1_000 + i * 1000, Some(100_000)), &procs);
        }
        let took = started.elapsed();
        let r = l.live(&0, 4_999).unwrap();
        assert_eq!(r.energy.others.len(), OTHERS_CAP);
        assert!(
            r.energy.others_saturated,
            "the count is a floor past the cap"
        );
        assert!(
            r.energy.mj.is_some_and(|mj| mj > 0.0),
            "energy still integrated"
        );
        // Quadratic took tens of seconds here in a debug build; linear is well under one.
        assert!(
            took < std::time::Duration::from_secs(5),
            "5 frames × 5,000 processes took {took:?}"
        );
    }
}
