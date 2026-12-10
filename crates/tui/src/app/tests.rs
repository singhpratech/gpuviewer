#[test]
fn ctrl_c_quits_but_bare_c_still_toggles_the_chart() {
    use ratatui::crossterm::event::KeyModifiers;
    assert!(super::is_ctrl_c(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(super::is_ctrl_c(
        KeyCode::Char('C'),
        KeyModifiers::CONTROL | KeyModifiers::SHIFT
    ));
    assert!(!super::is_ctrl_c(KeyCode::Char('c'), KeyModifiers::NONE));
    assert!(!super::is_ctrl_c(KeyCode::Char('x'), KeyModifiers::CONTROL));
}

/// Round-1 regression: the process-global terminal-restoring hook ran for EVERY
/// panic, including the collector's tick panics its `catch_unwind` firewall recovers
/// — so one recovered probe panic left the still-running TUI without raw mode, the
/// alternate screen, or mouse capture. Only a UI-thread panic may restore.
#[test]
fn recovered_collector_panics_never_restore_the_terminal() {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;
    static RESTORED: AtomicUsize = AtomicUsize::new(0);
    static BASE: AtomicUsize = AtomicUsize::new(0);
    let prev: super::SharedHook = Arc::new(std::panic::take_hook());
    let p = Arc::clone(&prev);
    let base: super::SharedHook = Arc::new(Box::new(move |info| {
        // Other tests' panics may pass through while this hook is installed; they
        // still reach the previous hook.
        BASE.fetch_add(1, Ordering::SeqCst);
        p(info)
    }));
    super::install_ui_panic_hook(
        base,
        Box::new(|_| {
            RESTORED.fetch_add(1, Ordering::SeqCst);
        }),
        false,
    );

    // The collector thread: a tick panic caught by its firewall.
    std::thread::spawn(|| {
        let caught = std::panic::catch_unwind(|| panic!("decoder choked (test)"));
        assert!(caught.is_err());
    })
    .join()
    .unwrap();
    assert_eq!(RESTORED.load(Ordering::SeqCst), 0, "terminal left alone");
    assert!(
        BASE.load(Ordering::SeqCst) >= 1,
        "the message still printed"
    );

    // The UI thread: a panic there ends the UI and must restore the terminal.
    std::thread::spawn(|| {
        super::mark_ui_thread();
        let _ = std::panic::catch_unwind(|| panic!("ui panicked (test)"));
    })
    .join()
    .unwrap();
    assert_eq!(RESTORED.load(Ordering::SeqCst), 1);

    let _ = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| prev(info)));
}

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use gpuviewer_core::{
    Confidence, DeviceId, DynamicSample, Event, EventKind, ProcessKind, ProcessSample, Severity,
    ThrottleReasons, Vendor,
};
use gpuviewer_history::{Recorder, SqliteStore, Tier};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyCode;
use ratatui::Terminal;

use super::{App, ChartStyle, KeyOutcome, Mode, ReplayBlock, TIMELINE_ZOOMS};
use crate::collector::test_collector;

/// Truncation labels, first-recorded notes, the young timeline's tier, launch warnings.
mod honesty;

/// Base timestamp of the seeded recording: aligned to BOTH the 10s and 1m buckets so
/// earliest/latest are exact, and fixed so the tests are deterministic.
const BASE: u64 = 1_000_000_080_000;

fn scratch_path() -> PathBuf {
    use std::sync::atomic::AtomicU64;
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "gpuviewer-replay-test-{}-{n}.db",
        std::process::id()
    ))
}

fn cleanup(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    for ext in ["-wal", "-shm"] {
        let mut p = path.as_os_str().to_os_string();
        p.push(ext);
        let _ = std::fs::remove_file(p);
    }
}

fn full_sample(ts_ms: u64, util: f32) -> DynamicSample {
    DynamicSample {
        ts_ms,
        util_pct: Some(util),
        util_engine: None,
        mem_used_bytes: Some(2 << 30),
        power_mw: Some(150_000),
        temp_c: Some(65.0),
        fan_pct: Some(45.0),
        sm_clock_mhz: Some(1600),
        mem_clock_mhz: Some(8000),
        encoder_pct: None,
        decoder_pct: None,
        throttle: Some(ThrottleReasons::default()),
        power_limit_mw: None,
        pcie_gen: None,
        pcie_width: None,
        ecc_uncorrected: None,
        mem_bw_util_pct: None,
        energy_mj: None,
        pstate: None,
        fan_rpm: None,
        temp_junction_c: None,
        temp_mem_c: None,
        voltage_mv: None,
        engines: None,
        ..Default::default()
    }
}

/// A process that exists ONLY in the seeded history — the live mock never produces a
/// "ghost-train", so seeing it on screen proves replay reads the store, not the live
/// process list.
fn ghost_proc() -> ProcessSample {
    ProcessSample {
        pid: 4242,
        name: "ghost-train".into(),
        kind: ProcessKind::Compute,
        mem_bytes: Some(2 << 30),
        util_pct: Some(35.0),
        cpu_pct: Some(150.0),
        container: Some("docker:3f2a9c1b".into()),
        cmdline: None,
        user: None,
        start_ms: None,
        ppid: None,
        host_mem_bytes: None,
        enc_pct: None,
        dec_pct: None,
        mem_bw_util_pct: None,
        gpu_sysmem_bytes: None,
        absence: None,
    }
}

fn throttle_event(ts_ms: u64, dev: &DeviceId) -> Event {
    Event {
        ts_ms,
        device: dev.clone(),
        kind: EventKind::ThrottleStart,
        severity: Severity::Warning,
        confidence: Confidence::Fact,
        title: "GPU0 began throttling (thermal)".into(),
        evidence: "throttle bits: [thermal]; 84C".into(),
    }
}

fn likely_event(ts_ms: u64, dev: &DeviceId) -> Event {
    Event {
        ts_ms,
        device: dev.clone(),
        kind: EventKind::IdleGap,
        severity: Severity::Info,
        confidence: Confidence::Likely,
        title: "GPU0 sat idle 14s — likely a dataloader stall".into(),
        evidence: "util 92% -> mean 2% over 14s".into(),
    }
}

/// Seed a recording for `dev`: three 10s buckets (BASE util_avg 50, BASE+10s util 20,
/// BASE+20s util 80), the ghost-train process in every bucket, and two events at
/// BASE+5s (fact) and BASE+15s (inference).
fn seed_store(path: &PathBuf, dev: &DeviceId) {
    let (store, _) = SqliteStore::open(path).unwrap();
    let mut rec = Recorder::new(store);
    rec.store_mut()
        .register_device(dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
        .unwrap();
    rec.observe(dev, &full_sample(BASE + 1_000, 40.0), &[ghost_proc()]);
    rec.observe(dev, &full_sample(BASE + 3_000, 60.0), &[ghost_proc()]);
    rec.observe(dev, &full_sample(BASE + 11_000, 20.0), &[ghost_proc()]);
    rec.observe(dev, &full_sample(BASE + 21_000, 80.0), &[ghost_proc()]);
    rec.record_events(&[
        throttle_event(BASE + 5_000, dev),
        likely_event(BASE + 15_000, dev),
    ]);
    rec.flush();
}

/// An app over a seeded store: returns it plus the scratch path for cleanup.
fn seeded_app() -> (App, PathBuf) {
    let path = scratch_path();
    let collector = test_collector(Some(path.clone()));
    let dev = collector.shared.lock().unwrap().infos[0].id.clone();
    seed_store(&path, &dev);
    (App::new(collector), path)
}

/// An app pinned to the recording at `path` (`gpuviewer view incident.gpvr`),
/// with `dev` as its one device. Split from [`seeded_viewer`] so tests can seed a
/// custom store first.
fn viewer_over(path: &PathBuf, dev: &DeviceId) -> App {
    let store = SqliteStore::open_readonly(path).unwrap();
    let infos = vec![gpuviewer_core::StaticInfo {
        id: dev.clone(),
        vendor: Vendor::Unknown,
        name: "Seeded GPU".into(),
        backend: "file".into(),
        mem_total_bytes: Some(24 << 30),
        power_limit_mw: None,
        max_sm_clock_mhz: None,
        temp_slowdown_c: None,
        driver_version: None,
        process_hint: None,
        source_caveat: None,
        pcie_max_gen: None,
        pcie_max_width: None,
        limits: Default::default(),
    }];
    let collector = crate::collector::Collector::stationary(infos, Some(path.clone()));
    App::viewer(collector, store, "incident.gpvr".into())
}

/// Regression: `gpuviewer view` on a `.gpvr` with ONE negative `bucket_ms` aborted
/// (the earliest bucket wrapped to ~1.8e19, past the latest, and the replay/timeline
/// clamp asserted min <= max). Hostile metric cells must also render as unknown, not
/// as a wrapped "17179869184.0 GiB" or "inf%".
#[test]
fn hostile_gpvr_views_without_panic_or_fabricated_numbers() {
    let path = scratch_path();
    let dev = DeviceId("0000:09:00.0".into());
    seed_store(&path, &dev);
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "UPDATE samples_10s SET bucket_ms = -5000 WHERE rowid = \
                   (SELECT MIN(rowid) FROM samples_10s);
                 UPDATE samples_1m SET bucket_ms = -60000 - rowid;
                 UPDATE samples_10s SET mem_max = -1, mem_avg = -1, util_avg = 9e999, \
                   util_max = 9e999, util_min = 9e999;
                 UPDATE processes_10s SET mem_max = -1, util_avg = 9e999;",
        )
        .unwrap();
    }
    let mut app = viewer_over(&path, &dev);
    let screen = draw(&app);
    app.handle_key(KeyCode::Char('t'));
    let timeline = draw(&app);
    for k in ['+', '-', '-', '-'] {
        app.handle_key(KeyCode::Char(k));
        let _ = draw(&app);
    }
    app.handle_key(KeyCode::Left);
    app.handle_key(KeyCode::Enter);
    let replay = draw(&app);
    for s in [&screen, &timeline, &replay] {
        assert!(!s.contains("17179869184"), "wrapped memory rendered:\n{s}");
        assert!(!s.contains("inf"), "non-finite util rendered:\n{s}");
    }
    cleanup(&path);
}

/// A viewer over the standard [`seed_store`] recording, plus the scratch path for
/// cleanup and the device the file records.
fn seeded_viewer() -> (App, PathBuf, DeviceId) {
    let path = scratch_path();
    let dev = DeviceId("0000:09:00.0".into());
    seed_store(&path, &dev);
    (viewer_over(&path, &dev), path, dev)
}

fn draw(app: &App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();
    {
        let sh = app.collector.shared.lock().unwrap();
        terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
    }
    terminal.backend().to_string()
}

/// 'r' enters replay anchored at the newest recorded bucket, and everything on screen
/// comes from the store: chart title shows the cursor bucket's util_avg, the process
/// table shows a process that exists only in history (with cpu column and container
/// after the name), and the story feed lists the window's events.
#[test]
fn replay_enters_at_latest_and_renders_from_store() {
    let (mut app, path) = seeded_app();

    assert_eq!(app.handle_key(KeyCode::Char('r')), KeyOutcome::Continue);
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.cursor_ms,
        BASE + 20_000,
        "r anchors at the newest recorded bucket"
    );

    let screen = draw(&app);
    assert!(screen.contains("REPLAY"), "must say REPLAY:\n{screen}");
    assert!(
        screen.contains("util 80% REPLAY"),
        "chart must show the cursor bucket's util_avg from the store:\n{screen}"
    );
    assert!(
        screen.contains("ghost-train"),
        "process present only in history must render:\n{screen}"
    );
    assert!(
        screen.contains("[docker:3f2a9c1b]"),
        "container shown after the process name:\n{screen}"
    );
    assert!(
        screen.contains("150%"),
        "cpu column from cpu_avg:\n{screen}"
    );
    assert!(
        screen.contains("began throttling"),
        "window events must reach the story feed:\n{screen}"
    );
    cleanup(&path);
}

/// Left/Right scrub ±10s and PgUp/PgDn ±5min, all clamped to the recorded range;
/// Home jumps to the earliest bucket; '[' / ']' switch devices.
#[test]
fn replay_scrub_clamps_to_recorded_range() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.cursor_ms, BASE + 20_000);

    app.handle_key(KeyCode::Left);
    assert_eq!(app.cursor_ms, BASE + 10_000, "left scrubs back 10s");
    app.handle_key(KeyCode::Right);
    app.handle_key(KeyCode::Right);
    assert_eq!(
        app.cursor_ms,
        BASE + 20_000,
        "right scrub clamps at the newest bucket"
    );
    app.handle_key(KeyCode::PageUp);
    assert_eq!(app.cursor_ms, BASE, "PgUp clamps at the earliest bucket");
    app.handle_key(KeyCode::PageDown);
    assert_eq!(app.cursor_ms, BASE + 20_000, "PgDn clamps at the newest");
    app.handle_key(KeyCode::Home);
    assert_eq!(app.cursor_ms, BASE, "Home jumps to the earliest bucket");

    app.handle_key(KeyCode::Char(']'));
    assert_eq!(app.selected, 1, "']' switches devices in replay");
    app.handle_key(KeyCode::Char('['));
    assert_eq!(app.selected, 0, "'[' switches back");
    app.handle_key(KeyCode::Tab);
    assert_eq!(
        app.selected, 0,
        "Tab moves focus, never the device, in replay"
    );
    assert_eq!(app.focus, super::Focus::Story);
    cleanup(&path);
}

/// Up/Down select events within the replay window and Enter re-anchors the cursor to
/// the selected event's ts (the selection follows the event into the new window).
#[test]
fn replay_enter_anchors_cursor_to_selected_event() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
    app.handle_key(KeyCode::Char('r'));

    app.handle_key(KeyCode::Down); // first press selects the oldest window event
    assert_eq!(app.story_selected, Some(0));
    app.handle_key(KeyCode::Enter);
    assert_eq!(
        app.cursor_ms,
        BASE + 5_000,
        "Enter re-anchors the cursor to the event ts"
    );
    assert_eq!(
        app.story_selected,
        Some(0),
        "selection follows the event into the re-centered window"
    );

    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.cursor_ms, BASE + 15_000);
    cleanup(&path);
}

/// From live: Up selects the newest story row and Enter enters replay anchored at
/// that event's ts.
#[test]
fn live_enter_on_selected_event_enters_replay() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let dev = sh.infos[0].id.clone();
        sh.history.push_events([throttle_event(BASE + 5_000, &dev)]);
    }
    app.handle_key(KeyCode::Up);
    assert_eq!(
        app.story_selected,
        Some(0),
        "first press selects the top row"
    );
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.cursor_ms,
        BASE + 5_000,
        "cursor anchors at the selected event's ts"
    );
    cleanup(&path);
}

/// Live story drift: the feed is newest-first, so each arriving event pushes every
/// row down one index. A bare index re-pointed the highlight — and Enter's replay
/// seek — at whatever newer event now sat there. The selection must follow the SAME
/// event by identity (in a filtered feed too), and clear once it leaves the ring.
#[test]
fn live_story_selection_follows_its_event_as_new_events_arrive() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
    let dev = app.collector.shared.lock().unwrap().infos[0].id.clone();
    app.collector
        .shared
        .lock()
        .unwrap()
        .history
        .push_events([throttle_event(BASE + 5_000, &dev)]);
    app.story_filter = super::StoryFilter::Facts;
    app.handle_key(KeyCode::Up);
    assert_eq!(app.story_selected, Some(0));

    // Three newer events land while the row is selected; one is an inference, which
    // the facts filter hides — so the event moves two VISIBLE rows down.
    app.collector.shared.lock().unwrap().history.push_events([
        throttle_event(BASE + 6_000, &dev),
        likely_event(BASE + 7_000, &dev),
        throttle_event(BASE + 8_000, &dev),
    ]);
    app.live_story_follow();
    assert_eq!(app.story_selected, Some(2), "the same event, two rows down");
    {
        // What the renderer will highlight IS the selected event.
        let sh = app.collector.shared.lock().unwrap();
        let shown = sh
            .history
            .events()
            .iter()
            .rev()
            .filter(|e| super::StoryFilter::Facts.admits(e))
            .nth(2)
            .unwrap();
        assert_eq!(shown.ts_ms, BASE + 5_000);
    }
    // A key press resolves before it acts: Down steps from the event's real row.
    app.collector
        .shared
        .lock()
        .unwrap()
        .history
        .push_events([throttle_event(BASE + 9_000, &dev)]);
    app.handle_key(KeyCode::Up);
    let sh = app.collector.shared.lock().unwrap();
    let sel = sh
        .history
        .events()
        .iter()
        .rev()
        .filter(|e| super::StoryFilter::Facts.admits(e))
        .nth(app.story_selected.unwrap())
        .unwrap()
        .ts_ms;
    drop(sh);
    assert_eq!(
        sel,
        BASE + 6_000,
        "Up moved one row newer than the anchored event"
    );

    // Enter seeks the anchored event, never a drifted neighbour.
    app.collector
        .shared
        .lock()
        .unwrap()
        .history
        .push_events([throttle_event(BASE + 10_000, &dev)]);
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(app.cursor_ms, BASE + 6_000);
    cleanup(&path);
}

/// The anchored event leaving the ring (capacity eviction) clears the selection
/// rather than handing it to whichever event slid into its index.
#[test]
fn live_story_selection_clears_when_its_event_is_evicted() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
    let dev = app.collector.shared.lock().unwrap().infos[0].id.clone();
    app.collector.shared.lock().unwrap().history = gpuviewer_history::HistoryStore::new(16, 2);
    app.collector
        .shared
        .lock()
        .unwrap()
        .history
        .push_events([throttle_event(BASE + 1_000, &dev)]);
    app.handle_key(KeyCode::Up);
    assert_eq!(app.story_selected, Some(0));
    app.collector.shared.lock().unwrap().history.push_events([
        throttle_event(BASE + 2_000, &dev),
        throttle_event(BASE + 3_000, &dev),
    ]);
    app.live_story_follow();
    assert_eq!(
        app.story_selected, None,
        "its event is gone, so is the selection"
    );
    cleanup(&path);
}

/// Live filter: with "facts only", the newest row is the fact even though a newer
/// inference exists, and Enter jumps to THAT fact — selection indexes the filtered feed.
#[test]
fn live_story_filter_hides_inferences_and_enter_follows_the_filtered_row() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let dev = sh.infos[0].id.clone();
        sh.history.push_events([
            throttle_event(BASE + 5_000, &dev),
            likely_event(BASE + 15_000, &dev),
        ]);
    }
    app.handle_key(KeyCode::Char('f')); // warnings+
    assert_eq!(app.story_filter, super::StoryFilter::Warnings);
    app.handle_key(KeyCode::Char('f')); // facts only
    assert_eq!(app.story_filter, super::StoryFilter::Facts);
    app.handle_key(KeyCode::Up);
    app.handle_key(KeyCode::Down); // only one visible row: stays on it
    assert_eq!(app.story_selected, Some(0));
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.cursor_ms,
        BASE + 5_000,
        "the fact, not the newer inference"
    );
    app.handle_key(KeyCode::Char('f')); // back to all
    assert_eq!(app.story_filter, super::StoryFilter::All);
    assert_eq!(
        app.story_selected, None,
        "a filter change drops the stale index"
    );
    cleanup(&path);
}

/// Replay filter: selection steps over hidden rows, and the stored index is still
/// the real window index (Enter seeks to the right event).
#[test]
fn replay_story_filter_skips_hidden_rows() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
    app.enter_replay(Some(BASE + 10_000));
    app.handle_key(KeyCode::Char('f'));
    app.handle_key(KeyCode::Char('f')); // facts only: the BASE+15s inference is hidden
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Down);
    let w = app.replay_window().expect("replay window");
    let sel = app.story_selected.expect("a row is selected");
    assert_eq!(
        w.events[sel].ts_ms,
        BASE + 5_000,
        "only the fact is selectable"
    );
    cleanup(&path);
}

/// Break-it regression (key mash, 16 devices): scrubbing re-queries the replay window,
/// but the story selection was a bare index into the OLD window's events — after a
/// scrub it highlighted (and Enter jumped to) a different event, or pointed past the
/// end of the new list. The selection must follow the same event, or clear once that
/// event leaves the window.
#[test]
fn replay_scrub_keeps_the_story_selection_on_the_same_event() {
    let path = scratch_path();
    let collector = test_collector(Some(path.clone()));
    let dev = collector.shared.lock().unwrap().infos[0].id.clone();
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        // 40 minutes of buckets, one event every minute.
        for s in 0..(40 * 6) {
            rec.observe(&dev, &full_sample(BASE + s * 10_000, 50.0), &[]);
        }
        let evs: Vec<Event> = (1..40)
            .map(|m| {
                let mut e = throttle_event(BASE + m * 60_000 + 500, &dev);
                e.title = format!("event at minute {m}");
                e
            })
            .collect();
        rec.record_events(&evs);
        rec.flush();
    }
    let mut app = App::new(collector);
    app.focus = super::Focus::Story;
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.mode, Mode::Replay);
    // Select the newest event in the window (the last row).
    app.handle_key(KeyCode::Char('G'));
    for _ in 0..20 {
        app.handle_key(KeyCode::Down);
    }
    let picked = {
        let w = app.replay_window().unwrap();
        w.events[app.story_selected.expect("a row is selected")].clone()
    };
    // Scrub back one step at a time: while the picked event is in the window, the
    // selection stays on it; once it leaves, nothing is selected.
    for step in 0..40 {
        app.handle_key(KeyCode::Left);
        let w = app.replay_window().unwrap();
        match app.story_selected {
            Some(i) => {
                let e = w
                    .events
                    .get(i)
                    .unwrap_or_else(|| panic!("step {step}: row {i} of {}", w.events.len()));
                assert_eq!(
                    (e.ts_ms, &e.title),
                    (picked.ts_ms, &picked.title),
                    "step {step}: the selection moved to a different event"
                );
            }
            None => assert!(
                !w.events.iter().any(|e| e.ts_ms == picked.ts_ms),
                "step {step}: the selection was dropped while its event is still listed"
            ),
        }
    }
    cleanup(&path);
}

/// q quits from BOTH modes; Esc quits only from live — in replay it returns to live
/// (and 'r' toggles back out too).
#[test]
fn quit_and_escape_semantics_per_mode() {
    let (mut app, path) = seeded_app();

    assert_eq!(app.handle_key(KeyCode::Char('q')), KeyOutcome::Quit);
    assert_eq!(
        app.handle_key(KeyCode::Esc),
        KeyOutcome::Quit,
        "Esc quits live"
    );

    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.handle_key(KeyCode::Esc),
        KeyOutcome::Continue,
        "Esc must NOT quit while in replay"
    );
    assert_eq!(app.mode, Mode::Live, "Esc returns to live");

    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.handle_key(KeyCode::Char('q')),
        KeyOutcome::Quit,
        "q still quits from replay"
    );
    assert_eq!(app.handle_key(KeyCode::Char('r')), KeyOutcome::Continue);
    assert_eq!(app.mode, Mode::Live, "'r' in replay returns to live");

    // Esc back in live quits again, and the footer no longer says REPLAY.
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
    let screen = draw(&app);
    assert!(
        !screen.contains("REPLAY"),
        "live view must not be labeled REPLAY:\n{screen}"
    );
    cleanup(&path);
}

/// `gpuviewer view`: the app opens pinned to the file — replay from the first frame,
/// anchored at the newest event — and Esc/'r' must NOT drop to Live (there is no live
/// behind a recording); 'q' still quits; the footer names the file as read-only.
#[test]
fn viewer_pins_replay_and_never_drops_to_live() {
    let (mut app, path, _dev) = seeded_viewer();

    assert_eq!(app.mode, Mode::Replay, "the viewer starts in replay");
    assert_eq!(
        app.cursor_ms,
        BASE + 15_000,
        "cursor anchors at the file's newest event"
    );

    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert_eq!(
        app.mode,
        Mode::Replay,
        "Esc must not drop to Live — there is no live behind the file"
    );
    assert_eq!(app.handle_key(KeyCode::Char('r')), KeyOutcome::Continue);
    assert_eq!(app.mode, Mode::Replay, "'r' is inert in the viewer too");

    let screen = draw(&app);
    assert!(
        screen.contains("viewing incident.gpvr (read-only)"),
        "footer must name the file and promise read-only:\n{screen}"
    );
    assert!(
        screen.contains("REPLAY"),
        "viewer is labeled REPLAY:\n{screen}"
    );
    assert!(
        screen.contains("ghost-train"),
        "the file's recorded processes must render:\n{screen}"
    );

    assert_eq!(
        app.handle_key(KeyCode::Char('q')),
        KeyOutcome::Quit,
        "q quits the viewer"
    );
    cleanup(&path);
}

/// Replay keys with no store (persistence disabled) stay live and surface the footer
/// hint instead of doing nothing silently.
#[test]
fn replay_without_store_shows_footer_hint() {
    let mut app = App::new(test_collector(None));
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.mode, Mode::Live, "no store: replay must not engage");
    assert_eq!(app.replay_hint, Some(ReplayBlock::NoPersistence));
    let screen = draw(&app);
    assert!(
        screen.contains("no recording to replay (this session records nothing)"),
        "footer must explain the dead key:\n{screen}"
    );
    // Cycle-3 grading: the empty story feed promised "(r replays the recording)" with
    // nothing to replay. It promises it only where a recording exists.
    assert!(!screen.contains("r replays the recording"), "{screen}");
    let (app, path) = seeded_app();
    assert!(draw(&app).contains("r replays the recording"));
    cleanup(&path);
}

/// 't' opens the timeline overview at the 6h rung with the window ending at "now"
/// and the cursor on the newest edge; '+'/'-' walk the zoom ladder and clamp at both
/// ends; the cursor steps by rendered column, jumps by page, and pins to the window
/// edges; Enter drills down into replay anchored exactly at the cursor; 't' from
/// replay climbs back up with the cursor carried over; Esc drops to live.
#[test]
fn timeline_zooms_steps_and_drills_into_replay() {
    let (mut app, path) = seeded_app();

    app.handle_key(KeyCode::Char('t'));
    assert_eq!(app.mode, Mode::Timeline);
    let w = app.timeline_window().expect("entering builds a window");
    let (from, to) = (w.from_ms, w.to_ms);
    let span = TIMELINE_ZOOMS[2].span_ms;
    assert!(
        to - from >= span && to - from < span + 60_000,
        "default window spans the 6h rung (start aligned down to the 1m tier)"
    );
    assert_eq!(w.tier, Tier::OneMin, "6h reads the 1m tier");
    assert_eq!(
        app.timeline_cursor_ms, to,
        "cursor starts at the newest edge"
    );

    // Zoom ladder: '+' narrows and clamps at 1h, '-' widens and clamps at 7d.
    app.handle_key(KeyCode::Char('+'));
    app.handle_key(KeyCode::Char('+'));
    assert_eq!(app.timeline_zoom, 0);
    assert_eq!(
        app.timeline_window().unwrap().tier,
        Tier::TenSec,
        "the 1h rung reads the 10s tier"
    );
    app.handle_key(KeyCode::Char('+'));
    assert_eq!(app.timeline_zoom, 0, "'+' clamps at the narrowest rung");
    for _ in 0..10 {
        app.handle_key(KeyCode::Char('-'));
    }
    assert_eq!(
        app.timeline_zoom,
        TIMELINE_ZOOMS.len() - 1,
        "'-' clamps at 7d"
    );

    // Cursor: Home/End pin to the edges, arrows step one rendered column, PgDn
    // jumps ten, and steps clamp at the window edges.
    app.timeline_cols = 100;
    app.handle_key(KeyCode::Home);
    let w = app.timeline_window().unwrap();
    let (from, to) = (w.from_ms, w.to_ms);
    let col_ms = ((to - from).max(1) / 100).max(1);
    assert_eq!(
        app.timeline_cursor_ms, from,
        "Home pins to the window start"
    );
    app.handle_key(KeyCode::Left);
    assert_eq!(app.timeline_cursor_ms, from, "Left clamps at the start");
    app.handle_key(KeyCode::Right);
    assert_eq!(
        app.timeline_cursor_ms,
        from + col_ms,
        "Right steps exactly one rendered column"
    );
    app.handle_key(KeyCode::PageDown);
    assert_eq!(app.timeline_cursor_ms, from + 11 * col_ms, "PgDn jumps ten");
    app.handle_key(KeyCode::End);
    assert_eq!(app.timeline_cursor_ms, to, "End pins to the window end");
    app.handle_key(KeyCode::PageUp);
    assert_eq!(app.timeline_cursor_ms, to - 10 * col_ms);

    // Enter drills down; 't' climbs back up with the cursor carried over.
    let cursor = app.timeline_cursor_ms;
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.cursor_ms, cursor,
        "Enter drills into replay at the timeline cursor"
    );
    app.handle_key(KeyCode::Char('t'));
    assert_eq!(app.mode, Mode::Timeline);
    assert_eq!(
        app.timeline_cursor_ms, cursor,
        "re-entering from replay keeps the cursor"
    );
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert_eq!(app.mode, Mode::Live, "Esc drops from the overview to live");

    // Tab still switches devices in the overview.
    app.handle_key(KeyCode::Char('t'));
    app.handle_key(KeyCode::Tab);
    assert_eq!(app.selected, 1);
    assert_eq!(
        app.handle_key(KeyCode::Char('q')),
        KeyOutcome::Quit,
        "q quits from the timeline too"
    );
    cleanup(&path);
}

/// A db path that exists but will not open is NOT the same as persistence being off.
/// The old footer asserted "--no-persist is set" for both, telling the user a flag was
/// set that they never passed — the exact confidently-wrong narration the honesty
/// contract rules out. Each cause gets its own sentence.
#[test]
fn unreadable_db_blames_the_db_not_the_flag() {
    // A path that is not there — the file was deleted or quarantined out from under a
    // running session. A read-only open refuses to create it, so this is the real
    // Err branch. (Junk CONTENT would not do: SQLite parses lazily and opens fine.)
    let path = scratch_path();
    cleanup(&path);

    let mut app = App::new(test_collector(Some(path.clone())));
    app.handle_key(KeyCode::Char('r'));

    assert_eq!(
        app.mode,
        Mode::Live,
        "unreadable store: replay must not engage"
    );
    assert_eq!(app.replay_hint, Some(ReplayBlock::Unreadable));

    let screen = draw(&app);
    assert!(
        screen.contains("history db unreadable"),
        "footer must name the real cause:\n{screen}"
    );
    assert!(
        !screen.contains("--no-persist"),
        "footer must not assert a flag the user never passed:\n{screen}"
    );
    cleanup(&path);
}

/// 't' with no store behaves like 'r': stays live and surfaces the footer hint.
#[test]
fn timeline_without_store_shows_footer_hint() {
    let mut app = App::new(test_collector(None));
    app.handle_key(KeyCode::Char('t'));
    assert_eq!(
        app.mode,
        Mode::Live,
        "no store: the overview must not engage"
    );
    assert_eq!(app.replay_hint, Some(ReplayBlock::NoPersistence));
}

/// In the file viewer the timeline window ends at the END of the file's newest
/// bucket — its key plus the 10s width, never the key itself, which would clip the
/// final recorded bucket to a zero-width slice rendered as a gap (a recording has
/// no "now" either way). The start clamps to the recorded span, the replay cursor
/// carries over, the screen labels itself TIMELINE with solid strips and lane
/// markers, and Esc returns to the pinned replay — never to a live view that does
/// not exist.
#[test]
fn viewer_timeline_clamps_to_file_span_and_returns_to_replay() {
    let (mut app, path, _dev) = seeded_viewer();

    app.handle_key(KeyCode::Char('t'));
    assert_eq!(app.mode, Mode::Timeline);
    let w = app.timeline_window().expect("viewer builds a window");
    assert_eq!(
        w.to_ms,
        BASE + 30_000,
        "the viewer window ends at the END of the file's newest bucket (key + 10s)"
    );
    assert_eq!(
        w.from_ms, BASE,
        "the start clamps to the file's oldest bucket"
    );
    assert!(w.clamped, "a 20s file inside a 6h zoom is clamped");
    assert_eq!(
        app.timeline_cursor_ms,
        BASE + 15_000,
        "the replay cursor (the file's newest event) carries over"
    );

    let screen = draw(&app);
    assert!(
        screen.contains("TIMELINE") && screen.contains("peak per col"),
        "the overview labels itself and its aggregation:\n{screen}"
    );
    assert!(
        screen.contains('█'),
        "strips paint solid filled columns:\n{screen}"
    );
    assert!(
        screen.contains('⚠'),
        "the lane marks the throttle fact with its severity icon:\n{screen}"
    );
    assert!(
        screen.contains('?'),
        "the lane marks the inference as '?' — not a fact icon:\n{screen}"
    );
    assert!(
        screen.contains("viewing incident.gpvr (read-only)"),
        "the viewer keeps naming the file:\n{screen}"
    );
    assert!(
        screen.contains("(30s recorded)"),
        "a clamped window must state the actual recorded span — three full 10s \
             buckets, not one bucket short:\n{screen}"
    );

    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert_eq!(
        app.mode,
        Mode::Replay,
        "the viewer's overview exits to the pinned replay, not to live"
    );
    cleanup(&path);
}

/// Window-end defect guard at the 1h/TenSec rung, where the newest 10s bucket's KEY
/// always equals the old (buggy) window end: the window must extend to the bucket's
/// END, so the file's final recorded bucket paints and the End-cursor readout shows
/// its values — never "util — · vram —" over recorded data.
#[test]
fn viewer_timeline_tensec_rung_covers_the_final_bucket() {
    let (mut app, path, _dev) = seeded_viewer();

    app.handle_key(KeyCode::Char('t'));
    app.handle_key(KeyCode::Char('+'));
    app.handle_key(KeyCode::Char('+'));
    let w = app.timeline_window().expect("viewer builds a window");
    assert_eq!(w.tier, Tier::TenSec, "the 1h rung reads the 10s tier");
    assert_eq!(
        w.to_ms,
        BASE + 30_000,
        "the window ends at the newest 10s bucket's END — ending on its key clips \
             the final bucket to a zero-width slice that renders as a gap"
    );

    app.handle_key(KeyCode::End);
    assert_eq!(app.timeline_cursor_ms, BASE + 30_000);
    let screen = draw(&app);
    assert!(
        screen.contains("util 80%"),
        "the End cursor sits over the final recorded bucket, not a phantom gap:\n{screen}"
    );
    assert!(
        screen.contains("vram 2.0 GiB"),
        "vram at the End cursor comes from the final bucket too:\n{screen}"
    );
    cleanup(&path);
}

/// The OneMin-rung variant of the window-end defect: when a recording's final frame
/// lands in the first 10s slot of a minute (the newest 10s key equals the 1m key —
/// about one in six recordings), a window ending on the bucket KEY clips the entire
/// final minute to nothing. The recorded minute must render.
#[test]
fn viewer_timeline_keeps_final_minute_when_file_ends_at_minute_start() {
    let path = scratch_path();
    let dev = DeviceId("0000:09:00.0".into());
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        // An hour earlier: wide enough that a column (~47 s at the default 78) keeps the
        // 1m tier this defect lives in — a window of seconds reads 10s buckets now
        // (`timeline_tier`).
        rec.observe(&dev, &full_sample(BASE - 3_600_000 + 1_000, 40.0), &[]);
        rec.observe(&dev, &full_sample(BASE + 1_000, 40.0), &[]);
        // The final frame sits just past a minute boundary: 10s key == 1m key.
        rec.observe(&dev, &full_sample(BASE + 61_000, 70.0), &[]);
        rec.flush();
    }
    let mut app = viewer_over(&path, &dev);

    app.handle_key(KeyCode::Char('t'));
    let w = app.timeline_window().expect("viewer builds a window");
    assert_eq!(
        w.tier,
        Tier::OneMin,
        "the default 6h rung reads the 1m tier"
    );
    assert_eq!(
        w.to_ms,
        BASE + 70_000,
        "the window ends at the newest 10s bucket's END (BASE+60s key + 10s)"
    );

    app.handle_key(KeyCode::End);
    let screen = draw(&app);
    assert!(
        screen.contains("util 70%"),
        "the file's final minute must render under the End cursor, not vanish:\n{screen}"
    );
    assert!(
        screen.contains("(30s recorded of 1h01m)"),
        "three frames fill three 10s buckets — the hour and the 50 s between them are \
         not recorded, and the footer says so:\n{screen}"
    );
    cleanup(&path);
}

/// The "(N recorded)" footer counts only recorded time. A recording whose first frame
/// lands mid-minute (10s key BASE+40s) is floored to BASE for the 1m-tier query; the
/// span used to be measured from that floor and read "1m10s recorded" for 30 s of data
/// (up to 50 s of never-recorded time counted as recorded).
#[test]
fn timeline_recorded_span_starts_at_the_first_recorded_bucket_not_the_tier_floor() {
    let path = scratch_path();
    let dev = DeviceId("0000:09:00.0".into());
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        rec.observe(&dev, &full_sample(BASE + 41_000, 40.0), &[]);
        rec.observe(&dev, &full_sample(BASE + 61_000, 70.0), &[]);
        // 50 minutes on: wide enough that a column (~39 s at the default 78) keeps the
        // 1m tier — a window of seconds now reads 10s buckets (`timeline_tier`), where
        // the start is no longer floored to the minute at all.
        rec.observe(&dev, &full_sample(BASE + 50 * 60_000 + 1_000, 50.0), &[]);
        rec.flush();
    }
    let mut app = viewer_over(&path, &dev);
    app.handle_key(KeyCode::Char('t'));
    let w = app.timeline_window().expect("viewer builds a window");
    assert_eq!(w.tier, Tier::OneMin);
    assert_eq!(w.from_ms, BASE, "the query start is tier-aligned");
    assert_eq!(
        w.recorded_from_ms,
        BASE + 40_000,
        "the first recorded 10s bucket"
    );
    let screen = draw(&app);
    assert!(
        screen.contains("(30s recorded of 49m30s)") && !screen.contains("50m10s"),
        "40s..50m10s spans 49m30s, not the aligned 50m10s — and its three frames fill \
         three 10s buckets:\n{screen}"
    );
    cleanup(&path);
}

/// Cycle-3 regression: two short sessions 3 h apart read "(3h00m recorded)" — the
/// footer measured first-to-last and counted the hole between them as recorded. It
/// now sums the recorded buckets and states the span beside it.
#[test]
fn timeline_footer_never_counts_the_hole_between_sessions() {
    let path = scratch_path();
    let dev = DeviceId("0000:09:00.0".into());
    const H: u64 = 3_600_000;
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        // Session 1: 30 s (three 10s buckets). Session 2, three hours later: 20 s.
        for t in [0, 10_000, 20_000, 3 * H, 3 * H + 10_000] {
            rec.observe(&dev, &full_sample(BASE + t + 1_000, 50.0), &[]);
        }
        rec.flush();
    }
    let mut app = viewer_over(&path, &dev);
    app.handle_key(KeyCode::Char('t'));
    let w = app.timeline_window().expect("viewer builds a window");
    assert!(w.clamped, "3h of history inside the 6h rung");
    assert_eq!(w.recorded_ms, (50_000, false));
    let screen = draw(&app);
    assert!(
        screen.contains("(50s recorded of 3h)"),
        "the recorded buckets, then the span:\n{screen}"
    );
    assert!(!screen.contains("(3h00m recorded)"), "{screen}");
    cleanup(&path);
}

/// Events land in the store the moment they happen, while their bucket may never be
/// flushed (the recording can end first) — an event past the last flushed bucket
/// must stretch the viewer's window so it still appears in the event lane.
#[test]
fn viewer_timeline_stretches_to_an_event_past_the_last_bucket() {
    let (mut app, path, dev) = seeded_viewer();
    {
        let (mut store, _) = SqliteStore::open(&path).unwrap();
        store
            .insert_events(&[throttle_event(BASE + 45_000, &dev)])
            .unwrap();
    }

    app.handle_key(KeyCode::Char('t'));
    let w = app.timeline_window().expect("viewer builds a window");
    assert_eq!(
        w.to_ms,
        BASE + 45_000,
        "the window end stretches to the newest event past the last bucket"
    );
    assert!(
        w.events.iter().any(|e| e.ts_ms == BASE + 45_000),
        "the late event must be inside the window, not silently dropped"
    );
    cleanup(&path);
}

/// Tick-invalidation defect guard: a live overview must not freeze at the instant
/// 't' was pressed. Between ticks the cache holds (no SQLite on the render path);
/// once the collector folds a new frame the window is re-queried with its right
/// edge back at "now" — an edge-pinned cursor rides the edge, a scrolled-back
/// cursor keeps its wall-clock position.
#[test]
fn timeline_refreshes_on_collector_tick() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Char('t'));
    assert_eq!(app.mode, Mode::Timeline);

    // No tick since the window was built: the cache holds (sentinel survives).
    app.timeline.as_mut().unwrap().to_ms = 12_345;
    app.timeline_tick();
    assert_eq!(
        app.timeline.as_ref().unwrap().to_ms,
        12_345,
        "no tick → no re-query"
    );

    // A tick landed: the window is rebuilt ending at "now", and the cursor —
    // sitting on the newest edge — rides it.
    let before = gpuviewer_core::now_ms();
    app.collector.shared.lock().unwrap().tick_seq += 1;
    app.timeline_tick();
    let to_ms = app.timeline.as_ref().unwrap().to_ms;
    assert!(
        to_ms >= before,
        "a tick must pull the stale right edge back to now"
    );
    assert_eq!(
        app.timeline_cursor_ms, to_ms,
        "a cursor pinned to the newest edge rides the refreshed edge"
    );

    // A scrolled-back cursor stays put across a refresh.
    app.timeline_cols = 100;
    app.handle_key(KeyCode::Home);
    app.handle_key(KeyCode::Right);
    app.handle_key(KeyCode::Right);
    let scrolled = app.timeline_cursor_ms;
    app.collector.shared.lock().unwrap().tick_seq += 1;
    app.timeline_tick();
    assert_eq!(
        app.timeline_cursor_ms, scrolled,
        "a scrolled-back cursor must keep its wall-clock position on refresh"
    );
    cleanup(&path);
}

/// The file viewer's overview never tick-refreshes — a recording does not grow (and
/// its stationary collector never ticks; the guard holds even if the seq moved).
#[test]
fn viewer_timeline_never_tick_refreshes() {
    let (mut app, path, _dev) = seeded_viewer();
    app.handle_key(KeyCode::Char('t'));
    app.timeline.as_mut().unwrap().to_ms = 12_345;
    app.collector.shared.lock().unwrap().tick_seq += 1;
    app.timeline_tick();
    assert_eq!(
        app.timeline.as_ref().unwrap().to_ms,
        12_345,
        "a pinned recording must never be re-queried on ticks"
    );
    cleanup(&path);
}

/// 'c' cycles braille↔solid in live and replay — same data, same gaps, different
/// paint — and the timeline ignores it (its strips are always solid). 's' must NOT
/// touch the style: it is wasd-down (story selection) since the Mac-alias change.
#[test]
fn chart_style_toggles_in_live_and_replay_but_not_timeline() {
    let (mut app, path) = seeded_app();
    assert_eq!(
        app.chart_style,
        ChartStyle::Braille,
        "braille is the default"
    );

    fn has_braille(s: &str) -> bool {
        s.chars().any(|c| ('\u{2800}'..='\u{28FF}').contains(&c))
    }

    app.handle_key(KeyCode::Char('s'));
    assert_eq!(
        app.chart_style,
        ChartStyle::Braille,
        "'s' is story-down now, never the style toggle"
    );
    app.handle_key(KeyCode::Char('c'));
    assert_eq!(app.chart_style, ChartStyle::Solid, "'c' toggles in live");
    app.handle_key(KeyCode::Char('r'));
    let screen = draw(&app);
    assert!(
        screen.contains("util 80% REPLAY"),
        "solid replay shows the same cursor value:\n{screen}"
    );
    assert!(
        !has_braille(&screen),
        "solid mode must not draw braille outlines:\n{screen}"
    );

    app.handle_key(KeyCode::Char('c'));
    assert_eq!(
        app.chart_style,
        ChartStyle::Braille,
        "'c' toggles in replay"
    );
    let screen = draw(&app);
    assert!(
        has_braille(&screen),
        "braille mode draws the step outline:\n{screen}"
    );
    // The footer keeps only the essentials now; the help overlay advertises 'c'.
    app.handle_key(KeyCode::Char('?'));
    let screen = draw(&app);
    assert!(
        screen.contains("chart style (braille / solid)"),
        "the help overlay advertises the toggle:\n{screen}"
    );
    app.handle_key(KeyCode::Esc);

    app.handle_key(KeyCode::Char('t'));
    app.handle_key(KeyCode::Char('c'));
    assert_eq!(
        app.chart_style,
        ChartStyle::Braille,
        "the timeline ignores 'c' — its strips are always solid"
    );
    cleanup(&path);
}

/// Mac laptops have no PgUp/PgDn/Home/End and terminals eat Fn+arrows, so every
/// navigation key has a letter alias: wasd = arrows, A/D = PgUp/PgDn, g/G =
/// Home/End. The aliases must land in the SAME match arms as the keys they mirror —
/// this walks each mode through the letters and asserts identical movement.
#[test]
fn mac_letter_aliases_mirror_navigation_keys() {
    let (mut app, path) = seeded_app();

    // Live: a/d switch device exactly like ←/→. (The live story ring is empty in
    // this harness — w/s are exercised against the replay window below.)
    app.handle_key(KeyCode::Char('d'));
    assert_eq!(app.selected, 1, "'d' switches device forward in live");
    app.handle_key(KeyCode::Char('a'));
    assert_eq!(app.selected, 0, "'a' switches device back in live");

    // Replay: a/d scrub 10s, A/D scrub a 5m page, g/G jump to the recorded ends —
    // all clamped to the recorded range exactly like the keys they alias — and
    // w/s walk the story feed like ↑/↓.
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.cursor_ms, BASE + 20_000);
    app.handle_key(KeyCode::Char('s'));
    assert_eq!(
        app.story_selected,
        Some(0),
        "'s' selects down the story feed"
    );
    app.handle_key(KeyCode::Char('s'));
    assert_eq!(app.story_selected, Some(1), "'s' again steps deeper");
    app.handle_key(KeyCode::Char('w'));
    assert_eq!(app.story_selected, Some(0), "'w' selects back up");
    app.handle_key(KeyCode::Char('a'));
    assert_eq!(app.cursor_ms, BASE + 10_000, "'a' scrubs back 10s");
    app.handle_key(KeyCode::Char('d'));
    assert_eq!(app.cursor_ms, BASE + 20_000, "'d' scrubs forward 10s");
    app.handle_key(KeyCode::Char('A'));
    assert_eq!(
        app.cursor_ms, BASE,
        "'A' pages back, clamped at the earliest"
    );
    app.handle_key(KeyCode::Char('D'));
    assert_eq!(app.cursor_ms, BASE + 20_000, "'D' pages forward, clamped");
    app.handle_key(KeyCode::Char('g'));
    assert_eq!(app.cursor_ms, BASE, "'g' jumps to the earliest bucket");
    app.handle_key(KeyCode::Char('G'));
    assert_eq!(
        app.cursor_ms,
        BASE + 20_000,
        "'G' jumps to the newest bucket"
    );
    app.handle_key(KeyCode::End);
    assert_eq!(
        app.cursor_ms,
        BASE + 20_000,
        "End matches 'G' (new alias pair)"
    );

    // Timeline: a/d move the cursor one column, A/D a page of columns, g/G the
    // window edges.
    app.handle_key(KeyCode::Char('t'));
    app.timeline_cols = 100;
    app.handle_key(KeyCode::Char('g'));
    let from = app.timeline_cursor_ms;
    app.handle_key(KeyCode::Char('d'));
    assert!(app.timeline_cursor_ms > from, "'d' steps the cursor right");
    app.handle_key(KeyCode::Char('a'));
    assert_eq!(app.timeline_cursor_ms, from, "'a' steps it back");
    app.handle_key(KeyCode::Char('D'));
    let paged = app.timeline_cursor_ms;
    assert!(paged > from, "'D' pages the cursor right");
    app.handle_key(KeyCode::Char('A'));
    assert_eq!(app.timeline_cursor_ms, from, "'A' pages it back");
    app.handle_key(KeyCode::Char('G'));
    let to = app.timeline_cursor_ms;
    assert!(to > from, "'G' jumps to the window's newest edge");
    app.handle_key(KeyCode::Char('g'));
    assert_eq!(
        app.timeline_cursor_ms, from,
        "'g' jumps back to the oldest edge"
    );
    cleanup(&path);
}

fn draw_at(app: &App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    {
        let sh = app.collector.shared.lock().unwrap();
        terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
    }
    terminal.backend().to_string()
}

/// '?' opens the help overlay from every mode; while open it swallows keys (Esc and
/// q close it instead of quitting or leaving the mode underneath), and the mode
/// beneath is untouched when it closes.
#[test]
fn help_overlay_has_top_precedence_and_esc_closes_it() {
    let (mut app, path) = seeded_app();

    assert_eq!(app.handle_key(KeyCode::Char('?')), KeyOutcome::Continue);
    assert!(app.help_open);
    let screen = draw(&app);
    for needle in [
        "gpuviewer help",
        "Live",
        "Replay",
        "Timeline",
        "Processes",
        "jump to GPU N",
    ] {
        assert!(
            screen.contains(needle),
            "help must list {needle:?}:\n{screen}"
        );
    }
    assert_eq!(
        app.handle_key(KeyCode::Esc),
        KeyOutcome::Continue,
        "Esc closes help, it must not quit live"
    );
    assert!(!app.help_open);

    // Keys are swallowed while open: 'r' must not enter replay, 'd' must not switch.
    app.handle_key(KeyCode::Char('?'));
    app.handle_key(KeyCode::Char('d'));
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.mode, Mode::Live);
    assert_eq!(app.selected, 0);
    assert_eq!(
        app.handle_key(KeyCode::Char('q')),
        KeyOutcome::Continue,
        "q closes the overlay like a pager's help"
    );
    assert!(!app.help_open);

    // In replay: Esc closes help and stays in replay; a second Esc goes live.
    app.handle_key(KeyCode::Char('r'));
    app.handle_key(KeyCode::Char('?'));
    app.handle_key(KeyCode::Esc);
    assert_eq!(app.mode, Mode::Replay, "Esc closed the overlay, not replay");
    app.handle_key(KeyCode::Esc);
    assert_eq!(app.mode, Mode::Live);
    cleanup(&path);
}

/// A help list taller than the terminal must say how much is hidden, and scrolling
/// reveals the rest.
#[test]
fn help_overlay_announces_hidden_lines_and_scrolls() {
    let mut app = App::new(test_collector(None));
    app.handle_key(KeyCode::Char('?'));
    let screen = draw_at(&app, 80, 24);
    assert!(
        screen.contains("more lines"),
        "truncation must be announced:\n{screen}"
    );
    assert!(
        !screen.contains("click strips"),
        "the last rows start hidden"
    );
    app.handle_key(KeyCode::Char('G'));
    let screen = draw_at(&app, 80, 24);
    assert!(
        screen.contains("click strips"),
        "End scrolls to the last rows:\n{screen}"
    );
    assert!(!screen.contains("more lines"));
}

fn mouse(kind: super::MouseEventKind, column: u16, row: u16) -> super::MouseEvent {
    super::MouseEvent {
        kind,
        column,
        row,
        modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
    }
}

/// Clicking a tab selects that GPU; the wheel over the story feed moves its
/// selection; the wheel over the process pane reaches the (no-op) hook harmlessly;
/// with help open, the wheel scrolls help and clicks do nothing underneath.
#[test]
fn mouse_clicks_tabs_and_scrolls_panes() {
    use super::{MouseButton, MouseEventKind};
    let (mut app, path) = seeded_app();
    app.last_area = ratatui::layout::Rect::new(0, 0, 200, 40);
    // The second tab starts after tab 0: pad + " 0 " + " name " + pad + divider.
    let name0 = app.collector.shared.lock().unwrap().infos[0].name.clone();
    let col = (1 + 3 + name0.chars().count() + 2 + 1 + 1) as u16 + 2;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, 0));
    assert_eq!(app.selected, 1, "click on the second tab selects GPU1");
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 0));
    assert_eq!(app.selected, 0, "click on the first tab selects GPU0");

    // Story pane: rows 30..39 at 200x40 (tabs 1 + main 29 + story 9 + footer 1).
    app.handle_key(KeyCode::Char('r'));
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 33));
    assert_eq!(
        app.story_selected,
        Some(0),
        "wheel down selects the first event"
    );
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 33));
    assert_eq!(app.story_selected, Some(1));
    app.handle_mouse(mouse(MouseEventKind::ScrollUp, 10, 33));
    assert_eq!(app.story_selected, Some(0));

    // Process pane (the right-hand column): the hook is a no-op today; it must not disturb state.
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, 190, 10));
    assert_eq!(app.story_selected, Some(0));
    assert_eq!(app.mode, Mode::Replay);

    // Help open: wheel scrolls help, a click on a tab does nothing underneath.
    app.handle_key(KeyCode::Char('?'));
    app.handle_mouse(mouse(MouseEventKind::ScrollDown, 100, 20));
    assert_eq!(app.help_scroll, 1);
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, 0));
    assert_eq!(app.selected, 0, "clicks never reach through the overlay");
    cleanup(&path);
}

/// A click on the timeline strips moves the cursor to the clicked column — exactly
/// the column the renderer maps that timestamp back to.
#[test]
fn mouse_click_moves_the_timeline_cursor() {
    use super::{MouseButton, MouseEventKind};
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Char('t'));
    app.last_area = ratatui::layout::Rect::new(0, 0, 102, 40);
    let (from, to) = {
        let w = app.timeline_window().unwrap();
        (w.from_ms, w.to_ms)
    };
    // 100 strip columns; column 25 is at x = 26 (left border at x = 0).
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 26, 5));
    let span = to - from;
    let ts = app.timeline_cursor_ms;
    assert_eq!(
        ((ts - from) * 100 / span) as usize,
        25,
        "cursor lands in column 25"
    );
    // The border and the footer rows are not strip columns.
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 5));
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 50, 39));
    assert_eq!(app.timeline_cursor_ms, ts);
    cleanup(&path);
}

/// README screenshot source (not a check): with `GPV_SHOTS_DIR` set, seeds the real
/// 8h demo recording, renders the replay view (at the last throttle onset) and the
/// timeline overview through the real `ui::render` into a 144×32 buffer, and writes
/// every cell (symbol, fg, bg, modifiers) as JSON. `tools/make-screenshots.py` turns
/// those into `docs/assets/{replay,timeline,process,overview}.svg`. Run:
/// `GPV_SHOTS_DIR=/tmp/shots cargo test -p gpuviewer-tui --bin gpuviewer -- --ignored screenshot_dump`
#[test]
#[ignore = "screenshot generator, run on demand"]
fn screenshot_dump() {
    let Ok(dir) = std::env::var("GPV_SHOTS_DIR") else {
        eprintln!("GPV_SHOTS_DIR not set — nothing to do");
        return;
    };
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = scratch_path();
    let now = gpuviewer_core::now_ms();
    crate::seed_demo(&path, now - 8 * 3_600_000, now).unwrap();
    let anchor = SqliteStore::open_readonly(&path)
        .unwrap()
        .latest_event_ms(Some(EventKind::ThrottleStart))
        .unwrap();
    let collector = test_collector(Some(path.clone()));
    let mut app = App::new(collector);

    let dump_sized = |app: &App, name: &str, h: u16| {
        let mut terminal = Terminal::new(TestBackend::new(144, h)).unwrap();
        {
            let sh = app.collector.shared.lock().unwrap();
            terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        let buf = terminal.backend().buffer().clone();
        let mut rows = Vec::new();
        for y in 0..buf.area.height {
            let mut row = Vec::new();
            for x in 0..buf.area.width {
                let c = &buf[(x, y)];
                row.push(serde_json::json!([
                    c.symbol(),
                    format!("{:?}", c.fg),
                    format!("{:?}", c.bg),
                    format!("{:?}", c.modifier),
                ]));
            }
            rows.push(row);
        }
        std::fs::write(
            dir.join(format!("{name}.json")),
            serde_json::to_string(&rows).unwrap(),
        )
        .unwrap();
    };
    let dump = |app: &App, name: &str| dump_sized(app, name, 32);

    app.enter_replay(anchor);
    // Select the onset row so the feed shows the selection highlight, as a user
    // pressing Enter on it would see.
    let sel = app
        .replay_window()
        .and_then(|w| w.events.iter().position(|e| Some(e.ts_ms) == anchor));
    app.story_selected = sel;
    dump(&app, "replay");

    app.enter_timeline();
    // 1h rung (10s tier): narrow enough that the stalls and throttle episodes show as
    // real dips, instead of every column's peak reading ~99%. Cursor on the onset.
    while app.timeline_zoom > 0 {
        app.handle_key(KeyCode::Char('+'));
    }
    if let Some(a) = anchor {
        app.timeline_cursor_ms = a;
    }
    dump(&app, "timeline");

    // The process detail popup over the same replay moment: the demo's top process at
    // the onset, with its recorded run, peaks, and device energy while it ran.
    app.enter_replay(anchor);
    app.story_selected = sel;
    app.handle_key(KeyCode::Char(' '));
    dump(&app, "process");
    app.handle_key(KeyCode::Esc);

    // The multi-GPU overview is live-only: a separate mock session (not recorded)
    // ticking fast enough to fill every card and the host line.
    let engine = crate::collector::Engine::new(crate::collector::EngineConfig {
        force_mock: true,
        persist: false,
        ..Default::default()
    });
    let live =
        crate::collector::Collector::start(engine, std::time::Duration::from_millis(250), false);
    std::thread::sleep(std::time::Duration::from_secs(3));
    let mut live_app = App::new(live);
    live_app.handle_key(KeyCode::Char('o'));
    // Three 2-row cards + host line + frame, at the minimum dashboard height: a short
    // image, not a mostly-blank one.
    dump_sized(&live_app, "overview", crate::ui::MIN_H);
    cleanup(&path);
}

// ---- the process pane: selection, sort, filter, exited section, popup ----

fn gpu_proc(pid: u32, name: &str, mem_gib: u64, util: f32) -> ProcessSample {
    ProcessSample {
        pid,
        name: name.into(),
        kind: ProcessKind::Compute,
        mem_bytes: Some(mem_gib << 30),
        util_pct: Some(util),
        ..Default::default()
    }
}

fn set_procs(app: &App, dev: usize, procs: Vec<ProcessSample>) {
    app.collector.shared.lock().unwrap().processes[dev] = procs;
}

fn selected_pid(app: &App) -> Option<u32> {
    app.procs.selected.map(|k| k.pid)
}

fn draw_sized(app: &App, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    {
        let sh = app.collector.shared.lock().unwrap();
        terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
    }
    terminal.backend().to_string()
}

/// `e` opens the event popup on the newest event with its raw evidence and the
/// inference label spelled out; Enter jumps into replay at it; Esc closes.
#[test]
fn event_popup_shows_evidence_and_jumps_to_replay() {
    let (mut app, path) = seeded_app();
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let dev = sh.infos[0].id.clone();
        sh.history.push_events([
            throttle_event(BASE + 5_000, &dev),
            likely_event(BASE + 7_000, &dev),
        ]);
    }
    app.handle_key(KeyCode::Char('e'));
    assert_eq!(
        app.story_selected,
        Some(0),
        "e selects the newest row first"
    );
    let e = app.event_popup.clone().expect("popup opened");
    assert_eq!(e.ts_ms, BASE + 7_000);
    let screen = draw_sized(&app, 120, 40);
    assert!(screen.contains("util 92% -> mean 2% over 14s"), "{screen}");
    assert!(screen.contains("likely — an inference"), "{screen}");
    // Modal: a story key does not move the selection underneath.
    app.handle_key(KeyCode::Down);
    assert_eq!(app.story_selected, Some(0));
    app.handle_key(KeyCode::Esc);
    assert!(app.event_popup.is_none());
    assert_eq!(app.mode, Mode::Live, "Esc closes the popup, never quits");
    app.handle_key(KeyCode::Down);
    app.handle_key(KeyCode::Char('e'));
    assert_eq!(
        app.event_popup.as_ref().map(|e| e.ts_ms),
        Some(BASE + 5_000)
    );
    let screen = draw_sized(&app, 120, 40);
    assert!(screen.contains("fact — observed directly"), "{screen}");
    app.handle_key(KeyCode::Enter);
    assert!(app.event_popup.is_none());
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(app.cursor_ms, BASE + 5_000);
    cleanup(&path);
}

/// Make device 0 of a test collector a REAL-looking device (the test collector's are
/// mock devices, whose processes `K` refuses outright).
#[cfg(target_os = "linux")]
fn make_device_real(app: &App) {
    let mut sh = app.collector.shared.lock().unwrap();
    sh.infos[0].id = gpuviewer_core::DeviceId("0000:01:00.0".into());
    sh.infos[0].backend = "nvidia".into();
    sh.mock = false;
}

/// Cycle-1 grading: `K` on a simulated (--mock) process armed a REAL signal at the
/// invented pid. It is refused before any confirm, with the true reason.
#[test]
fn k_refuses_a_simulated_process() {
    let mut app = App::new(test_collector(None));
    set_procs(&app, 0, vec![gpu_proc(std::process::id(), "sim", 1, 5.0)]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    assert!(
        app.signal_confirm.is_none(),
        "no confirm armed for a mock row"
    );
    assert!(
        app.notice.as_deref().unwrap().contains("simulated process"),
        "{:?}",
        app.notice
    );
}

/// SIGINT is the confirm's `i` (unix): Python's KeyboardInterrupt / checkpoint path.
#[cfg(target_os = "linux")]
#[test]
fn k_then_i_sends_sigint() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = gpuviewer_core::proc_meta::ProcIdentity::new().lookup(pid).1;
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    let mut p = gpu_proc(pid, "sleep", 1, 5.0);
    p.start_ms = start;
    set_procs(&app, 0, vec![p]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    let screen = draw_sized(&app, 160, 40);
    assert!(screen.contains("i SIGINT"), "{screen}");
    app.handle_key(KeyCode::Char('i'));
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGINT));
    assert!(app.notice.as_deref().unwrap().contains("sent SIGINT"));
}

/// `K` arms a confirm in the footer; any key but `i`/`y`/`K` cancels with nothing sent;
/// `y` sends SIGTERM to exactly the selected (own, same-identity) process.
#[cfg(target_os = "linux")]
#[test]
fn k_confirms_before_ending_the_selected_process() {
    use std::os::unix::process::ExitStatusExt;
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = child.id();
    let start = gpuviewer_core::proc_meta::ProcIdentity::new().lookup(pid).1;
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    let mut p = gpu_proc(pid, "sleep", 1, 5.0);
    p.start_ms = start;
    set_procs(&app, 0, vec![p]);
    app.handle_key(KeyCode::Char('K'));
    assert!(app.signal_confirm.is_none(), "nothing selected yet");
    assert!(app.notice.is_some());
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    assert_eq!(
        app.signal_confirm.as_ref().map(|c| c.targets[0].key.pid),
        Some(pid)
    );
    let screen = draw_sized(&app, 140, 40);
    assert!(screen.contains("y SIGTERM"), "{screen}");
    app.handle_key(KeyCode::Char('n'));
    assert!(app.signal_confirm.is_none());
    assert!(child.try_wait().unwrap().is_none(), "cancel sends nothing");
    app.handle_key(KeyCode::Char('K'));
    assert_eq!(app.handle_key(KeyCode::Char('y')), KeyOutcome::Continue);
    assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
    assert!(app.notice.as_deref().unwrap().contains("sent SIGTERM"));
}

/// The 0.3 focus model: ↑↓ move the PROCESS selection by default (nvtop/htop and the
/// GUI agree); Tab hands the arrows to the story feed and back; `j`/`k` and `w`/`s`
/// keep their panes whatever has focus; Enter acts on the focused pane; devices move
/// on ←→ and `[`/`]`, the live chart zoom on `+`/`-`.
#[test]
fn arrows_follow_focus_and_brackets_switch_gpus() {
    let (mut app, path) = seeded_app();
    set_procs(
        &app,
        0,
        vec![
            gpu_proc(111, "alpha", 4, 10.0),
            gpu_proc(222, "bravo", 2, 20.0),
        ],
    );
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let dev = sh.infos[0].id.clone();
        sh.history.push_events([
            throttle_event(BASE + 5_000, &dev),
            throttle_event(BASE + 6_000, &dev),
        ]);
    }
    assert_eq!(
        app.focus,
        super::Focus::Procs,
        "processes have focus at start"
    );
    app.handle_key(KeyCode::Down);
    assert_eq!(selected_pid(&app), Some(111), "↓ selects the first process");
    assert_eq!(app.story_selected, None, "…and leaves the story alone");
    app.handle_key(KeyCode::Down);
    assert_eq!(selected_pid(&app), Some(222));
    app.handle_key(KeyCode::Up);
    assert_eq!(selected_pid(&app), Some(111));

    app.handle_key(KeyCode::Tab);
    assert_eq!(app.focus, super::Focus::Story);
    app.handle_key(KeyCode::Down);
    assert_eq!(app.story_selected, Some(0), "↓ now moves the story");
    assert_eq!(selected_pid(&app), Some(111), "…and not the processes");
    app.handle_key(KeyCode::Char('j'));
    assert_eq!(selected_pid(&app), Some(222), "j is always the processes");
    app.handle_key(KeyCode::Tab);
    assert_eq!(app.focus, super::Focus::Procs);
    app.handle_key(KeyCode::Char('s'));
    assert_eq!(app.story_selected, Some(1), "s is always the story");
    app.handle_key(KeyCode::BackTab);
    assert_eq!(app.focus, super::Focus::Story, "Shift-Tab cycles too");

    // Enter on the focused process opens its detail; on the story it replays.
    app.handle_key(KeyCode::Tab);
    app.handle_key(KeyCode::Enter);
    assert!(
        app.procs.popup.is_some(),
        "Enter on a process opens the detail"
    );
    app.handle_key(KeyCode::Esc);
    assert_eq!(app.mode, Mode::Live);

    // Devices: ']' / '[' and ←→; Tab never moves the device any more.
    assert_eq!(app.selected, 0);
    app.handle_key(KeyCode::Char(']'));
    assert_eq!(app.selected, 1);
    app.handle_key(KeyCode::Char('['));
    app.handle_key(KeyCode::Char('['));
    let n = app.collector.shared.lock().unwrap().infos.len();
    assert_eq!(app.selected, n - 1, "'[' wraps to the last device");
    app.handle_key(KeyCode::Right);
    assert_eq!(app.selected, 0, "→ wraps forward");

    // Live chart zoom moved to '+' / '-'.
    let z = app.chart_zoom;
    app.handle_key(KeyCode::Char('-'));
    assert_eq!(app.chart_zoom, (z + 1).min(super::CHART_ZOOMS.len() - 1));
    app.handle_key(KeyCode::Char('+'));
    assert_eq!(app.chart_zoom, z);
    cleanup(&path);
}

/// The setup screen (nvtop's F2): hide and reorder process columns, choose the chart
/// panels `v` cycles, and persist both into config.toml without touching its other
/// lines.
#[test]
fn setup_screen_hides_reorders_and_saves_columns_and_panels() {
    use crate::setup::ProcCol;
    let dir = std::env::temp_dir().join(format!("gpv-setup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("config.toml");
    std::fs::write(
        &cfg,
        "# mine\ncolor = \"never\"   # keep\ngui_theme = dark\n",
    )
    .unwrap();

    let mut app = App::new(test_collector(None));
    app.config_path = Some(cfg.clone());
    set_procs(&app, 0, vec![gpu_proc(111, "alpha", 4, 10.0)]);
    let header = |app: &App| -> String {
        draw_sized(app, 160, 40)
            .lines()
            .find(|l| l.contains("name") && l.contains("mem"))
            .unwrap_or_default()
            .to_string()
    };
    assert!(header(&app).contains("pid"), "{}", header(&app));

    app.handle_key(KeyCode::F(2));
    assert!(app.setup.is_some());
    let screen = draw_sized(&app, 160, 40);
    assert!(
        screen.contains("setup — columns & chart panels"),
        "{screen}"
    );
    assert!(screen.contains("[x] pid"), "{screen}");
    // Modal: q closes the screen, never quits underneath it.
    app.handle_key(KeyCode::Char(' ')); // hide pid (row 0)
    assert!(!app.layout.col_shown(ProcCol::Pid));
    // Name cannot be hidden.
    let name_row = app.layout.col_pos(ProcCol::Name);
    for _ in 0..name_row {
        app.handle_key(KeyCode::Down);
    }
    app.handle_key(KeyCode::Char(' '));
    assert!(app.layout.col_shown(ProcCol::Name));
    assert!(app.notice.as_deref().unwrap().contains("always shown"));
    // Move name to the end of the shown columns' order: after mem.
    for _ in 0..12 {
        app.handle_key(KeyCode::Char(']'));
    }
    assert_eq!(app.layout.cols.last().unwrap().0, ProcCol::Name);
    // Panels: turn off all but engines.
    let first_panel = app.layout.cols.len();
    app.setup.as_mut().unwrap().cursor = first_panel;
    for _ in 0..3 {
        app.handle_key(KeyCode::Char(' '));
        app.handle_key(KeyCode::Down);
    }
    assert_eq!(
        app.chart_panel,
        super::ChartPanel::Engines,
        "a hidden panel is left"
    );
    assert_eq!(app.handle_key(KeyCode::Char('q')), KeyOutcome::Continue);
    assert!(app.setup.is_none());
    assert!(
        app.notice.as_deref().unwrap().contains("layout saved"),
        "{:?}",
        app.notice
    );

    let h = header(&app);
    assert!(!h.contains("pid"), "pid hidden: {h}");
    assert!(
        h.find("mem").unwrap() < h.find("name").unwrap(),
        "name last: {h}"
    );
    app.handle_key(KeyCode::Char('v'));
    assert_eq!(
        app.chart_panel,
        super::ChartPanel::Engines,
        "v cycles only engines"
    );
    assert!(draw_sized(&app, 160, 40).contains("v:engines 1/1"));

    let text = std::fs::read_to_string(&cfg).unwrap();
    assert!(
        text.starts_with("# mine\ncolor = \"never\"   # keep\ngui_theme = dark\n"),
        "{text}"
    );
    assert!(text.contains("chart_panels = engines\n"), "{text}");
    let (parsed, warnings) = crate::config::parse(&text);
    assert!(warnings.is_empty(), "{warnings:?}");
    // What shows, and in what order, survives the round trip (hidden entries are not
    // listed in the file, so they come back at the end, still hidden).
    let back = crate::setup::ViewLayout {
        cols: parsed.process_columns.unwrap(),
        panels: parsed.chart_panels.unwrap(),
    };
    assert_eq!(back.columns_value(), app.layout.columns_value());
    assert_eq!(back.panels_value(), "engines");

    // Reopen with C and close without changes: nothing is rewritten.
    std::fs::write(&cfg, "# untouched\n").unwrap();
    app.handle_key(KeyCode::Char('C'));
    app.handle_key(KeyCode::Esc);
    assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "# untouched\n");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The focused pane is marked where the user looks: a "▸" in its title.
#[test]
fn the_focused_pane_is_marked() {
    let mut app = App::new(test_collector(None));
    let screen = draw_sized(&app, 140, 40);
    assert!(screen.contains("▸ processes"), "{screen}");
    assert!(!screen.contains("▸ story"), "{screen}");
    app.handle_key(KeyCode::Tab);
    let screen = draw_sized(&app, 140, 40);
    assert!(!screen.contains("▸ processes"), "{screen}");
    assert!(screen.contains("▸ story"), "{screen}");
}

/// An empty live feed explains itself instead of drawing a blank box.
#[test]
fn empty_story_feed_says_what_will_appear() {
    let app = App::new(test_collector(None));
    let screen = draw_sized(&app, 140, 40);
    assert!(screen.contains("no events yet"), "{screen}");
}

/// A click on a process row selects exactly the row drawn under the pointer, and a
/// click on a story row selects that event — through the renderer's own layout.
#[test]
fn clicking_a_row_selects_the_row_drawn_there() {
    use super::{MouseButton, MouseEventKind};
    let mut app = App::new(test_collector(None));
    set_procs(
        &app,
        0,
        vec![
            gpu_proc(111, "alpha", 4, 10.0),
            gpu_proc(222, "bravo", 2, 20.0),
            gpu_proc(333, "charlie", 1, 30.0),
        ],
    );
    let area = ratatui::layout::Rect::new(0, 0, 140, 40);
    app.last_area = area;
    let screen = draw_sized(&app, 140, 40);
    let lines: Vec<&str> = screen.lines().collect();
    let mut clicked = 0;
    for y in 0..area.height {
        let hit = {
            let sh = app.collector.shared.lock().unwrap();
            crate::ui::hit_test(&app, &sh, area, 120, y)
        };
        if let crate::ui::Hit::Procs(Some(i)) = hit {
            app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 120, y));
            let pid = selected_pid(&app).expect("a click selects");
            assert_eq!(app.proc_rows().position(app.procs.selected), Some(i));
            assert!(
                lines[y as usize].contains(&pid.to_string()),
                "row {y} drawn as {:?} but selected pid {pid}",
                lines[y as usize]
            );
            clicked += 1;
        }
    }
    assert_eq!(clicked, 3, "every drawn row is clickable, nothing else is");

    let dev = app.collector.shared.lock().unwrap().infos[0].id.clone();
    app.collector.shared.lock().unwrap().history.push_events([
        throttle_event(BASE + 1_000, &dev),
        throttle_event(BASE + 2_000, &dev),
    ]);
    let mut story_rows = Vec::new();
    for y in 0..area.height {
        for x in [2, 100] {
            let hit = {
                let sh = app.collector.shared.lock().unwrap();
                crate::ui::hit_test(&app, &sh, area, x, y)
            };
            if let crate::ui::Hit::Story(Some(i)) = hit {
                app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
                assert_eq!(app.story_selected, Some(i));
                story_rows.push(i);
                break;
            }
        }
    }
    assert_eq!(story_rows, vec![0, 1], "both event rows, newest first");
}

/// j/k select by IDENTITY: a re-sort (memory changed) keeps the same process
/// selected, and a process that exits is followed into the exited section.
#[test]
fn process_selection_is_stable_by_pid_across_ticks() {
    let app_collector = test_collector(None);
    let mut app = App::new(app_collector);
    let tick = |app: &App, ts: u64, procs: Vec<ProcessSample>| {
        let mut sh = app.collector.shared.lock().unwrap();
        let s = DynamicSample {
            ts_ms: ts,
            ..Default::default()
        };
        sh.ledger.observe(&0, &s, &procs);
        sh.processes[0] = procs;
    };
    tick(
        &app,
        1_000,
        vec![
            gpu_proc(1, "a", 1, 0.0),
            gpu_proc(2, "b", 2, 0.0),
            gpu_proc(3, "c", 3, 0.0),
        ],
    );
    app.handle_key(KeyCode::Char('j'));
    assert_eq!(
        selected_pid(&app),
        Some(3),
        "first press selects the top row"
    );
    app.handle_key(KeyCode::Char('j'));
    assert_eq!(selected_pid(&app), Some(2));
    // pid 2 becomes the biggest: it moves to the top and stays selected.
    tick(
        &app,
        2_000,
        vec![
            gpu_proc(1, "a", 1, 0.0),
            gpu_proc(2, "b", 9, 0.0),
            gpu_proc(3, "c", 3, 0.0),
        ],
    );
    assert_eq!(selected_pid(&app), Some(2));
    assert_eq!(app.proc_rows().position(app.procs.selected), Some(0));
    app.handle_key(KeyCode::Char('j'));
    assert_eq!(selected_pid(&app), Some(3), "moves from where pid 2 is now");
    app.handle_key(KeyCode::Char('k'));
    // pid 2 exits: the selection follows it into the exited section.
    tick(
        &app,
        3_000,
        vec![gpu_proc(1, "a", 1, 0.0), gpu_proc(3, "c", 3, 0.0)],
    );
    let rows = app.proc_rows();
    let pos = rows.position(app.procs.selected).unwrap();
    assert_eq!(pos, 2, "live rows first, then the exited one");
    assert!(rows.get(pos).unwrap().exit.is_some());
    let screen = draw(&app);
    assert!(screen.contains("left the GPU · this session"), "{screen}");
    assert!(screen.contains("seen for"), "{screen}");
    // x hides the section and says how many it hides.
    app.handle_key(KeyCode::Char('x'));
    let screen = draw(&app);
    assert!(!screen.contains("left the GPU · this session"), "{screen}");
    assert!(screen.contains("1 left the GPU (x shows)"), "{screen}");
}

/// S cycles the sort key, and the active key is in the pane title.
#[test]
fn sort_key_cycles_and_shows_in_the_title() {
    let mut app = App::new(test_collector(None));
    // `S` skips columns the pane does not show: size the app as the draw below.
    app.last_area = ratatui::layout::Rect::new(0, 0, 200, 40);
    set_procs(
        &app,
        0,
        vec![gpu_proc(10, "big", 8, 5.0), gpu_proc(20, "busy", 1, 95.0)],
    );
    let screen = draw(&app);
    assert!(screen.contains("processes · mem↓"), "{screen}");
    let order = |app: &App| {
        app.proc_rows()
            .live
            .iter()
            .map(|r| r.key.pid)
            .collect::<Vec<_>>()
    };
    assert_eq!(order(&app), vec![10, 20]);
    app.handle_key(KeyCode::Char('S'));
    assert_eq!(order(&app), vec![20, 10], "util↓");
    let screen = draw(&app);
    assert!(screen.contains("processes · util↓"), "{screen}");
    // 's' (lowercase) is still the story feed's down key, not the sort.
    app.handle_key(KeyCode::Char('s'));
    assert_eq!(app.procs.sort, crate::proc_view::ProcSort::Util);
}

/// '/' opens the filter input, which consumes every key (even 'q'); Enter keeps the
/// filter; Esc clears an active filter before it may quit.
#[test]
fn filter_input_consumes_keys_and_esc_clears_before_quitting() {
    let mut app = App::new(test_collector(None));
    set_procs(
        &app,
        0,
        vec![
            gpu_proc(1, "ollama", 4, 5.0),
            gpu_proc(2, "blender", 1, 9.0),
        ],
    );
    app.handle_key(KeyCode::Char('/'));
    for c in "olq".chars() {
        assert_eq!(app.handle_key(KeyCode::Char(c)), KeyOutcome::Continue);
    }
    app.handle_key(KeyCode::Backspace);
    assert_eq!(app.procs.filter, "ol");
    let screen = draw(&app);
    assert!(
        screen.contains("/ol▏"),
        "the input shows in the title:\n{screen}"
    );
    assert!(
        screen.contains("ollama") && !screen.contains("blender"),
        "{screen}"
    );
    app.handle_key(KeyCode::Enter);
    assert!(!app.procs.filter_editing);
    let screen = draw(&app);
    assert!(screen.contains("filter \"ol\""), "{screen}");
    // Esc clears the filter; it does not quit.
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert!(app.procs.filter.is_empty());
    assert!(draw(&app).contains("blender"));
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
    // Esc inside the input clears AND closes.
    app.handle_key(KeyCode::Char('/'));
    app.handle_key(KeyCode::Char('z'));
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert!(!app.procs.filter_editing && app.procs.filter.is_empty());
}

/// Cycle-3 grading: filtering down to one row selected nothing (`K` then answered
/// "select a process first"), and re-opening `/` APPENDED to the old needle ("glx" +
/// "Xorg" = "glxXorg"). Enter now selects the first match when the selection is not
/// among the matches, and a re-opened needle is selected: typing replaces it,
/// Backspace clears it, → keeps it.
#[test]
fn filter_selects_its_first_match_and_reopening_replaces_the_needle() {
    let mut app = App::new(test_collector(None));
    set_procs(
        &app,
        0,
        vec![
            gpu_proc(10, "Xorg", 4, 5.0),
            gpu_proc(20, "glxgears", 1, 9.0),
        ],
    );
    // Select Xorg, then filter it away: the selection moves to the only match.
    app.handle_key(KeyCode::Char('j'));
    assert_eq!(selected_pid(&app), Some(10));
    app.handle_key(KeyCode::Char('/'));
    for c in "glx".chars() {
        app.handle_key(KeyCode::Char(c));
    }
    app.handle_key(KeyCode::Enter);
    assert_eq!(selected_pid(&app), Some(20), "the one match is selected");
    // Re-open: the old needle shows as selected, and typing replaces it.
    app.handle_key(KeyCode::Char('/'));
    let screen = draw_sized(&app, 200, 40);
    assert!(screen.contains("/[glx]▏ typing replaces"), "{screen}");
    for c in "Xorg".chars() {
        app.handle_key(KeyCode::Char(c));
    }
    assert_eq!(app.procs.filter, "Xorg", "never \"glxXorg\"");
    app.handle_key(KeyCode::Enter);
    assert_eq!(selected_pid(&app), Some(10));
    // A selection already among the matches is kept.
    app.handle_key(KeyCode::Char('/'));
    app.handle_key(KeyCode::Backspace);
    assert_eq!(
        app.procs.filter, "",
        "Backspace on the selected needle clears it"
    );
    app.handle_key(KeyCode::Enter);
    assert_eq!(selected_pid(&app), Some(10));
    // → keeps the old needle and appends.
    app.handle_key(KeyCode::Char('/'));
    app.handle_key(KeyCode::Char('g'));
    app.handle_key(KeyCode::Enter);
    app.handle_key(KeyCode::Char('/'));
    app.handle_key(KeyCode::Right);
    app.handle_key(KeyCode::Char('l'));
    assert_eq!(app.procs.filter, "gl");
    app.handle_key(KeyCode::Enter);
    assert_eq!(selected_pid(&app), Some(20));
}

/// More processes than rows: the pane says "+N more", and scrolling with j keeps
/// the selection visible.
#[test]
fn truncated_process_list_says_plus_n_more() {
    let mut app = App::new(test_collector(None));
    set_procs(
        &app,
        0,
        (1..=40)
            .map(|i| gpu_proc(i, &format!("w{i:02}"), i as u64, 1.0))
            .collect(),
    );
    let screen = draw(&app);
    let more = screen
        .lines()
        .find(|l| l.contains("more ↓"))
        .unwrap_or_else(|| panic!("no +N more:\n{screen}"));
    assert!(more.contains("+14 more ↓"), "{more}");
    for _ in 0..30 {
        app.handle_key(KeyCode::Char('j'));
    }
    assert_eq!(selected_pid(&app), Some(11), "30th row by mem desc");
    let screen = draw(&app);
    assert!(
        screen.contains("w11"),
        "selection scrolled into view:\n{screen}"
    );
    assert!(screen.contains("more ↑↓"), "{screen}");
}

/// The exited section is capped; what fell off is counted, never silently lost.
#[test]
fn exited_section_is_capped_with_plus_n_older() {
    let app = App::new(test_collector(None));
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let n = gpuviewer_core::session::EXITED_CAP as u32 + 3;
        for pid in 0..n {
            let ts = 1_000 + pid as u64 * 2_000;
            let s = |ts_ms| DynamicSample {
                ts_ms,
                ..Default::default()
            };
            sh.ledger
                .observe(&0, &s(ts), &[gpu_proc(pid + 100, "short", 1, 1.0)]);
            sh.ledger.observe(&0, &s(ts + 1_000), &[]);
        }
    }
    let rows = app.proc_rows();
    assert_eq!(rows.exited.len(), gpuviewer_core::session::EXITED_CAP);
    assert_eq!(rows.exited_older, 3);
    let screen = draw(&app);
    assert!(screen.contains("+3 older"), "{screen}");
}

/// Narrow terminals drop the nice-to-have columns instead of wrapping garbage.
#[test]
fn narrow_pane_drops_columns() {
    let app = App::new(test_collector(None));
    set_procs(&app, 0, vec![gpu_proc(1, "trainer", 4, 50.0)]);
    let wide = draw(&app);
    assert!(wide.contains("runtime") && wide.contains("user"), "{wide}");
    let narrow = draw_sized(&app, 80, 30);
    assert!(narrow.contains("trainer"), "{narrow}");
    assert!(narrow.contains("4.0 GiB"), "{narrow}");
    assert!(
        !narrow.contains("runtime") && !narrow.contains("user"),
        "{narrow}"
    );
}

/// Cycle-3 grading (rows 1 and 7): the process pane was a fixed 38%, so at 200 columns
/// user, type and dec (all on by default) vanished — enc showed without dec — and at
/// 120 columns the table was pid/name/mem/util/cpu, with no word about the rest.
/// Now: 200 columns show every default column; a narrower pane counts what it dropped
/// in the title and names the key; `z` gives the table the charts' width too (also
/// where the compact layout would hide it), and clicks land on the rows drawn there.
#[test]
fn process_table_shows_or_counts_every_enabled_column_and_z_widens_it() {
    use super::{MouseButton, MouseEventKind};
    let mut app = App::new(test_collector(None));
    let mut p = gpu_proc(4242, "trainer", 4, 50.0);
    p.user = Some("papapratlinux".into());
    p.enc_pct = Some(3.0);
    p.dec_pct = Some(1.0);
    p.host_mem_bytes = Some(2 << 30);
    p.start_ms = Some(gpuviewer_core::now_ms() - 60_000);
    set_procs(&app, 0, vec![p]);
    let header = |screen: &str| -> String {
        screen
            .lines()
            .find(|l| l.contains("pid") && l.contains("name"))
            .unwrap_or_else(|| panic!("no header:\n{screen}"))
            .to_string()
    };
    let wide = draw_sized(&app, 200, 55);
    let h = header(&wide);
    for col in [
        "user", "type", "mem", "util", "cpu", "enc", "dec", "host mem", "runtime",
    ] {
        assert!(h.contains(col), "{col} missing at 200 cols: {h}");
    }
    assert!(
        wide.contains("papapratlinux"),
        "the user is not cut:\n{wide}"
    );
    assert!(!wide.contains("hidden (z"), "{wide}");

    let mid = draw_sized(&app, 120, 40);
    let h = header(&mid);
    assert_eq!(
        h.contains("enc"),
        h.contains("dec"),
        "enc and dec join together: {h}"
    );
    assert!(mid.contains("cols hidden (z widens)"), "{mid}");

    // z: the table takes the full width; every column shows and the title says so.
    app.handle_key(KeyCode::Char('z'));
    let full = draw_sized(&app, 120, 40);
    let h = header(&full);
    for col in ["user", "type", "enc", "dec", "host mem", "runtime"] {
        assert!(h.contains(col), "{col} missing after z: {h}");
    }
    assert!(full.contains("full width (z)"), "{full}");
    // The pointer agrees with the maximized layout: a click left of the old split
    // (where the charts were) lands on the row.
    let area = ratatui::layout::Rect::new(0, 0, 120, 40);
    app.last_area = area;
    let row_y = full
        .lines()
        .position(|l| l.contains("4242"))
        .expect("row drawn") as u16;
    app.procs.selected = None;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 10, row_y));
    assert_eq!(selected_pid(&app), Some(4242));

    // Where the compact layout hides the pane, z still shows it.
    let tiny = draw_sized(&app, 60, 16);
    assert!(
        tiny.contains("trainer") && !tiny.contains("processes hidden"),
        "{tiny}"
    );
    app.handle_key(KeyCode::Char('z'));
    let tiny = draw_sized(&app, 60, 16);
    assert!(tiny.contains("processes hidden at this size"), "{tiny}");
    assert!(tiny.contains("z shows them (or ≥80 cols)"), "{tiny}");
}

/// u lists every GPU's processes with a GPU column.
#[test]
fn all_gpus_list_tags_rows_with_the_device() {
    let mut app = App::new(test_collector(None));
    set_procs(&app, 0, vec![gpu_proc(1, "on-zero", 1, 1.0)]);
    set_procs(&app, 1, vec![gpu_proc(2, "on-one", 2, 1.0)]);
    assert!(!draw(&app).contains("on-one"));
    app.handle_key(KeyCode::Char('u'));
    let screen = draw(&app);
    assert!(screen.contains("all GPUs"), "{screen}");
    assert!(
        screen.contains("on-zero") && screen.contains("on-one"),
        "{screen}"
    );
    assert!(screen.contains("gpu"), "{screen}");
    let devs: Vec<usize> = app.proc_rows().live.iter().map(|r| r.key.dev).collect();
    assert_eq!(devs, vec![1, 0], "sorted across devices by mem");
}

/// Space opens the popup, which outranks everything: '/' and 'j' are swallowed and
/// Esc closes it instead of quitting. The popup states device energy while it ran
/// with the sharing qualifier.
#[test]
fn popup_opens_consumes_keys_and_esc_closes_it() {
    let mut app = App::new(test_collector(None));
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let procs = vec![gpu_proc(7, "trainer", 4, 60.0), gpu_proc(8, "viz", 1, 5.0)];
        for i in 0..=10u64 {
            let s = DynamicSample {
                ts_ms: 1_000 + i * 1_000,
                power_mw: Some(360_000),
                ..Default::default()
            };
            sh.ledger.observe(&0, &s, &procs);
        }
        sh.processes[0] = procs;
    }
    app.handle_key(KeyCode::Char(' '));
    assert!(app.procs.popup.is_some());
    assert_eq!(
        selected_pid(&app),
        Some(7),
        "Space with no selection picks the top row"
    );
    let screen = draw(&app);
    assert!(screen.contains("trainer · pid 7"), "{screen}");
    assert!(
        screen.contains("device energy while it ran: 1.00 Wh (shared with 1 other process)"),
        "{screen}"
    );
    assert!(
        screen.contains("already running when gpuviewer started"),
        "{screen}"
    );
    app.handle_key(KeyCode::Char('/'));
    app.handle_key(KeyCode::Char('j'));
    assert!(
        !app.procs.filter_editing,
        "the popup outranks the filter input"
    );
    assert_eq!(selected_pid(&app), Some(7));
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert!(app.procs.popup.is_none(), "Esc closes the popup");
    assert!(!draw(&app).contains("device energy while it ran"));
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
}

/// Unobservable device power renders "—", never "0 Wh".
#[test]
fn popup_energy_is_a_dash_when_power_is_unobservable() {
    let mut app = App::new(test_collector(None));
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let procs = vec![gpu_proc(7, "trainer", 4, 60.0)];
        for i in 0..3u64 {
            let s = DynamicSample {
                ts_ms: 1_000 + i * 1_000,
                ..Default::default()
            };
            sh.ledger.observe(&0, &s, &procs);
        }
        sh.processes[0] = procs;
    }
    app.handle_key(KeyCode::Char(' '));
    let screen = draw(&app);
    assert!(
        screen.contains("device energy while it ran: — (device power not observable)"),
        "{screen}"
    );
    assert!(!screen.contains("0.000 Wh"), "{screen}");
}

/// Enter in a live popup jumps to replay at the process's first observation.
#[test]
fn popup_enter_jumps_to_replay_at_first_seen() {
    let (mut app, path) = seeded_app();
    {
        let mut sh = app.collector.shared.lock().unwrap();
        let procs = vec![ghost_proc()];
        for ts in [BASE + 10_000, BASE + 11_000] {
            let s = DynamicSample {
                ts_ms: ts,
                ..Default::default()
            };
            sh.ledger.observe(&0, &s, &procs);
        }
        sh.processes[0] = procs;
    }
    app.handle_key(KeyCode::Char(' '));
    app.handle_key(KeyCode::Enter);
    assert!(app.procs.popup.is_none());
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.cursor_ms,
        BASE + 10_000,
        "first seen, not the latest tick"
    );
    cleanup(&path);
}

/// In replay the popup reads the recorded run from the store: first recorded
/// bucket, energy from 10s power averages (labeled approximate), and Enter rewinds
/// to the run's first bucket.
#[test]
fn replay_popup_reads_the_recorded_run() {
    let (mut app, path) = seeded_app();
    app.handle_key(KeyCode::Char('r'));
    app.handle_key(KeyCode::Char('j'));
    assert_eq!(selected_pid(&app), Some(4242));
    app.handle_key(KeyCode::Char(' '));
    let d = app
        .procs
        .popup
        .as_ref()
        .and_then(|p| p.replay.clone())
        .expect("replay detail");
    assert_eq!(d.first_seen_ms, Some(BASE));
    assert_eq!(d.mem_series.len(), 3);
    // 150 W for three 10s buckets = 4500 J = 1.25 Wh, alone on the device.
    assert!((d.energy.wh().unwrap() - 1.25).abs() < 1e-9);
    let screen = draw(&app);
    assert!(
        screen.contains("ghost-train · pid 4242 · REPLAY"),
        "{screen}"
    );
    assert!(
        screen.contains("device energy while it ran: ~1.25 Wh (from 10s power averages)"),
        "{screen}"
    );
    assert!(screen.contains("first recorded"), "{screen}");
    app.handle_key(KeyCode::Enter);
    assert_eq!(app.cursor_ms, BASE, "rewinds to the first recorded bucket");
    cleanup(&path);
}

/// The real collector thread folds every collected process list into the ledger, so
/// each row on screen has a session record behind its popup.
#[test]
fn collector_thread_feeds_the_process_ledger() {
    use crate::collector::{Collector, Engine, EngineConfig};
    let engine = Engine::new(EngineConfig {
        force_mock: true,
        ..Default::default()
    });
    let mut collector = Collector::start(engine, std::time::Duration::from_millis(20), false);
    let mut fed = false;
    for _ in 0..500 {
        {
            let sh = collector.shared.lock().unwrap();
            if sh.tick_seq >= 2 && !sh.processes[0].is_empty() {
                for p in &sh.processes[0] {
                    let rec = sh.ledger.live(&0, p.pid).expect("ledger record");
                    assert!(rec.before_session || rec.first_seen_ms > 0);
                    assert!(!rec.series.is_empty());
                }
                fed = true;
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    collector.shutdown();
    assert!(fed, "the mock never produced a process list");
}

/// Cycle-2 grading: at 160 columns the pane showed pid/name/mem/util/cpu/runtime, yet
/// `S` moved the sort to `enc↓` — rows reordered by a value nobody could see. `S` now
/// only lands on columns the pane draws, and a sort whose column fell off (a resize, the
/// setup screen) is named as off-screen instead of silently ordering the rows.
#[test]
fn s_skips_sort_columns_the_pane_does_not_show() {
    use crate::proc_view::ProcSort;
    let mut app = App::new(test_collector(None));
    let (w, h) = (160, 50);
    app.last_area = ratatui::layout::Rect::new(0, 0, w, h);
    let mut a = gpu_proc(10, "a", 8, 5.0);
    let mut b = gpu_proc(20, "b", 1, 95.0);
    for (p, v) in [(&mut a, 3.0), (&mut b, 9.0)] {
        p.enc_pct = Some(v);
        p.dec_pct = Some(v);
        p.host_mem_bytes = Some(1 << 30);
        p.user = Some("me".into());
        p.start_ms = Some(1);
    }
    set_procs(&app, 0, vec![a, b]);
    let screen = draw_sized(&app, w, h);
    let header = screen
        .lines()
        .find(|l| l.contains("pid") && l.contains("name"))
        .expect("the table header")
        .to_string();
    // The grading scenario: at this width the enc/dec columns are dropped.
    assert!(!header.contains(" enc"), "{header}");
    let mut seen = Vec::new();
    for _ in 0..ProcSort::ALL.len() {
        app.handle_key(KeyCode::Char('S'));
        seen.push(app.procs.sort);
        let screen = draw_sized(&app, w, h);
        assert!(
            !screen.contains("off-screen"),
            "{:?}:\n{screen}",
            app.procs.sort
        );
    }
    for (s, col) in [
        (ProcSort::Enc, " enc"),
        (ProcSort::Dec, " dec"),
        (ProcSort::User, " user"),
        (ProcSort::Gpu, " gpu"),
    ] {
        if !header.contains(col) {
            assert!(
                !seen.contains(&s),
                "S landed on hidden {s:?}; header {header:?}"
            );
        }
    }
    assert!(seen.contains(&ProcSort::Name) && seen.contains(&ProcSort::Mem));
    // A sort whose column is not drawn says so (the gpu column needs `u`).
    app.procs.sort = ProcSort::Gpu;
    let screen = draw_sized(&app, w, h);
    assert!(screen.contains("gpu↑ (column off-screen · S)"), "{screen}");
}

/// Cycle-3 grading (row 1): nvitop's %GMBW. The per-process memory-bandwidth share
/// shows as its own column (only when a source reports it) and in the detail popup,
/// worded as bandwidth — never as memory used.
#[test]
fn memory_bandwidth_share_is_a_column_and_a_popup_line() {
    let mut app = App::new(test_collector(None));
    let mut p = gpu_proc(77, "trainer", 4, 61.0);
    p.mem_bw_util_pct = Some(37.0);
    set_procs(&app, 0, vec![p]);
    app.handle_key(KeyCode::Char('z'));
    let screen = draw_sized(&app, 160, 40);
    let header = screen
        .lines()
        .find(|l| l.contains("pid") && l.contains("name"))
        .expect("the table header");
    assert!(header.contains("mem bw"), "{header}");
    let row = screen.lines().find(|l| l.contains("trainer")).unwrap();
    assert!(row.contains("37%"), "{row}");
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char(' '));
    let popup = draw_sized(&app, 160, 50);
    assert!(
        popup.contains("now 37% of the memory bandwidth (not memory used)"),
        "{popup}"
    );
    // A source that never reports it grows no column of dashes.
    app.handle_key(KeyCode::Esc);
    set_procs(&app, 0, vec![gpu_proc(78, "other", 1, 5.0)]);
    let screen = draw_sized(&app, 160, 40);
    assert!(!screen.contains("mem bw"), "{screen}");
}

/// Feed the ledger one frame of `procs` on device 0 (what the collector does).
#[cfg(target_os = "linux")]
fn ledger_frame(app: &App, procs: Vec<ProcessSample>) {
    let mut sh = app.collector.shared.lock().unwrap();
    let s = DynamicSample {
        ts_ms: gpuviewer_core::now_ms(),
        ..Default::default()
    };
    sh.ledger.observe(&0, &s, &procs);
    sh.processes[0] = procs;
}

#[cfg(target_os = "linux")]
fn own_sleeper(name: &str) -> (std::process::Child, ProcessSample) {
    let child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let mut p = gpu_proc(child.id(), name, 1, 5.0);
    p.start_ms = gpuviewer_core::proc_signal::start_ms(child.id());
    (child, p)
}

/// Cycle-2 grading (nvitop's tagging): `m` marks processes, the gutter and the title
/// show it, and one `K` + confirm signals every marked process through the per-row
/// guards. Esc clears the marks before it may quit.
#[cfg(target_os = "linux")]
#[test]
fn m_marks_processes_and_one_k_signals_them_all() {
    use std::os::unix::process::ExitStatusExt;
    let (c1, p1) = own_sleeper("one");
    let (c2, p2) = own_sleeper("two");
    let (c3, p3) = own_sleeper("three");
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    ledger_frame(&app, vec![p1, p2, p3]);
    app.handle_key(KeyCode::Char('j'));
    let first = app.procs.selected.unwrap().pid;
    app.handle_key(KeyCode::Char('m'));
    let second = app.procs.selected.unwrap().pid;
    assert_ne!(first, second, "m steps down to the next row");
    app.handle_key(KeyCode::Char('m'));
    assert_eq!(app.procs.marks.len(), 2);
    let screen = draw_sized(&app, 200, 40);
    assert!(screen.contains("2 marked"), "{screen}");
    assert_eq!(screen.matches('●').count(), 2, "{screen}");
    // m on a marked row unmarks it; marking it again restores the pair.
    let select = |app: &mut App, pid: u32| {
        app.procs.selected = app
            .proc_rows()
            .live
            .iter()
            .find(|r| r.key.pid == pid)
            .map(|r| r.key);
    };
    select(&mut app, second);
    app.handle_key(KeyCode::Char('m'));
    assert_eq!(app.procs.marks.len(), 1);
    select(&mut app, second);
    app.handle_key(KeyCode::Char('m'));
    app.handle_key(KeyCode::Char('K'));
    let screen = draw_sized(&app, 200, 40);
    assert!(screen.contains("signal 2 marked processes"), "{screen}");
    app.handle_key(KeyCode::Char('y'));
    let notice = app.notice.clone().unwrap();
    assert!(
        notice.contains("SIGTERM sent to 2 of 2 marked processes"),
        "{notice}"
    );
    for mut c in [c1, c2, c3] {
        if c.id() == first || c.id() == second {
            assert_eq!(c.wait().unwrap().signal(), Some(libc::SIGTERM));
        } else {
            assert!(c.try_wait().unwrap().is_none(), "the unmarked one lives");
            let _ = c.kill();
            let _ = c.wait();
        }
    }
    // Esc clears the marks first, then quits.
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
    assert!(app.procs.marks.is_empty());
    assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
}

/// Cycle-2 grading (nvtop's F9 list): `m` in the confirm opens more signals. Their keys
/// act ONLY once it is open — a stray `s` meant as cancel never pauses a job. SIGSTOP
/// and SIGCONT go through the same guards, are narrated on the process in the session
/// ledger (the popup lists them), and never become an exit's recorded cause.
#[cfg(target_os = "linux")]
#[test]
fn more_signals_pause_and_resume_and_are_narrated() {
    let state = |pid: u32| -> char {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        stat[stat.rfind(')').unwrap() + 2..].chars().next().unwrap()
    };
    let wait_state = |pid: u32, want: char| {
        for _ in 0..200 {
            if state(pid) == want {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("pid {pid} is {} not {want}", state(pid));
    };
    let (mut child, p) = own_sleeper("trainer");
    let pid = child.id();
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    ledger_frame(&app, vec![p]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char('K'));
    let screen = draw_sized(&app, 200, 40);
    assert!(screen.contains("m more signals"), "{screen}");
    // Without `m`, `s` cancels.
    app.handle_key(KeyCode::Char('s'));
    assert!(app.notice.as_deref().unwrap().contains("cancelled"));
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_ne!(state(pid), 'T', "a stray s paused nothing");
    app.handle_key(KeyCode::Char('K'));
    app.handle_key(KeyCode::Char('m'));
    let screen = draw_sized(&app, 220, 40);
    assert!(screen.contains("s SIGSTOP"), "{screen}");
    assert!(screen.contains("c SIGCONT"), "{screen}");
    app.handle_key(KeyCode::Char('s'));
    assert!(app.notice.as_deref().unwrap().contains("sent SIGSTOP"));
    wait_state(pid, 'T');
    app.handle_key(KeyCode::Char('K'));
    app.handle_key(KeyCode::Char('m'));
    app.handle_key(KeyCode::Char('c'));
    wait_state(pid, 'S');
    {
        let sh = app.collector.shared.lock().unwrap();
        let names: Vec<&str> = sh
            .ledger
            .live(&0, pid)
            .unwrap()
            .signals
            .iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["SIGSTOP", "SIGCONT"]);
    }
    app.handle_key(KeyCode::Char(' '));
    let screen = draw_sized(&app, 200, 50);
    assert!(screen.contains("SIGSTOP"), "{screen}");
    assert!(screen.contains("(sent from here)"), "{screen}");
    // Never a recorded exit cause.
    let notes = gpuviewer_ipc::signals::read(&gpuviewer_ipc::state_dir(), gpuviewer_core::now_ms());
    assert!(
        !notes.iter().any(|n| n.pid == pid),
        "STOP/CONT left an exit note: {notes:?}"
    );
    let _ = child.kill();
    let _ = child.wait();
}

/// Cycle-2 grading (usability): a new user met an empty replay and timeline with no word
/// on why. While the recording is young (or empty) both say when history starts and
/// point at `gpuviewer demo`; an established recording and the file viewer never do.
#[test]
fn a_young_recording_says_so_and_points_at_the_demo() {
    let path = scratch_path();
    let collector = test_collector(Some(path.clone()));
    let dev = collector.shared.lock().unwrap().infos[0].id.clone();
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        drop(store);
    }
    let mut app = App::new(collector);
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.mode, Mode::Replay);
    let screen = draw(&app);
    assert!(screen.contains("Nothing recorded yet"), "{screen}");
    assert!(screen.contains("gpuviewer demo"), "{screen}");
    app.handle_key(KeyCode::Esc);

    // One minute of history: the note names when it starts.
    let now = gpuviewer_core::now_ms();
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        rec.observe(&dev, &full_sample(now - 60_000, 40.0), &[]);
        rec.observe(&dev, &full_sample(now - 30_000, 60.0), &[]);
        rec.flush();
    }
    app.handle_key(KeyCode::Char('r'));
    let screen = draw(&app);
    assert!(screen.contains("Recorded since"), "{screen}");
    assert!(screen.contains("8 h of example history"), "{screen}");
    app.handle_key(KeyCode::Char('t'));
    assert_eq!(app.mode, Mode::Timeline);
    let screen = draw(&app);
    assert!(screen.contains("Recorded since"), "timeline too:\n{screen}");
    cleanup(&path);

    // An established recording (hours old) and the file viewer: no note.
    let (mut old, old_path) = seeded_app();
    old.handle_key(KeyCode::Char('r'));
    assert!(!draw(&old).contains("gpuviewer demo"));
    cleanup(&old_path);
    let (viewer, vpath, _) = seeded_viewer();
    assert!(viewer.young_history_note(None).is_none());
    cleanup(&vpath);
}

/// Cycle-2 grading (nvitop's environment screen): `e` in the process detail shows the
/// process's environment — your own process only, secrets redacted, read on demand —
/// and goes back to the detail on `e`/Esc. A simulated row has none to show.
#[cfg(target_os = "linux")]
#[test]
fn e_in_the_detail_shows_the_redacted_environment() {
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .env("GPV_ENV_SHOWN", "visible-value")
        .env("GPV_ENV_TOKEN", "do-not-show")
        .spawn()
        .unwrap();
    // `spawn` can return before the new image's environ is readable (it reads empty).
    for _ in 0..200 {
        if std::fs::read(format!("/proc/{}/environ", child.id())).is_ok_and(|b| !b.is_empty()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let mut p = gpu_proc(child.id(), "trainer", 1, 5.0);
    p.start_ms = gpuviewer_core::proc_signal::start_ms(child.id());
    let mut app = App::new(test_collector(None));
    make_device_real(&app);
    ledger_frame(&app, vec![p]);
    app.handle_key(KeyCode::Char('j'));
    app.handle_key(KeyCode::Char(' '));
    assert!(draw_sized(&app, 160, 50).contains("e environment"));
    app.handle_key(KeyCode::Char('e'));
    let screen = draw_sized(&app, 160, 60);
    assert!(screen.contains("environment"), "{screen}");
    assert!(screen.contains("never recorded"), "{screen}");
    let env = app.procs.popup.as_ref().unwrap().env.clone().unwrap();
    let lines = env.lines.expect("own process");
    assert!(lines.iter().any(|l| l == "GPV_ENV_SHOWN=visible-value"));
    assert!(lines.iter().any(|l| l == "GPV_ENV_TOKEN=***"));
    assert!(!screen.contains("do-not-show"), "{screen}");
    // Esc goes back to the detail; a second Esc closes the popup.
    app.handle_key(KeyCode::Esc);
    assert!(app.procs.popup.as_ref().is_some_and(|p| p.env.is_none()));
    app.handle_key(KeyCode::Esc);
    assert!(app.procs.popup.is_none());
    let _ = child.kill();
    let _ = child.wait();

    // A simulated row: refused with the reason, nothing read.
    let mut sim = App::new(test_collector(None));
    set_procs(&sim, 0, vec![gpu_proc(std::process::id(), "sim", 1, 5.0)]);
    sim.handle_key(KeyCode::Char('j'));
    sim.handle_key(KeyCode::Char(' '));
    sim.handle_key(KeyCode::Char('e'));
    let env = sim.procs.popup.as_ref().unwrap().env.clone().unwrap();
    assert!(env.lines.unwrap_err().contains("simulated"));
}

/// Cycle-3 regression: under `--no-persist` the empty story promised "(r replays the
/// recording)" while `r` only printed "replay needs persistence" in the footer. The hint
/// now follows the session: no db path, no replay promise.
#[test]
fn empty_story_never_promises_a_replay_without_a_recording() {
    use crate::ui::story::empty_story_text;
    let app = App::new(test_collector(None));
    {
        let sh = app.collector.shared.lock().unwrap();
        let text = empty_story_text(&app, &sh);
        assert!(!text.contains("r replays"), "{text}");
        assert!(text.contains("records nothing to replay"), "{text}");
    }
    let (app, path) = seeded_app();
    {
        let sh = app.collector.shared.lock().unwrap();
        assert!(empty_story_text(&app, &sh).contains("r replays the recording"));
    }
    cleanup(&path);
}
