use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use gpuviewer_core::{DeviceId, DynamicSample, EngineUtil, StaticInfo, ThrottleReasons};
use gpuviewer_history::{Recorder, SqliteStore};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyCode;
use ratatui::Terminal;

use super::*;
use crate::app::{App, Mode, CHART_ZOOMS};
use crate::collector::{test_collector, Shared};

fn draw(app: &App, shared: &Arc<Mutex<Shared>>) -> String {
    let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();
    {
        let sh = shared.lock().unwrap();
        terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
    }
    terminal.backend().to_string()
}

/// Push `n` 1s samples ending now into device 0's ring (`make(i, ts)`), the last one
/// also becoming the latest tick.
fn fill_ring(shared: &Arc<Mutex<Shared>>, n: u64, make: impl Fn(u64, u64) -> DynamicSample) {
    let now = gpuviewer_core::now_ms();
    let mut sh = shared.lock().unwrap();
    let id = sh.infos[0].id.clone();
    for i in 0..n {
        let s = make(i, now - (n - 1 - i) * 1000);
        sh.history.push_sample(&id, s.clone());
        sh.latest[0] = Some(s);
    }
}

fn util_sample(ts_ms: u64) -> DynamicSample {
    DynamicSample {
        ts_ms,
        util_pct: Some(50.0),
        mem_used_bytes: Some(1 << 30),
        ..Default::default()
    }
}

fn scratch_path() -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "gpuviewer-charts-test-{}-{n}.db",
        std::process::id()
    ))
}

fn cleanup(path: &PathBuf) {
    let _ = std::fs::remove_file(path);
    for ext in ["-wal", "-shm", ".lock"] {
        let mut p = path.as_os_str().to_os_string();
        p.push(ext);
        let _ = std::fs::remove_file(p);
    }
}

/// Record `frames` into a fresh store at `path` for `dev` and flush.
fn seed(path: &PathBuf, dev: &DeviceId, frames: &[DynamicSample]) {
    let (store, _) = SqliteStore::open(path).unwrap();
    let mut rec = Recorder::new(store);
    rec.store_mut()
        .register_device(dev, "Seeded GPU", gpuviewer_core::Vendor::Unknown, None)
        .unwrap();
    for f in frames {
        rec.observe(dev, f, &[]);
    }
    rec.flush();
}

fn mock_info() -> StaticInfo {
    test_collector(None).shared.lock().unwrap().infos[0].clone()
}

/// Render one pane alone into a `w`×`h` buffer.
fn render_one(pane: &Pane, ctx: &PanelCtx, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal
        .draw(|f| render_pane(f, f.area(), pane, ctx, true))
        .unwrap();
    terminal.backend().to_string()
}

fn ctx_over<'a>(rows: &'a [Row], at: Option<&'a Row>, info: &'a StaticInfo) -> PanelCtx<'a> {
    PanelCtx {
        rows,
        at,
        info,
        tag: "",
        x: XAxis {
            bounds: [-300.0, 0.0],
            labels: &[],
            trail_s: LIVE_SAMPLE_W_S,
            style: ChartStyle::Braille,
        },
        hint: PanelHint::default(),
        live: true,
        latest: None,
        util_engine: None,
        mem_headline: "—".into(),
    }
}

fn has_braille(screen: &str) -> bool {
    screen
        .chars()
        .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
}

/// `v` walks the four chart sets in order and wraps, in live AND replay, and the
/// active set is named in the chart title every time — never a guess.
#[test]
fn v_cycles_the_four_panel_sets_and_names_them() {
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let mut app = App::new(collector);
    assert_eq!(
        app.chart_panel,
        ChartPanel::UtilVram,
        "util·vram is the default"
    );
    for expect in [
        "v:util·vram 1/4",
        "v:power·temp 2/4",
        "v:clocks·fan 3/4",
        "v:engines 4/4",
        "v:util·vram 1/4",
    ] {
        let screen = draw(&app, &shared);
        assert!(screen.contains(expect), "missing {expect:?}:\n{screen}");
        app.handle_key(KeyCode::Char('v'));
    }

    // Replay cycles the same sets over the rollups.
    let path = scratch_path();
    let dev = DeviceId("0000:0a:00.0".into());
    let base = 1_000_000_080_000;
    seed(&path, &dev, &[util_sample(base + 1_000)]);
    let infos = vec![StaticInfo {
        id: dev.clone(),
        ..mock_info()
    }];
    let collector = crate::collector::Collector::stationary(infos, Some(path.clone()));
    let shared = Arc::clone(&collector.shared);
    let store = SqliteStore::open_readonly(&path).unwrap();
    let mut app = App::viewer(collector, store, "x.gpvr".into());
    assert_eq!(app.mode, Mode::Replay);
    app.handle_key(KeyCode::Char('v'));
    let screen = draw(&app, &shared);
    assert!(
        screen.contains("v:power·temp 2/4 · ±5m"),
        "replay names the set and its fixed window:\n{screen}"
    );
    drop(app);
    cleanup(&path);
}

/// `[` widens and `]` narrows the live window along 1m · 5m · 15m · 1h, clamping at
/// both ends; the title always names the rung.
#[test]
fn zoom_steps_the_ladder_and_clamps_at_both_ends() {
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let mut app = App::new(collector);
    assert!(draw(&app, &shared).contains("+/-:5m"), "5m is the default");
    for _ in 0..3 {
        app.handle_key(KeyCode::Char('+'));
    }
    assert_eq!(app.chart_zoom, 0, "'+' clamps at the narrowest rung");
    assert!(draw(&app, &shared).contains("+/-:1m"));
    for _ in 0..6 {
        app.handle_key(KeyCode::Char('-'));
    }
    assert_eq!(app.chart_zoom, CHART_ZOOMS.len() - 1, "'-' clamps at 1h");
    assert!(draw(&app, &shared).contains("+/-:1h"));
}

/// The RAM ring holds 1800 samples — 30 minutes at 1s. With no store to read the
/// older part from, a 1h window must clamp to what the ring holds and SAY so, not
/// draw a half-empty hour as if the first 30 minutes were a recording gap.
#[test]
fn wide_zoom_without_a_store_clamps_to_the_ring_and_says_so() {
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let mut app = App::new(collector);
    fill_ring(&shared, 1800, |_, ts| util_sample(ts));

    app.handle_key(KeyCode::Char('-'));
    let screen = draw(&app, &shared);
    assert!(screen.contains("+/-:15m"));
    assert!(
        !screen.contains("ring holds"),
        "15m fits the ring:\n{screen}"
    );

    app.handle_key(KeyCode::Char('-'));
    assert!(app.live_backfill().is_none(), "no db path = no backfill");
    let screen = draw(&app, &shared);
    assert!(
        screen.contains("+/-:1h (ring holds 30m)"),
        "an hour the ring cannot hold must be labeled:\n{screen}"
    );
    let sh = shared.lock().unwrap();
    let info = sh.infos[0].clone();
    let w = live_window(&app, &sh, &info, gpuviewer_core::now_ms() as f64);
    assert!(
        w.x_lo > -1810.0 && w.x_lo < -1790.0,
        "the axis clamps to the ring's reach, got {}",
        w.x_lo
    );
    drop(sh);

    // A ring that is NOT full has not evicted anything: its start is the session's
    // start, the rest of the hour is simply unrecorded — a hole, with no clamp and
    // no claim about what the ring "holds".
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let mut app = App::new(collector);
    fill_ring(&shared, 120, |_, ts| util_sample(ts));
    app.handle_key(KeyCode::Char('-'));
    app.handle_key(KeyCode::Char('-'));
    let screen = draw(&app, &shared);
    assert!(!screen.contains("ring holds"), "{screen}");
    let sh = shared.lock().unwrap();
    let info = sh.infos[0].clone();
    let w = live_window(&app, &sh, &info, gpuviewer_core::now_ms() as f64);
    assert_eq!(w.x_lo, -3600.0);
}

/// With a store behind the session, the part of a 1h window older than the ring is
/// read from the 10s rollups (read-only) — only buckets starting before the ring —
/// and the title says where that part came from.
#[test]
fn wide_zoom_reads_the_older_part_from_the_rollups() {
    let path = scratch_path();
    let collector = test_collector(Some(path.clone()));
    let shared = Arc::clone(&collector.shared);
    let dev = shared.lock().unwrap().infos[0].id.clone();
    let now = gpuviewer_core::now_ms();
    // 15 minutes recorded 35–50 minutes ago (a frame every 5s), util 77.
    let frames: Vec<DynamicSample> = (0..180u64)
        .map(|i| DynamicSample {
            util_pct: Some(77.0),
            ..util_sample(now - 50 * 60_000 + i * 5_000)
        })
        .collect();
    seed(&path, &dev, &frames);
    let mut app = App::new(collector);
    fill_ring(&shared, 1800, |_, ts| util_sample(ts));

    app.handle_key(KeyCode::Char('-'));
    app.handle_key(KeyCode::Char('-'));
    assert!(
        app.live_backfill().is_some(),
        "the zoom key queries the rollups"
    );
    let screen = draw(&app, &shared);
    assert!(
        screen.contains("before -30m: 10s rollups"),
        "the rollup-backed part must be named:\n{screen}"
    );
    assert!(!screen.contains("ring holds"), "{screen}");

    let sh = shared.lock().unwrap();
    let info = sh.infos[0].clone();
    let w = live_window(&app, &sh, &info, gpuviewer_core::now_ms() as f64);
    assert_eq!(w.x_lo, -3600.0, "the full hour is on the axis");
    let ring_start = w.rows.iter().find(|r| !r.rollup).unwrap().x;
    let rolled: Vec<&Row> = w.rows.iter().filter(|r| r.rollup).collect();
    assert!(!rolled.is_empty(), "older rollups must be in the window");
    assert!(
        rolled
            .iter()
            .all(|r| r.x < ring_start && r.util == Some(77.0)),
        "only buckets older than the ring's start"
    );
    drop(sh);
    drop(app);
    cleanup(&path);
}

/// A metric the device never reported is NOT drawn — no flat zero line — and the
/// legend says why (for the mock: the simulation does not model it, the 'i' panel's
/// reason); missing sensors are grouped, not repeated.
#[test]
fn all_none_series_is_not_drawn_and_the_legend_says_na() {
    let info = mock_info();
    let rows: Vec<Row> = (0..60)
        .map(|i| Row {
            x: -60.0 + i as f64,
            util: Some(40.0),
            temp: Some(65.0),
            ..Row::default()
        })
        .collect();
    let ctx = ctx_over(&rows, rows.last(), &info);

    let screen = render_one(&fan_pane(&ctx), &ctx, 70, 12);
    assert!(screen.contains("fan not simulated"), "{screen}");
    assert!(!has_braille(&screen), "nothing may be plotted:\n{screen}");

    let screen = render_one(&temp_pane(&ctx), &ctx, 120, 12);
    assert!(
        screen.contains("junction, mem not simulated"),
        "absent sensors grouped under one reason:\n{screen}"
    );
    // mock_info() plays the NVIDIA board: NVML's reading is the core die sensor.
    assert!(screen.contains("■core 65°C"), "{screen}");

    // Control: once the metric is reported, it is drawn.
    let rows: Vec<Row> = rows
        .into_iter()
        .map(|r| Row {
            fan: Some(30.0),
            ..r
        })
        .collect();
    let ctx = ctx_over(&rows, rows.last(), &info);
    let screen = render_one(&fan_pane(&ctx), &ctx, 70, 12);
    assert!(has_braille(&screen), "{screen}");
    assert!(screen.contains("■fan 30%"), "{screen}");

    // No rows at all is "no data", not a claim about the device — and no scale.
    let ctx = ctx_over(&[], None, &info);
    let pane = clock_pane(&PanelCtx {
        info: &StaticInfo {
            max_sm_clock_mhz: None,
            ..info.clone()
        },
        ..ctx_over(&[], None, &info)
    });
    assert!(pane.y_labels.is_empty(), "an empty chart invents no scale");
    let screen = render_one(&pane, &ctx, 90, 12);
    assert!(screen.contains("sm, mem no data"), "{screen}");
    assert!(!screen.contains("not simulated"), "{screen}");
}

#[test]
fn availability_tells_device_gaps_from_tier_gaps() {
    let live = Row::default();
    let rolled = Row {
        rollup: true,
        ..Row::default()
    };
    let none = |_: &Row| false;
    assert_eq!(availability(&[], none, false), Avail::NoData);
    assert_eq!(
        availability(std::slice::from_ref(&live), none, false),
        Avail::Unreported
    );
    assert_eq!(
        availability(std::slice::from_ref(&rolled), none, false),
        Avail::LiveOnly
    );
    assert_eq!(
        availability(std::slice::from_ref(&rolled), none, true),
        Avail::Unreported,
        "a metric the rollups DO carry, absent from them, is the device's gap"
    );
    assert_eq!(
        availability(&[rolled, live], none, false),
        Avail::Unreported,
        "a live row lacking it is evidence about the device"
    );
}

/// The per-engine chart draws one line per engine, caps the count, and names the
/// rest as "+N more" rather than dropping them silently.
#[test]
fn engine_lines_are_capped_with_a_count_of_the_rest() {
    let info = mock_info();
    let engines: Vec<EngineUtil> = (0..8)
        .map(|i| EngineUtil {
            name: format!("e{i}"),
            pct: 10.0 * i as f32,
        })
        .collect();
    let s = DynamicSample {
        engines: Some(engines),
        ..util_sample(1_000)
    };
    let rows = vec![row_from_sample(&s, 2_000.0)];
    let ctx = ctx_over(&rows, rows.last(), &info);
    let pane = engine_pane(&ctx);
    assert_eq!(pane.series.len(), MAX_ENGINE_LINES);
    assert_eq!(pane.notes, vec!["+2 more".to_string()]);
    let screen = render_one(&pane, &ctx, 160, 10);
    assert!(screen.contains("■e5 50%"), "{screen}");
    assert!(screen.contains("+2 more"), "{screen}");
}

/// The strip marks only what was OBSERVED: throttling beats quiet within a column,
/// and a span nobody could see stays blank — never painted as quiet.
#[test]
fn throttle_strip_marks_only_observed_spans() {
    assert_eq!(
        throttle_strip_cols(
            &[
                (0.0, 10.0, Some(true)),
                (10.0, 10.0, None),
                (20.0, 10.0, Some(false)),
            ],
            [0.0, 30.0],
            3
        ),
        vec![Some(true), None, Some(false)]
    );
    assert_eq!(
        throttle_strip_cols(
            &[(0.0, 10.0, Some(false)), (10.0, 10.0, Some(true))],
            [0.0, 20.0],
            1
        ),
        vec![Some(true)],
        "one throttled reading in a column marks the column"
    );
    assert_eq!(
        throttle_strip_cols(&[(-50.0, 10.0, Some(true))], [0.0, 30.0], 3),
        vec![None, None, None],
        "out-of-window readings mark nothing"
    );

    // Rendered: a mixed window shows both marks with the blind third blank between
    // them; an all-blind window says so in words and paints neither.
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let app = App::new(collector);
    fill_ring(&shared, 300, |i, ts| DynamicSample {
        throttle: match i / 100 {
            0 => Some(ThrottleReasons {
                thermal: true,
                ..Default::default()
            }),
            1 => None,
            _ => Some(ThrottleReasons::default()),
        },
        ..util_sample(ts)
    });
    let screen = draw(&app, &shared);
    let strip = screen.lines().find(|l| l.contains("thr ")).unwrap();
    let marks: String = strip
        .chars()
        .filter(|c| matches!(c, '█' | '·' | ' '))
        .collect();
    let marks = marks.trim();
    assert!(
        marks.starts_with('█') && marks.ends_with('·'),
        "throttled first, quiet last: {strip}"
    );
    assert!(
        marks.contains("█ ") && marks.contains(" ·"),
        "the unobserved third is blank between the marks: {strip}"
    );

    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let app = App::new(collector);
    fill_ring(&shared, 60, |_, ts| util_sample(ts)); // throttle: None throughout
    let screen = draw(&app, &shared);
    assert!(
        screen.contains("throttle unobserved in this window"),
        "{screen}"
    );
    let strip = screen.lines().find(|l| l.contains("thr ")).unwrap();
    assert!(!strip.contains('·') && !strip.contains('█'), "{strip}");
}

/// The strip sits under the plot column-for-column: its gutter equals the chart's
/// own y-axis column, for both the live (no x labels) and replay (x labels) shapes.
#[test]
fn strip_gutter_matches_the_chart_axis_column() {
    let cases: [(Vec<String>, &[&str]); 3] = [
        (vec!["0".into(), "50".into(), "100".into()], &[]),
        (vec!["0".into(), "250W".into()], &REPLAY_X_LABELS),
        (vec!["0".into(), "9500".into()], &[]),
    ];
    for (y_labels, x_labels) in cases {
        let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
        terminal
            .draw(|f| {
                let chart = Chart::new(Vec::new())
                    .x_axis(
                        Axis::default()
                            .bounds([0.0, 1.0])
                            .labels(x_labels.iter().copied()),
                    )
                    .y_axis(
                        Axis::default()
                            .bounds([0.0, 1.0])
                            .labels(y_labels.iter().map(String::as_str)),
                    );
                f.render_widget(chart, f.area());
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let axis_col = (0..60u16).find(|&x| buf[(x, 0)].symbol() == "│").unwrap();
        assert_eq!(
            graph_left_offset(60, &y_labels, x_labels),
            axis_col + 1,
            "labels {y_labels:?} / {x_labels:?}"
        );
    }
}

/// Replay draws the same sets over the 10s rollups; a metric the rollups never
/// record reads "live only" — even when the device reported it live — instead of a
/// fake line or a false "n/a on this device".
#[test]
fn replay_labels_metrics_the_rollups_do_not_carry_as_live_only() {
    let path = scratch_path();
    let dev = DeviceId("0000:0b:00.0".into());
    let base = 1_000_000_080_000;
    let full = |ts: u64| DynamicSample {
        power_mw: Some(150_000),
        power_limit_mw: Some(250_000),
        temp_c: Some(65.0),
        temp_junction_c: Some(80.0),
        fan_pct: Some(45.0),
        sm_clock_mhz: Some(1600),
        mem_clock_mhz: Some(8000),
        encoder_pct: Some(12.0),
        mem_bw_util_pct: Some(30.0),
        throttle: Some(ThrottleReasons::default()),
        engines: Some(vec![EngineUtil {
            name: "render".into(),
            pct: 50.0,
        }]),
        ..util_sample(ts)
    };
    seed(&path, &dev, &[full(base + 1_000), full(base + 11_000)]);
    let infos = vec![StaticInfo {
        id: dev.clone(),
        temp_slowdown_c: Some(84.0),
        ..mock_info()
    }];
    let collector = crate::collector::Collector::stationary(infos, Some(path.clone()));
    let shared = Arc::clone(&collector.shared);
    let store = SqliteStore::open_readonly(&path).unwrap();
    let mut app = App::viewer(collector, store, "x.gpvr".into());

    app.handle_key(KeyCode::Char('v'));
    let screen = draw(&app, &shared);
    assert!(screen.contains("■draw 150W"), "{screen}");
    assert!(screen.contains("limit live only"), "{screen}");
    assert!(screen.contains("junction, mem live only"), "{screen}");
    assert!(
        screen.contains("━slowdown 84°C"),
        "a static threshold holds in replay:\n{screen}"
    );
    assert!(screen.contains("REPLAY"), "{screen}");
    assert!(
        screen.contains("thr "),
        "replay keeps the throttle strip:\n{screen}"
    );

    app.handle_key(KeyCode::Char('v'));
    let screen = draw(&app, &shared);
    assert!(screen.contains("■sm 1600MHz"), "{screen}");
    assert!(screen.contains("mem live only"), "{screen}");
    assert!(screen.contains("■fan 45%"), "{screen}");

    app.handle_key(KeyCode::Char('v'));
    let screen = draw(&app, &shared);
    assert!(screen.contains("enc, dec, mem-bw live only"), "{screen}");
    assert!(screen.contains("engine list live only"), "{screen}");
    assert!(
        !screen.contains("n/a on this device"),
        "a tier gap is not a device gap:\n{screen}"
    );
    drop(app);
    cleanup(&path);
}

/// The fan · clock gauge carries the P-state when the source reports one.
#[test]
fn gauge_row_shows_pstate_when_known() {
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let app = App::new(collector);
    fill_ring(&shared, 5, |_, ts| DynamicSample {
        sm_clock_mhz: Some(1410),
        pstate: Some(2),
        ..util_sample(ts)
    });
    let screen = draw(&app, &shared);
    assert!(screen.contains("1410 MHz · P2"), "{screen}");
    shared.lock().unwrap().latest[0].as_mut().unwrap().pstate = None;
    let screen = draw(&app, &shared);
    assert!(!screen.contains(" · P"), "{screen}");
}

/// A sample carrying nearly every reading (the dev RTX 4090 Laptop's shape).
fn rich_sample(ts: u64) -> DynamicSample {
    DynamicSample {
        power_mw: Some(30_000),
        power_limit_mw: Some(80_000),
        temp_c: Some(50.0),
        sm_clock_mhz: Some(1410),
        mem_clock_mhz: Some(8001),
        encoder_pct: Some(0.0),
        decoder_pct: Some(0.0),
        throttle: Some(ThrottleReasons::default()),
        pcie_gen: Some(4),
        pcie_width: Some(8),
        mem_bw_util_pct: Some(3.0),
        energy_mj: Some(1),
        pstate: Some(8),
        // What the dev board also reads since 0.3's vendor metrics (BAR1, the
        // graphics/video clocks); ECC, MIG, NVLink and fan stay absent there.
        bar1_used_bytes: Some(8 << 20),
        bar1_total_bytes: Some(16 << 30),
        graphics_clock_mhz: Some(1815),
        video_clock_mhz: Some(1785),
        // The cycle-3 NVML readings a current driver answers (stub-tested; JPEG/OFA,
        // FBC averages and the per-engine list stay absent, as on a GeForce).
        mem_reserved_bytes: Some(433 << 20),
        temp_margin_c: Some(30.0),
        pcie_replay_count: Some(0),
        fbc_sessions: Some(0),
        ..util_sample(ts)
    }
}

/// The real Intel iGPU case: the live pane is mostly "—", and the TOP reason is
/// printed inline on the dashboard — not only behind 'i'. A mostly-present source
/// (NVIDIA) gets no banner for its few dashes.
#[test]
fn a_mostly_dashed_pane_says_why_inline() {
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    let app = App::new(collector);
    shared.lock().unwrap().infos[0].backend = "intel".into();
    fill_ring(&shared, 3, |_, ts| util_sample(ts));
    let screen = draw(&app, &shared);
    assert!(
        screen.contains("· power, power limit, temp +4: no Intel hwmon"),
        "{screen}"
    );
    assert!(
        screen.contains("22/24 readings unavailable (i: every reason)"),
        "{screen}"
    );

    shared.lock().unwrap().infos[0].backend = "nvidia".into();
    fill_ring(&shared, 3, |_, ts| rich_sample(ts));
    let screen = draw(&app, &shared);
    assert!(!screen.contains("readings unavailable"), "{screen}");
}

#[test]
fn absence_summary_threshold_and_top_reason() {
    let s = util_sample(0);
    let line = absence_summary("intel", &s)
        .expect("22 of 24 absent")
        .full();
    assert!(line.starts_with(" 22/24 readings unavailable"), "{line}");
    assert!(line.contains("hwmon"), "{line}");
    assert_eq!(absence_summary("nvidia", &rich_sample(0)), None);
    // Exactly half absent is "mostly": the banner shows.
    let half = DynamicSample {
        fan_pct: Some(10.0),
        ..rich_sample(0)
    };
    let absent = gpuviewer_core::absence::absent_with_reasons("nvidia", &half).len();
    assert_eq!(
        absence_summary("nvidia", &half).is_some(),
        absent * 2 >= gpuviewer_core::absence::applicable_count("nvidia")
    );
}

/// An Intel iGPU's latest sample as the backend records it on an unprivileged run with
/// the GT asleep (the checklist 3.2 machine): util/engines behind the fdinfo privilege
/// wall, the clock absent because the GT is in RC6, hwmon readings absent because an
/// iGPU has none of its own.
fn igpu_sample(ts_ms: u64) -> DynamicSample {
    use gpuviewer_core::absence::cause;
    let mut s = DynamicSample {
        ts_ms,
        rc6_pct: Some(100.0),
        ..Default::default()
    };
    s.note_absent("util_pct", cause::NEEDS_PRIVILEGE);
    s.note_absent("engines", cause::NEEDS_PRIVILEGE);
    s.note_absent("sm_clock_mhz", cause::GT_ASLEEP);
    for f in [
        "power_mw",
        "power_limit_mw",
        "temp_c",
        "fan_pct",
        "temp_junction_c",
        "temp_mem_c",
    ] {
        s.note_absent(f, cause::INTEGRATED);
    }
    s
}

/// Checklist 3.2/5.4 (regression): on an Intel iGPU, util, engines, the sm clock and
/// enc/dec are absent because of privilege or a sleeping GT — the device HAS them — so
/// the live legend names that cause, the same one the 'i' panel gives, and never "n/a
/// on this device". Only the iGPU's missing hwmon readings are "n/a on this device".
#[test]
fn live_legend_names_the_observed_absence_cause_not_a_device_gap() {
    let collector = test_collector(None);
    let shared = Arc::clone(&collector.shared);
    {
        let mut sh = shared.lock().unwrap();
        let info = &mut sh.infos[0];
        info.backend = "intel".into();
        info.vendor = gpuviewer_core::Vendor::Intel;
        info.power_limit_mw = None;
        info.max_sm_clock_mhz = Some(1500);
    }
    let mut app = App::new(collector);
    fill_ring(&shared, 30, |_, ts| igpu_sample(ts));
    let draw_wide = |app: &App| {
        let mut terminal = Terminal::new(TestBackend::new(320, 50)).unwrap();
        let sh = shared.lock().unwrap();
        terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        terminal.backend().to_string()
    };

    // util·vram
    let screen = draw_wide(&app);
    assert!(screen.contains("util — needs root (fdinfo)"), "{screen}");
    // power·temp: the iGPU really has no hwmon of its own.
    app.handle_key(KeyCode::Char('v'));
    let screen = draw_wide(&app);
    assert!(
        screen.contains("draw, limit n/a on this device"),
        "{screen}"
    );
    assert!(
        screen.contains("package, junction, mem n/a on this device"),
        "{screen}"
    );
    // clocks·fan
    app.handle_key(KeyCode::Char('v'));
    let screen = draw_wide(&app);
    assert!(screen.contains("sm GT asleep (RC6)"), "{screen}");
    assert!(screen.contains("mem no unprivileged source"), "{screen}");
    assert!(screen.contains("fan n/a on this device"), "{screen}");
    // media·mem + per-engine
    app.handle_key(KeyCode::Char('v'));
    let screen = draw_wide(&app);
    assert!(screen.contains("enc, dec behind PMU wall"), "{screen}");
    assert!(
        screen.contains("engine list needs root (fdinfo)"),
        "{screen}"
    );

    // None of the readings the device HAS may be called absent from it, on any set.
    for _ in 0..4 {
        app.handle_key(KeyCode::Char('v'));
        let screen = draw_wide(&app);
        for wrong in [
            "util — n/a",
            "sm n/a",
            "sm, mem n/a",
            "enc, dec n/a",
            "enc, dec, mem-bw n/a",
            "engine list n/a",
        ] {
            assert!(!screen.contains(wrong), "{wrong:?}:\n{screen}");
        }
    }
}

/// Per cause, the legend follows what the backend observed THIS tick; with no observed
/// cause and a structural reason that names several (Intel util: privilege, client
/// churn, or an old kernel), it points at the 'i' panel instead of picking one. Replay
/// never presents today's cause as the past's: it says "not recorded", and adds today's
/// labeled "now" (or the device fact, for an integrated GPU's VRAM).
#[test]
fn legend_reason_per_observed_cause() {
    use gpuviewer_core::absence::cause;
    let info = StaticInfo {
        backend: "intel".into(),
        vendor: gpuviewer_core::Vendor::Intel,
        ..mock_info()
    };
    let rows: Vec<Row> = (0..10)
        .map(|i| Row {
            x: -10.0 + i as f64,
            ..Row::default()
        })
        .collect();
    let util_title = |latest: Option<&DynamicSample>, live: bool| {
        let ctx = PanelCtx {
            latest,
            live,
            ..ctx_over(&rows, rows.last(), &info)
        };
        util_pane(&ctx).title_override.unwrap()
    };
    for (code, want) in [
        (cause::NEEDS_PRIVILEGE, "needs root (fdinfo)"),
        (cause::CLIENT_CHURN, "client churn"),
        (cause::NO_CLIENTS, "no GPU clients"),
        (cause::KERNEL_TOO_OLD, "kernel too old"),
        (cause::NO_ENGINE_COUNTERS, "no engine counters"),
    ] {
        let mut s = DynamicSample::default();
        s.note_absent("util_pct", code);
        let t = util_title(Some(&s), true);
        assert!(t.contains(&format!("util — {want}")), "{code}: {t}");
    }
    // A cause recorded for ANOTHER field says nothing about util.
    let mut asleep = DynamicSample::default();
    asleep.note_absent("sm_clock_mhz", cause::GT_ASLEEP);
    let t = util_title(Some(&asleep), true);
    assert!(t.contains("util — unavailable (i: why)"), "{t}");
    assert!(!t.contains("n/a on this device"), "{t}");
    // Replay: the recording holds no value; today's cause is said as today's.
    let mut unpriv = DynamicSample::default();
    unpriv.note_absent("util_pct", cause::NEEDS_PRIVILEGE);
    let t = util_title(Some(&unpriv), false);
    assert!(
        t.contains("util — not recorded · now needs root (fdinfo)"),
        "{t}"
    );
    // No device to ask (a `view` of a file, a lost device): only "not recorded".
    let t = util_title(None, false);
    assert!(
        t.contains("util — not recorded ") && !t.contains("now"),
        "{t}"
    );
    // A device that reports util now: why it was missing then is not known.
    let reporting = DynamicSample {
        util_pct: Some(4.0),
        ..Default::default()
    };
    let t = util_title(Some(&reporting), false);
    assert!(
        t.contains("util — not recorded ") && !t.contains("now"),
        "{t}"
    );
    // An empty window (a replay cursor in a recording gap) says so, in both modes.
    for live in [true, false] {
        let ctx = PanelCtx {
            live,
            ..ctx_over(&[], None, &info)
        };
        let t = util_pane(&ctx).title_override.unwrap();
        assert!(t.contains("util — no data"), "{t}");
    }

    // The GT-asleep clock, per series in a grouped legend.
    let ctx = PanelCtx {
        latest: Some(&asleep),
        ..ctx_over(&rows, rows.last(), &info)
    };
    let screen = render_one(&clock_pane(&ctx), &ctx, 140, 10);
    assert!(screen.contains("sm GT asleep (RC6)"), "{screen}");
    assert!(screen.contains("mem no unprivileged source"), "{screen}");
}

/// The live hint at its longest: a window that backfilled from the rollups.
fn rollup_hint() -> PanelHint {
    PanelHint {
        set: "util·vram".into(),
        ord: "1/4".into(),
        window: "+/-:5m".into(),
        note: " · before -4s: 10s rollups".into(),
        note_short: "+10s rollups".into(),
    }
}

/// The top border row of a rendered pane.
fn top_row(screen: &str) -> String {
    screen
        .lines()
        .next()
        .unwrap_or_default()
        .trim_matches('"')
        .to_string()
}

/// Checklist 1.5: at 80 columns the chart box is ~47 wide, and the right-aligned hint
/// (" v:util·vram 1/4 · +/-:5m · before -4s: 10s rollups ", 52 cols) was drawn straight
/// over the title — "┌l·vram 1/4 · +/-:5m · before -4s: 10s rollups ┐", the util
/// reading gone. At every width the title now comes first, whole, and the hint takes
/// only what is left, degrading step by step; the rollup note moves to the bottom
/// border rather than vanish.
#[test]
fn narrow_chart_keeps_the_reading_and_the_hint_gives_way() {
    let info = mock_info();
    let rows: Vec<Row> = (0..60)
        .map(|i| Row {
            x: -60.0 + i as f64,
            util: Some(97.0),
            ..Row::default()
        })
        .collect();
    let ctx = PanelCtx {
        hint: rollup_hint(),
        ..ctx_over(&rows, rows.last(), &info)
    };
    let pane = util_pane(&ctx);
    for w in 14..=160u16 {
        let screen = render_one(&pane, &ctx, w, 8);
        let top = top_row(&screen);
        assert!(
            top.starts_with("┌ util 97% "),
            "the reading is overwritten at width {w}:\n{screen}"
        );
        // Whatever of the hint is drawn is one of its whole variants, never a cut one.
        if let Some(i) = top.find(" v:") {
            let hint = top[i..].trim_end_matches('┐');
            assert!(
                [
                    " v:util·vram 1/4 · +/-:5m · before -4s: 10s rollups ",
                    " v:util·vram 1/4 · +/-:5m · +10s rollups ",
                    " v:util·vram 1/4 · +/-:5m ",
                    " v:util·vram 1/4 ",
                    " v:1/4 ",
                ]
                .contains(&hint),
                "a cut hint {hint:?} at width {w}"
            );
            // From 45 columns the short caveat and the note share the bottom border
            // (28 + 1 + 14 inside the corners); below that the caveat outranks it.
            if !hint.contains("rollups") && w >= 45 {
                assert!(
                    screen.contains(" +10s rollups "),
                    "the rollup note moved to the bottom at width {w}:\n{screen}"
                );
            }
        }
    }
    // The 80-column terminal's chart box: the reading, the set, the zoom AND where the
    // older part came from all on screen.
    let screen = render_one(&pane, &ctx, 47, 8);
    let top = top_row(&screen);
    assert!(top.contains("util 97%") && top.contains("v:util·vram 1/4 · +/-:5m"));
    assert!(screen.contains("+10s rollups"), "{screen}");
    assert!(
        screen.contains("duty-cycle, not saturation"),
        "the caveat is whole, in its short form:\n{screen}"
    );
    // Wide: everything in full.
    let screen = render_one(&pane, &ctx, 120, 8);
    assert!(screen.contains(" v:util·vram 1/4 · +/-:5m · before -4s: 10s rollups "));
    assert!(screen.contains("duty-cycle: time ≥1 kernel resident, not saturation"));
}

/// The REPLAY / STALE tag says what the numbers ARE, so it survives every width a
/// title fits in — a long absence reason gives way instead ("RE" was all that was
/// left of it at 80 columns on a real Intel iGPU).
#[test]
fn narrow_chart_keeps_the_tag_whole_and_cuts_reasons_at_a_word() {
    let info = StaticInfo {
        backend: "intel".into(),
        vendor: gpuviewer_core::Vendor::Intel,
        ..mock_info()
    };
    let rows: Vec<Row> = (0..10)
        .map(|i| Row {
            x: -10.0 + i as f64,
            ..Row::default()
        })
        .collect();
    let mut s = DynamicSample::default();
    s.note_absent("util_pct", gpuviewer_core::absence::cause::NEEDS_PRIVILEGE);
    for tag in [" REPLAY", " STALE"] {
        let ctx = PanelCtx {
            hint: rollup_hint(),
            tag,
            latest: Some(&s),
            ..ctx_over(&rows, rows.last(), &info)
        };
        let pane = util_pane(&ctx);
        let full = format!("┌ util — needs root (fdinfo) {} ", tag.trim());
        for w in 12..=120u16 {
            let screen = render_one(&pane, &ctx, w, 8);
            let top = top_row(&screen);
            assert!(
                top.contains(&format!(" {} ", tag.trim())),
                "{tag} lost at width {w}:\n{screen}"
            );
            assert!(
                top.starts_with(&full) || top.contains("… "),
                "a cut title is marked at width {w}:\n{screen}"
            );
        }
    }
    // Word boundaries only: a reading is never cut mid-number.
    let t = fit_title(
        vec![Span::raw(" util 97% needs root (fdinfo) ")],
        " REPLAY",
        20,
    );
    assert_eq!(t.to_string(), " util 97%… REPLAY ");
    let t = fit_title(vec![Span::raw(" util 97% ")], "", 7);
    assert_eq!(t.to_string(), " util…");
    // A colour marker whose series name was cut goes with it.
    let t = fit_title(
        vec![
            Span::raw(" power "),
            Span::raw("■"),
            Span::raw("draw 329W "),
            Span::raw("■"),
            Span::raw("limit 450W "),
        ],
        "",
        24,
    );
    assert_eq!(t.to_string(), " power ■draw 329W…");
}

/// The hint's ladder, longest first, and the note it hands to the bottom border.
#[test]
fn panel_hint_degrades_step_by_step() {
    let h = rollup_hint();
    let full = " v:util·vram 1/4 · +/-:5m · before -4s: 10s rollups ";
    assert_eq!(h.fit(200), (Some(full.into()), None));
    assert_eq!(
        h.fit(full.chars().count() - 1),
        (
            Some(" v:util·vram 1/4 · +/-:5m · +10s rollups ".into()),
            None
        )
    );
    assert_eq!(
        h.fit(30),
        (
            Some(" v:util·vram 1/4 · +/-:5m ".into()),
            Some("+10s rollups".into())
        )
    );
    assert_eq!(
        h.fit(20),
        (
            Some(" v:util·vram 1/4 ".into()),
            Some("+10s rollups".into())
        )
    );
    assert_eq!(
        h.fit(8),
        (Some(" v:1/4 ".into()), Some("+10s rollups".into()))
    );
    assert_eq!(h.fit(3), (None, Some("+10s rollups".into())));
    // Replay: no note, nothing to move.
    let r = PanelHint {
        note: String::new(),
        note_short: String::new(),
        window: "±5m".into(),
        ..rollup_hint()
    };
    assert_eq!(r.fit(3), (None, None));
}
