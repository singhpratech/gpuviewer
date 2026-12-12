//! Checklist cycle-2 regressions for the GUI: what a real window showed that one-frame
//! offscreen snapshots could not — overlays corrupted by the CPU renderer's partial
//! redraws, the replay hero's absence reasons, a live click that rewound, a clipped
//! reference label, and a rail note that claimed a recorder that never started.

use gpuviewer_core::DeviceId;
use iced::{Rectangle, Size};
use iced_test::runtime::user_interface::{self, UserInterface};
use iced_tiny_skia::graphics::damage;

use crate::app::{App, ChildState, Message, Metric, Screen};
use crate::snapshots::{fixture, has_text, simulator, SNAP_SIZE};
use crate::view;

// ------------------------------------------------------------------------------------
// The CPU renderer's partial redraws (iced_tiny_skia's damage tracking)
// ------------------------------------------------------------------------------------

/// Presents frames through iced_tiny_skia's own partial-redraw path, the way its window
/// compositor does (`iced_tiny_skia::window::compositor::present`): the new frame's
/// layers are diffed against the previous frame's, the damage grouped, and ONLY the
/// damage is redrawn into the SAME persistent buffer. iced_test's snapshots always draw
/// the whole frame into a fresh buffer and cannot see what this path leaves behind.
struct DamagePresenter {
    w: u32,
    h: u32,
    scale: f32,
    persistent: tiny_skia::Pixmap,
    mask: tiny_skia::Mask,
    last: Option<Vec<iced_tiny_skia::Layer>>,
    /// One renderer and widget cache for every frame, as in the window (glyph caches).
    renderer: iced::Renderer,
    cache: user_interface::Cache,
    /// Per frame: view+layout+record ms, partial draw ms, whole draw ms, damaged share.
    times: Vec<[f64; 4]>,
    /// Use the window's own background (`App::window_style`), as main.rs does — a
    /// changed background makes the compositor redraw the whole window. `false` = the
    /// theme's fixed one: every redraw partial (what hover-only redraws get).
    window_rule: bool,
    last_bg: Option<iced::Color>,
}

impl DamagePresenter {
    fn new(w: u32, h: u32, scale: f32, window_rule: bool) -> Self {
        Self {
            window_rule,
            last_bg: None,
            w,
            h,
            scale,
            persistent: tiny_skia::Pixmap::new(w, h).unwrap(),
            mask: tiny_skia::Mask::new(w, h).unwrap(),
            last: None,
            renderer: iced::Renderer::Secondary(iced_tiny_skia::Renderer::new(
                view::widgets::SANS,
                iced::Pixels(16.0),
            )),
            cache: user_interface::Cache::default(),
            times: Vec::new(),
        }
    }

    fn logical(&self) -> Size {
        Size::new(self.w as f32 / self.scale, self.h as f32 / self.scale)
    }

    /// Present `app` once. Returns `(partial, full)`: the persistent buffer after the
    /// damage-only redraw, and the same frame drawn whole into a fresh buffer.
    fn present(&mut self, app: &App) -> (Vec<u8>, Vec<u8>) {
        self.present_with(app, iced::mouse::Cursor::Unavailable, &[])
    }

    /// [`Self::present`] after delivering `events` (pointer moves) to the widget tree
    /// with the pointer at `cursor` — what a hover-only redraw does in the window: widget
    /// state changes (the chart's crosshair), the app does not.
    fn present_with(
        &mut self,
        app: &App,
        cursor: iced::mouse::Cursor,
        events: &[iced::Event],
    ) -> (Vec<u8>, Vec<u8>) {
        let theme = app.pal().iced_theme();
        let base = iced::theme::Base::base(&theme);
        let logical = self.logical();
        let t0 = std::time::Instant::now();
        let renderer = &mut self.renderer;
        let mut ui = UserInterface::build(
            view::view(app),
            logical,
            std::mem::take(&mut self.cache),
            renderer,
        );
        if !events.is_empty() {
            let mut messages = Vec::new();
            let _ = ui.update(
                events,
                cursor,
                renderer,
                &mut iced_test::runtime::core::clipboard::Null,
                &mut messages,
            );
        }
        ui.draw(
            renderer,
            &theme,
            &iced_tiny_skia::core::renderer::Style {
                text_color: base.text_color,
            },
            cursor,
        );
        self.cache = ui.into_cache();
        let iced::Renderer::Secondary(ts) = renderer else {
            unreachable!("built as the tiny-skia renderer")
        };
        let viewport = iced_tiny_skia::graphics::Viewport::with_physical_size(
            Size::new(self.w, self.h),
            self.scale,
        );
        let whole = Rectangle::with_size(logical);
        let layers = ts.layers().to_vec();
        let bg = if self.window_rule {
            app.window_style(&theme).background_color
        } else {
            base.background_color
        };
        // The compositor's rule: no previous frame, or a changed background = whole.
        let regions = match self.last.as_ref().filter(|_| self.last_bg == Some(bg)) {
            Some(last) => damage::diff(
                last,
                &layers,
                |l| vec![l.bounds],
                iced_tiny_skia::Layer::damage,
            ),
            None => vec![whole],
        };
        let regions = damage::group(regions, whole);
        self.last_bg = Some(bg);
        let t1 = std::time::Instant::now();
        if !regions.is_empty() {
            ts.draw(
                &mut self.persistent.as_mut(),
                &mut self.mask,
                &viewport,
                &regions,
                bg,
            );
        }
        let t2 = std::time::Instant::now();
        self.last = Some(layers);
        let mut fresh = tiny_skia::Pixmap::new(self.w, self.h).unwrap();
        ts.draw(&mut fresh.as_mut(), &mut self.mask, &viewport, &[whole], bg);
        let t3 = std::time::Instant::now();
        let area: f32 = regions.iter().map(|r| r.area()).sum::<f32>() / whole.area();
        self.times.push([
            (t1 - t0).as_secs_f64() * 1e3,
            (t2 - t1).as_secs_f64() * 1e3,
            (t3 - t2).as_secs_f64() * 1e3,
            f64::from(area),
        ]);
        (self.persistent.data().to_vec(), fresh.data().to_vec())
    }
}

/// Pixels whose colour differs by more than a rounding step in any channel.
fn differing(a: &[u8], b: &[u8]) -> usize {
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0)
        .filter(|(x, y)| x.iter().zip(y.iter()).any(|(p, q)| p.abs_diff(*q) > 3))
        .count()
}

/// The frame's timestamp, when `m` is a live frame.
fn frame_ts(m: &Message) -> Option<u64> {
    match m {
        Message::Feed(crate::procs::Feed::Line(crate::wire::Line::Frame(fr))) => Some(fr.ts_ms),
        _ => None,
    }
}

/// The fixture's live app on Live, fed all but the last `held` live frames; returns the
/// lines it held back (the caller feeds them, presenting after each frame).
fn live_app_holding(held: usize) -> (App, Vec<Message>) {
    let f = fixture();
    let frames: Vec<usize> = f
        .lines
        .iter()
        .enumerate()
        .filter(|(_, m)| frame_ts(m).is_some())
        .map(|(i, _)| i)
        .collect();
    let split = frames[frames.len() - held];
    let opts = crate::cli::Options {
        mock: true,
        db: Some(f.db.clone()),
        ..Default::default()
    };
    let settings = crate::settings::Settings {
        theme: crate::theme::ThemePref::Dark,
        ..Default::default()
    };
    let mut app = App::with(opts, settings);
    app.child = ChildState::Detached;
    app.open_db();
    for m in &f.lines[..split] {
        let _ = app.update(m.clone());
    }
    let last = f.lines[..split].iter().rev().find_map(frame_ts);
    app.fixed_now = Some(last.unwrap_or(f.t_end) + 400);
    app.refresh_rec_status();
    (app, f.lines[split..].to_vec())
}

/// Feed `rest` one live frame at a time, presenting after each, and return the most
/// pixels by which the window ever differed from a whole redraw of the same frame (and
/// the frame count). `window_rule`: the background as main.rs sets it (see
/// [`DamagePresenter`]).
fn worst_partial_redraw(
    mut app: App,
    rest: Vec<Message>,
    scale: f32,
    window_rule: bool,
) -> (usize, usize, usize) {
    let (w, h) = ((1100.0 * scale) as u32, (720.0 * scale) as u32);
    app.win_w = 1100.0;
    let mut p = DamagePresenter::new(w, h, scale, window_rule);
    let (first, full) = p.present(&app);
    assert_eq!(
        differing(&first, &full),
        0,
        "the first frame is drawn whole"
    );
    let (mut frames, mut worst) = (0, 0);
    for m in rest {
        let ts = frame_ts(&m);
        if let Some(ts) = ts {
            app.fixed_now = Some(ts + 400);
        }
        let _ = app.update(m);
        if ts.is_none() {
            continue;
        }
        frames += 1;
        let (partial, full) = p.present(&app);
        worst = worst.max(differing(&partial, &full));
    }
    assert!(frames >= 10, "only {frames} live frames were presented");
    (worst, frames, (w * h) as usize)
}

/// Checklist 2.1 (seen on Xvfb, the tiny-skia renderer chosen automatically): the `?`
/// list, the About box and the Timeline banner went dark and patchy within seconds of
/// live redraws. iced_tiny_skia draws a quad's SHADOW with no clip mask
/// (`engine.rs` `draw_quad`: `draw_pixmap(…, None)`), so every partial redraw that
/// touched a dialog re-blended its shadow over pixels it had not cleared — the 50% shadow
/// inside the box compounding to black (561,812 of 792,000 pixels wrong after ONE live
/// frame under the `?` list, before the fix).
///
/// Now: (1) no style casts a shadow on tiny-skia (`theme::SHADOWS`); (2) the window's
/// background flips by a sub-pixel amount per live delivery, so the compositor redraws the WHOLE window for every live frame and what is
/// on screen equals a whole redraw exactly; (3) the partial path that hover-only redraws
/// still take is within a few pixels of it (strokes kept inside their canvas, icons
/// cached — what is left is glyph ink a pixel outside its text bounds, healed by the next
/// live frame).
#[test]
fn overlays_survive_partial_redraws_on_the_cpu_renderer() {
    type Open = fn(&mut App);
    let cases: [(&str, Open, f32); 3] = [
        (
            "the ? shortcut list",
            |a| {
                let _ = a.update(Message::Shortcuts(true));
            },
            1.0,
        ),
        (
            "the About box",
            |a| {
                let _ = a.update(Message::About(true));
            },
            2.0,
        ),
        ("the live dashboard", |_| {}, 2.0),
    ];
    for (what, open, scale) in cases {
        let (mut app, rest) = live_app_holding(12);
        open(&mut app);
        let (worst, frames, _) = worst_partial_redraw(app, rest, scale, true);
        assert_eq!(
            worst, 0,
            "{what} at ×{scale}: over {frames} live frames the window differed from a \
             whole redraw in up to {worst} pixels"
        );
        let (mut app, rest) = live_app_holding(12);
        open(&mut app);
        let (worst, frames, px) = worst_partial_redraw(app, rest, scale, false);
        assert!(
            worst * 10_000 <= px,
            "{what} at ×{scale}, partial redraws only: up to {worst} of {px} pixels wrong \
             over {frames} live frames (more than 0.01%)"
        );
    }
}

/// What one live frame costs the CPU renderer: view + layout, the partial redraw the
/// window really does, and a whole redraw, at 1440×940 ×1 and ×2 (4K auto-DPI) over the
/// busy mock. A measurement, not a gate (wall clock):
/// `ICED_TEST_BACKEND=tiny-skia cargo test --release -p gpuviewer-gui -- --ignored bench_cpu_render --nocapture`
#[test]
#[ignore = "a measurement; run in --release"]
fn bench_cpu_render() {
    for scale in [1.0f32, 2.0] {
        let (mut app, rest) = live_app_holding(30);
        app.win_w = 1440.0;
        let mut p = DamagePresenter::new(
            (1440.0 * scale) as u32,
            (940.0 * scale) as u32,
            scale,
            false,
        );
        let _ = p.present(&app);
        for m in rest {
            let ts = frame_ts(&m);
            if let Some(ts) = ts {
                app.fixed_now = Some(ts + 400);
            }
            let _ = app.update(m);
            if ts.is_some() {
                let _ = p.present(&app);
            }
        }
        let t = &p.times[1..];
        let med = |k: usize| {
            let mut v: Vec<f64> = t.iter().map(|x| x[k]).collect();
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        eprintln!(
            "scale {scale}: {} frames; median view+layout {:.1} ms, partial redraw {:.1} ms \
             ({:.0}% of the window damaged), whole redraw {:.1} ms",
            t.len(),
            med(0),
            med(1),
            med(3) * 100.0,
            med(2)
        );
    }
}

/// On the CPU renderer (what this test binary draws as — `theme::SHADOWS`) no style
/// casts a shadow: tiny-skia cannot clip one (see above), so a shadow anywhere is a smear
/// waiting for the next partial redraw. A wgpu window keeps it (`theme` tests).
#[test]
fn no_style_casts_a_shadow() {
    for dark in [true, false] {
        let pal = crate::theme::Pal::for_dark(dark);
        let theme = pal.iced_theme();
        assert_eq!(pal.tooltip()(&theme).shadow.color.a, 0.0, "tooltip/dialog");
    }
}

// ------------------------------------------------------------------------------------
// 2.1: a reference label never cut by the plot's top edge
// ------------------------------------------------------------------------------------

/// At 320×240 the hero's "limit 450 W" label was cut in half at the plot's top edge: it
/// was always drawn above its line. Near the top it now goes below the line, and where
/// neither fits it is not drawn at all.
#[test]
fn a_reference_label_stays_inside_the_plot() {
    use crate::chart::{ref_label_top, REF_LABEL_H};
    let plot = Rectangle {
        x: 34.0,
        y: 4.0,
        width: 250.0,
        height: 60.0,
    };
    for y in [4.0f32, 6.0, 10.0, 19.0, 20.0, 30.0, 47.0, 49.0, 60.0, 64.0] {
        if let Some(top) = ref_label_top(y, plot) {
            assert!(top >= plot.y, "line at {y}: chip top {top} above the plot");
            assert!(
                top + REF_LABEL_H <= plot.y + plot.height,
                "line at {y}: chip bottom past the plot"
            );
            assert!(
                top + REF_LABEL_H <= y || top >= y,
                "line at {y}: the chip covers its own line"
            );
        }
    }
    // A line 2 px under the top (the 450 W limit at 320×240) keeps a label, below it.
    assert_eq!(ref_label_top(6.0, plot), Some(8.0));
    // Room above: unchanged (above the line).
    assert_eq!(ref_label_top(40.0, plot), Some(40.0 - 2.0 - REF_LABEL_H));
    // A plot too short for any label: none.
    let tiny = Rectangle {
        height: 14.0,
        ..plot
    };
    assert_eq!(ref_label_top(10.0, tiny), None);
}

// ------------------------------------------------------------------------------------
// 2.4: the replay hero gives the recorded GPU's own reason
// ------------------------------------------------------------------------------------

/// The Replay hero over a real i915 iGPU's rows said "Utilization is not reported by this
/// driver / VRAM use is not reported by this driver" — false (i915 reports util behind a
/// privilege wall, and an iGPU has no VRAM) — while the Timeline strip over the SAME rows
/// gave the observed causes. Both now say the same text.
#[test]
fn the_replay_hero_gives_the_timeline_reason_for_an_igpu() {
    use crate::grade3_tests::null_row;
    use crate::view::dashboard::{hero_empty_note, replay};
    let mut app = crate::polish_tests::igpu_app(30);
    let dev = app.model.devices[0].id.clone();
    let now = app.now();
    let rows: Vec<_> = (0..30)
        .map(|k| null_row(&dev, now - 300_000 + k * 10_000))
        .collect();
    app.replay.devices = vec![gpuviewer_history::store::DeviceRow {
        device_id: dev.clone(),
        name: "Intel UHD Graphics 620".into(),
        vendor: gpuviewer_core::Vendor::Intel,
        mem_total_bytes: None,
    }];
    app.replay.at = now - 120_000;
    app.replay.window = (now - 600_000, now);
    app.replay.tier = Some(gpuviewer_history::Tier::TenSec);
    app.replay.at_rows = vec![rows
        .iter()
        .rev()
        .find(|r| r.bucket_ms <= now - 120_000)
        .cloned()];
    app.replay.rows = rows.clone();
    app.screen = Screen::Replay;
    for m in [Metric::Power, Metric::Temp, Metric::Clock, Metric::Fan] {
        let _ = app.update(Message::ToggleSeries(m));
    }
    let d = replay(&app);
    assert!(d.recorded);
    let strip = view::timeline::strip_note(&app, &dev, &rows);
    for m in [Metric::Util, Metric::Vram] {
        let tr = d.track(m).expect("a track");
        assert!(
            strip.lines().any(|l| l == tr.empty),
            "{m:?}: the hero says {:?}, the Timeline says {strip:?}",
            tr.empty
        );
        assert!(
            !tr.empty.contains("not reported by this driver"),
            "{}",
            tr.empty
        );
    }
    let note = hero_empty_note(&app, &d, false);
    assert!(note.contains("fdinfo"), "the observed util cause: {note}");
    assert!(note.contains("no VRAM"), "the observed VRAM cause: {note}");
    assert!(!note.contains("this driver"), "{note}");
    // The "—" in the legend says the same as the chart.
    let util = d
        .readings
        .iter()
        .find(|r| r.metric == Some(Metric::Util))
        .unwrap();
    assert_eq!(util.why, d.track(Metric::Util).unwrap().empty);
    // On screen, too.
    let mut sim = simulator(SNAP_SIZE, view::view(&app));
    assert!(!has_text(&mut sim, "not reported by this driver"));
    drop(sim);

    // A recorded GPU that is not connected now: no cause is invented.
    let gone = DeviceId("0000:09:00.0".into());
    app.replay.devices[0].device_id = gone.clone();
    app.replay.rows = rows.iter().map(|r| null_row(&gone, r.bucket_ms)).collect();
    app.replay.at_rows = vec![app.replay.rows.last().cloned()];
    let d = replay(&app);
    let util = d.track(Metric::Util).unwrap();
    assert!(util.empty.contains("does not keep why"), "{}", util.empty);
    assert!(!util.empty.contains("driver"), "{}", util.empty);
}

// ------------------------------------------------------------------------------------
// 2.6: a click on the live chart engages it; only a dot rewinds
// ------------------------------------------------------------------------------------

/// On Live, ANY click in the plot rewound into Replay: a dot was hit-tested on x alone,
/// and with dozens of events nearly every x is within 6 px of one. Now a click in the
/// plot engages the chart (the "or click the chart first" hint: a plain wheel then
/// zooms), and only a click on a dot in the event lane rewinds ("click a dot").
#[test]
fn a_click_on_the_live_plot_engages_and_only_a_dot_rewinds() {
    use crate::chart::{Gesture, Marker, TimeChart};
    use iced::mouse::{self, Button, ScrollDelta};
    use iced::widget::canvas::Event;
    use iced::Point;
    let pal = crate::theme::Pal::for_dark(true);
    let mut c: TimeChart<Message> = TimeChart::new(0, 600_000, pal, crate::fmt::Units::default());
    c.axis = true;
    c.y_labels = true;
    // An event every 10 s: every x in the plot is within a few px of a dot.
    c.markers = (0..60)
        .map(|k| Marker {
            t: k * 10_000,
            color: pal.amber,
            label: format!("event {k}"),
        })
        .collect();
    c.on_marker = Some(Box::new(|t| Message::Rewind(None, t)));
    c.on_gesture = Some(Box::new(Message::Chart));
    let bounds = Rectangle {
        x: 0.0,
        y: 0.0,
        width: 600.0,
        height: 300.0,
    };
    let map = c.layout(bounds.size());
    let mut st = crate::chart::ChartState::default();
    let at = |p: Point| mouse::Cursor::Available(p);
    let click = |st: &mut crate::chart::ChartState, p: Point| {
        let _ = c.handle(
            st,
            &Event::Mouse(mouse::Event::ButtonPressed(Button::Left)),
            bounds,
            at(p),
        );
        c.handle(
            st,
            &Event::Mouse(mouse::Event::ButtonReleased(Button::Left)),
            bounds,
            at(p),
        )
    };
    // The empty middle of the plot, right above a dot.
    let mid = Point::new(map.x(300_000), map.plot.y + map.plot.height / 2.0);
    assert!(
        c.marker_hit(mid.x, mid.y, &map).is_none(),
        "the plot is not the event lane"
    );
    let out = click(&mut st, mid);
    let published = out.and_then(|a| a.into_inner().0);
    assert!(
        !matches!(published, Some(Message::Rewind(..))),
        "a plot click must not rewind: {published:?}"
    );
    // …and it engaged the chart: a plain wheel there now zooms.
    let wheel = c
        .handle(
            &mut st,
            &Event::Mouse(mouse::Event::WheelScrolled {
                delta: ScrollDelta::Lines { x: 0.0, y: 1.0 },
            }),
            bounds,
            at(mid),
        )
        .and_then(|a| a.into_inner().0);
    assert!(
        matches!(wheel, Some(Message::Chart(Gesture::Zoom { .. }))),
        "the hint's 'or click the chart first' holds on Live: {wheel:?}"
    );
    // A click ON the dot (the event lane under the plot) rewinds to that event.
    let mut st = crate::chart::ChartState::default();
    let dot = Point::new(map.x(300_000), map.plot.y + map.plot.height + 9.0);
    let out = click(&mut st, dot).and_then(|a| a.into_inner().0);
    assert!(
        matches!(out, Some(Message::Rewind(None, 300_000))),
        "a dot rewinds to its event: {out:?}"
    );
}

/// The live hero is wired as the caption says: dots rewind, the plot does not.
#[test]
fn the_live_hero_rewinds_only_from_dots() {
    let app = crate::snapshots::app_on(Screen::Live, false);
    let mut sim = simulator(SNAP_SIZE, view::view(&app));
    assert!(has_text(&mut sim, "click a dot to rewind"));
}

// ------------------------------------------------------------------------------------
// The rail note follows the tray launch, not the setting
// ------------------------------------------------------------------------------------

/// With gpuviewer-tray absent (`cargo install gpuviewer-gui` alone) or exiting at once
/// (no D-Bus), the pill said "Not recording" while the rail said "Closing this window
/// keeps recording in the tray": the note read the SETTING, never the launch outcome.
#[test]
fn the_rail_note_follows_the_tray_launch_outcome() {
    use crate::procs::TrayLaunch;
    let lock = crate::history::tests::scratch("rail-note").with_file_name("gpuviewer-tray.lock");
    let cases: [(TrayLaunch, &str); 4] = [
        (
            TrayLaunch::NotFound,
            "Not recording: gpuviewer-tray was not found",
        ),
        (
            TrayLaunch::Failed("exited at once (status 1): no D-Bus session bus".into()),
            "Not recording: gpuviewer-tray did not start (exited at once",
        ),
        (TrayLaunch::Started, "keeps recording in the tray"),
        (TrayLaunch::AlreadyRunning, "keeps recording in the tray"),
    ];
    for (launch, want) in cases {
        let mut app = crate::snapshots::app_on(Screen::Live, false);
        app.tray_lock = Some(lock.clone());
        let failed = matches!(launch, TrayLaunch::NotFound | TrayLaunch::Failed(_));
        // A launch that started (or found) a tray means one holds its instance lock —
        // the probe right after the launch reads it.
        let held = (!failed).then(|| crate::trayctl::hold(&lock, 4242));
        let _ = app.update(Message::TrayLaunched(launch.clone()));
        let note = view::dashboard::recording_note(&app);
        assert!(note.contains(want), "{launch:?}: {note}");
        if let Some(held) = held {
            // Checklist cycle 4: that tray has since exited (its lock is free) — its
            // rows still look fresh, but it records nothing: no claim.
            drop(held);
            let mut gone = crate::snapshots::app_on(Screen::Live, false);
            gone.tray_lock = Some(lock.clone());
            let _ = gone.update(Message::TrayLaunched(launch.clone()));
            let note = view::dashboard::recording_note(&gone);
            assert!(!note.contains(want), "{launch:?}, tray gone: {note}");
            assert!(
                matches!(gone.rec, crate::app::RecStatus::Off(_)),
                "{launch:?}, tray gone: {:?}",
                gone.rec
            );
        }
        let mut sim = simulator(SNAP_SIZE, view::view(&app));
        assert!(has_text(&mut sim, want), "{launch:?}: on screen");
        if failed {
            assert!(
                !has_text(&mut sim, "keeps recording in the tray"),
                "{launch:?}: no recorder claimed"
            );
            assert!(has_text(&mut sim, "live data only"));
        }
    }
    // Before the launch answers, with no row landed yet: neither claim.
    let mut app = crate::snapshots::app_on(Screen::Live, false);
    app.tray_lock = Some(lock);
    app.probe_tray();
    app.tray = None;
    app.rec = crate::app::RecStatus::Unknown;
    assert!(view::dashboard::recording_note(&app).starts_with("Starting gpuviewer-tray"));
    // …but fresh rows the tray wrote (its holder note) are the answer: it records.
    app.rec = crate::app::RecStatus::Recording {
        kept_ms: 60_000,
        holder: Some(gpuviewer_history::store::TRAY_RECORDER.into()),
    };
    assert!(view::dashboard::recording_note(&app).contains("keeps recording in the tray"));
}

/// Checklist cycle 3: with `--no-tray` and ANOTHER gpuviewer holding this database's
/// recording lock, the rail said "Recording runs in this window's collector (no tray): it
/// stops when the window closes" — false twice: our child lost the lock and records
/// nothing, and closing the window stops nothing. The header pill (lock-holder note +
/// fresh rows) was right. The rail and Settings now name the holder.
#[test]
fn the_no_tray_rail_note_names_a_foreign_lock_holder() {
    use crate::app::RecStatus;
    use crate::live::ChildRecording;
    let f = fixture();
    // A private copy: the holder note is written beside the db.
    let db = crate::history::tests::scratch("no-tray-holder");
    std::fs::copy(&f.db, &db).unwrap();
    let note_path = {
        let mut p = db.clone().into_os_string();
        p.push(".lock.holder");
        std::path::PathBuf::from(p)
    };
    std::fs::write(&note_path, "gpuviewer\npid 4242\n").unwrap();
    let opts = crate::cli::Options {
        mock: true,
        no_tray: true,
        db: Some(db.clone()),
        ..Default::default()
    };
    let mut app = App::with(opts, crate::settings::Settings::default());
    app.child = ChildState::Detached;
    app.fixed_now = Some(f.t_end + 400);
    app.open_db();
    app.refresh_rec_status();
    assert!(!app.tray_owns_recording());
    assert_eq!(app.model.child_recording, ChildRecording::Unknown);
    assert!(
        matches!(&app.rec, RecStatus::Recording { holder: Some(h), .. } if h == "gpuviewer"),
        "the pill's evidence: {:?}",
        app.rec
    );
    let note = view::dashboard::recording_note(&app);
    assert!(
        note.starts_with("gpuviewer is recording this database"),
        "{note}"
    );
    assert!(
        note.contains("records nothing") && note.contains("does not stop"),
        "{note}"
    );
    assert!(!note.contains("stops when the window closes"), "{note}");
    let mut sim = simulator(SNAP_SIZE, view::view(&app));
    assert!(has_text(&mut sim, &note), "on the rail");
    drop(sim);
    let (settings_text, _) = view::settings::tray_note(&app);
    assert!(
        settings_text.contains("gpuviewer holds this database's recording lock")
            && !settings_text.contains("recording stops when the window closes"),
        "{settings_text}"
    );
    // Our own collector announced its recording: it is the recorder, and closing the
    // window does stop it.
    app.model.child_recording = ChildRecording::Recording;
    app.refresh_rec_status();
    assert!(view::dashboard::recording_note(&app).contains("stops when the window closes"));
    // Nothing announced and no holder writing: no recording is claimed.
    app.model.child_recording = ChildRecording::Unknown;
    std::fs::remove_file(&note_path).unwrap();
    app.refresh_rec_status();
    let note = view::dashboard::recording_note(&app);
    assert!(
        !note.contains("Recording runs") && !note.contains("is recording"),
        "{note}"
    );
    app.model.child_recording = ChildRecording::Stopped;
    assert!(view::dashboard::recording_note(&app).starts_with("Not recording"));
    let _ = std::fs::remove_file(&db);
}

/// Checklist cycle 3 (seen on Xvfb, where tiny-skia is chosen automatically): the hover
/// crosshair was a stroked `Path::line`, and iced_tiny_skia's damage takes a primitive's
/// PATH bounds without the stroke width — a vertical line is a zero-width rectangle, so
/// a hover-only partial redraw never painted the crosshair, and once the pointer left,
/// never cleared it (a stale line through the plot until the next live frame forced a
/// whole redraw). Hover in, move, and leave, on Live (×1, ×2) and Replay: every partial
/// redraw must equal a whole redraw of the same frame.
#[test]
fn the_hover_crosshair_survives_partial_redraws() {
    use iced::mouse::{Cursor, Event as Mouse};
    use iced::Point;
    for (screen, scale) in [
        (Screen::Live, 1.0f32),
        (Screen::Live, 2.0),
        (Screen::Replay, 1.0),
    ] {
        let mut app = crate::snapshots::app_on(screen, false);
        app.win_w = 1100.0;
        let mut p =
            DamagePresenter::new((1100.0 * scale) as u32, (720.0 * scale) as u32, scale, true);
        let (first, full) = p.present(&app);
        assert_eq!(
            differing(&first, &full),
            0,
            "the first frame is drawn whole"
        );
        let moved = |x: f32, y: f32| {
            let at = Point::new(x, y);
            (
                Cursor::Available(at),
                vec![iced::Event::Mouse(Mouse::CursorMoved { position: at })],
            )
        };
        let steps = [
            ("hover in", moved(560.0, 420.0)),
            ("hover moved", moved(760.0, 460.0)),
            ("pointer left the chart", moved(2.0, 2.0)),
            (
                "pointer left the window",
                (
                    Cursor::Unavailable,
                    vec![iced::Event::Mouse(Mouse::CursorLeft)],
                ),
            ),
        ];
        let mut hovered = 0;
        for (i, (what, (cursor, events))) in steps.into_iter().enumerate() {
            let (partial, full) = p.present_with(&app, cursor, &events);
            if i == 0 {
                hovered = differing(&full, &first);
            }
            let wrong = differing(&partial, &full);
            assert_eq!(
                wrong, 0,
                "{screen:?} ×{scale}, {what}: the window differed from a whole redraw in \
                 {wrong} pixels"
            );
        }
        assert!(
            hovered > 200,
            "{screen:?}: the pointer was over the chart (the hover drew {hovered} pixels)"
        );
        let (back, _) = p.present(&app);
        assert_eq!(differing(&back, &first), 0, "{screen:?}: no hover residue");
    }
}

// ------------------------------------------------------------------------------------
// 2.8: the CPU renderer's redraw budget
// ------------------------------------------------------------------------------------

/// Only a live delivery flips the window background (= one whole redraw per batch on the
/// CPU renderer); a heartbeat, a click or a note leaves it, so they take the cheap path.
#[test]
fn only_live_frames_force_a_whole_redraw() {
    let (mut app, rest) = live_app_holding(3);
    let theme = app.pal().iced_theme();
    let base = iced::theme::Base::base(&theme).background_color;
    let mut bgs = vec![app.window_style(&theme).background_color];
    for m in rest.into_iter().filter(|m| frame_ts(m).is_some()) {
        let _ = app.update(m);
        bgs.push(app.window_style(&theme).background_color);
    }
    assert!(
        bgs.windows(2).all(|w| w[0] != w[1]),
        "every live frame changes the background: {bgs:?}"
    );
    for c in &bgs {
        let d = (c.r - base.r).abs() + (c.g - base.g).abs() + (c.b - base.b).abs();
        assert!(
            d <= 1.01 / 255.0,
            "one 8-bit step at most: {c:?} vs {base:?}"
        );
    }
    let before = app.window_style(&theme).background_color;
    let _ = app.update(Message::Feed(crate::procs::Feed::Tick));
    let _ = app.update(Message::ToggleSeries(Metric::Fan));
    assert_eq!(app.window_style(&theme).background_color, before);
}

/// On the CPU renderer busy frames are batched by window size (2 s at 1440×900, 5 s at
/// 4K ×2), the caption says so, and STALE allows for the hold; a hardware renderer
/// changes nothing.
#[test]
fn the_cpu_renderer_batches_redraws_by_window_size_and_says_so() {
    let mut app = crate::snapshots::app_on(Screen::Live, false);
    app.cpu_render = false;
    assert_eq!(app.cpu_hold_ms(), 0);
    assert_eq!(app.stale_interval_ms(), app.interval_ms());
    app.cpu_render = true;
    app.display.os_scale = Some(1.0);
    let _ = app.update(Message::Resized(1440.0, 900.0));
    assert_eq!(app.cpu_hold_ms(), crate::app::redraw::CPU_HOLD_MIN_MS);
    app.win_w = 2880.0;
    app.win_h = 1880.0;
    assert_eq!(app.cpu_hold_ms(), crate::app::redraw::CPU_HOLD_MAX_MS);
    let _ = app.update(Message::ToggleSeries(Metric::Fan));
    assert_eq!(
        app.pace.busy_hold(),
        crate::app::redraw::CPU_HOLD_MAX_MS,
        "the pacer is told"
    );
    // A frame held 5 s (+ the pacer's 1 s tick) is not STALE.
    let threshold = 3 * app.stale_interval_ms();
    assert!(
        threshold > crate::app::redraw::CPU_HOLD_MAX_MS + crate::pace::TICK_MS,
        "{threshold}"
    );
    let d = view::dashboard::live(&app);
    assert!(
        d.source_note.contains("CPU renderer: redrawn every 5 s"),
        "{}",
        d.source_note
    );
}
