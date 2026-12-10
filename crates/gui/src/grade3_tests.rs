//! Cycle-3 grading regressions for the GUI (row 2): honest timeline/report empty states
//! on a GPU that was recorded but reports nothing, and the layout/interaction fixes that
//! came from real screenshots.

use gpuviewer_core::DeviceId;
use gpuviewer_history::SampleRollup;

use crate::app::{App, Message, Screen};
use crate::polish_tests::igpu_app;
use crate::snapshots::{has_text, simulator, SNAP_SIZE};
use crate::view;

/// A 10 s rollup in which the GPU reported nothing but its clock (the real i915 case:
/// 24 rows in an hour, util and VRAM all NULL).
pub(crate) fn null_row(dev: &DeviceId, bucket_ms: u64) -> SampleRollup {
    SampleRollup {
        device_id: dev.clone(),
        bucket_ms,
        n: 10,
        util_min: None,
        util_avg: None,
        util_max: None,
        mem_avg: None,
        mem_max: None,
        power_avg_mw: None,
        power_max_mw: None,
        temp_avg_c: None,
        temp_max_c: None,
        fan_max_pct: None,
        sm_clock_min: Some(350),
        sm_clock_avg: Some(350),
        sm_clock_max: Some(350),
        throttle_n: 0,
        throttle_thermal_n: 0,
        throttle_power_n: 0,
        throttle_hw_n: 0,
        throttle_observed_n: 0,
        extra: Default::default(),
    }
}

/// The timeline strip said "Nothing recorded for this GPU in this window" over 24 rows
/// of the real i915 iGPU (the strip unhatched = recorded). Rows without util/VRAM are
/// "recorded, but reported nothing", with the live backend's observed cause.
#[test]
fn a_recorded_strip_without_readings_is_not_called_unrecorded() {
    let app = igpu_app(30);
    let dev = app.model.devices[0].id.clone();
    assert_eq!(
        view::timeline::strip_note(&app, &dev, &[]),
        "Nothing recorded for this GPU in this window"
    );
    let rows: Vec<SampleRollup> = (0..24).map(|k| null_row(&dev, k * 10_000)).collect();
    let note = view::timeline::strip_note(&app, &dev, &rows);
    assert!(!note.contains("Nothing recorded"), "{note}");
    assert!(
        note.starts_with("Recorded, but this GPU reported no utilization or memory use"),
        "{note}"
    );
    assert!(note.contains("No utilization reading:"), "{note}");
    assert!(note.contains("fdinfo"), "the observed util cause: {note}");
    assert!(note.contains("No memory use reading:"), "{note}");
    // A GPU recorded earlier but not present now: no invented cause.
    let gone = DeviceId("0000:09:00.0".into());
    let note = view::timeline::strip_note(&app, &gone, &[null_row(&gone, 0)]);
    assert_eq!(
        note,
        "Recorded, but this GPU reported no utilization or memory use here"
    );
}

/// The report card of such a GPU says the same instead of a column of bare "—".
#[test]
fn a_report_card_without_readings_says_recorded_but_unreported() {
    let mut app = igpu_app(3);
    let r = r#"{"v":1,"type":"report","from_ms":1,"to_ms":2,"devices":[
        {"id":"0000:00:02.0","name":"Intel UHD Graphics 620","has_samples":true,
         "util_avg_pct":null,"util_max_pct":null,"temp_max_c":null,"mem_max_bytes":null,
         "throttle_buckets":null},
        {"id":"0000:01:00.0","name":"Busy GPU","has_samples":true,
         "util_avg_pct":50.0,"util_max_pct":90.0,"temp_max_c":60.0,"mem_max_bytes":1024,
         "throttle_buckets":0}],"events":[]}"#;
    let rep = crate::wire::parse_report(&r.replace('\n', "")).unwrap();
    app.report.result = Some(Ok(rep));
    app.report.loaded_ms = app.now();
    app.screen = Screen::Report;
    let mut sim = simulator(SNAP_SIZE, view::view(&app));
    let n = crate::polish_tests::texts(&mut sim)
        .iter()
        .filter(|(c, _)| c == view::report::REPORTED_NOTHING)
        .count();
    assert_eq!(n, 1, "only the GPU that reported nothing carries the note");
    assert!(!has_text(&mut sim, "Nothing recorded for this GPU"));
}

/// The hero chart's on-screen height, found by its widget id.
fn hero_h(sim: &mut iced_test::Simulator<'_, crate::app::Message>) -> f32 {
    use iced_test::selector::Candidate;
    let want = iced::widget::Id::from(crate::view::dashboard::HERO_CHART_ID);
    sim.find(move |c: Candidate<'_>| match c {
        Candidate::Container {
            id: Some(id),
            bounds,
            ..
        } if *id == want => Some(bounds.height),
        _ => None,
    })
    .expect("the hero chart is rendered")
}

/// Cycle-3 grading: with the drawer open the "big main chart" was ~139 px at 1280×800
/// and ~122 px on a real 1146×636 desktop, under a three-row wall of 15 static-fact
/// chips that is not in the approved layout. The chips are behind a "Details" toggle
/// that starts closed, and the chart keeps at least ~40% of the window's height.
#[test]
fn the_hero_chart_is_big_with_the_drawer_open() {
    use crate::app::Message;
    for (w, h) in [(1146.0, 636.0), (1280.0, 800.0), (1440.0, 940.0)] {
        let mut app = crate::snapshots::app_on(Screen::Live, false);
        app.win_w = w;
        assert!(app.settings.drawer_open, "the drawer is open by default");
        let n = crate::view::dashboard::live(&app).details.len();
        assert!(n >= 10, "the mock NVIDIA has a details wall: {n}");
        let mut sim = simulator((w, h), view::view(&app));
        let ch = hero_h(&mut sim);
        assert!(
            ch >= h * 0.40,
            "{w}x{h}: hero chart {ch} px < 40% of the window"
        );
        assert!(has_text(&mut sim, "What happened"), "{w}x{h}: drawer open");
        assert!(
            has_text(&mut sim, &format!("Details · {n} more readings")),
            "{w}x{h}: the toggle"
        );
        assert!(
            !has_text(&mut sim, "compute mode"),
            "{w}x{h}: details closed"
        );
        drop(sim);
        // Opening it shows every detail chip, and the chart keeps its floor.
        let _ = app.update(Message::ToggleDetails);
        let mut sim = simulator((w, h), view::view(&app));
        assert!(has_text(&mut sim, "compute mode"), "{w}x{h}: details open");
        assert!(hero_h(&mut sim) >= h * 0.40);
    }
}

/// Cycle-3 grading: the pill said "Not recording" for 7–12 s after launch while the
/// tray was recording (its `recording_started` already in the feed) — the database's
/// newest row was the previous session's until the first 10 s bucket closed. A recorder
/// that announced itself is "Recording · starting" for a bounded grace; then the
/// database decides again.
#[test]
fn a_just_started_tray_recorder_is_not_called_not_recording() {
    use crate::app::{RecStatus, REC_STARTING_GRACE_MS};
    use crate::procs::{Feed, TrayLaunch};
    use crate::wire::Line;
    use gpuviewer_core::{Confidence, Event, EventKind, Severity};
    let path = crate::history::tests::scratch("recstarting");
    let t0 = 1_780_000_000_000u64;
    crate::history::tests::seed(&path, t0, t0 + 120_000, None);
    let mk = |now: u64| {
        let mut app = App::with(
            crate::cli::Options {
                db: Some(path.clone()),
                mock: true,
                ..Default::default()
            },
            crate::settings::Settings::default(),
        );
        app.fixed_now = Some(now);
        app.child = crate::app::ChildState::Detached;
        app
    };
    // Hours after the last session: the old rows alone say "not recording".
    let now = t0 + 3_600_000;
    let mut app = mk(now);
    app.refresh_rec_status();
    assert!(matches!(&app.rec, RecStatus::Off(m) if m.contains("last recorded")));
    // The tray's stream says recording_started: credited at once.
    let _ = app.update(Message::Feed(Feed::Source(
        crate::livesource::LiveSource::Tray {
            pid: Some(7),
            interval_ms: None,
        },
    )));
    let _ = app.update(Message::Feed(Feed::Line(Line::Event(Box::new(Event {
        ts_ms: now - 2_000,
        device: DeviceId("host".into()),
        kind: EventKind::RecordingStarted,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: "recording started — gpuviewer 0.3.0".into(),
        evidence: "test".into(),
    })))));
    assert!(
        matches!(&app.rec, RecStatus::Starting(w) if w.contains("gpuviewer-tray")),
        "{:?}",
        app.rec
    );
    {
        let mut sim = simulator(SNAP_SIZE, view::view(&app));
        assert!(has_text(&mut sim, "Recording · starting"));
        assert!(!has_text(&mut sim, "Not recording"));
    }
    // Still no row after the grace: the database decides again (never stuck "starting").
    app.fixed_now = Some(now + REC_STARTING_GRACE_MS + 1_000);
    app.refresh_rec_status();
    assert!(matches!(&app.rec, RecStatus::Off(_)), "{:?}", app.rec);

    // No stream event (connected after it): a FRESH tray lock-holder note, while our tray
    // launch runs, says the same. An old note says nothing.
    let real_now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let note = format!("{}.lock.holder", path.display());
    std::fs::write(&note, "gpuviewer-tray\n").unwrap();
    let mut app = mk(real_now);
    app.refresh_rec_status();
    assert!(
        matches!(&app.rec, RecStatus::Off(_)),
        "a note alone, no tray known to run: {:?}",
        app.rec
    );
    app.tray = Some(TrayLaunch::Started);
    app.refresh_rec_status();
    assert!(
        matches!(&app.rec, RecStatus::Starting(w) if w.contains("lock")),
        "{:?}",
        app.rec
    );
    let f = std::fs::OpenOptions::new().write(true).open(&note).unwrap();
    f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3_600))
        .unwrap();
    app.refresh_rec_status();
    assert!(
        matches!(&app.rec, RecStatus::Off(_)),
        "stale note: {:?}",
        app.rec
    );
}

/// Cycle-3 grading: readings wrapped mid-value in narrow cards ("302 / ⏎450 W",
/// "2053 ⏎rpm · ⏎67%", "86 °C · jct ⏎100") and process names took up to four lines, so
/// rows and cards had uneven heights. Every sparkline reading and every command cell is
/// ONE line at any width: compact form first, then "…", the full text on hover.
#[test]
fn readings_and_process_names_never_wrap() {
    use crate::app::Metric;
    use crate::view::dashboard::{live, spark_value};
    assert_eq!(spark_value("302 / 450 W", 6), "302 W");
    assert_eq!(spark_value("2053 rpm · 67%", 9), "2053 rpm");
    assert_eq!(spark_value("86 °C · jct 100", 8), "86 °C");
    assert_eq!(spark_value("1794 MHz", 20), "1794 MHz");
    assert_eq!(spark_value("2053 rpm · 67%", 5).chars().count(), 5);
    for (w, h) in [
        (880.0f32, 700.0f32),
        (1000.0, 700.0),
        (1280.0, 800.0),
        (1440.0, 940.0),
        (3840.0, 2160.0),
    ] {
        let mut app = crate::snapshots::app_on(Screen::Live, false);
        app.win_w = w;
        // The rail open even where it would auto-collapse (the 1280×800 case).
        app.rail_narrow_open = true;
        let d = live(&app);
        let nows: Vec<String> = [Metric::Power, Metric::Temp, Metric::Clock, Metric::Fan]
            .into_iter()
            .filter_map(|m| d.track(m).map(|t| t.now.clone()))
            .collect();
        let cmds: Vec<String> = crate::view::procs::table(&app, None)
            .rows
            .iter()
            .map(|r| r.cmd.clone())
            .collect();
        assert!(!nows.is_empty() && !cmds.is_empty());
        let mut sim = simulator((w, h.max(1400.0)), view::view(&app));
        let all = crate::polish_tests::texts(&mut sim);
        let mut seen = (0, 0);
        for (c, b) in &all {
            let stem = c.trim_end_matches('…');
            if stem.is_empty() {
                continue;
            }
            let is_now = nows
                .iter()
                .any(|n| n == c || (n.starts_with(stem) && stem.len() >= 3));
            let is_cmd = cmds
                .iter()
                .any(|n| n == c || (c.ends_with('…') && n.starts_with(stem)));
            if is_now {
                seen.0 += 1;
            }
            if is_cmd {
                seen.1 += 1;
            }
            if is_now || is_cmd {
                assert!(b.height < 20.0, "{w}x{h}: {c:?} wraps: {b:?}");
            }
        }
        assert!(
            seen.0 >= nows.len() && seen.1 >= 1,
            "{w}x{h}: {seen:?} in {all:?}"
        );
    }
}
