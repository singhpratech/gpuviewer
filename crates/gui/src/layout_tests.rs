//! Layout tests from the 0.3 checklist cycle 1 (row 2.1): nothing clipped sideways or
//! drawn under a scrollbar, on every screen and overlay, from 320×240 to 1920×1080.
//! (Split out of `ux_tests.rs`, which is at the file-size limit.)

use iced_test::selector::Candidate;

use crate::app::{App, Message, Screen};
use crate::snapshots::{app_on, simulator};
use crate::ux_tests::clipped_sideways;
use crate::view;

/// Texts drawn under a scrollable's FLOATING scrollbar (the bar's 10 px strip at the
/// scrollable's right edge, while it scrolls), as `"text" bounds / bar x`.
fn under_scrollbar(sim: &mut iced_test::Simulator<'_, Message>) -> Vec<String> {
    let mut bars = Vec::new();
    let _ = sim.find(|c: Candidate<'_>| {
        if let Candidate::Scrollable {
            bounds,
            content_bounds,
            ..
        } = c
        {
            // Only a scrollable that actually scrolls shows its bar.
            if content_bounds.height > bounds.height + 0.5 {
                bars.push(bounds);
            }
        }
        None::<()>
    });
    let mut out = Vec::new();
    let _ = sim.find(|c: Candidate<'_>| {
        if let Candidate::Text {
            content,
            bounds,
            visible_bounds: Some(v),
            ..
        } = c
        {
            if v.height <= 0.0 || content.trim().is_empty() {
                return None::<()>;
            }
            for s in &bars {
                let inside = v.x >= s.x - 0.5
                    && v.x + v.width <= s.x + s.width + 0.5
                    && v.y >= s.y - 0.5
                    && v.y + v.height <= s.y + s.height + 0.5;
                let bar_x = s.x + s.width - 10.0;
                if inside && bounds.x + bounds.width > bar_x + 0.5 {
                    out.push(format!("{content:?} {bounds:?} / bar at x {bar_x}"));
                }
            }
        }
        None::<()>
    });
    out
}

/// Cycle-1 grading (2.1): at 320×240 the `?` list's descriptions ran under its scrollbar
/// ("select a GP|U") squeezed beside a fixed 190 px key column, the About box lost the
/// "R" of "MIT OR" under its bar, the Timeline header pushed "later"/"now"/the zoom rungs
/// off-screen, and at 1280×800 the `?` list's K row was cut under the bar. Every screen
/// and both overlays, at 320×240, a 640×400 layout (a 1280×800 window at ×2) and
/// 1280×800: no text cut off sideways, none under a scrollbar, and every Timeline
/// control on screen.
#[test]
fn no_text_is_clipped_or_under_a_scrollbar_at_any_size() {
    let mut failures = Vec::new();
    for (w, h) in [
        (320.0f32, 240.0f32),
        (640.0, 400.0),
        (1000.0, 700.0),
        (1280.0, 800.0),
        (1920.0, 1080.0),
    ] {
        let screens = [
            Screen::Live,
            Screen::Overview,
            Screen::Timeline,
            Screen::Replay,
            Screen::Record,
            Screen::Report,
            Screen::Settings,
        ];
        let cases: Vec<(String, App)> = screens
            .iter()
            .map(|s| {
                let mut app = app_on(*s, false);
                app.win_w = w;
                (format!("{s:?}"), app)
            })
            .collect();
        for (name, app) in &cases {
            let mut sim = simulator((w, h), view::view(app));
            for c in clipped_sideways(&mut sim, w) {
                failures.push(format!("{w}x{h} {name}: cut sideways {c}"));
            }
            for c in under_scrollbar(&mut sim) {
                failures.push(format!("{w}x{h} {name}: under the scrollbar {c}"));
            }
        }
        // The overlays alone (the layer drawn on top of the page, full window): the
        // finder cannot tell an overlay's text from the hidden page's beneath it.
        let mut app = app_on(Screen::Live, false);
        app.win_w = w;
        for (name, el) in [
            ("? list", view::shortcuts_overlay(&app)),
            ("About", view::about_modal(&app)),
        ] {
            let mut sim = simulator((w, h), el);
            for c in clipped_sideways(&mut sim, w) {
                failures.push(format!("{w}x{h} {name}: cut sideways {c}"));
            }
            for c in under_scrollbar(&mut sim) {
                failures.push(format!("{w}x{h} {name}: under the scrollbar {c}"));
            }
        }
        // Every Timeline control is on screen (reachable by the mouse) at its full width
        // on one line — a header row too wide for the window squeezed them to 0 px.
        let mut sim = simulator((w, h), view::view(&cases[2].1));
        for label in ["← earlier", "later →", "now", "1h", "7d"] {
            match crate::polish_tests::text_bounds(&mut sim, label) {
                Some(b)
                    if b.x >= 0.0
                        && b.x + b.width <= w + 0.5
                        && b.y + b.height <= h
                        && b.width >= label.chars().count() as f32 * 4.0
                        && b.height < 20.0 => {}
                other => failures.push(format!("{w}x{h} Timeline: {label:?} at {other:?}")),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
