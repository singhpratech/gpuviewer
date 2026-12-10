//! Break-it torture tests for the GUI (test-only): every screen through iced_test's
//! headless simulator at tiny, normal and huge sizes with 0, 1 and 16 devices, over a
//! seeded, missing, corrupt and foreign history database; plus the live child dying
//! mid-stream, failing to start, and the gpuviewer binary missing entirely.

use std::path::{Path, PathBuf};

use gpuviewer_core::mock::MockBackend;
use gpuviewer_core::{
    Confidence, DeviceId, Event, EventKind, GpuBackend, HostSample, ProcessKind, ProcessSample,
    Severity,
};
use iced::Theme;

use crate::app::{App, ChildState, Message, ProcTab, Screen};
use crate::cli::Options;
use crate::history::tests::{scratch, seed};
use crate::ledger::ProcKey;
use crate::procs::Feed;
use crate::settings::Settings as GuiSettings;
use crate::snapshots::{has_text, simulator};
use crate::view;
use crate::wire::{Frame, Line, WireDevice};

const T0: u64 = 1_781_100_000_000;
const FRAMES: u64 = 90;

#[derive(Clone, Copy, Debug)]
enum DbCase {
    Seeded,
    Missing,
    Corrupt,
    Foreign,
}

fn db_for(case: DbCase, tag: &str) -> PathBuf {
    let p = scratch(&format!("torture-{tag}-{case:?}"));
    match case {
        DbCase::Seeded => {
            seed(&p, T0 - 2 * 3_600_000, T0 + FRAMES * 1000, None);
        }
        DbCase::Missing => {}
        DbCase::Corrupt => {
            let junk: Vec<u8> = (0..100_000u32)
                .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
                .collect();
            std::fs::write(&p, junk).unwrap();
        }
        DbCase::Foreign => {
            // An empty file is a valid, empty SQLite database — not a recording.
            std::fs::write(&p, b"").unwrap();
        }
    }
    p
}

fn hostile_procs(i: usize) -> Vec<ProcessSample> {
    (0..30u32)
        .map(|k| ProcessSample {
            pid: 50_000 + k + i as u32 * 100,
            name: match k % 4 {
                0 => format!("界面プロセス-{}", "ß".repeat(80)),
                1 => String::new(),
                2 => "🔥".repeat(40),
                _ => "python3".into(),
            },
            kind: ProcessKind::Compute,
            mem_bytes: (k % 3 != 0).then_some(u64::MAX / (k as u64 + 2)),
            util_pct: (k % 2 == 0).then_some(k as f32 * 3.0),
            cpu_pct: (k % 5 == 0).then_some(f32::MAX),
            container: None,
            cmdline: Some(format!("python {}", "a".repeat(500))),
            user: None,
            start_ms: None,
            ppid: None,
            host_mem_bytes: None,
            enc_pct: None,
            dec_pct: None,
            mem_bw_util_pct: None,
            gpu_sysmem_bytes: None,
            absence: None,
        })
        .collect()
}

/// An app with `n` live devices folded from `FRAMES` frames, over `db`.
fn app_with(n: usize, db: &Path) -> App {
    let mut app = App::with(
        Options {
            mock: true,
            db: Some(db.to_path_buf()),
            ..Default::default()
        },
        GuiSettings::default(),
    );
    app.fixed_now = Some(T0 + FRAMES * 1000 + 400);
    app.child = ChildState::Detached;
    app.open_db();
    let mut mock = MockBackend::new();
    let infos: Vec<_> = mock
        .devices()
        .iter()
        .map(|id| mock.static_info(id).unwrap())
        .collect();
    for t in 0..FRAMES {
        let ts = T0 + t * 1000;
        let ticks = mock.tick_at(ts);
        let devices = (0..n)
            .map(|i| {
                let (_, s, procs) = &ticks[i % 3];
                WireDevice {
                    id: DeviceId(format!("mock:0000:{:02x}:00.0", i + 1)),
                    name: if i % 5 == 4 {
                        format!("GPU {i} 日本語 🚀 {}", "x".repeat(200))
                    } else {
                        infos[i % 3].name.clone()
                    },
                    mem_total_bytes: infos[i % 3].mem_total_bytes,
                    sample: (i % 7 != 6).then(|| s.clone()),
                    processes: Some(if i == 0 {
                        hostile_procs(i)
                    } else {
                        procs.clone()
                    }),
                    info: None,
                }
            })
            .collect();
        let _ = app.update(Message::Feed(Feed::Line(Line::Frame(Box::new(Frame {
            ts_ms: ts,
            devices,
            host: Some(HostSample {
                ts_ms: ts,
                cpu_pct: None,
                mem_used_bytes: Some(1),
                mem_total_bytes: Some(0),
            }),
            cadence_ms: None,
        })))));
        if t % 10 == 0 && n > 0 {
            let _ = app.update(Message::Feed(Feed::Line(Line::Event(Box::new(Event {
                ts_ms: ts,
                device: DeviceId(format!("mock:0000:{:02x}:00.0", (t as usize % n) + 1)),
                kind: EventKind::ThrottleStart,
                severity: Severity::Warning,
                confidence: Confidence::Likely,
                title: format!("{} 🚀", "long title ".repeat(30)),
                evidence: "line1\nline2".into(),
            })))));
        }
    }
    app.refresh_rec_status();
    app
}

fn screens(app: &mut App) -> Vec<Screen> {
    let mut out = Vec::new();
    for s in [
        Screen::Live,
        Screen::Overview,
        Screen::Timeline,
        Screen::Replay,
        Screen::Report,
        Screen::Settings,
    ] {
        let _ = app.update(Message::Nav(s));
        out.push(app.screen);
    }
    out
}

fn draw(app: &App, size: (f32, f32), snapshot: bool) {
    let theme: Theme = app.pal().iced_theme();
    let mut sim = simulator(size, view::view(app));
    if snapshot {
        sim.snapshot(&theme).expect("snapshot renders");
    }
}

#[test]
fn every_screen_at_tiny_normal_and_huge_sizes() {
    let started = std::time::Instant::now();
    let sizes = [
        (320.0, 240.0),
        (1440.0, 980.0),
        (3840.0, 2160.0),
        (1.0, 1.0),
    ];
    for case in [
        DbCase::Seeded,
        DbCase::Missing,
        DbCase::Corrupt,
        DbCase::Foreign,
    ] {
        let db = db_for(case, "sizes");
        // Every device count over the seeded recording; the broken databases only need
        // to prove the screens survive them (one device count keeps the suite quick).
        let counts: &[usize] = match case {
            DbCase::Seeded | DbCase::Missing => &[0, 1, 16],
            DbCase::Corrupt | DbCase::Foreign => &[1],
        };
        for &n in counts {
            let mut app = app_with(n, &db);
            for s in screens(&mut app) {
                let _ = app.update(Message::Nav(s));
                for (k, size) in sizes.iter().enumerate() {
                    // Layout every size; rasterize the tiny one (cheap), and the huge one
                    // once, on the densest screen (a debug-build 4K raster takes seconds).
                    let snap = k == 0
                        || (k == 2
                            && n == 16
                            && s == Screen::Live
                            && matches!(case, DbCase::Seeded));
                    draw(&app, *size, snap);
                }
            }
            // The record screen: a running process, and a key nothing knows.
            let key = app
                .model
                .devices
                .first()
                .and_then(|d| app.model.ledger.running(&d.id).next().map(|r| r.key()))
                .unwrap_or(ProcKey {
                    dev: DeviceId("nope".into()),
                    pid: 1,
                    first_seen_ms: 0,
                });
            let _ = app.update(Message::OpenProc(key));
            for size in sizes {
                draw(&app, size, false);
            }
            let _ = app.update(Message::OpenProc(ProcKey {
                dev: DeviceId("never-seen".into()),
                pid: u32::MAX,
                first_seen_ms: T0 - 86_400_000,
            }));
            draw(&app, (320.0, 240.0), true);
            let _ = app.update(Message::Nav(Screen::Live));
            let _ = app.update(Message::ProcTab(ProcTab::Exited));
            draw(&app, (320.0, 240.0), true);
            // Out-of-range device selections and extreme replay seeks.
            let _ = app.update(Message::SelectDevice(usize::MAX));
            draw(&app, (1440.0, 980.0), false);
            let _ = app.update(Message::Rewind(None, u64::MAX));
            let _ = app.update(Message::ReplayStep(i64::MIN));
            let _ = app.update(Message::ReplayStep(i64::MAX));
            let _ = app.update(Message::ReplayAt(u64::MAX));
            let _ = app.update(Message::SelectDevice(usize::MAX));
            draw(&app, (1440.0, 980.0), false);
            let _ = app.update(Message::TlZoom(usize::MAX));
            // Pan far past both ends of the recording, the way the buttons do.
            for _ in 0..40 {
                let _ = app.update(Message::TlPan(-1));
            }
            draw(&app, (1440.0, 980.0), false);
            for _ in 0..80 {
                let _ = app.update(Message::TlPan(1));
            }
            draw(&app, (1440.0, 980.0), false);
        }
    }
    eprintln!("gui torture: {:?}", started.elapsed());
}

/// The live collector dying AFTER frames arrived must be stated on the dashboard — not
/// only as a STALE pill with the cause nowhere on screen.
#[test]
fn a_child_that_dies_mid_stream_is_stated_on_the_dashboard() {
    let db = db_for(DbCase::Seeded, "midstream");
    let mut app = app_with(3, &db);
    let _ = app.update(Message::Feed(Feed::Exited(
        "gpuviewer exited (exit status: 101): thread 'main' panicked".into(),
    )));
    let mut sim = simulator((1440.0, 980.0), view::view(&app));
    assert!(
        has_text(&mut sim, "The live collector stopped"),
        "a dead collector must be named on screen"
    );
    assert!(has_text(&mut sim, "panicked"), "with its cause");
}

/// A collector that could not start at all, and the gpuviewer binary missing entirely:
/// a clear failure line on the dashboard, never an endless "waiting".
#[test]
fn a_missing_or_unstartable_collector_is_a_clear_error() {
    let db = db_for(DbCase::Missing, "nobin");
    for (feed, needle) in [
        (
            Feed::Failed("the gpuviewer binary was not found next to gpuviewer-gui".into()),
            "not found",
        ),
        (
            Feed::Failed("/x/gpuviewer: Permission denied (os error 13)".into()),
            "Permission denied",
        ),
    ] {
        for n in [0usize, 2] {
            let mut app = app_with(n, &db);
            let _ = app.update(Message::Feed(feed.clone()));
            let mut sim = simulator((1440.0, 980.0), view::view(&app));
            assert!(
                has_text(&mut sim, "Could not start the live collector"),
                "n={n}"
            );
            assert!(has_text(&mut sim, needle), "n={n}");
        }
    }
}
