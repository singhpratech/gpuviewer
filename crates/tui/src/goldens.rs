//! Golden snapshots of the TUI's key screens: the exact text of every cell plus a digest
//! of every cell's style (fg, bg, modifiers), rendered through the real `ui::render` over
//! a demo recording seeded at a FIXED epoch and opened the way `gpuviewer view` opens a
//! file. A layout, wording, colour or highlight change fails here with a row diff.
//!
//! Goldens live in `crates/tui/tests/goldens/<screen>.txt`. After an intended change:
//!
//! ```sh
//! UPDATE_GOLDENS=1 cargo test -p gpuviewer-tui --bin gpuviewer goldens
//! ```
//!
//! and review the diff like code. Stable across OSes: wall-clock text is formatted in
//! local time, so the renders run in a CHILD test process with `TZ=UTC` (setting TZ in
//! this multi-threaded process would race every other test's getenv); the recording is
//! simulated from a fixed seed at a fixed time, so no live clock or host value reaches
//! a cell.

use std::path::{Path, PathBuf};

use gpuviewer_core::StaticInfo;
use gpuviewer_history::SqliteStore;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyCode;
use ratatui::Terminal;

use crate::app::App;
use crate::collector::Collector;

/// 2026-01-01 12:00:00 UTC — the seeded recording's left edge.
const T0: u64 = 1_767_268_800_000;
const CHILD_ENV: &str = "GPV_GOLDEN_CHILD";

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens")
}

/// FNV-1a over the style of every cell, row-major — positions are implied by order.
fn style_digest(buf: &ratatui::buffer::Buffer) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            let c = &buf[(x, y)];
            for b in format!("{:?}|{:?}|{:?};", c.fg, c.bg, c.modifier).bytes() {
                h ^= u64::from(b);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
        }
    }
    h
}

fn render(app: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    let shared = std::sync::Arc::clone(&app.collector_shared());
    let area = {
        let sh = shared.lock().unwrap();
        t.draw(|f| crate::ui::render(f, app, &sh)).unwrap().area
    };
    // What the event loop does after a draw: later keys hit-test against this layout.
    app.timeline_cols = crate::ui::timeline_strip_cols(area.width);
    app.last_area = area;
    let buf = t.backend().buffer().clone();
    let mut out = format!("# style-digest: {:016x}\n", style_digest(&buf));
    for y in 0..buf.area.height {
        let mut row = String::new();
        for x in 0..buf.area.width {
            row.push_str(buf[(x, y)].symbol());
        }
        out.push_str(row.trim_end());
        out.push('\n');
    }
    out
}

/// The demo recording opened as `gpuviewer view` opens a `.gpvr`.
fn viewer(db: &Path) -> App {
    let store = SqliteStore::open_readonly(db).unwrap();
    let infos: Vec<StaticInfo> = store
        .devices()
        .unwrap()
        .into_iter()
        .map(crate::static_info_from_row)
        .collect();
    let collector = Collector::stationary(infos, Some(db.to_path_buf()));
    App::viewer(collector, store, "golden.gpvr".into())
}

/// A LIVE session over the mock's three devices: ten minutes of seeded ticks folded into
/// the shared state exactly as the collector folds them (ring, latest, process lists,
/// ledger, derived events), with "now" pinned half a second after the last tick — so
/// the live dashboard and the overview render the same bytes at any time of day.
fn live_app() -> App {
    live_app_over(T0, 600, None)
}

/// [`live_app`] with `ticks` 1s ticks from `start`, and optionally a recording behind
/// it (the store the live chart backfills its window from).
fn live_app_over(start: u64, ticks: u64, db: Option<&Path>) -> App {
    use gpuviewer_core::mock::MockBackend;
    use gpuviewer_core::{EventEngine, GpuBackend};
    let mut mock = MockBackend::new();
    let mut engine = EventEngine::new();
    let infos: Vec<StaticInfo> = mock
        .devices()
        .into_iter()
        .enumerate()
        .map(|(i, id)| {
            engine.register_device(id.clone(), format!("GPU{i}"));
            mock.static_info(&id).unwrap()
        })
        .collect();
    let collector = Collector::stationary(infos.clone(), db.map(Path::to_path_buf));
    let mut last = start;
    {
        let mut sh = collector.shared.lock().unwrap();
        sh.mock = true;
        for k in 0..ticks {
            let ts = start + k * 1000;
            last = ts;
            let ticks = mock.tick_at(ts);
            let mut events = Vec::new();
            for (i, (id, sample, procs)) in ticks.iter().enumerate() {
                events.extend(engine.observe(
                    id,
                    sample,
                    Some(procs.as_slice()),
                    infos[i].mem_total_bytes,
                    infos[i].temp_slowdown_c,
                ));
                sh.history.push_sample(id, sample.clone());
                sh.ledger.observe(&i, sample, procs);
                sh.latest[i] = Some(sample.clone());
                sh.processes[i] = procs.clone();
            }
            sh.history.push_events(events);
            sh.tick_seq += 1;
        }
    }
    let mut app = App::new(collector);
    app.fixed_now = Some(last + 500);
    app
}

/// The real Intel iGPU of the checklist machine (i915, unprivileged, GT asleep): its
/// static facts and the absence causes its backend recorded, copied from a real
/// `gpuviewer --json --once` frame (2026-12-11) — the dashboard whose absence line and
/// info-panel driver value were hard-cut mid-word (checklist 1.5/5.3).
pub(crate) fn igpu_info() -> StaticInfo {
    use gpuviewer_core::{DeviceId, DeviceLimits, Vendor};
    StaticInfo {
        id: DeviceId("0000:00:02.0".into()),
        vendor: Vendor::Intel,
        name: "Intel Raptor Lake-P [Iris Xe Graphics] [8086:a7a0]".into(),
        backend: "intel".into(),
        mem_total_bytes: None,
        power_limit_mw: None,
        max_sm_clock_mhz: Some(1500),
        temp_slowdown_c: None,
        driver_version: Some("i915 (in-tree, kernel 7.0.0-42-generic)".into()),
        process_hint: Some(
            "showing your processes only — others need root or CAP_SYS_PTRACE (fdinfo)".into(),
        ),
        source_caveat: None,
        pcie_max_gen: None,
        pcie_max_width: None,
        limits: DeviceLimits {
            clock_floor_mhz: Some(100),
            clock_efficient_mhz: Some(300),
            clock_min_cap_mhz: Some(100),
            clock_max_cap_mhz: Some(1500),
            clock_boost_mhz: Some(1500),
            ..Default::default()
        },
    }
}

/// One tick of that iGPU: every reading absent, each with the cause the real backend
/// recorded (RC6 present — a steady-state tick, not the first).
pub(crate) fn igpu_sample(ts_ms: u64) -> gpuviewer_core::DynamicSample {
    use gpuviewer_core::absence::cause;
    let mut s = gpuviewer_core::DynamicSample {
        ts_ms,
        rc6_pct: Some(99.0),
        throttle: Some(Default::default()),
        throttle_detail: Some(Vec::new()),
        ..Default::default()
    };
    for f in [
        "energy_mj",
        "fan_pct",
        "fan_rpm",
        "mem_used_bytes",
        "pcie_gen",
        "pcie_width",
        "power_limit_mw",
        "power_mw",
        "temp_c",
        "temp_junction_c",
        "temp_mem_c",
        "voltage_mv",
    ] {
        s.note_absent(f, cause::INTEGRATED);
    }
    for f in ["engines", "util_pct"] {
        s.note_absent(f, cause::NEEDS_PRIVILEGE);
    }
    for f in ["requested_clock_mhz", "sm_clock_mhz"] {
        s.note_absent(f, cause::GT_ASLEEP);
    }
    s
}

/// A live session over [`igpu_info`] alone: ten minutes of [`igpu_sample`] ticks.
pub(crate) fn live_igpu_app() -> App {
    let collector = Collector::stationary(vec![igpu_info()], None);
    let last = T0 + 599_000;
    {
        let mut sh = collector.shared.lock().unwrap();
        let id = sh.infos[0].id.clone();
        for k in 0..600u64 {
            let sample = igpu_sample(T0 + k * 1000);
            sh.history.push_sample(&id, sample.clone());
            sh.latest[0] = Some(sample);
            sh.tick_seq += 1;
        }
    }
    let mut app = App::new(collector);
    app.fixed_now = Some(last + 500);
    app
}

/// The sizes every surface is pinned at (checklist 1.5): the smallest common terminal and
/// a large one. Each surface also keeps its original golden size where it had one.
const BAR_SIZES: [(u16, u16); 2] = [(80, 24), (220, 70)];

/// The surfaces checklist 1.5 names: live charts, both zoom ends, every other `v` panel
/// set, the overview (per-GPU history), the info panel, the story feed (selected), the
/// `e` event popup, replay, the timeline and `?` help.
const BAR_SURFACES: [&str; 15] = [
    "live",
    "live-zoom-1m",
    "live-zoom-1h",
    "live-panels-powertemp",
    "live-panels-clocksfan",
    "live-panels-engines",
    "overview",
    "info-panel",
    "replay-story-select",
    "event-popup",
    "replay",
    "timeline",
    "help",
    "live-igpu",
    "live-igpu-info",
];

/// Render `app` at both [`BAR_SIZES`] as `<name>-<w>x<h>`, then — when given — at `main`
/// as `<name>`. The main size goes LAST: a render records the layout later keys
/// hit-test against (`last_area`, the timeline columns), so the key sequence after it
/// runs exactly as it did when `<name>` was the only render.
fn shot(out: &mut Vec<(String, String)>, app: &mut App, name: &str, main: Option<(u16, u16)>) {
    for (w, h) in BAR_SIZES {
        out.push((format!("{name}-{w}x{h}"), render(app, w, h)));
    }
    if let Some((w, h)) = main {
        out.push((name.to_string(), render(app, w, h)));
    }
}

/// The sizes the narrow-chart goldens are pinned at (checklist 1.5's border fitting):
/// the default terminal, and one where a reading used to lose its "%".
const NARROW_SIZES: [(u16, u16); 2] = [(80, 24), (100, 30)];

/// A recording of one integrated GPU with no utilization or VRAM counter (the real
/// Intel iGPU case): util and memory are never written, clocks are.
fn seed_no_util(path: &Path) {
    use gpuviewer_core::{DeviceId, DynamicSample, Vendor};
    use gpuviewer_history::{DataSource, Recorder};
    let (store, _) = SqliteStore::open_recording(path, DataSource::Mock).unwrap();
    let mut rec = Recorder::new(store);
    let dev = DeviceId("mock:0000:00:02.0".into());
    rec.store_mut()
        .register_device(&dev, "Intel UHD Graphics 770", Vendor::Intel, None)
        .unwrap();
    for k in 0..600u64 {
        let s = DynamicSample {
            ts_ms: T0 + k * 1000,
            sm_clock_mhz: Some(300 + (k % 7) as u32 * 100),
            ..Default::default()
        };
        rec.observe(&dev, &s, &[]);
    }
    rec.flush();
}

/// The chart borders at [`NARROW_SIZES`]: a live session a few seconds old over an
/// existing recording (the window backfills from the 10s rollups, so the hint carries
/// its longest note), and replay of a device whose util was never recorded. The title
/// — headline reading, absence reason, REPLAY — must survive whole; the hint gives way.
fn narrow_chart_screens(dir: &Path, out: &mut Vec<(String, String)>) {
    let db = dir.join("backfill.db");
    crate::seed_demo(&db, T0, T0 + 1_800_000).unwrap();
    // The new session's first ticks, right after the recorded half hour.
    let mut app = live_app_over(T0 + 1_801_000, 3, Some(&db));
    // A zoom change re-queries the rollups at once (the background tick would too).
    app.handle_key(KeyCode::Char('+'));
    app.handle_key(KeyCode::Char('-'));
    assert!(app.live_backfill().is_some(), "the live window backfilled");
    for (w, h) in NARROW_SIZES {
        let got = render(&mut app, w, h);
        let chart_title = got.lines().nth(2).unwrap_or_default();
        assert!(
            chart_title.contains("┌ util ") && chart_title.contains("% "),
            "the util reading is whole at {w}x{h}:\n{got}"
        );
        assert!(
            got.contains("10s rollups"),
            "where the older part came from is still said at {w}x{h}:\n{got}"
        );
        out.push((format!("live-backfill-{w}x{h}"), got));
    }

    let db = dir.join("noutil.db");
    seed_no_util(&db);
    let mut app = viewer(&db);
    for (w, h) in NARROW_SIZES {
        let got = render(&mut app, w, h);
        assert!(
            got.contains("┌ util — not recorded REPLAY "),
            "the absence reason and the REPLAY tag are whole at {w}x{h}:\n{got}"
        );
        out.push((format!("replay-noutil-{w}x{h}"), got));
    }
    // The same recording on the timeline: its rows exist, so the strips are not a hole
    // — they say the rows carry no util/VRAM, and (no live device to ask here) that why
    // was not recorded (checklist row 5).
    app.handle_key(KeyCode::Char('t'));
    for (w, h) in NARROW_SIZES {
        let got = render(&mut app, w, h);
        for want in [
            "recorded, but no util reading — why was not recorded",
            "recorded, but no vram reading — why was not recorded",
            "util — not recorded",
        ] {
            assert!(got.contains(want), "{want:?} at {w}x{h}:\n{got}");
        }
        out.push((format!("timeline-noutil-{w}x{h}"), got));
    }
}

/// Every golden screen as (name, rendered text).
fn screens() -> Vec<(String, String)> {
    let dir = std::env::temp_dir().join(format!("gpuviewer-goldens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("golden.db");
    crate::seed_demo(&db, T0, T0 + 8 * 3_600_000).unwrap();

    let mut out = Vec::new();
    let mut app = viewer(&db);
    // Replay pinned on the recording's last event, as `gpuviewer view` opens.
    shot(&mut out, &mut app, "replay", Some((144, 32)));
    // Step back three story rows: the selection highlight and the seek both move.
    for _ in 0..3 {
        app.handle_key(KeyCode::Up);
    }
    shot(&mut out, &mut app, "replay-story-select", Some((144, 32)));
    // The selected story event in full: kind, fact vs likely, raw evidence. `e` also
    // focuses the story; the focus goes back so the screens after it are unchanged.
    let focus = app.focus;
    app.handle_key(KeyCode::Char('e'));
    assert!(app.event_popup.is_some(), "e opened the event popup");
    shot(&mut out, &mut app, "event-popup", None);
    app.handle_key(KeyCode::Esc);
    app.focus = focus;
    app.handle_key(KeyCode::Char(' '));
    shot(&mut out, &mut app, "process-popup", Some((144, 32)));
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Char('i'));
    shot(&mut out, &mut app, "info-panel", Some((144, 32)));
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Char('?'));
    shot(&mut out, &mut app, "help", Some((144, 40)));
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Char('t'));
    shot(&mut out, &mut app, "timeline", Some((144, 32)));

    // A brand-new recording (90 s old): replay and the timeline say when history starts
    // and point at `gpuviewer demo` — the first-run note, pinned at a fixed "now".
    let young = dir.join("young.db");
    crate::seed_demo(&young, T0, T0 + 90_000).unwrap();
    let mut app = viewer(&young);
    app.history_hint = true;
    app.fixed_now = Some(T0 + 90_000);
    out.push(("replay-young".into(), render(&mut app, 144, 32)));
    app.handle_key(KeyCode::Char('t'));
    out.push(("timeline-young".into(), render(&mut app, 144, 32)));

    // Live: the dashboard and the 'o' overview over a pinned clock.
    let mut app = live_app();
    let live = render(&mut app, 144, 32);
    // Pinned means pinned: a render a moment later is the same bytes.
    std::thread::sleep(std::time::Duration::from_millis(1_100));
    assert_eq!(
        render(&mut app, 144, 32),
        live,
        "the live golden read the wall clock"
    );
    shot(&mut out, &mut app, "live", None);
    out.push(("live".into(), live));
    // Every other `v` chart panel set, then back to the first.
    let first = app.chart_panel;
    for _ in 1..crate::app::ChartPanel::ALL.len() {
        app.handle_key(KeyCode::Char('v'));
        let name = format!("live-panels-{:?}", app.chart_panel).to_lowercase();
        shot(&mut out, &mut app, &name, None);
    }
    app.handle_key(KeyCode::Char('v'));
    assert_eq!(app.chart_panel, first, "v cycled through every panel set");
    // `+` / `-`: the narrowest and the widest live window (the 10-minute ring clamps the
    // 1h window, and the title says so), then back to the default.
    app.handle_key(KeyCode::Char('+'));
    shot(&mut out, &mut app, "live-zoom-1m", None);
    for _ in 0..3 {
        app.handle_key(KeyCode::Char('-'));
    }
    shot(&mut out, &mut app, "live-zoom-1h", None);
    app.chart_zoom = crate::app::CHART_DEFAULT_ZOOM;
    app.handle_key(KeyCode::Char('o'));
    shot(&mut out, &mut app, "overview", Some((144, 32)));
    // The real iGPU: the absence line under its all-"—" panes, then its info panel.
    let mut app = live_igpu_app();
    shot(&mut out, &mut app, "live-igpu", None);
    app.handle_key(KeyCode::Char('i'));
    shot(&mut out, &mut app, "live-igpu-info", None);
    narrow_chart_screens(&dir, &mut out);
    let _ = std::fs::remove_dir_all(&dir);
    out
}

/// A row-level diff of two goldens, enough to see what moved.
fn diff(want: &str, got: &str) -> String {
    let (w, g): (Vec<&str>, Vec<&str>) = (want.lines().collect(), got.lines().collect());
    let mut s = String::new();
    for i in 0..w.len().max(g.len()) {
        let (a, b) = (w.get(i).copied(), g.get(i).copied());
        if a != b {
            s.push_str(&format!(
                "row {i}:\n  want |{}|\n  got  |{}|\n",
                a.unwrap_or("<none>"),
                b.unwrap_or("<none>")
            ));
        }
    }
    s
}

/// Runs in the child process (`TZ=UTC`); never on its own.
#[test]
#[ignore = "run by goldens_match in a TZ=UTC child process"]
fn goldens_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    // Windows' chrono ignores TZ (it asks the OS for the zone). CI runners are UTC on every
    // OS; a developer machine in another zone skips loudly instead of failing falsely.
    use chrono::{Offset, TimeZone};
    let offset = chrono::Local
        .timestamp_millis_opt(T0 as i64)
        .single()
        .map(|t| t.offset().fix().local_minus_utc());
    if offset != Some(0) {
        eprintln!("goldens skipped: local time is not UTC here and TZ=UTC was not honored");
        return;
    }
    let update = std::env::var_os("UPDATE_GOLDENS").is_some();
    std::fs::create_dir_all(golden_dir()).unwrap();
    let mut failures = Vec::new();
    let screens = screens();
    // Checklist 1.5: every surface the bar names is pinned at both sizes.
    for s in BAR_SURFACES {
        for (w, h) in BAR_SIZES {
            let want = format!("{s}-{w}x{h}");
            assert!(screens.iter().any(|(n, _)| *n == want), "no golden {want}");
        }
    }
    for (name, got) in screens {
        let path = golden_dir().join(format!("{name}.txt"));
        if update {
            std::fs::write(&path, &got).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| {
                panic!(
                    "missing golden {} — run with UPDATE_GOLDENS=1",
                    path.display()
                )
            })
            .replace("\r\n", "\n");
        if want != got {
            failures.push(format!("== {name} ==\n{}", diff(&want, &got)));
        }
    }
    assert!(
        failures.is_empty(),
        "TUI goldens changed (UPDATE_GOLDENS=1 cargo test -p gpuviewer-tui --bin gpuviewer \
         goldens to accept, then review the diff):\n{}",
        failures.join("\n")
    );
}

#[test]
fn goldens_match() {
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "goldens::goldens_child",
            "--ignored",
            "--nocapture",
        ])
        .env(CHILD_ENV, "1")
        .env("TZ", "UTC")
        .env_remove("NO_COLOR")
        .output()
        .expect("spawn the golden child");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("1 passed"),
        "the golden child did not run: {text}"
    );
}
