//! The animated training manual's TUI frames (`docs/manual/tui-*.gif`): the REAL
//! `ui::render` over the seeded demo recording plus a live mock session, driven by the
//! app's own key handler. Each frame is the ratatui buffer dumped cell by cell (the format
//! `tools/make-screenshots.py` reads); `tools/make-manual.py` rasterizes it and adds only
//! the caption bar and the key badge.
//!
//! ```sh
//! cargo test -p gpuviewer-tui --bin gpuviewer -- --ignored --exact manual::manual_frames
//! python3 tools/make-manual.py target/manual-frames docs/manual
//! ```
//!
//! Privacy: the data is the mock backend's and the demo seed's; the host line is set to
//! fixed simulated values (a `--mock` session would read this machine's real CPU/RAM),
//! and every frame is checked against this machine's user, home and host names.

use std::path::{Path, PathBuf};

use gpuviewer_core::mock::MockBackend;
use gpuviewer_core::{now_ms, EventEngine, GpuBackend, HostSample};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyCode;
use ratatui::Terminal;
use serde_json::json;

use crate::app::{App, Mode, SignalConfirm};
use crate::collector::test_collector;

/// The terminal every reel renders into.
const COLS: u16 = 120;
const ROWS: u16 = 34;

fn frames_root() -> PathBuf {
    std::env::var_os("GPV_MANUAL_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/manual-frames"))
}

/// This machine's identity: user, home directory, host name.
fn private_needles() -> Vec<String> {
    let mut v = Vec::new();
    for var in ["USER", "LOGNAME", "USERNAME"] {
        if let Ok(u) = std::env::var(var) {
            if u.len() >= 3 && u != "root" {
                v.push(u);
            }
        }
    }
    if let Some(h) = std::env::var_os("HOME") {
        let h = h.to_string_lossy().into_owned();
        if h.len() > 1 {
            v.push(h);
        }
    }
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        let h = h.trim().to_string();
        if h.len() >= 3 && h != "localhost" {
            v.push(h);
        }
    }
    v
}

/// Render `app` into a fresh `COLS`×`ROWS` buffer: (cells as JSON rows, plain text).
fn render(app: &App) -> (serde_json::Value, String) {
    let mut terminal = Terminal::new(TestBackend::new(COLS, ROWS)).unwrap();
    {
        let shared = app.collector_shared();
        let sh = shared.lock().unwrap();
        terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
    }
    let buf = terminal.backend().buffer().clone();
    let mut rows = Vec::new();
    let mut text = String::new();
    for y in 0..buf.area.height {
        let mut row = Vec::new();
        for x in 0..buf.area.width {
            let c = &buf[(x, y)];
            text.push_str(c.symbol());
            row.push(json!([
                c.symbol(),
                format!("{:?}", c.fg),
                format!("{:?}", c.bg),
                format!("{:?}", c.modifier),
            ]));
        }
        text.push('\n');
        rows.push(row);
    }
    (json!(rows), text)
}

/// A live demo session: the seeded 8 h recording on disk (replay and timeline read it)
/// and a live mock run folded into `Shared` exactly as the collector thread folds frames.
struct Session {
    app: App,
    mock: MockBackend,
    engine: EventEngine,
    last_ts: u64,
    db: PathBuf,
}

impl Session {
    fn new() -> Session {
        let db = std::env::temp_dir().join(format!(
            "gpuviewer-manual-{}-{}.db",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let now = now_ms();
        crate::seed_demo(&db, now - 8 * 3_600_000, now - 20 * 60_000).unwrap();
        let mut mock = MockBackend::new();
        let mut engine = EventEngine::new();
        for (i, id) in mock.devices().into_iter().enumerate() {
            engine.register_device(id, format!("GPU{i}"));
        }
        let app = App::new(test_collector(Some(db.clone())));
        let mut s = Session {
            app,
            mock,
            engine,
            last_ts: now - 20 * 60_000,
            db,
        };
        s.advance();
        s
    }

    /// Fold mock ticks up to now into `Shared` (1 s apart), as the live collector would:
    /// the dashboard is current — never STALE — on every frame.
    fn advance(&mut self) {
        let now = now_ms();
        let shared = self.app.collector_shared();
        let mut sh = shared.lock().unwrap();
        while self.last_ts + 1_000 <= now {
            self.last_ts += 1_000;
            let ts = self.last_ts;
            let ticks = self.mock.tick_at(ts);
            let mut events = Vec::new();
            for (i, (id, s, procs)) in ticks.iter().enumerate() {
                let (mem_total, slowdown) = sh.infos.get(i).map_or((None, None), |inf| {
                    (inf.mem_total_bytes, inf.temp_slowdown_c)
                });
                events.extend(self.engine.observe(id, s, Some(procs), mem_total, slowdown));
                sh.history.push_sample(id, s.clone());
                sh.latest[i] = Some(s.clone());
                sh.processes[i] = procs.clone();
                sh.ledger.observe(&i, s, procs);
            }
            sh.history.push_events(events);
            // Simulated host readings: a --mock session would show THIS machine's.
            sh.host = Some(HostSample {
                ts_ms: ts,
                cpu_pct: Some(23.0 + (ts / 1000 % 7) as f32),
                mem_used_bytes: Some(41 << 30),
                mem_total_bytes: Some(64 << 30),
            });
            sh.tick_seq += 1;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for ext in ["", "-wal", "-shm", ".lock", ".lock.holder"] {
            let mut p = self.db.as_os_str().to_os_string();
            p.push(ext);
            let _ = std::fs::remove_file(p);
        }
    }
}

static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct Reel {
    name: String,
    title: String,
    dir: PathBuf,
    s: Session,
    frames: Vec<serde_json::Value>,
    private: Vec<String>,
}

impl Reel {
    fn new(name: &str, title: &str) -> Reel {
        let dir = frames_root().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Reel {
            name: name.into(),
            title: title.into(),
            dir,
            s: Session::new(),
            frames: Vec::new(),
            private: private_needles(),
        }
    }

    fn frame(&mut self, caption: &str, hold_ms: u64, key: Option<&str>) -> String {
        self.s.advance();
        let (cells, text) = render(&self.s.app);
        let leaked: Vec<&String> = self
            .private
            .iter()
            .filter(|n| text.contains(n.as_str()))
            .collect();
        assert!(
            leaked.is_empty(),
            "{}: frame {} would publish this machine's identity ({leaked:?})",
            self.name,
            self.frames.len()
        );
        let file = format!("frame-{:03}.json", self.frames.len());
        std::fs::write(self.dir.join(&file), serde_json::to_string(&cells).unwrap()).unwrap();
        self.frames.push(json!({
            "cells": file,
            "caption": caption,
            "cursor": null,
            "click": false,
            "key": key,
            "hold_ms": hold_ms,
        }));
        text
    }

    fn shot(&mut self, caption: &str, hold_ms: u64) -> String {
        self.frame(caption, hold_ms, None)
    }

    /// The badge before, the app's real key handler, the result.
    fn key(&mut self, code: KeyCode, badge: &str, caption: &str, after: &str) -> String {
        self.frame(caption, 700, Some(badge));
        self.s.app.handle_key(code);
        self.frame(after, 1300, Some(badge))
    }

    fn ch(&mut self, c: char, caption: &str, after: &str) -> String {
        self.key(KeyCode::Char(c), &c.to_string(), caption, after)
    }

    fn finish(self) {
        let script = json!({
            "name": self.name,
            "title": self.title,
            "terminal": [COLS, ROWS],
            "frames": self.frames,
        });
        std::fs::write(
            self.dir.join("script.json"),
            serde_json::to_string_pretty(&script).unwrap(),
        )
        .unwrap();
        eprintln!(
            "wrote {} ({} frames)",
            self.dir.display(),
            self.frames.len()
        );
    }
}

// ---- the reels ----

fn reel_live() {
    let mut r = Reel::new("tui-live", "The live dashboard");
    let t = r.shot(
        "gpuviewer in a terminal: one tab per GPU, charts, gauges, processes, story",
        2400,
    );
    assert!(t.contains("GeForce RTX 4090 (mock)"), "{t}");
    r.key(
        KeyCode::Right,
        "→",
        "→ (or ] or 1) switches GPU",
        "The next GPU",
    );
    r.ch('0', "Digits jump to a GPU by its tab chip", "Back to GPU 0");
    r.ch(
        'c',
        "c toggles the chart style (braille / solid)",
        "Solid bars instead of braille lines",
    );
    r.ch('v', "v cycles the chart panels", "Another set of charts");
    r.ch(
        '+',
        "+ / - narrow or widen the chart window",
        "A narrower window",
    );
    r.ch(
        'i',
        "i opens the device info panel",
        "Driver, limits, link — and why any reading is absent",
    );
    r.key(
        KeyCode::Esc,
        "Esc",
        "Esc closes the panel",
        "Back to the dashboard",
    );
    r.finish();
}

fn reel_processes() {
    let mut r = Reel::new("tui-processes", "Process keys");
    r.shot("The process pane: every GPU process, live", 1800);
    r.ch('j', "j / k (or ↑↓) select a process", "Selected");
    r.ch(
        'S',
        "S cycles the sort column",
        "Sorted by the next column (named in the title)",
    );
    r.ch('/', "/ starts a filter", "Type to filter");
    for c in "py".chars() {
        r.s.app.handle_key(KeyCode::Char(c));
        r.frame(
            "Type to filter: name, user, container, command",
            500,
            Some(&c.to_string()),
        );
    }
    r.key(
        KeyCode::Enter,
        "Enter",
        "Enter keeps the filter",
        "Filtered",
    );
    r.key(
        KeyCode::Char(' '),
        "Space",
        "Space opens the process detail",
        "Its run: seen for, peak VRAM, device energy while it ran",
    );
    r.key(KeyCode::Esc, "Esc", "Esc closes it", "Back");
    let t = r.ch(
        'K',
        "K ends YOUR selected process — after a confirm",
        "A simulated process is refused: there is nothing to end",
    );
    assert!(t.contains("simulated process"), "{t}");
    // What a real process gets: the confirm, armed here by state on the simulated row
    // (the real footer renders it); Esc is the only key sent, which sends nothing.
    let row = r.s.app.procs.selected.expect("a selected row");
    let name = {
        let shared = r.s.app.collector_shared();
        let sh = shared.lock().unwrap();
        sh.processes[row.dev]
            .iter()
            .find(|p| p.pid == row.pid)
            .map(|p| p.name.clone())
            .unwrap_or_default()
    };
    r.s.app.signal_confirm = Some(SignalConfirm {
        targets: vec![crate::proc_view::Mark {
            key: row,
            name,
            start_ms: None,
        }],
        marked: false,
        more: false,
    });
    r.frame(
        "On a real process K asks first: i SIGINT · y SIGTERM · K SIGKILL",
        2600,
        Some("K"),
    );
    let t = r.key(
        KeyCode::Esc,
        "Esc",
        "Any other key cancels",
        "Cancelled — nothing sent",
    );
    assert!(t.contains("cancelled — nothing sent"), "{t}");
    r.finish();
}

fn reel_story() {
    let mut r = Reel::new("tui-story", "Story feed & event popup");
    r.shot("The story feed narrates what happened, newest first", 2000);
    r.key(
        KeyCode::Tab,
        "Tab",
        "Tab gives the arrows to the story",
        "Story focused: the arrows now move in it",
    );
    r.key(KeyCode::Down, "↓", "↓ selects an event", "Selected");
    let t = r.ch(
        'e',
        "e opens the event: kind, FACT or LIKELY, raw evidence",
        "The evidence behind the sentence",
    );
    assert!(r.s.app.event_popup.is_some(), "{t}");
    r.key(KeyCode::Esc, "Esc", "Esc closes it", "Back to the feed");
    r.key(
        KeyCode::Enter,
        "Enter",
        "Enter replays the recording at that event",
        "Replay at the event's moment",
    );
    assert_eq!(r.s.app.mode, Mode::Replay);
    r.finish();
}

fn reel_replay() {
    let mut r = Reel::new("tui-replay", "Replay");
    r.ch(
        'r',
        "r opens replay at the newest recording",
        "REPLAY: the recording at 10 s resolution",
    );
    assert_eq!(r.s.app.mode, Mode::Replay);
    r.key(KeyCode::Left, "←", "← / → scrub 10 seconds", "10 s earlier");
    r.ch(
        'A',
        "A / D (PgUp/PgDn) scrub 5 minutes",
        "5 minutes earlier",
    );
    r.ch(
        'g',
        "g jumps to the oldest recording",
        "The start of the recording",
    );
    r.ch('G', "G to the newest", "The newest recorded moment");
    r.key(KeyCode::Esc, "Esc", "Esc goes back to live", "Live again");
    assert_eq!(r.s.app.mode, Mode::Live);
    r.finish();
}

fn reel_timeline() {
    let mut r = Reel::new("tui-timeline", "Timeline");
    r.ch(
        't',
        "t opens the timeline: hours of history per screen",
        "Every GPU's recorded history, with the event lane",
    );
    assert_eq!(r.s.app.mode, Mode::Timeline);
    r.ch('-', "- zooms out (up to 7 days)", "A wider window");
    r.ch('+', "+ zooms in", "One hour at 10 s resolution");
    for _ in 0..2 {
        r.s.app.handle_key(KeyCode::Char('A'));
    }
    r.frame("A / D move the cursor ten columns", 1400, Some("A"));
    r.key(
        KeyCode::Enter,
        "Enter",
        "Enter drills into replay at the cursor",
        "Replay at that moment",
    );
    assert_eq!(r.s.app.mode, Mode::Replay);
    r.finish();
}

fn reel_overview() {
    let mut r = Reel::new("tui-overview", "Multi-GPU overview");
    r.ch(
        'o',
        "o opens the overview: one card per GPU",
        "Readings, the why badge, host CPU and RAM",
    );
    assert!(r.s.app.overview_active());
    r.key(KeyCode::Down, "↓", "↓ / ↑ select a GPU", "GPU 1 selected");
    r.key(
        KeyCode::Enter,
        "Enter",
        "Enter opens it on the dashboard",
        "GPU 1's dashboard",
    );
    assert_eq!(r.s.app.selected, 1);
    r.finish();
}

fn reel_help() {
    let mut r = Reel::new("tui-help", "Help & setup");
    r.ch(
        '?',
        "? lists every key, by mode",
        "Every key — the same list as the docs",
    );
    assert!(r.s.app.help_open);
    for _ in 0..6 {
        r.s.app.handle_key(KeyCode::Down);
    }
    r.frame("↓ scrolls", 1300, Some("↓"));
    r.key(KeyCode::Esc, "Esc", "Esc closes help", "Back");
    r.key(
        KeyCode::F(2),
        "F2",
        "F2 (or C) sets up columns and chart panels",
        "Show, hide and reorder; saved to config.toml",
    );
    assert!(r.s.app.setup.is_some());
    r.key(KeyCode::Down, "↓", "↓ moves the cursor", "Next column");
    r.key(
        KeyCode::Char(' '),
        "Space",
        "Space shows / hides it",
        "Hidden",
    );
    r.key(KeyCode::Char(' '), "Space", "Space again", "Shown");
    r.key(
        KeyCode::Esc,
        "Esc",
        "Esc closes setup",
        "Back to the dashboard",
    );
    r.finish();
}

/// The manual's TUI frames. Ignored: run by hand (see the module docs).
/// `GPV_MANUAL_ONLY=tui-live,tui-help` renders a subset.
#[test]
#[ignore = "writes the training manual's frames (target/manual-frames)"]
fn manual_frames() {
    let only = std::env::var("GPV_MANUAL_ONLY").ok();
    let reels: &[(&str, fn())] = &[
        ("tui-live", reel_live),
        ("tui-processes", reel_processes),
        ("tui-story", reel_story),
        ("tui-replay", reel_replay),
        ("tui-timeline", reel_timeline),
        ("tui-overview", reel_overview),
        ("tui-help", reel_help),
    ];
    for (name, f) in reels {
        if only
            .as_deref()
            .is_none_or(|o| o.split(',').any(|x| x == *name))
        {
            f();
        }
    }
}
