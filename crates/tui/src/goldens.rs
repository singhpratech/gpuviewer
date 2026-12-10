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
    let collector = Collector::stationary(infos.clone(), None);
    let mut last = T0;
    {
        let mut sh = collector.shared.lock().unwrap();
        sh.mock = true;
        for k in 0..600u64 {
            let ts = T0 + k * 1000;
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

/// Every golden screen as (name, rendered text).
fn screens() -> Vec<(&'static str, String)> {
    let dir = std::env::temp_dir().join(format!("gpuviewer-goldens-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db = dir.join("golden.db");
    crate::seed_demo(&db, T0, T0 + 8 * 3_600_000).unwrap();

    let mut out = Vec::new();
    let mut app = viewer(&db);
    // Replay pinned on the recording's last event, as `gpuviewer view` opens.
    out.push(("replay", render(&mut app, 144, 32)));
    out.push(("replay-80x24", render(&mut app, 80, 24)));
    // Step back three story rows: the selection highlight and the seek both move.
    for _ in 0..3 {
        app.handle_key(KeyCode::Up);
    }
    out.push(("replay-story-select", render(&mut app, 144, 32)));
    app.handle_key(KeyCode::Char(' '));
    out.push(("process-popup", render(&mut app, 144, 32)));
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Char('i'));
    out.push(("info-panel", render(&mut app, 144, 32)));
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Char('?'));
    out.push(("help", render(&mut app, 144, 40)));
    app.handle_key(KeyCode::Esc);
    app.handle_key(KeyCode::Char('t'));
    out.push(("timeline", render(&mut app, 144, 32)));

    // A brand-new recording (90 s old): replay and the timeline say when history starts
    // and point at `gpuviewer demo` — the first-run note, pinned at a fixed "now".
    let young = dir.join("young.db");
    crate::seed_demo(&young, T0, T0 + 90_000).unwrap();
    let mut app = viewer(&young);
    app.history_hint = true;
    app.fixed_now = Some(T0 + 90_000);
    out.push(("replay-young", render(&mut app, 144, 32)));
    app.handle_key(KeyCode::Char('t'));
    out.push(("timeline-young", render(&mut app, 144, 32)));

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
    out.push(("live", live));
    app.handle_key(KeyCode::Char('o'));
    out.push(("overview", render(&mut app, 144, 32)));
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
    for (name, got) in screens() {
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
