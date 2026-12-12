use super::*;
use crate::live::tests::{frame, sample};

#[test]
fn interval_and_recording_owner_drive_the_child_spec() {
    let mut app = App::with(Options::default(), Settings::default());
    app.gpuviewer_bin = Some(PathBuf::from("/x/gpuviewer"));
    assert!(app.child_spec().args.contains(&"--no-persist".to_string()));
    app.settings.keep_tray = false;
    assert!(!app.child_spec().args.contains(&"--no-persist".to_string()));
    app.settings.interval_ms = 2000;
    assert!(app
        .child_spec()
        .args
        .windows(2)
        .any(|w| w == ["--interval", "2000"]));
    let o = Options {
        interval_ms: Some(500),
        no_tray: true,
        ..Default::default()
    };
    let app = App::with(o, Settings::default());
    assert!(!app.tray_owns_recording());
    assert_eq!(app.interval_ms(), 500);
}

#[test]
fn keys_and_sorting() {
    let mut app = App::with(Options::default(), Settings::default());
    app.fixed_now = Some(10_000);
    let _ = app.update(Message::Sort(Col::Vram));
    assert_eq!(app.sort, (Col::Vram, false), "same column flips");
    let _ = app.update(Message::Sort(Col::Process));
    assert_eq!(
        app.sort,
        (Col::Process, false),
        "text columns start ascending"
    );
    let _ = app.update(Message::Nav(Screen::Settings));
    let _ = app.update(Message::Key(Key::Named(Named::Escape)));
    assert_eq!(app.screen, Screen::Live);
    app.filter = "py".into();
    let _ = app.update(Message::Key(Key::Named(Named::Escape)));
    assert!(app.filter.is_empty(), "Esc clears the filter first");
}

#[test]
fn feed_folds_and_reports_child_state() {
    let mut app = App::with(Options::default(), Settings::default());
    app.fixed_now = Some(1000);
    let _ = app.update(Message::Feed(Feed::Started { pid: 42 }));
    assert_eq!(app.child, ChildState::Running(42));
    let _ = app.update(Message::Feed(Feed::Line(Line::Frame(Box::new(frame(
        1000,
        Some(sample(1000, 50.0, Some(false), 2000)),
        Some(vec![]),
    ))))));
    assert_eq!(app.model.frames, 1);
    let _ = app.update(Message::Feed(Feed::Exited("gone".into())));
    assert_eq!(app.child, ChildState::Exited("gone".into()));
}

/// Break-it regression: a live child that died (crash, killed, junk) was never
/// restarted — the dashboard froze behind a STALE pill until the window was reopened.
/// It is restarted on a doubling backoff (the tray's policy), a stale restart timer
/// is ignored, and a child that ran a healthy minute resets the backoff.
#[test]
fn a_dead_child_is_restarted_on_a_backoff() {
    let mut app = App::with(Options::default(), Settings::default());
    app.fixed_now = Some(1_000_000);
    app.child = ChildState::Starting;
    let g0 = app.child_spec().generation;
    let mut delays = Vec::new();
    for _ in 0..8 {
        let _ = app.update(Message::Feed(Feed::Started { pid: 7 }));
        let _ = app.update(Message::Feed(Feed::Exited("gpuviewer exited (1)".into())));
        let due = app.child_restart.due_ms.expect("a restart is armed");
        delays.push(due - app.now());
        let g = app.child_restart.generation;
        // A timer from an older generation must not restart anything.
        let _ = app.update(Message::RestartChild(g.wrapping_sub(1)));
        assert!(matches!(app.child, ChildState::Exited(_)));
        let _ = app.update(Message::RestartChild(g));
        assert_eq!(app.child, ChildState::Starting);
        assert_eq!(
            app.child_spec().generation,
            g + 1,
            "a new spec = a new child"
        );
    }
    assert_eq!(
        delays,
        [1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000]
    );
    assert_ne!(app.child_spec().generation, g0);
    // A child that ran a healthy minute before dying restarts quickly again.
    let _ = app.update(Message::Feed(Feed::Started { pid: 8 }));
    app.fixed_now = Some(1_000_000 + CHILD_HEALTHY_RUN_MS);
    let _ = app.update(Message::Feed(Feed::Failed("boom".into())));
    assert_eq!(app.child_restart.due_ms, Some(app.now() + 1_000));
}

#[test]
fn recording_status_comes_from_the_database() {
    let path = crate::history::tests::scratch("recstatus");
    let t0 = 1_780_000_000_000u64;
    crate::history::tests::seed(&path, t0, t0 + 120_000, None);
    let mut app = App::with(
        Options {
            db: Some(path.clone()),
            mock: true,
            ..Default::default()
        },
        Settings::default(),
    );
    app.fixed_now = Some(t0 + 150_000);
    app.refresh_rec_status();
    assert!(matches!(app.rec, RecStatus::Recording { kept_ms, .. } if kept_ms >= 140_000));
    app.fixed_now = Some(t0 + 3_600_000);
    app.refresh_rec_status();
    assert!(matches!(&app.rec, RecStatus::Off(m) if m.contains("last recorded")));
    // Rewind opens replay at the moment, with rows around it.
    let _ = app.update(Message::Rewind(None, t0 + 60_000));
    assert_eq!(app.screen, Screen::Replay);
    assert!(!app.replay.rows.is_empty());
    assert_eq!(app.replay.devices.len(), 3);
    let _ = app.update(Message::ReplayStep(-3_600_000));
    let (first, _) = app.replay.span.expect("span");
    assert!(
        first <= t0 && t0 - first < 60_000,
        "span starts at the first bucket"
    );
    assert_eq!(app.replay.at, first, "clamped to the recording");
    let _ = app.update(Message::Nav(Screen::Timeline));
    assert_eq!(app.timeline.strips.len(), 3);
}
