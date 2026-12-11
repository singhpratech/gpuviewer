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
pub(crate) fn hero_h(sim: &mut iced_test::Simulator<'_, crate::app::Message>) -> f32 {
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

    // Cycle-1 grading (2.12): the Overview at 1000 px (three cards a row) broke readings
    // mid-value ("power 320 / W") and cut the name mid-glyph ("GeForce RTX 409(").
    // Every card reading is ONE line at 880–1000 px (the row reflows whole readings),
    // and the name is ellipsized to the room the badge leaves — never under it.
    for w in [880.0f32, 940.0, 1000.0, 1280.0] {
        let mut app = crate::snapshots::app_on(Screen::Overview, false);
        app.win_w = w;
        let d = live(&app);
        let units = app.settings.units;
        let mut sim = simulator((w, 1400.0), view::view(&app));
        let all = crate::polish_tests::texts(&mut sim);
        for c in &d.cards {
            let values = [
                crate::fmt::pct_opt(c.util),
                units.used_of(c.mem_used, c.mem_total),
                units.temp_opt(c.temp),
                crate::fmt::watts_opt(c.power),
            ];
            for v in values.iter().filter(|v| v.as_str() != crate::fmt::NA) {
                let (_, b) = all
                    .iter()
                    .find(|(t, _)| t == v)
                    .unwrap_or_else(|| panic!("{w}: reading {v:?} drawn whole in {all:?}"));
                assert!(b.height < 24.0, "{w}: {v:?} wraps: {b:?}");
            }
            let (name, nb) = all
                .iter()
                .find(|(t, _)| {
                    *t == c.name
                        || (t.ends_with('…') && c.name.starts_with(t.trim_end_matches('…')))
                })
                .unwrap_or_else(|| panic!("{w}: the name of {:?} in {all:?}", c.name));
            let badge = view::overview::badge_label(c);
            let (_, bb) = all
                .iter()
                .find(|(t, b)| *t == badge && (b.y - nb.y).abs() < 20.0 && b.x > nb.x)
                .unwrap_or_else(|| panic!("{w}: badge {badge:?} beside {name:?}"));
            assert!(nb.height < 24.0, "{w}: {name:?} wraps");
            assert!(
                nb.x + nb.width <= bb.x,
                "{w}: {name:?} ({nb:?}) runs under its badge ({bb:?})"
            );
        }
    }
}

/// Cycle-1 grading (2.4): the Overview card of a real i915 iGPU said a generic
/// "utilization not reported" and its "—" values had no tooltip. The card now names the
/// OBSERVED cause under its sparkline, and every "—" says why on hover — the same text
/// as the dashboard's legend chips.
#[test]
fn an_igpu_overview_card_says_why_each_reading_is_missing() {
    let mut app = igpu_app(30);
    app.screen = Screen::Overview;
    let mut sim = simulator((1440.0, 900.0), view::view(&app));
    assert!(
        has_text(&mut sim, "fdinfo"),
        "the observed util cause under the sparkline"
    );
    // The "—" under each reading's label (the header has "—"s of its own).
    let all = crate::polish_tests::texts(&mut sim);
    let dashes: Vec<iced::Rectangle> = ["util", "VRAM", "temp", "power"]
        .iter()
        .map(|label| {
            let (_, lb) = all.iter().find(|(t, _)| t == label).expect("the label");
            all.iter()
                .find(|(t, b)| {
                    t == crate::fmt::NA
                        && (b.x - lb.x).abs() < 1.0
                        && b.y > lb.y
                        && b.y < lb.y + 30.0
                })
                .map(|(_, b)| *b)
                .unwrap_or_else(|| panic!("{label} is \u{2014}: {all:?}"))
        })
        .collect();
    // The reason each "—" carries, from the observed causes.
    use view::overview::card_why;
    for (metric, key, needle) in [
        ("utilization", "util", "fdinfo"),
        ("memory use", "vram used", "no VRAM"),
        ("temperature", "temp", "No temperature reading:"),
        ("board power", "power", "No board power reading:"),
    ] {
        let w = card_why(&app, 0, metric, key);
        assert!(w.contains(needle), "{metric}: {w}");
    }
    assert!(card_why(&app, 0, "memory use", "vram used").contains("integrated"));
    // ...and hovering a "—" really opens a tooltip under it (iced_test's finder does not
    // walk overlays, so compare pixels: the hovered frame draws a box below the dash).
    let theme = crate::theme::Pal::DARK.iced_theme();
    let base = {
        let mut sim = simulator((1440.0, 900.0), view::view(&app));
        crate::snapshots::pixels(&sim.snapshot(&theme).unwrap())
    };
    for d in &dashes {
        let mut sim = simulator((1440.0, 900.0), view::view(&app));
        sim.point_at(d.center());
        let _ = sim.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved {
            position: d.center(),
        })]);
        let (w, _, px) = crate::snapshots::pixels(&sim.snapshot(&theme).unwrap());
        let scale = w as f32 / 1440.0;
        let changed = (((d.y + d.height + 6.0) * scale) as u32
            ..((d.y + d.height + 40.0) * scale) as u32)
            .flat_map(|y| {
                ((d.x * scale) as u32..((d.x + 200.0) * scale) as u32).map(move |x| (x, y))
            })
            .filter(|&(x, y)| {
                let i = ((y * w + x) * 4) as usize;
                px[i..i + 4] != base.2[i..i + 4]
            })
            .count();
        assert!(
            changed > 300,
            "a tooltip under the \u{2014} at {d:?} ({changed} px)"
        );
    }
}

/// Cycle-3 grading: the process record's "whole run" over 8 h of 10 s rollups was a
/// solid blue block, its 1,090 event dots one continuous band, and its axis ran 13 min
/// past now. More samples than pixels fold to one column per pixel (mean line, min–max
/// band); dots closer than a dot merge into one counted dot; the window ends at now.
#[test]
fn a_long_run_record_chart_stays_readable() {
    use crate::chart::{dense, pixel_columns, Fmt, Marker, Series, TimeChart, MARKER_CLUSTER_PX};
    use crate::fmt::Units;
    use crate::theme::Pal;
    use iced::{Point, Size};
    // The fold: per-pixel min/max/mean, nothing dropped.
    let raw: Vec<Point> = (0..30)
        .map(|i| Point::new(i as f32 / 3.0, if i % 2 == 0 { 10.0 } else { 90.0 }))
        .collect();
    assert!(dense(&raw));
    let cols = pixel_columns(&raw);
    assert_eq!(cols.len(), 5, "2 px columns, 6 samples each");
    assert!(cols.iter().all(|c| c.top == 10.0 && c.bottom == 90.0));
    assert!(!dense(&[
        Point::new(0.0, 1.0),
        Point::new(10.0, 1.0),
        Point::new(20.0, 1.0)
    ]));

    // 8 h of 10 s rollups alternating 0 % / 100 % with 1,090 events, in a 1000 px chart.
    let (t0, t1) = (0u64, 8 * 3_600_000u64);
    let size = Size::new(1000.0, 240.0);
    let pal = Pal::DARK;
    let mk = || {
        let mut c: TimeChart<crate::app::Message> = TimeChart::new(t0, t1, pal, Units::default());
        c.axis = true;
        c.series.push(
            Series::line(
                "util",
                pal.util,
                (0..2880u64)
                    .map(|i| {
                        crate::chart::Pt::new(
                            i * 10_000 + 5_000,
                            Some(if i % 2 == 0 { 0.0 } else { 100.0 }),
                        )
                    })
                    .collect(),
                0.0,
                100.0,
                Fmt::Pct,
            )
            .gap(25_000),
        );
        c.markers = (0..1090u64)
            .map(|i| Marker {
                t: i * (t1 / 1090),
                color: pal.util,
                label: format!("event {i}"),
            })
            .collect();
        c
    };
    let c = mk();
    let map = c.layout(size);
    let clusters = c.marker_clusters(&map);
    assert_eq!(clusters.iter().map(|(_, m)| m.len()).sum::<usize>(), 1090);
    assert!(
        clusters.len() as f32 <= map.plot.width / MARKER_CLUSTER_PX + 1.0,
        "{} dots in {} px",
        clusters.len(),
        map.plot.width
    );
    // Pixels: the plot is no longer one opaque block of the series colour.
    let el: iced::Element<'_, crate::app::Message> =
        mk().view(iced::Length::Fill, iced::Length::Fill);
    let mut sim = simulator((size.width, size.height), el);
    let snap = sim.snapshot(&pal.iced_theme()).unwrap();
    let (w, h, px) = crate::snapshots::pixels(&snap);
    let scale = w as f32 / size.width;
    let blue = pal.util.into_rgba8();
    let (mut solid, mut total) = (0usize, 0usize);
    for y in
        ((map.plot.y + 2.0) * scale) as u32..((map.plot.y + map.plot.height - 2.0) * scale) as u32
    {
        for x in ((map.plot.x + 2.0) * scale) as u32
            ..((map.plot.x + map.plot.width - 2.0) * scale) as u32
        {
            let i = ((y * w + x) * 4) as usize;
            total += 1;
            let d: i32 = (0..3)
                .map(|k| (px[i + k] as i32 - blue[k] as i32).abs())
                .sum();
            if d < 40 {
                solid += 1;
            }
        }
    }
    let _ = h;
    assert!(
        (solid as f32) < 0.25 * total as f32,
        "the run is a solid block: {solid} of {total} plot pixels are the line colour"
    );

    // The window ends at now, not 13 minutes after it.
    let r = crate::record::RecordData {
        first_ms: 1_000_000,
        last_ms: 1_000_000 + 8 * 3_600_000,
        ..Default::default()
    };
    let now = r.last_ms + 2_000;
    let (a, b) = view::record::run_window(&r, now);
    assert!(a < r.first_ms && b <= now && b >= r.last_ms, "{a}..{b}");
    // An exited run keeps its air on the right when now is far later.
    let (_, b) = view::record::run_window(&r, r.last_ms + 86_400_000);
    assert!(b > r.last_ms);
}

/// The energy tile's line stays short (one line in a 200 px tile); the whole story —
/// sharing and how long power went unread — is in its tooltip, never dropped.
#[test]
fn the_energy_tile_is_one_line_with_the_story_on_hover() {
    use view::record::{energy_story, energy_sub};
    let mut r = crate::record::RecordData {
        shared_with: Some(12),
        energy_note: "from 10s averages · power unobserved for 3h 2m".into(),
        energy_unobserved_ms: 3 * 3_600_000 + 120_000,
        ..Default::default()
    };
    assert_eq!(energy_sub(&r), "whole GPU · 3h 2m unread");
    let story = energy_story(&r);
    assert!(
        story.contains("shared with 12 other processes") && story.contains("3h 2m"),
        "{story}"
    );
    r.energy_unobserved_ms = 0;
    for n in [Some(0), Some(1), Some(12), None] {
        r.shared_with = n;
        let s = energy_sub(&r);
        assert!(s.chars().count() <= 24, "{s:?}");
    }
    // Rendered: the record's tiles all keep the same height.
    let app = crate::snapshots::app_on(Screen::Record, false);
    let mut sim = simulator((1000.0, 1400.0), view::view(&app));
    let texts = crate::polish_tests::texts(&mut sim);
    let sub = texts
        .iter()
        .find(|(c, _)| c.starts_with("whole GPU"))
        .expect("the energy tile");
    assert!(sub.1.height < 20.0, "{sub:?} wraps");
}

/// Cycle-3 grading: with a demo-database window open, `gpuviewer-gui --mock` (the mock
/// database) only raised that window. The single-window lock is per flavor AND database:
/// only a launch on the SAME database raises the open window.
#[test]
fn the_single_window_lock_is_per_database() {
    use crate::cli::Options;
    use gpuviewer_ipc::gui_instance::{lock_path, lock_path_for_db};
    let state = std::path::Path::new("/run/user/1000/gpuviewer");
    let default = Options {
        mock: true,
        ..Default::default()
    };
    assert_eq!(default.non_default_db(), None);
    // `--db` naming the flavor's own default is the same window as no `--db`.
    let same = Options {
        mock: true,
        db: crate::history::default_path(true),
        ..Default::default()
    };
    assert_eq!(same.non_default_db(), None);
    let demo = Options {
        mock: true,
        db: Some(std::env::temp_dir().join("gpv-g3-history-demo.db")),
        ..Default::default()
    };
    let other = demo.non_default_db().expect("a non-default database");
    assert!(other.is_absolute());
    let demo_lock = lock_path_for_db(state, true, Some(&other));
    assert_ne!(demo_lock, lock_path(state, true));
    assert_eq!(
        lock_path_for_db(state, true, default.non_default_db().as_deref()),
        lock_path(state, true)
    );
}

/// Cycle-3 grading: the overview cards' "utilization, last 5 min" showed only this
/// window's own minute and left the rest blank — neither drawn nor hatched. The cards
/// now read the recording behind the window (as the hero does) and hatch only time no
/// row covers.
#[test]
fn overview_sparklines_reach_into_the_recording() {
    use crate::chart::Pt;
    use crate::view::overview::{spark_series, SPARK_MS};
    // Unit: rows before the live samples are drawn; an uncovered stretch is a hole.
    let dev = DeviceId("d".into());
    let (t0, t1) = (1_000_000u64, 1_000_000 + SPARK_MS);
    let live: Vec<Pt> = (0..60)
        .map(|i| Pt::new(t1 - 59_000 + i * 1000, Some(50.0)))
        .collect();
    let mut rows: Vec<SampleRollup> = (0..12)
        .map(|k| null_row(&dev, t0 + 60_000 + k * 10_000))
        .collect();
    for r in &mut rows {
        r.util_avg = Some(30.0);
    }
    let (pts, holes, _) = spark_series(&live, Some(&rows), t0, t1);
    assert!(pts.len() == live.len() + rows.len());
    assert!(
        holes.iter().any(|&(a, b)| a == t0 && b > t0 + 50_000),
        "the first minute is unrecorded: {holes:?}"
    );
    assert!(
        holes
            .iter()
            .any(|&(a, b)| a > t0 + 150_000 && b <= t1 - 58_000),
        "between the rows and the session: {holes:?}"
    );
    // No readable recording: only gaps inside the session are hatched, never before it.
    let (pts, holes, _) = spark_series(&live, None, t0, t1);
    assert_eq!(pts.len(), live.len());
    assert!(holes.iter().all(|&(a, _)| a >= live[0].t), "{holes:?}");

    // App: opening the overview loads every device's rows, and the GPU0 card's series
    // starts before this window's first live frame.
    // A window that has received ONE frame (just opened) over the fixture's recording.
    let mut app = crate::polish_tests::fresh_app();
    let _ = app.update(crate::polish_tests::frame_msg(
        crate::snapshots::last_frame(),
    ));
    let _ = app.update(Message::Nav(Screen::Overview));
    let (_, all) = app
        .overview_rows
        .clone()
        .expect("loaded from the recording");
    assert_eq!(all.len(), app.model.devices.len());
    let d = crate::view::dashboard::live(&app);
    let c = &d.cards[0];
    let t1 = app.model.last_frame_ms.unwrap();
    let (pts, _, _) = spark_series(&c.spark, Some(&all[0].1), t1 - SPARK_MS, t1);
    let first_live = c.spark.first().unwrap().t;
    assert!(
        pts.iter().any(|p| p.t < first_live && p.v.is_some()),
        "recorded utilization before the session is drawn"
    );
    let mut sim = simulator(SNAP_SIZE, view::view(&app));
    assert!(has_text(&mut sim, "All GPUs") || has_text(&mut sim, "GPU"));
}
