//! Every screen rendered headlessly (iced_test's Simulator, tiny-skia) over the real mock
//! sims: a recording seeded through the real event engine + recorder, and a live model
//! folded from the same frames `gpuviewer --json` would print. Each test renders a full
//! snapshot and asserts the honesty affordances are on screen.
//!
//! README/site screenshots come from the same fixture, never drawn by hand:
//!
//! ```sh
//! ICED_TEST_BACKEND=tiny-skia cargo test -p gpuviewer-gui -- --ignored gui_screenshot_dump
//! ```
//!
//! writes `docs/assets/gui-{dashboard,process,timeline,overview}.png`.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gpuviewer_core::mock::MockBackend;
use gpuviewer_core::{EventEngine, GpuBackend, HostSample, StaticInfo};
use iced::{Settings, Theme};
use iced_test::selector::Candidate;
use iced_test::Simulator;

use crate::app::{App, ChildState, Message, Range, Screen};
use crate::cli::Options;
use crate::history::tests::{scratch, seed};
use crate::ledger::ProcKey;
use crate::settings::Settings as GuiSettings;
use crate::theme::ThemePref;
use crate::view;
use crate::view::widgets::{FONT_BYTES, SANS};
use crate::wire::{DeviceInfo, Frame, WireDevice};

const SIZE: (f32, f32) = (1440.0, 980.0);
/// A fixed, plausible wall clock (2026-06-10 ~14:00 UTC) — the fixture never reads now().
const T_END_GUESS: u64 = 1_781_100_000_000;

fn info_of(s: &StaticInfo) -> DeviceInfo {
    DeviceInfo {
        vendor: serde_json::to_value(s.vendor)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string)),
        backend: Some(s.backend.clone()),
        driver_version: s.driver_version.clone(),
        power_limit_mw: s.power_limit_mw,
        max_sm_clock_mhz: s.max_sm_clock_mhz,
        temp_slowdown_c: s.temp_slowdown_c,
        pcie_max_gen: s.pcie_max_gen,
        pcie_max_width: s.pcie_max_width,
        process_hint: s.process_hint.clone(),
        source_caveat: s.source_caveat.clone(),
    }
}

struct Fixture {
    db: PathBuf,
    /// Live frames + events, as the child would deliver them.
    lines: Vec<Message>,
    t_end: u64,
}

/// Build once per test binary: seeding hours of 1s ticks is the slow part.
fn fixture() -> &'static Fixture {
    static F: OnceLock<Fixture> = OnceLock::new();
    F.get_or_init(|| {
        // Live: a fresh sim run for >=20 minutes, stopped on a throttled tick of GPU0 (the
        // moment the "why it's slow" story is on screen); capped at an hour.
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
        let start = T_END_GUESS - 3_600_000;
        let mut lines = Vec::new();
        let mut t_end = start;
        for k in 0..3600u64 {
            let ts = start + k * 1000;
            let ticks = mock.tick_at(ts);
            let mut devices = Vec::new();
            for (id, s, procs) in &ticks {
                let info = infos.iter().find(|i| i.id == *id).unwrap();
                for e in engine.observe(
                    id,
                    s,
                    Some(procs.as_slice()),
                    info.mem_total_bytes,
                    info.temp_slowdown_c,
                ) {
                    lines.push(Message::Feed(crate::procs::Feed::Line(
                        crate::wire::Line::Event(Box::new(e)),
                    )));
                }
                devices.push(WireDevice {
                    id: id.clone(),
                    name: info.name.clone(),
                    mem_total_bytes: info.mem_total_bytes,
                    sample: Some(s.clone()),
                    processes: Some(procs.clone()),
                    info: Some(info_of(info)),
                });
            }
            let throttled = ticks[0].1.throttle.is_some_and(|t| t.any());
            lines.push(Message::Feed(crate::procs::Feed::Line(
                crate::wire::Line::Frame(Box::new(Frame {
                    ts_ms: ts,
                    devices,
                    host: Some(HostSample {
                        ts_ms: ts,
                        cpu_pct: Some(23.0 + (k % 7) as f32),
                        mem_used_bytes: Some(41 * (1 << 30)),
                        mem_total_bytes: Some(64 * (1 << 30)),
                    }),
                })),
            )));
            t_end = ts;
            // 25+ minutes in, stop on a throttled tick: the banner then has an onset to cite.
            if k >= 1500 && throttled {
                break;
            }
        }
        // The recording: the previous 6 hours with a 25-minute suspend hole.
        let db = scratch("snapshots");
        let from = t_end - 6 * 3_600_000;
        seed(
            &db,
            from,
            t_end,
            Some((t_end - 4 * 3_600_000, t_end - 4 * 3_600_000 + 25 * 60_000)),
        );
        Fixture { db, lines, t_end }
    })
}

/// The fixture app on `screen`, dark theme unless `light`.
fn app_on(screen: Screen, light: bool) -> App {
    let f = fixture();
    let opts = Options {
        mock: true,
        db: Some(f.db.clone()),
        ..Default::default()
    };
    let settings = GuiSettings {
        theme: if light {
            ThemePref::Light
        } else {
            ThemePref::Dark
        },
        ..Default::default()
    };
    let mut app = App::with(opts, settings);
    app.fixed_now = Some(f.t_end + 400);
    app.child = ChildState::Detached;
    app.open_db();
    for m in &f.lines {
        let _ = app.update(m.clone());
    }
    app.refresh_rec_status();
    let _ = app.update(Message::Range(Range::M15));
    match screen {
        Screen::Live => {}
        Screen::Overview | Screen::Timeline | Screen::Report | Screen::Settings => {
            let _ = app.update(Message::Nav(screen));
        }
        Screen::Replay => {
            // Rewind to the first recorded throttle onset on GPU0.
            let dev = app.model.devices[0].id.clone();
            let at = app
                .db
                .as_ref()
                .unwrap()
                .events(0, f.t_end)
                .into_iter()
                .find(|e| e.device == dev && e.kind == gpuviewer_core::EventKind::ThrottleStart)
                .map_or(f.t_end - 3_600_000, |e| e.ts_ms + 20_000);
            let _ = app.update(Message::Rewind(Some(dev), at));
        }
        Screen::Record => {
            // The training job on GPU0: the biggest VRAM holder.
            let d = &app.model.devices[0].id;
            let k: ProcKey = app
                .model
                .ledger
                .running(d)
                .max_by_key(|r| r.sample.mem_bytes.unwrap_or(0))
                .map(|r| r.key())
                .expect("a running process on GPU0");
            let _ = app.update(Message::SelectProc(k.clone()));
            let _ = app.update(Message::OpenProc(k));
        }
    }
    app
}

pub(crate) fn settings() -> Settings {
    Settings {
        fonts: FONT_BYTES
            .iter()
            .map(|b| std::borrow::Cow::Borrowed(*b))
            .collect(),
        default_font: SANS,
        antialiasing: true,
        ..Default::default()
    }
}

pub(crate) fn has_text(sim: &mut Simulator<'_, Message>, needle: &str) -> bool {
    let n = needle.to_string();
    sim.find(move |c: Candidate<'_>| match c {
        Candidate::Text { content, .. } if content.contains(n.as_str()) => Some(()),
        _ => None,
    })
    .is_ok()
}

/// Render `app`, assert every needle is on screen, and return the snapshot.
fn render(app: &App, needles: &[&str]) -> iced_test::simulator::Snapshot {
    let theme: Theme = app.pal().iced_theme();
    let mut sim = Simulator::with_size(settings(), SIZE, view::view(app));
    for n in needles {
        assert!(
            has_text(&mut sim, n),
            "{n:?} should be on the {:?} screen",
            app.screen
        );
    }
    sim.snapshot(&theme).expect("snapshot renders")
}

#[test]
fn dashboard_renders_the_story() {
    let app = app_on(Screen::Live, false);
    assert!(app.model.devices.len() == 3);
    let w = crate::why::assess(
        &app.model.devices[0],
        app.model.cadence_ms(),
        1000,
        app.settings.units,
    );
    assert_eq!(
        w.kind,
        crate::why::WhyKind::Throttle,
        "the fixture stops on a throttled tick"
    );
    render(
        &app,
        &[
            "Simulated data",
            "Why it's slow",
            "FACT",
            "Utilization",
            "SM clock",
            "PCIe link",
            "width not judged",
            "Running ·",
            "What happened",
            "Recording ·",
            "Closing this window keeps recording",
            "All GPUs overview",
        ],
    );
}

#[test]
fn dashboard_light_theme_and_other_devices() {
    let mut app = app_on(Screen::Live, true);
    assert!(!app.pal().dark);
    let _ = app.update(Message::SelectDevice(2));
    let _ = app.update(Message::Range(Range::H1));
    // The 1h range reaches past the live buffer into the recording.
    assert!(!app.range_cache.rows.is_empty());
    render(&app, &["Utilization", "VRAM", "Simulated data"]);
    let _ = app.update(Message::ProcTab(crate::app::ProcTab::Exited));
    render(&app, &["Recently exited"]);
}

#[test]
fn overview_lists_every_gpu() {
    let app = app_on(Screen::Overview, false);
    render(&app, &["All GPUs · 3", "utilization, last 5 min"]);
}

#[test]
fn replay_is_labeled_and_shows_recorded_rows() {
    let app = app_on(Screen::Replay, false);
    assert_eq!(app.screen, Screen::Replay);
    assert!(!app.replay.rows.is_empty());
    render(&app, &["REPLAY", "Back to live", "10s avg"]);
}

#[test]
fn replay_in_the_hole_says_nothing_was_recorded() {
    let mut app = app_on(Screen::Replay, false);
    let f = fixture();
    let _ = app.update(Message::ReplayAt(f.t_end - 4 * 3_600_000 + 12 * 60_000));
    render(
        &app,
        &["REPLAY", "Nothing recorded at", "not the GPU sitting idle"],
    );
}

#[test]
fn timeline_has_strips_and_the_event_lane() {
    let mut app = app_on(Screen::Timeline, false);
    let _ = app.update(Message::TlZoom(3));
    assert_eq!(app.timeline.strips.len(), 3);
    render(&app, &["Timeline", "Events", "12h", "not recorded"]);
}

#[test]
fn process_record_is_honest_about_energy_and_gaps() {
    let app = app_on(Screen::Record, false);
    let r = app.record.as_ref().unwrap();
    assert!(r.running);
    render(
        &app,
        &[
            "RUNNING",
            "Seen for",
            "Peak VRAM",
            "Device energy",
            "whole GPU",
            "Not recorded",
            "Rewind to",
            "Export .gpvr",
        ],
    );
}

#[test]
fn report_and_settings_render() {
    let mut app = app_on(Screen::Settings, false);
    render(
        &app,
        &[
            "Settings",
            "Keep recording in the tray",
            "Start recording at login",
        ],
    );
    // No gpuviewer binary in the test: the report says so instead of hanging.
    let _ = app.update(Message::Nav(Screen::Report));
    render(&app, &["Report", "could not be built"]);
}

#[test]
fn clicking_a_device_card_selects_it() {
    let app = app_on(Screen::Live, false);
    let mut sim = Simulator::with_size(settings(), SIZE, view::view(&app));
    let name = app.model.devices[1].name.clone();
    sim.click(crate::fmt::ellipsize(&name, 28).as_str())
        .expect("card name is clickable");
    let msgs: Vec<Message> = sim.into_messages().collect();
    assert!(
        msgs.iter().any(|m| matches!(m, Message::SelectDevice(1))),
        "{msgs:?}"
    );
}

/// Write the README/site screenshots. Ignored: run by hand (see the module docs).
#[test]
#[ignore = "writes docs/assets/gui-*.png"]
fn gui_screenshot_dump() {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/assets");
    let tmp = scratch("shots").with_file_name("");
    let shots = [
        ("gui-dashboard", app_on(Screen::Live, false)),
        ("gui-process", app_on(Screen::Record, false)),
        ("gui-timeline", {
            let mut a = app_on(Screen::Timeline, false);
            let _ = a.update(Message::TlZoom(2));
            a
        }),
        ("gui-overview", app_on(Screen::Overview, false)),
    ];
    for (name, app) in shots {
        let snap = render(&app, &[]);
        // matches_image writes `<stem>-<renderer>.png` when absent: render into scratch,
        // then move it to its stable name.
        let stem = tmp.join(format!("{name}.png"));
        assert!(snap.matches_image(&stem).unwrap());
        let written = std::fs::read_dir(&tmp)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .and_then(|f| f.to_str())
                    .is_some_and(|f| f.starts_with(&format!("{name}-")) && f.ends_with(".png"))
            })
            .expect("snapshot png");
        std::fs::copy(&written, out.join(format!("{name}.png"))).unwrap();
        eprintln!("wrote {}", out.join(format!("{name}.png")).display());
    }
}
