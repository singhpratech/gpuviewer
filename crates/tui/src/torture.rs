//! Break-it torture tests for the TUI (test-only).
//!
//! Two attacks, both deterministic (fixed seeds, no clocks in the assertions):
//! - **Every surface at every size**: live, replay, timeline, the 'o' overview, the 'i'
//!   info panel, the process popup, the filter input and the help overlay, rendered through
//!   `TestBackend` from 1x1 up to 220x70 with 0, 1, 3 and 16 devices, in the normal,
//!   paused, collection-stopped and devices-lost states. No panic, no overflow, and the
//!   too-small notice wherever the dashboard cannot fit.
//! - **Key/mouse mash**: 100,000 seeded random key and mouse events through
//!   `App::handle_key`/`App::handle_mouse` across every mode, with devices going lost and
//!   returning, processes appearing and vanishing, and the terminal resizing between
//!   events. Asserts no panic, overlay-before-quit Esc semantics, and every selection
//!   index in range.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use gpuviewer_core::mock::MockBackend;
use gpuviewer_core::{
    Confidence, DeviceId, DynamicSample, Event, EventKind, GpuBackend, ProcessKind, ProcessSample,
    Severity, StaticInfo,
};
use gpuviewer_history::{Recorder, SqliteStore};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::Terminal;

use crate::app::{App, Focus, KeyOutcome, Mode};
use crate::collector::{Collector, CollectorStop};

/// xorshift64* — a tiny deterministic PRNG (no dev-dependency for one test).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }
    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len() as u64) as usize]
    }
}

/// Wall-clock anchor for the synthetic data: recent, so the live charts' "now"-relative
/// windows cover it, and fixed per test run.
fn base_ms() -> u64 {
    gpuviewer_core::now_ms() - 30 * 60_000
}

/// `n` device infos: the three mock devices, then copies with fresh ids — every fourth
/// with a hostile name (very long, CJK, emoji, combining marks, a tab).
fn infos(n: usize) -> Vec<StaticInfo> {
    let mut mock = MockBackend::new();
    let base: Vec<StaticInfo> = mock
        .devices()
        .iter()
        .map(|id| mock.static_info(id).unwrap())
        .collect();
    (0..n)
        .map(|i| {
            let mut s = base[i % 3].clone();
            if i >= 3 {
                s.id = DeviceId(format!("mock:0000:{:02x}:00.0", 0x10 + i));
                if i % 4 == 0 {
                    s.name = format!(
                        "GPU {i} 日本語のとても長いデバイス名 🚀🚀 e\u{301}\u{301}\t{}",
                        "x".repeat(150)
                    );
                }
            }
            s
        })
        .collect()
}

fn hostile_procs(ts: u64, i: usize) -> Vec<ProcessSample> {
    let mut v: Vec<ProcessSample> = (0..40u32)
        .map(|k| ProcessSample {
            pid: 90_000 + k + (i as u32) * 100,
            name: match k % 5 {
                0 => "python3".into(),
                1 => format!("界面プロセス-{k}-{}", "ß".repeat(60)),
                2 => "".into(),
                3 => "\u{200b}\u{200b}zw".into(),
                _ => "🔥".repeat(30),
            },
            kind: if k % 2 == 0 {
                ProcessKind::Compute
            } else {
                ProcessKind::Graphics
            },
            mem_bytes: if k % 3 == 0 {
                None
            } else {
                Some(u64::MAX / (k as u64 + 1))
            },
            util_pct: if k % 4 == 0 {
                None
            } else {
                Some(k as f32 * 7.0)
            },
            cpu_pct: if k % 6 == 0 { Some(f32::MAX) } else { None },
            container: (k % 7 == 0).then(|| "docker:🚀🚀🚀".into()),
            cmdline: (k % 2 == 1).then(|| format!("python train.py --lr {}", "9".repeat(300))),
            user: (k % 3 == 1).then(|| "rööt".into()),
            start_ms: (k % 2 == 0).then_some(ts.saturating_sub(k as u64 * 1000)),
            ppid: None,
            host_mem_bytes: None,
            enc_pct: None,
            dec_pct: None,
            mem_bw_util_pct: None,
            gpu_sysmem_bytes: None,
            absence: None,
        })
        .collect();
    // Toggle half of them by tick parity so the ledger records exits.
    if (ts / 1000).is_multiple_of(2) {
        v.truncate(20);
    }
    v
}

fn event(ts_ms: u64, dev: &DeviceId, kind: EventKind, k: usize) -> Event {
    let (severity, confidence) = match k % 3 {
        0 => (Severity::Critical, Confidence::Fact),
        1 => (Severity::Warning, Confidence::Likely),
        _ => (Severity::Info, Confidence::Fact),
    };
    Event {
        ts_ms,
        device: dev.clone(),
        kind,
        severity,
        confidence,
        title: if k.is_multiple_of(5) {
            format!("GPU{k} {} — 長い説明 🚀", "very long title ".repeat(20))
        } else {
            format!("GPU{k} event {k}")
        },
        evidence: "evidence\nwith a newline\tand a tab".into(),
    }
}

const KINDS: [EventKind; 6] = [
    EventKind::ThrottleStart,
    EventKind::ProcessExited,
    EventKind::IdleGap,
    EventKind::DeviceLost,
    EventKind::VramPressure,
    EventKind::CollectorStall,
];

/// Seed a recording for `infos` covering the last 30 minutes (with a hole), and fold the
/// same data into the live `Shared` state: ring samples, latest, process lists, ledger,
/// and events.
fn populate(collector: &Collector, infos: &[StaticInfo], db: Option<&PathBuf>) {
    let base = base_ms();
    let mut mock = MockBackend::new();
    let mut rec = db.map(|p| {
        let (store, _) = SqliteStore::open(p).unwrap();
        let mut rec = Recorder::new(store);
        for s in infos {
            rec.store_mut()
                .register_device(&s.id, &s.name, s.vendor, s.mem_total_bytes)
                .unwrap();
        }
        rec
    });
    let mut sh = collector.shared.lock().unwrap();
    for t in 0..(30 * 60) as u64 {
        let ts = base + t * 1000;
        let ticks = mock.tick_at(ts);
        // A 5-minute hole: unrecorded time must render as a hole, not crash.
        if (600..900).contains(&t) {
            continue;
        }
        for (i, info) in infos.iter().enumerate() {
            let mut s: DynamicSample = ticks[i % 3].1.clone();
            s.ts_ms = ts;
            if i % 5 == 4 {
                // A sparse device: everything unobservable.
                s.util_pct = None;
                s.mem_used_bytes = None;
                s.power_mw = None;
                s.temp_c = None;
                s.throttle = None;
            }
            let procs = if i == 0 {
                hostile_procs(ts, i)
            } else {
                ticks[i % 3].2.clone()
            };
            if t % 10 == 0 || t > 1700 {
                if let Some(r) = rec.as_mut() {
                    r.observe(&info.id, &s, &procs);
                }
            }
            if t > 1700 {
                sh.history.push_sample(&info.id, s.clone());
                sh.ledger.observe(&i, &s, &procs);
                sh.latest[i] = Some(s);
                sh.processes[i] = procs;
            }
        }
    }
    let mut evs = Vec::new();
    for (i, info) in infos.iter().enumerate() {
        for (k, kind) in KINDS.iter().enumerate() {
            evs.push(event(
                base + (k as u64 * 300_000) + i as u64,
                &info.id,
                *kind,
                k + i,
            ));
        }
    }
    evs.sort_by_key(|e| e.ts_ms);
    if let Some(r) = rec.as_mut() {
        r.record_events(&evs);
        r.flush();
    }
    sh.history.push_events(evs);
    sh.tick_seq += 1;
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gpuviewer-torture-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("history.db")
}

/// An app with `n` devices over a seeded recording at `db`.
fn app_with(n: usize, db: &PathBuf) -> App {
    let infos = infos(n);
    let collector = Collector::stationary(infos.clone(), Some(db.clone()));
    collector.shared.lock().unwrap().mock = true;
    populate(&collector, &infos, Some(db));
    App::new(collector)
}

fn draw(app: &mut App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    let shared = std::sync::Arc::clone(&app.collector_shared());
    let area = {
        let sh = shared.lock().unwrap();
        let n = sh.infos.len();
        // The event loop's clamp, reproduced exactly.
        if n > 0 && app.selected >= n {
            app.selected = n - 1;
        }
        t.draw(|f| crate::ui::render(f, app, &sh)).unwrap().area
    };
    app.timeline_cols = crate::ui::timeline_strip_cols(area.width);
    app.last_area = area;
    t.backend().to_string()
}

#[derive(Clone, Copy, Debug)]
enum State {
    Normal,
    Paused,
    Stopped,
    Lost,
}

fn set_state(app: &App, st: State) {
    let shared = app.collector_shared();
    let mut sh = shared.lock().unwrap();
    app.collector_paused()
        .store(matches!(st, State::Paused), Ordering::Relaxed);
    sh.stopped = matches!(st, State::Stopped).then(|| CollectorStop {
        at_ms: gpuviewer_core::now_ms() - 5_000,
        reason: "attempt to multiply with overflow ".repeat(10),
    });
    let n = sh.lost.len();
    for (i, l) in sh.lost.iter_mut().enumerate() {
        *l = (matches!(st, State::Lost) && (i % 2 == 0 || n == 1))
            .then(|| gpuviewer_core::now_ms() - 40_000);
    }
}

/// A surface to render: a label and the keys that open it from a fresh live view.
const SURFACES: &[(&str, &[KeyCode])] = &[
    ("live", &[]),
    ("live-info", &[KeyCode::Char('i')]),
    ("overview", &[KeyCode::Char('o')]),
    ("popup", &[KeyCode::Char('j'), KeyCode::Char(' ')]),
    (
        "filter",
        &[KeyCode::Char('/'), KeyCode::Char('p'), KeyCode::Char('y')],
    ),
    ("help", &[KeyCode::Char('?'), KeyCode::Char('G')]),
    (
        "panels",
        &[KeyCode::Char('v'), KeyCode::Char('v'), KeyCode::Char('[')],
    ),
    ("replay", &[KeyCode::Char('r')]),
    (
        "replay-info-popup",
        &[KeyCode::Char('r'), KeyCode::Char('i'), KeyCode::Char(' ')],
    ),
    ("timeline", &[KeyCode::Char('t')]),
    (
        "timeline-7d-help",
        &[
            KeyCode::Char('t'),
            KeyCode::Char('-'),
            KeyCode::Char('-'),
            KeyCode::Char('-'),
            KeyCode::Char('-'),
            KeyCode::Char('-'),
            KeyCode::Char('-'),
            KeyCode::Char('?'),
        ],
    ),
];

/// Bring the app back to a plain live view (closing every overlay) without quitting.
fn reset(app: &mut App) {
    app.help_open = false;
    app.procs.popup = None;
    app.procs.filter_editing = false;
    app.procs.filter.clear();
    app.info_open = false;
    if app.focus == Focus::Info {
        app.focus = Focus::Procs;
    }
    app.procs.marks.clear();
    app.overview = false;
    app.mode = Mode::Live;
}

const WIDTHS: &[u16] = &[
    1, 2, 3, 5, 9, 17, 30, 45, 59, 60, 61, 72, 79, 80, 81, 99, 100, 101, 133, 160, 199, 220,
];
const HEIGHTS: &[u16] = &[
    1, 2, 3, 5, 9, 15, 16, 17, 19, 20, 24, 28, 29, 30, 31, 45, 60, 70,
];

#[test]
fn every_surface_at_every_size_with_0_1_3_16_devices() {
    let started = std::time::Instant::now();
    let mut draws = 0usize;
    for n in [0usize, 1, 3, 16] {
        let db = scratch(&format!("sizes-{n}"));
        let mut app = app_with(n, &db);
        for st in [State::Normal, State::Paused, State::Stopped, State::Lost] {
            set_state(&app, st);
            // The full grid in the normal state; the other states on a coarser grid.
            let (ws, hs): (Vec<u16>, Vec<u16>) = match st {
                State::Normal => (WIDTHS.to_vec(), HEIGHTS.to_vec()),
                _ => (
                    WIDTHS.iter().copied().step_by(3).collect(),
                    HEIGHTS.iter().copied().step_by(3).collect(),
                ),
            };
            for (label, keys) in SURFACES {
                reset(&mut app);
                for k in *keys {
                    assert_eq!(
                        app.handle_key(*k),
                        KeyOutcome::Continue,
                        "{label}: opening key {k:?} must never quit"
                    );
                }
                for &w in &ws {
                    for &h in &hs {
                        let screen = draw(&mut app, w, h);
                        draws += 1;
                        let small = w < crate::ui::MIN_W || h < crate::ui::MIN_H;
                        // Wide enough to hold the whole notice: it must be there.
                        if small && w >= 52 {
                            assert!(
                                screen.contains("terminal too small"),
                                "{label} n={n} {st:?} {w}x{h}:\n{screen}"
                            );
                        }
                        if !small {
                            assert!(
                                !screen.trim().is_empty(),
                                "{label} n={n} {st:?} {w}x{h} drew nothing"
                            );
                            assert!(!screen.contains("terminal too small"));
                        }
                    }
                }
            }
        }
        reset(&mut app);
        drop(app);
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }
    eprintln!("{draws} draws in {:?}", started.elapsed());
}

/// Every key the mash draws from: all printable ASCII, a few non-ASCII chars, and every
/// named key crossterm delivers.
fn key_pool() -> Vec<KeyCode> {
    let mut v: Vec<KeyCode> = (0x20u8..0x7f).map(|b| KeyCode::Char(b as char)).collect();
    v.extend("éß日🚀\u{0}\u{7f}".chars().map(KeyCode::Char));
    v.extend([
        KeyCode::Esc,
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::BackTab,
        KeyCode::Backspace,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Up,
        KeyCode::Down,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::F(1),
        KeyCode::F(2),
        KeyCode::F(12),
        KeyCode::Null,
        KeyCode::CapsLock,
    ]);
    // Weight the mode/overlay keys up so the mash actually spends time in every mode.
    for c in "rtoi?/ xujkSqC[]".chars() {
        for _ in 0..4 {
            v.push(KeyCode::Char(c));
        }
    }
    for _ in 0..6 {
        v.push(KeyCode::Esc);
    }
    v
}

fn random_mouse(rng: &mut Rng, area: Rect) -> MouseEvent {
    let kinds = [
        MouseEventKind::ScrollUp,
        MouseEventKind::ScrollDown,
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Down(MouseButton::Right),
        MouseEventKind::Up(MouseButton::Left),
        MouseEventKind::Drag(MouseButton::Left),
        MouseEventKind::Moved,
        MouseEventKind::ScrollLeft,
    ];
    let (column, row) = match rng.below(10) {
        0 => (u16::MAX, u16::MAX),
        1 => (rng.below(u16::MAX as u64) as u16, 0),
        _ => (
            rng.below(area.width as u64 + 2) as u16,
            rng.below(area.height as u64 + 2) as u16,
        ),
    };
    MouseEvent {
        kind: *rng.pick(&kinds),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

/// The invariants that must hold after every event.
fn check_invariants(app: &App, n_before: usize, ctx: &str) {
    // The info panel takes focus only while it is open.
    assert!(
        app.focus != Focus::Info || app.info_open,
        "{ctx}: focus on a closed info panel"
    );
    let shared = app.collector_shared();
    let sh = shared.lock().unwrap();
    let n = sh.infos.len();
    if n > 0 && n == n_before {
        assert!(app.selected < n, "{ctx}: selected {} of {n}", app.selected);
    }
    if let Some(i) = app.story_selected {
        match app.mode {
            Mode::Live => {
                let filter = app.story_filter;
                let count = sh
                    .history
                    .events()
                    .iter()
                    .filter(|e| filter.admits(e))
                    .count();
                assert!(i < count, "{ctx}: live story row {i} of {count}");
            }
            Mode::Replay => {
                let len = app.replay_window().map_or(0, |w| w.events.len());
                assert!(i < len, "{ctx}: replay story row {i} of {len}");
            }
            Mode::Timeline => panic!("{ctx}: the timeline has no story selection"),
        }
    }
    assert!(
        app.help_scroll as usize <= crate::ui::help::line_count(),
        "{ctx}: help scrolled past its end"
    );
    if app.mode != Mode::Live {
        assert!(!app.overview_active(), "{ctx}: overview outside live");
    }
    // The setup screen: its cursor stays on a row, the name column never hides, at
    // least one chart panel stays on, and the panel showing is one that is on.
    if let Some(st) = &app.setup {
        assert!(st.cursor < app.layout.row_count(), "{ctx}: setup cursor");
    }
    assert!(
        app.layout.col_shown(crate::setup::ProcCol::Name),
        "{ctx}: the name column was hidden"
    );
    assert!(
        app.layout.shown_panels().contains(&app.chart_panel),
        "{ctx}: chart panel {:?} is hidden",
        app.chart_panel
    );
}

fn mash(seed: u64, n: usize, events: usize) {
    mash_with(seed, n, events, false)
}

fn mash_with(seed: u64, n: usize, events: usize, viewer: bool) {
    let db = scratch(&format!("mash-{seed}"));
    let mut app = app_with(n, &db);
    if viewer {
        // `gpuviewer view FILE`: the same recording, pinned, no live source behind it.
        let infos = app.collector_shared().lock().unwrap().infos.clone();
        let collector = Collector::stationary(infos, Some(db.clone()));
        let store = SqliteStore::open_readonly(&db).unwrap();
        app = App::viewer(collector, store, "incident.gpvr".into());
    }
    let mut rng = Rng(seed);
    let keys = key_pool();
    let sizes: [(u16, u16); 8] = [
        (220, 70),
        (120, 40),
        (100, 30),
        (80, 24),
        (60, 16),
        (61, 29),
        (40, 10),
        (1, 1),
    ];
    let mut quits = 0usize;
    draw(&mut app, 120, 40);
    for step in 0..events {
        let ctx = format!("seed {seed:#x} step {step}");
        // The world moves under the UI: devices go lost and return, processes come and
        // go, new events land, the collector pauses or dies and is revived.
        if rng.below(50) == 0 {
            let shared = app.collector_shared();
            let mut sh = shared.lock().unwrap();
            let len = sh.infos.len();
            if len > 0 {
                let i = rng.below(len as u64) as usize;
                sh.lost[i] = match sh.lost[i] {
                    Some(_) => None,
                    None => Some(gpuviewer_core::now_ms()),
                };
                if rng.below(2) == 0 {
                    sh.processes[i].clear();
                    sh.latest[i] = None;
                } else {
                    let ts = gpuviewer_core::now_ms();
                    sh.processes[i] = hostile_procs(ts + step as u64 * 1000, i);
                    let p = sh.processes[i].clone();
                    if let Some(s) = sh.latest[i].clone() {
                        let mut s = s;
                        s.ts_ms = ts + step as u64;
                        sh.ledger.observe(&i, &s, &p);
                    }
                }
                let id = sh.infos[i].id.clone();
                let k = rng.below(6) as usize;
                sh.history
                    .push_events([event(gpuviewer_core::now_ms(), &id, KINDS[k], k)]);
            }
            sh.tick_seq += 1;
        }
        if rng.below(500) == 0 {
            let st = *rng.pick(&[State::Normal, State::Paused, State::Stopped, State::Lost]);
            set_state(&app, st);
        }

        let n_before = app.collector_shared().lock().unwrap().infos.len();
        let before = (
            app.help_open,
            app.procs.popup.is_some(),
            app.procs.filter_editing,
            app.info_open,
            app.overview_active(),
            app.mode,
            app.procs.filter.is_empty(),
        );
        // The popup's environment page (`e`): Esc steps back to the detail first.
        let env_page = app.procs.popup.as_ref().is_some_and(|p| p.env.is_some());
        if rng.below(4) == 0 {
            let m = random_mouse(&mut rng, app.last_area);
            app.handle_mouse(m);
        } else {
            let k = *rng.pick(&keys);
            let out = app.handle_key(k);
            let (help, popup, editing, info, overview, mode, filter_empty) = before;
            if k == KeyCode::Esc {
                let overlay = help || popup || editing || info || overview || !filter_empty;
                if overlay || mode != Mode::Live {
                    assert_eq!(
                        out,
                        KeyOutcome::Continue,
                        "{ctx}: Esc quit past an overlay/mode {before:?}"
                    );
                }
                if help {
                    assert!(!app.help_open, "{ctx}: Esc must close help first");
                } else if popup && env_page {
                    assert!(
                        app.procs.popup.as_ref().is_some_and(|p| p.env.is_none()),
                        "{ctx}: Esc must step back from the environment page"
                    );
                } else if popup && mode != Mode::Timeline {
                    assert!(app.procs.popup.is_none(), "{ctx}: Esc must close the popup");
                }
            }
            if out == KeyOutcome::Quit {
                quits += 1;
                // Only plain 'q' or a bare Esc in live may quit.
                assert!(
                    k == KeyCode::Char('q') || (k == KeyCode::Esc && mode == Mode::Live),
                    "{ctx}: {k:?} quit"
                );
            }
        }
        check_invariants(&app, n_before, &ctx);
        if viewer {
            assert_ne!(
                app.mode,
                Mode::Live,
                "{ctx}: the file viewer dropped to live"
            );
        }
        if rng.below(40) == 0 {
            let (w, h) = *rng.pick(&sizes);
            draw(&mut app, w, h);
        }
    }
    // Leave every mode open at least once more at the end.
    draw(&mut app, 220, 70);
    eprintln!("seed {seed:#x}: {events} events, {quits} quit outcomes");
    drop(app);
    let _ = std::fs::remove_dir_all(db.parent().unwrap());
}

#[test]
fn key_and_mouse_mash_0_devices() {
    mash(0x0BAD_5EED_0000_0001, 0, 25_000);
}

#[test]
fn key_and_mouse_mash_1_device() {
    mash(0x0BAD_5EED_0000_0002, 1, 25_000);
}

#[test]
fn key_and_mouse_mash_3_devices() {
    mash(0x0BAD_5EED_0000_0003, 3, 25_000);
}

#[test]
fn key_and_mouse_mash_16_devices() {
    mash(0x0BAD_5EED_0000_0004, 16, 25_000);
}

#[test]
fn key_and_mouse_mash_file_viewer() {
    mash_with(0x0BAD_5EED_0000_0005, 3, 15_000, true);
}
