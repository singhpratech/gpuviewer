//! Checklist cycle-5 GUI verification regressions (row 2): defects found by running the
//! release GUI for real (Xvfb at 1280×800 / 1366×768 / 1920×1080 / 3840×2160, the
//! RTX 4090 Laptop + i915 desktop) that the offscreen suites did not catch.

use crate::app::Message;
use crate::polish_tests::fresh_app;

/// A 1366×768 (or 1280×800) panel at OS scale 1 opened the 1440×940 default window as
/// is: on a bare X server (and on Windows, which does not clamp) its right and bottom
/// edges — the drawer, the chart's "now" — were off the screen. The window's FIRST
/// display report now fits the default inside the monitor; a monitor it fits, and a
/// later report at an unchanged scale (the user's own size), are left alone.
#[test]
fn the_first_window_fits_a_small_monitor() {
    for (mw, mh) in [(1366.0, 768.0), (1280.0, 800.0)] {
        let mut app = fresh_app();
        let _ = app.update(Message::DisplayInfo {
            id: None,
            os: 1.0,
            monitor: Some(iced::Size::new(mw, mh)),
            scale_then: 1.0,
        });
        assert_eq!(app.ui_scale(), 1.0, "{mw}x{mh} needs no auto scale");
        let (w, h) = app
            .refit
            .expect("the default does not fit: the window is refitted");
        assert!(
            w <= mw && h <= mh,
            "{mw}x{mh}: window {w}x{h} must fit the monitor"
        );
        assert!(
            w >= mw * 0.85 && h >= mh * 0.8,
            "{w}x{h}: still a big window"
        );
        // A second report at the same scale (the scale-factor event, a monitor change)
        // never fights the size the user chose since.
        app.refit = None;
        let _ = app.update(Message::DisplayInfo {
            id: None,
            os: 1.0,
            monitor: Some(iced::Size::new(mw, mh)),
            scale_then: 1.0,
        });
        assert_eq!(app.refit, None, "{mw}x{mh}: only the first report fits");
    }
    // A monitor the default fits: no resize at all.
    for (mw, mh) in [(1920.0, 1080.0), (2560.0, 1440.0)] {
        let mut app = fresh_app();
        let _ = app.update(Message::DisplayInfo {
            id: None,
            os: 1.0,
            monitor: Some(iced::Size::new(mw, mh)),
            scale_then: 1.0,
        });
        assert_eq!(app.refit, None, "{mw}x{mh}");
    }
    // An OS that scales a 1920×1080 panel by 1.5 reports it as 1280×720 layout units:
    // the 1440×940 default does not fit there either.
    let mut app = fresh_app();
    let _ = app.update(Message::DisplayInfo {
        id: None,
        os: 1.5,
        monitor: Some(iced::Size::new(1280.0, 720.0)),
        scale_then: 1.0,
    });
    let (w, h) = app.refit.expect("refitted at OS scale 1.5");
    assert!(w <= 1280.0 && h <= 720.0, "{w}x{h}");
}

/// A 4K window at auto ×2 (3840×2160 physical, 1920×1080 layout units) on the busy mock
/// cost 3.82% of a core on Xvfb with wgpu (1.55% for the same layout at 1920×1080 ×1:
/// the extra is presenting the pixels every second). A 4K-class window now batches busy
/// live frames on a hardware renderer too, and the chart's caption says so; a 1440×900
/// window redraws every frame as before. Verification (row 2.8): held 2 s at 2880×1880
/// and 4 s at 3840×2160 it still cost up to 1.67% and 1.50% (3.0–3.7% in the
/// verifier's runs under heavier load) — no margin under 2%. Both now hold 5 s, the CPU
/// renderer's cap; a window just over 4 Mpx holds 4 s.
#[test]
fn a_4k_window_batches_busy_frames_and_says_so() {
    use crate::app::redraw::{GPU_HOLD_MAX_MS, GPU_HOLD_MIN_MS};
    use crate::app::Screen;
    let mut app = crate::snapshots::app_on(Screen::Live, false);
    app.cpu_render = false;
    app.display.os_scale = Some(1.0);
    app.display.monitor_px_w = Some(3840.0);
    assert_eq!(app.ui_scale(), 2.0, "auto DPI on a 4K panel");
    let _ = app.update(Message::Resized(1920.0, 1080.0));
    assert!(
        (app.physical_mpx() - 8.29).abs() < 0.01,
        "{}",
        app.physical_mpx()
    );
    assert_eq!(app.busy_hold_ms(), GPU_HOLD_MAX_MS);
    assert_eq!(app.cpu_hold_ms(), 0, "not the CPU renderer");
    assert_eq!(app.pace.busy_hold(), GPU_HOLD_MAX_MS, "the pacer is told");
    let note = crate::view::dashboard::live(&app).source_note;
    assert_eq!(GPU_HOLD_MAX_MS, 5_000);
    assert!(note.contains("large window: redrawn every 5 s"), "{note}");
    // The STALE check allows for the hold.
    assert!(3 * app.stale_interval_ms() > GPU_HOLD_MAX_MS + crate::pace::TICK_MS);
    // The default 4K window (2880×1880 physical, 5.4 Mpx): the same 5 s.
    let _ = app.update(Message::Resized(1440.0, 940.0));
    assert_eq!(app.busy_hold_ms(), GPU_HOLD_MAX_MS);
    // Just over the 4 Mpx line (2560×1600 physical): the shortest hold, 4 s.
    let _ = app.update(Message::Resized(1280.0, 800.0));
    assert_eq!((app.busy_hold_ms(), GPU_HOLD_MIN_MS), (4_000, 4_000));
    let note = crate::view::dashboard::live(&app).source_note;
    assert!(note.contains("large window: redrawn every 4 s"), "{note}");
    // An ordinary window redraws every busy frame.
    app.display.monitor_px_w = Some(1920.0);
    let _ = app.update(Message::Resized(1440.0, 900.0));
    assert_eq!(app.busy_hold_ms(), 0);
    let note = crate::view::dashboard::live(&app).source_note;
    assert!(!note.contains("redrawn every"), "{note}");
}

/// Checklist 2.5, pinned at the sizes it names: the hero chart is at least 45% of the
/// window's height with the drawer closed at 1280×800 and 1920×1080 (measured live:
/// ~380 px of 800), at least 220 px at 1280×800 with the drawer open, the largest
/// element on the page either way, and closing the drawer gives the chart its room.
#[test]
fn the_hero_is_the_largest_element_at_the_checklist_sizes() {
    use crate::app::Screen;
    use crate::grade3_tests::hero_h;
    for (w, h) in [(1280.0f32, 800.0f32), (1920.0, 1080.0)] {
        let mut app = crate::snapshots::app_on(Screen::Live, false);
        app.win_w = w;
        app.win_h = h;
        assert!(app.settings.drawer_open);
        let mut sim = crate::snapshots::simulator((w, h), crate::view::view(&app));
        let open = hero_h(&mut sim);
        drop(sim);
        let _ = app.update(Message::ToggleDrawer { small: false });
        assert!(!app.settings.drawer_open);
        let mut sim = crate::snapshots::simulator((w, h), crate::view::view(&app));
        let closed = hero_h(&mut sim);
        assert!(
            closed >= h * 0.45,
            "{w}x{h} drawer closed: hero {closed} px < 45% of {h}"
        );
        assert!(closed > open, "{w}x{h}: closing the drawer grows the chart");
        if w == 1280.0 {
            assert!(open >= 220.0, "1280x800 drawer open: hero {open} px");
        }
        // Nothing else on the page is taller than the hero (the rail is a column, not
        // an element; the drawer's panes are closed here).
        let all = crate::polish_tests::texts(&mut sim);
        assert!(
            all.iter().all(|(_, b)| b.height < closed),
            "{w}x{h}: a text block taller than the hero"
        );
    }
}
