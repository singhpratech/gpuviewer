use super::*;
use crate::DeviceId;

fn s(ts_ms: u64, power_mw: Option<u32>) -> DynamicSample {
    DynamicSample {
        ts_ms,
        power_mw,
        ..Default::default()
    }
}

fn p(pid: u32, mem: Option<u64>) -> ProcessSample {
    ProcessSample {
        pid,
        name: format!("p{pid}"),
        mem_bytes: mem,
        ..Default::default()
    }
}

/// The same fold under either frontend's device key: the TUI's tab index and the GUI's
/// `DeviceId` produce identical records (they were two copies that had drifted).
#[test]
fn both_frontend_keys_fold_identically() {
    let mut by_index: Ledger<usize> = Ledger::default();
    let gpu = DeviceId("0000:01:00.0".into());
    let mut by_id: Ledger<DeviceId> = Ledger::default();
    let frames: [(u64, Option<u32>, &[u32]); 4] = [
        (1_000, Some(100_000), &[1, 2]),
        (2_000, Some(120_000), &[1, 2, 3]),
        (3_000, None, &[1, 3]),
        (4_000, Some(90_000), &[3]),
    ];
    for (ts, mw, pids) in frames {
        let procs: Vec<ProcessSample> = pids.iter().map(|&q| p(q, Some(ts + q as u64))).collect();
        by_index.observe(&0, &s(ts, mw), &procs);
        by_id.observe(&gpu, &s(ts, mw), &procs);
    }
    let strip = |r: &ProcRecord<usize>| {
        (
            r.sample.pid,
            r.first_seen_ms,
            r.last_seen_ms,
            r.peak_mem,
            r.peak_mem_ms,
            r.energy.clone(),
            r.before_session,
        )
    };
    let strip_id = |r: &ProcRecord<DeviceId>| {
        (
            r.sample.pid,
            r.first_seen_ms,
            r.last_seen_ms,
            r.peak_mem,
            r.peak_mem_ms,
            r.energy.clone(),
            r.before_session,
        )
    };
    let a: Vec<_> = by_index.running(&0).map(strip).collect();
    let b: Vec<_> = by_id.running(&gpu).map(strip_id).collect();
    assert_eq!(a, b);
    let ea: Vec<_> = by_index
        .exited()
        .map(|e| (strip(&e.rec), e.gone_ms))
        .collect();
    let eb: Vec<_> = by_id
        .exited()
        .map(|e| (strip_id(&e.rec), e.gone_ms))
        .collect();
    assert_eq!(ea, eb);
    assert_eq!(ea.len(), 2, "pids 2 and 1 left");
    assert_eq!(a[0].0, 3);
    assert_eq!(a[0].4, Some(4_000), "peak time follows the peak");
}

/// An exit of device A pushed past the cap by device B's departures is still counted
/// against A (the GUI's copy counted one global number).
#[test]
fn dropped_exits_are_counted_per_device() {
    let mut l: Ledger<usize> = Ledger::default();
    l.observe(&0, &s(1, None), &[p(1, None)]);
    l.observe(&0, &s(2, None), &[]);
    for i in 0..EXITED_CAP as u32 {
        l.observe(&1, &s(10 + 2 * i as u64, None), &[p(100 + i, None)]);
        l.observe(&1, &s(11 + 2 * i as u64, None), &[]);
    }
    assert_eq!(l.exited().count(), EXITED_CAP);
    assert_eq!(
        l.exited_dropped(Some(&0)),
        1,
        "device 0's only exit fell off"
    );
    assert_eq!(l.exited_dropped(Some(&1)), 0);
    assert_eq!(l.exited_dropped(None), 1);
}

/// Cycle 3 (row 6): the GUI's copy lacked the big-frame co-resident fast path, so its
/// FIRST 16 × 5,000 frame did ~80,000 × 256 set inserts on the UI thread. The shared
/// ledger folds that frame through the fast path for every frontend.
#[test]
fn a_documented_scale_first_frame_takes_the_fast_path() {
    let mut l: Ledger<DeviceId> = Ledger::default();
    let devs: Vec<DeviceId> = (0..16)
        .map(|g| DeviceId(format!("0000:{g:02x}:00.0")))
        .collect();
    let procs: Vec<Vec<ProcessSample>> = (0..16u32)
        .map(|g| {
            (0..5_000u32)
                .map(|i| p(g * 10_000 + i, Some(1 << 20)))
                .collect()
        })
        .collect();
    let t = std::time::Instant::now();
    for (d, ps) in devs.iter().zip(&procs) {
        l.observe(d, &s(1_000, Some(300_000)), ps);
    }
    let took = t.elapsed();
    for (d, ps) in devs.iter().zip(&procs) {
        let last = l.live(d, ps[4_999].pid).unwrap();
        assert_eq!(last.energy.others.len(), OTHERS_CAP);
        assert!(last.energy.others_saturated);
    }
    eprintln!("first 16 x 5,000 frame folded in {took:?}");
    assert!(
        took < std::time::Duration::from_secs(20),
        "first documented-scale frame took {took:?}"
    );
}

#[test]
fn signals_are_kept_bounded_and_only_for_live_processes() {
    let mut l: Ledger<usize> = Ledger::default();
    l.observe(&0, &s(1, None), &[p(7, None)]);
    for i in 0..(SIGNALS_KEPT as u64 + 3) {
        assert!(l.note_signal(&0, 7, i, "SIGSTOP"));
    }
    let r = l.live(&0, 7).unwrap();
    assert_eq!(r.signals.len(), SIGNALS_KEPT);
    assert_eq!(r.signals[0].ts_ms, 3, "the oldest fell off");
    let key = r.key();
    assert!(!l.note_signal(&0, 8, 1, "SIGTERM"), "not held: not noted");
    assert!(l.find(&key).is_some_and(|(_, gone)| gone.is_none()));
    l.observe(&0, &s(2, None), &[]);
    assert_eq!(l.find(&key).map(|(_, g)| g), Some(Some(2)));
    assert!(l.exited_one(&0, 7, None).is_some());
}

/// Cycle 3 (row 6): 16 GPUs × 5,000 long-running processes kept one sparkline point per
/// process per frame for 10 minutes — 48M points, gigabytes, in both frontends. Past
/// SERIES_FULL_PROCS a device's points are bounded; a small device keeps every frame.
#[test]
fn series_memory_is_bounded_per_device_at_scale() {
    let window_frames = SERIES_WINDOW_MS / 1_000;
    for (n, want_max_per_proc) in [
        (10usize, window_frames + 1),
        (
            5_000,
            window_frames / (5_000usize.div_ceil(SERIES_FULL_PROCS) as u64) + 2,
        ),
    ] {
        let mut l: Ledger<usize> = Ledger::default();
        let procs: Vec<ProcessSample> = (0..n as u32).map(|q| p(q, Some(1))).collect();
        for f in 0..(window_frames + 60) {
            l.observe(&0, &s(1_000 + f * 1_000, None), &procs);
        }
        let points: u64 = l.running(&0).map(|r| r.series.len() as u64).sum();
        let per = l.running(&0).map(|r| r.series.len() as u64).max().unwrap();
        assert!(per <= want_max_per_proc, "n={n}: {per} points per process");
        assert!(
            points <= (SERIES_FULL_PROCS as u64) * (window_frames + 2) + n as u64,
            "n={n}: {points} points on one device"
        );
        let r = l.live(&0, 0).unwrap();
        let span = r.series.back().unwrap().ts_ms - r.series.front().unwrap().ts_ms;
        assert!(
            span >= SERIES_WINDOW_MS - 25_000,
            "n={n}: the series still spans the window ({span} ms)"
        );
    }
    // A frontend that never draws series keeps none.
    let mut l: Ledger<usize> = Ledger::default().without_series();
    l.observe(&0, &s(1_000, None), &[p(1, Some(1))]);
    assert!(l.live(&0, 1).unwrap().series.is_empty());
}
