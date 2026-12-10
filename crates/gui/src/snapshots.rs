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

use crate::app::{App, ChildState, Message, Metric, Range, Screen};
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
        limits: s.limits.clone(),
        process_hint: s.process_hint.clone(),
        source_caveat: s.source_caveat.clone(),
    }
}

pub(crate) struct Fixture {
    pub(crate) db: PathBuf,
    /// Live frames + events, as the child would deliver them.
    pub(crate) lines: Vec<Message>,
    pub(crate) t_end: u64,
}

/// Build once per test binary: seeding hours of 1s ticks is the slow part.
pub(crate) fn fixture() -> &'static Fixture {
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
                    cadence_ms: Some(1000),
                    unmonitored: Vec::new(),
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
        // The default 0.3 story: the tray's child recorded it. The seed's own Recorder
        // left the generic "gpuviewer" holder note, which the rail and the pill read
        // as "a gpuviewer (the TUI) holds the lock" — true of the test, not the story.
        let mut holder = db.clone().into_os_string();
        holder.push(".lock.holder");
        std::fs::write(
            holder,
            format!("{}\npid 1\n", gpuviewer_history::store::TRAY_RECORDER),
        )
        .unwrap();
        Fixture { db, lines, t_end }
    })
}

/// The fixture app on `screen`, dark theme unless `light`.
pub(crate) fn app_on(screen: Screen, light: bool) -> App {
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

/// Every test simulator is built here. Construction creates the headless renderer, and
/// with the default (wgpu) backend two threads creating Vulkan instances at once crashed
/// the Vulkan loader (SIGSEGV in `vkEnumerateInstanceExtensionProperties` on an NVIDIA
/// host — the "flaky" GUI test binary). CI pins `ICED_TEST_BACKEND=tiny-skia` and never
/// hit it; local runs do. Only construction is serialized: rendering stays parallel.
pub(crate) fn simulator<'a>(
    size: impl Into<iced::Size>,
    element: impl Into<iced::Element<'a, Message>>,
) -> Simulator<'a, Message> {
    static RENDERER_INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = RENDERER_INIT.lock().unwrap_or_else(|e| e.into_inner());
    Simulator::with_size(settings(), size, element)
}

pub(crate) const SNAP_SIZE: (f32, f32) = SIZE;

pub(crate) fn has_text(sim: &mut Simulator<'_, Message>, needle: &str) -> bool {
    let n = needle.to_string();
    sim.find(move |c: Candidate<'_>| match c {
        Candidate::Text { content, .. } if content.contains(n.as_str()) => Some(()),
        _ => None,
    })
    .is_ok()
}

/// The RGBA pixels of a snapshot `(width, height, rgba)`. iced_test exposes them only
/// through `matches_image`, which writes a PNG when the file is absent — so write one to a
/// fresh scratch path and decode it.
pub(crate) fn pixels(snap: &iced_test::simulator::Snapshot) -> (u32, u32, Vec<u8>) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "gpv-gui-pixels-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(snap.matches_image(dir.join("shot.png")).unwrap());
    let png_path = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "png"))
        .expect("the snapshot PNG");
    let decoder = png::Decoder::new(std::io::BufReader::new(
        std::fs::File::open(&png_path).unwrap(),
    ));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    std::fs::remove_dir_all(&dir).ok();
    (info.width, info.height, buf)
}

/// Render `app`, assert every needle is on screen, and return the snapshot.
pub(crate) fn render(app: &App, needles: &[&str]) -> iced_test::simulator::Snapshot {
    let theme: Theme = app.pal().iced_theme();
    let mut sim = simulator(SIZE, view::view(app));
    for n in needles {
        assert!(
            has_text(&mut sim, n),
            "{n:?} should be on the {:?} screen",
            app.screen
        );
    }
    sim.snapshot(&theme).expect("snapshot renders")
}

/// Whether text exactly `needle` is drawn wholly inside a `w`×`h` viewport and not
/// clipped by any container — on screen, readable, not just present in the tree.
pub(crate) fn fully_visible(
    sim: &mut Simulator<'_, Message>,
    needle: &str,
    w: f32,
    h: f32,
) -> bool {
    let n = needle.to_string();
    sim.find(move |c: Candidate<'_>| match c {
        Candidate::Text {
            content,
            bounds,
            visible_bounds,
            ..
        } if content == n.as_str() => {
            let inside = bounds.x >= 0.0
                && bounds.y >= 0.0
                && bounds.x + bounds.width <= w + 0.5
                && bounds.y + bounds.height <= h + 0.5;
            let unclipped = visible_bounds
                .is_some_and(|v| v.width + 0.5 >= bounds.width && v.height + 0.5 >= bounds.height);
            (inside && unclipped).then_some(())
        }
        _ => None,
    })
    .is_ok()
}

/// The header at a phone-sized 320×240, a small 640×480 window, and 4K: every screen
/// button and the "Simulated data" honesty pill are on screen and unclipped — the narrow
/// layout stacks into two rows instead of pushing them off the right edge.
#[test]
fn header_fits_small_windows_and_4k() {
    for (w, h) in [(320.0, 240.0), (640.0, 480.0), (3840.0, 2160.0)] {
        let mut app = app_on(Screen::Live, false);
        app.win_w = w;
        let theme: Theme = app.pal().iced_theme();
        let mut sim = simulator((w, h), view::view(&app));
        for needle in ["Live", "Timeline", "Replay", "Report", "Simulated data"] {
            assert!(
                fully_visible(&mut sim, needle, w, h),
                "{needle:?} clipped or off-screen at {w}x{h}"
            );
        }
        sim.snapshot(&theme).expect("renders at this size");
    }
}

/// Keyboard: Ctrl+1-4 switch screens (bare digits pick a GPU, as in the TUI), `t` the
/// timeline, `o` the overview, Ctrl+, Settings; `?` opens the shortcut list (rendered
/// from the same table the handlers use) and Esc closes it.
#[test]
fn keyboard_shortcuts_navigate_and_list_themselves() {
    use iced::keyboard::{key::Named, Key, Modifiers};
    let mut app = app_on(Screen::Live, false);
    let ch = |c: &str| Message::Key(Key::Character(c.into()));
    let ctrl = |c: &str| crate::app::shortcut(Key::Character(c.into()), Modifiers::COMMAND);
    let _ = app.update(ctrl("2"));
    assert_eq!(app.screen, Screen::Timeline);
    let _ = app.update(ctrl("4"));
    assert_eq!(app.screen, Screen::Report);
    let _ = app.update(ctrl("1"));
    assert_eq!(app.screen, Screen::Live);
    // A bare digit selects that GPU and stays on the dashboard.
    let _ = app.update(ch("2"));
    assert_eq!((app.screen, app.sel), (Screen::Live, 2));
    let _ = app.update(ch("9"));
    assert_eq!(app.sel, 2, "no GPU 9: nothing changes");
    let _ = app.update(ch("0"));
    assert_eq!(app.sel, 0);
    let _ = app.update(ch("t"));
    assert_eq!(app.screen, Screen::Timeline);
    let _ = app.update(Message::Key(Key::Named(Named::Escape)));
    let _ = app.update(crate::app::shortcut(
        Key::Character(",".into()),
        // The platform command key: Cmd on macOS, Ctrl elsewhere (what `command()` reads).
        Modifiers::COMMAND,
    ));
    assert_eq!(app.screen, Screen::Settings);
    let _ = app.update(Message::Key(Key::Named(Named::Escape)));
    let _ = app.update(ch("?"));
    assert!(app.shortcuts_open);
    // Modal: a screen key does nothing while the list is open.
    let _ = app.update(ctrl("2"));
    assert_ne!(app.screen, Screen::Timeline);
    render(
        &app,
        &[
            "Keyboard shortcuts",
            "Ctrl+,  (Cmd+, on macOS)",
            "Esc or ? closes this",
        ],
    );
    let _ = app.update(Message::Key(Key::Named(Named::Escape)));
    assert!(!app.shortcuts_open);
}

/// The fixture's last live frame, cloned for a test to vary.
pub(crate) fn last_frame() -> Frame {
    fixture()
        .lines
        .iter()
        .rev()
        .find_map(|m| match m {
            Message::Feed(crate::procs::Feed::Line(crate::wire::Line::Frame(f))) => {
                Some((**f).clone())
            }
            _ => None,
        })
        .expect("the fixture has frames")
}

/// The honesty affordances, each rendered: an unread reading is "—" (never 0), a list
/// cut off says "+N more", a silent collector tags the header STALE, and a lost device's
/// readings say "LOST · frozen".
#[test]
fn honesty_affordances_render() {
    let mut app = app_on(Screen::Live, false);
    let mut f = last_frame();
    f.ts_ms += 1_000;
    let dev = &mut f.devices[0];
    let s = dev.sample.as_mut().unwrap();
    s.ts_ms = f.ts_ms;
    s.temp_c = None; // unread → "—"
    let mut procs = dev.processes.clone().unwrap();
    for k in 0..20u32 {
        procs.push(gpuviewer_core::ProcessSample {
            pid: 60_000 + k,
            name: format!("worker{k}"),
            kind: gpuviewer_core::ProcessKind::Compute,
            mem_bytes: Some(256 << 20),
            ..Default::default()
        });
    }
    dev.processes = Some(procs);
    let ts = f.ts_ms;
    let _ = app.update(Message::Feed(crate::procs::Feed::Line(
        crate::wire::Line::Frame(Box::new(f)),
    )));
    app.fixed_now = Some(ts + 200);
    let theme: Theme = app.pal().iced_theme();
    {
        let mut sim = simulator(SIZE, view::view(&app));
        assert!(
            has_text(&mut sim, "more — narrow with the filter"),
            "+N more"
        );
        // The Temperature legend chip's value is the dash, with the reason on hover.
        assert!(has_text(&mut sim, "—"), "unread temperature renders —");
        assert!(!has_text(&mut sim, "STALE"), "fresh data is not tagged");
        sim.snapshot(&theme).unwrap();
    }
    // The collector goes quiet for two minutes: the header says STALE.
    app.fixed_now = Some(ts + 120_000);
    {
        let mut sim = simulator(SIZE, view::view(&app));
        assert!(has_text(&mut sim, "STALE"), "a silent collector is tagged");
    }
    // The device is declared lost: every reading is marked frozen.
    app.fixed_now = Some(ts + 200);
    app.model.devices[0].lost_since = Some(ts);
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(
        has_text(&mut sim, "LOST · frozen"),
        "lost readings are frozen, and say so"
    );
}

#[test]
fn dashboard_renders_the_story() {
    let mut app = app_on(Screen::Live, false);
    // The rail's note follows the tray launch (checklist2_tests covers every outcome):
    // here the tray started, so the window says closing it keeps recording.
    app.tray = Some(crate::procs::TrayLaunch::Started);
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
            // The why pill on the chart, with its provenance chip.
            "Thermal throttling since",
            "FACT",
            "Rewind to onset →",
            // Legend-as-readings: labels with their live context.
            "Util",
            "duty cycle",
            "SM clock",
            "PCIe",
            "width not judged",
            // The sparkline strip.
            "Power vs limit",
            "Temperature",
            "Fan",
            // The drawer, open by default, with its summary line.
            "Processes & events",
            "events in range",
            "Running ·",
            "What happened",
            "Recording ·",
            "Closing this window keeps recording",
            "All GPUs overview",
        ],
    );
}

/// The legend chips are the readings AND the series switches; the sparklines promote.
#[test]
fn legend_chips_toggle_and_sparklines_promote() {
    let mut app = app_on(Screen::Live, false);
    let mut sim = simulator(SIZE, view::view(&app));
    sim.click("Power").expect("the Power chip is clickable");
    sim.click("Temperature")
        .expect("the temperature sparkline is clickable");
    let msgs: Vec<Message> = sim.into_messages().collect();
    assert!(
        msgs.iter()
            .any(|m| matches!(m, Message::ToggleSeries(Metric::Power))),
        "{msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| matches!(m, Message::Promote(Metric::Temp))),
        "{msgs:?}"
    );
    for m in msgs {
        let _ = app.update(m);
    }
    // Promote wins: the main chart now plots temperature only.
    assert_eq!(app.shown.sole(), Some(Metric::Temp));
    render(&app, &["Temp", "slowdown"]);
    // Promoting it again brings every series back.
    let _ = app.update(Message::Promote(Metric::Temp));
    assert_eq!(app.shown, crate::app::Shown::all());
    let _ = app.update(Message::Promote(Metric::Temp));
    let _ = app.update(Message::ToggleSeries(Metric::Temp));
    render(&app, &["Util"]);
}

/// The device rail: collapsed by the chevron (and persisted), or automatically on a
/// narrow window — chips, util and status dots instead of full cards.
#[test]
fn the_device_rail_collapses() {
    let mut app = app_on(Screen::Live, false);
    let name = crate::fmt::ellipsize(&app.model.devices[1].name, 24);
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(&mut sim, &name), "expanded: full cards");
    drop(sim);
    let _ = app.update(Message::ToggleRail { narrow: false });
    assert!(app.settings.rail_collapsed, "the choice is a setting");
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(!has_text(&mut sim, &name), "collapsed: no names");
    assert!(!has_text(&mut sim, "Closing this window keeps recording"));
    assert!(has_text(&mut sim, "All"), "the overview stays reachable");
    drop(sim);
    let _ = app.update(Message::ToggleRail { narrow: false });
    // A narrow window collapses it without touching the setting.
    let mut sim = simulator((820.0, 700.0), view::view(&app));
    assert!(!has_text(&mut sim, &name), "auto-collapsed below 900 px");
    sim.snapshot(&app.pal().iced_theme())
        .expect("narrow renders");
    drop(sim);
    let _ = app.update(Message::ToggleRail { narrow: true });
    assert!(!app.settings.rail_collapsed && app.rail_narrow_open);
    let mut sim = simulator((820.0, 700.0), view::view(&app));
    assert!(
        has_text(&mut sim, &name),
        "opened by hand on a narrow window"
    );
}

/// Clicking a card in the collapsed rail selects that GPU AND expands the rail — both
/// for the saved setting (wide window) and the narrow-window auto-collapse — and the
/// collapsed card really is wired to that message.
#[test]
fn a_collapsed_rail_card_opens_the_rail_on_its_device() {
    let mut app = app_on(Screen::Live, false);
    let name = crate::fmt::ellipsize(&app.model.devices[1].name, 24);
    let _ = app.update(Message::ToggleRail { narrow: false });
    assert!(app.settings.rail_collapsed);
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(!has_text(&mut sim, &name), "collapsed: no names");
    drop(sim);
    let _ = app.update(Message::OpenDevice {
        idx: 1,
        narrow: false,
    });
    assert!(
        !app.settings.rail_collapsed,
        "the rail is expanded (and saved)"
    );
    assert_eq!(app.sel, 1, "and the clicked GPU is selected");
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(&mut sim, &name), "full cards again");
    drop(sim);
    // Narrow window: opens for this session, the saved setting is untouched.
    let _ = app.update(Message::OpenDevice {
        idx: 0,
        narrow: true,
    });
    assert!(app.rail_narrow_open && !app.settings.rail_collapsed);
    assert_eq!(app.sel, 0);
    let mut sim = simulator((820.0, 700.0), view::view(&app));
    assert!(has_text(&mut sim, &name), "opened on a narrow window");
}

/// The bottom drawer closes to its summary line.
#[test]
fn the_drawer_collapses_to_a_summary() {
    let mut app = app_on(Screen::Live, false);
    let _ = app.update(Message::ToggleDrawer { small: false });
    assert!(!app.settings.drawer_open);
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(&mut sim, "Processes & events"));
    let d = crate::view::dashboard::live(&app);
    let summary = crate::view::dashboard::drawer_summary(&app, &d);
    assert!(
        summary.contains(" running · ") && summary.ends_with("events in range"),
        "{summary}"
    );
    assert!(has_text(&mut sim, &summary), "{summary}");
    assert!(!has_text(&mut sim, "What happened"), "closed");
}

/// Review regression: with "Keep recording in the tray" Off, Settings said this window
/// records and recording stops when it closes — false while a tray still runs and
/// records. It now says the tray is still recording and offers to quit it.
#[test]
fn settings_tell_the_truth_about_a_running_tray() {
    let mut app = app_on(Screen::Settings, false);
    app.settings.keep_tray = false;
    // This window's own collector is the recorder here (it announced its recording):
    // the fixture's tray holder note would otherwise name gpuviewer-tray as the one
    // writing the database (`App::foreign_recorder`), which Settings now says instead.
    app.model.child_recording = crate::live::ChildRecording::Recording;
    app.refresh_rec_status();
    let lock = scratch("tray-running").with_file_name("gpuviewer-tray.lock");
    app.tray_lock = Some(lock.clone());
    app.probe_tray();
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(&mut sim, "recording stops when the window"));
    assert!(!has_text(&mut sim, "still running"));
    drop(sim);
    let held = crate::trayctl::hold(&lock, 4242);
    app.probe_tray();
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(&mut sim, "still running and keeps recording"));
    assert!(!has_text(&mut sim, "recording stops when the window"));
    if crate::trayctl::CAN_QUIT {
        sim.click("Quit gpuviewer-tray").expect("a quit button");
        assert!(sim.into_messages().any(|m| matches!(m, Message::QuitTray)));
    } else {
        assert!(has_text(&mut sim, "tray icon menu"));
        drop(sim);
    }
    let _ = app.update(Message::Nav(Screen::Live));
    assert!(crate::view::dashboard::recording_note(&app).contains("still running"));
    drop(held);
}

/// Checklist cycle 2: with "Keep recording in the tray" on, the rail promised "Closing
/// this window keeps recording in the tray" even when the running tray records ANOTHER
/// database (`gpuviewer-gui --mock --db history-demo.db` beside the mock tray recording
/// `history-mock.db`): the window ran a `--no-persist` child and nothing recorded. The
/// note now follows the database's own recording state, like the header pill.
#[test]
fn the_rail_note_never_promises_a_tray_that_records_another_db() {
    use crate::app::RecStatus;
    use crate::view::dashboard::recording_note;
    let mut app = app_on(Screen::Live, false);
    assert!(app.tray_owns_recording());
    // Hours after the fixture's last row; the tray answered for another database.
    app.fixed_now = Some(fixture().t_end + 3 * 3_600_000);
    let why = "gpuviewer-tray records /x/history-mock.db; this window reads /y/history-demo.db";
    let _ = app.update(Message::Feed(crate::procs::Feed::Source(
        crate::livesource::LiveSource::Own { why: why.into() },
    )));
    assert!(matches!(app.rec, RecStatus::Off(_)), "{:?}", app.rec);
    let note = recording_note(&app);
    assert!(!note.contains("keeps recording in the tray"), "{note}");
    assert!(
        note.contains("Nothing is recording this database"),
        "{note}"
    );
    assert!(note.contains("history-mock.db"), "{note}");
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(&mut sim, &note), "the rail shows it");
    drop(sim);
    // Rows landing, written by the tray: the promise is true.
    app.rec = RecStatus::Recording {
        kept_ms: 60_000,
        holder: Some(gpuviewer_history::store::TRAY_RECORDER.into()),
    };
    assert!(recording_note(&app).contains("keeps recording in the tray"));
    // Written by a TUI that won the lock first: named, and no tray promise.
    app.rec = RecStatus::Recording {
        kept_ms: 60_000,
        holder: Some("gpuviewer".into()),
    };
    let note = recording_note(&app);
    assert!(
        note.starts_with("gpuviewer is recording this database"),
        "{note}"
    );
    assert!(!note.contains("in the tray"), "{note}");
    // Nothing landed yet and we do not stream from the tray: no promise either.
    app.rec = RecStatus::Paused("starting — no rows recorded yet".into());
    assert!(!recording_note(&app).contains("keeps recording in the tray"));
    app.live_source = Some(crate::livesource::LiveSource::Tray {
        pid: Some(7),
        interval_ms: None,
    });
    assert!(recording_note(&app).contains("keeps recording in the tray"));
}

/// Checklist cycle 2: on the default path (the tray's re-broadcast) a GPU NVML counts
/// but cannot open vanished from the GUI — no device entry, and the launch warning only
/// ever went to a child's stderr. The stream's `unmonitored` list is named in the rail
/// and on the overview with its observed cause; a hostile cause is cleaned like every
/// other wire string; a list longer than the rail shows says "+N more".
#[test]
fn a_gpu_that_could_not_be_opened_is_named_not_dropped() {
    let mut app = app_on(Screen::Live, false);
    let cause = "unavailable: NVML counts 1 NVIDIA GPU but could not open it (index 0: \
                 Unknown Error (NVML_ERROR_UNKNOWN = 999))";
    // Through the real decoder: a bidi override and a newline in the cause are stripped.
    let v = serde_json::to_value(serde_json::json!({
        "v": 1, "type": "frame", "ts_ms": 1, "devices": [], "host": null, "cadence_ms": 1000,
        "unmonitored": [{"backend": "nvidia", "reason": format!("{cause}\u{202e}\nGPU9"), "backend_failed": true}],
    }))
    .unwrap();
    let crate::wire::Line::Frame(wire) = crate::wire::parse_line(&v.to_string()) else {
        panic!("a frame");
    };
    assert!(!wire.unmonitored[0].reason.contains(['\u{202e}', '\n']));
    let mut f = last_frame();
    f.unmonitored = wire.unmonitored.clone();
    f.unmonitored[0].reason = cause.into();
    let _ = app.update(Message::Feed(crate::procs::Feed::Line(
        crate::wire::Line::Frame(Box::new(f.clone())),
    )));
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(
        has_text(&mut sim, "NVIDIA — not monitored"),
        "the rail names it"
    );
    assert!(
        has_text(&mut sim, "NVML_ERROR_UNKNOWN = 999"),
        "with its cause"
    );
    drop(sim);
    let _ = app.update(Message::Nav(Screen::Overview));
    let mut sim = simulator(SIZE, view::view(&app));
    let n = app.model.devices.len();
    assert!(has_text(
        &mut sim,
        &format!("All GPUs · {n} (+1 not monitored)")
    ));
    assert!(has_text(&mut sim, "NVIDIA — not monitored"));
    drop(sim);
    // A board an initialized backend could not open says so, and a long list is counted.
    f.unmonitored = (0..6)
        .map(|i| gpuviewer_core::Unmonitored {
            backend: "nvidia".into(),
            reason: format!("NVIDIA GPU index {i} could not be opened"),
            backend_failed: false,
        })
        .collect();
    let _ = app.update(Message::Feed(crate::procs::Feed::Line(
        crate::wire::Line::Frame(Box::new(f.clone())),
    )));
    let _ = app.update(Message::Nav(Screen::Live));
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(
        &mut sim,
        "NVIDIA GPU present — could not be opened"
    ));
    assert!(has_text(&mut sim, "+2 more not monitored"));
    drop(sim);
    // A frame without the field (an older binary, or the board recovered): gone.
    f.unmonitored.clear();
    let _ = app.update(Message::Feed(crate::procs::Feed::Line(
        crate::wire::Line::Frame(Box::new(f)),
    )));
    assert!(crate::view::dashboard::unmonitored_cards(&app, false).is_none());
}

#[test]
fn dashboard_light_theme_and_other_devices() {
    let mut app = app_on(Screen::Live, true);
    assert!(!app.pal().dark);
    let _ = app.update(Message::SelectDevice(2));
    let _ = app.update(Message::Range(Range::H1));
    // The 1h range reaches past the live buffer into the recording.
    assert!(!app.range_cache.rows.is_empty());
    render(&app, &["Util", "VRAM", "Simulated data"]);
    let _ = app.update(Message::ProcTab(crate::app::ProcTab::Exited));
    render(&app, &["Left the GPU"]);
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
    render(
        &app,
        &["REPLAY", "Back to live", "10s avg", "Processes & events"],
    );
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
    let mut sim = simulator(SIZE, view::view(&app));
    let name = app.model.devices[1].name.clone();
    sim.click(crate::fmt::ellipsize(&name, 24).as_str())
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

/// The header brand is the REAL product mark (orange-rimmed dark plate, cyan stepped
/// waveform, orange playhead), not a generic glyph: all three mark colors are on screen.
#[test]
fn the_header_logo_is_the_product_mark() {
    use crate::icon::{CYAN, ORANGE, PLATE};
    let pal = crate::theme::Pal::DARK;
    let el = crate::view::widgets::icon(crate::view::widgets::Icon::Logo, 128.0, pal);
    let mut sim = simulator((128.0, 128.0), el);
    let snap = sim.snapshot(&pal.iced_theme()).unwrap();
    let (_, _, px) = pixels(&snap);
    let near = |c: [u8; 3]| {
        px.chunks(4)
            .any(|p| p[3] > 200 && (0..3).all(|k| (p[k] as i32 - c[k] as i32).abs() <= 6))
    };
    assert!(near(PLATE), "the dark plate");
    assert!(near(ORANGE), "the orange rim and playhead");
    assert!(near(CYAN), "the cyan waveform");
}

/// The About box: opened by the logo (Message::About), F1 and Settings; it shows the
/// version, author, license, the no-nvidia-smi note and every credited project; Esc and
/// a click outside close it.
#[test]
fn the_about_box_credits_everyone() {
    use iced::keyboard::{key::Named, Key};
    let mut app = app_on(Screen::Live, false);
    let _ = app.update(Message::About(true));
    assert!(app.about_open);
    let mut sim = simulator((1440.0, 2400.0), view::view(&app));
    for needle in [
        "gpuviewer",
        gpuviewer_ipc::about::AUTHOR,
        "Created by",
        "Built on these open-source projects — thank you",
        "iced",
        "SQLite",
        "Fira Sans, Fira Mono",
    ] {
        assert!(
            has_text(&mut sim, needle),
            "{needle} missing from the About box"
        );
    }
    for c in gpuviewer_ipc::about::CREDITS {
        assert!(has_text(&mut sim, c.name), "credit {} not shown", c.name);
    }
    drop(sim);
    // The × in the top-right corner closes it (no bottom Close button).
    let mut sim = simulator((1440.0, 2400.0), view::view(&app));
    assert!(has_text(&mut sim, "×"), "the corner close button");
    assert!(!has_text(&mut sim, "Close"), "no separate Close button");
    let _ = sim.click("×");
    let msgs: Vec<Message> = sim.into_messages().collect();
    assert!(
        msgs.iter().any(|m| matches!(m, Message::About(false))),
        "{msgs:?}"
    );
    let _ = app.update(Message::Key(Key::Named(Named::Escape)));
    assert!(!app.about_open, "Esc closes it");
    let _ = app.update(Message::Key(Key::Named(Named::F1)));
    assert!(app.about_open, "F1 opens it");
    let _ = app.update(Message::CloseOverlay);
    assert!(!app.about_open, "a click outside closes it");
    // Settings carries the entry too; a small window still renders (it scrolls).
    let app = app_on(Screen::Settings, false);
    let mut sim = simulator(SIZE, view::view(&app));
    assert!(has_text(&mut sim, "About & credits"));
    drop(sim);
    let mut app = app_on(Screen::Live, false);
    let _ = app.update(Message::About(true));
    let mut sim = simulator((320.0, 240.0), view::view(&app));
    sim.snapshot(&app.pal().iced_theme())
        .expect("renders at 320x240");
}

/// The About links only ever hand fixed https URLs to the system opener.
#[test]
fn the_url_opener_refuses_anything_but_https() {
    assert!(crate::procs::open_url("file:///etc/passwd").is_err());
    assert!(crate::procs::open_url("https://x \"; rm -rf ~").is_err());
    assert!(crate::procs::open_url("javascript:alert(1)").is_err());
}

/// Cycle-2 grading (row 7, first run): a recording younger than ten minutes (or empty)
/// says so on the timeline and in replay — since when, and `gpuviewer demo` for example
/// history — instead of an unexplained near-empty screen. An older recording shows no
/// note (the fixture at its own clock).
#[test]
fn a_young_recording_says_so_on_the_timeline_and_in_replay() {
    let mut app = app_on(Screen::Timeline, false);
    assert!(
        app.young_history_note(app.timeline.span).is_none(),
        "hours of history: no note"
    );
    let (a, _) = app.timeline.span.expect("the fixture recorded");
    app.fixed_now = Some(a + 90_000);
    let _ = app.update(Message::Nav(Screen::Timeline));
    let note = app.young_history_note(app.timeline.span).expect("young");
    assert!(note.starts_with("Recorded since "), "{note}");
    assert!(note.contains("Run `gpuviewer demo`"), "{note}");
    render(&app, &["Timeline", "Recorded since", "gpuviewer demo"]);
    // Replay, same recording, same clock.
    let _ = app.update(Message::Nav(Screen::Replay));
    render(&app, &["REPLAY", "Recorded since", "gpuviewer demo"]);
    // Nothing recorded at all.
    let mut app = app_on(Screen::Timeline, false);
    app.timeline.span = None;
    render(&app, &["Nothing recorded yet", "gpuviewer demo"]);
}
