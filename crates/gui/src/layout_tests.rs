//! Layout tests from the 0.3 checklist cycle 1 (row 2.1): nothing clipped sideways or
//! drawn under a scrollbar, on every screen and overlay, from 320×240 to 1920×1080.
//! (Split out of `ux_tests.rs`, which is at the file-size limit.)
//!
//! Cycle 3 adds what those edge checks could not see: a text whose ink runs past its own
//! layout box — and so past the button or container that sized the box ("Rewind" out of
//! its button at 320×240) — and canvas reference labels drawn over each other.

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

/// The faces the GUI draws text in (`view::widgets`).
const FACES: [iced::Font; 4] = [
    view::widgets::SANS,
    view::widgets::SANS_SEMI,
    view::widgets::MONO,
    view::widgets::MONO_MED,
];

/// `content` laid out the way iced's text widget lays it out (default line height and
/// shaping) at `width`: its `(widest line, height)`.
fn measure(
    content: &str,
    font: iced::Font,
    size: f32,
    width: f32,
    wrapping: iced::widget::text::Wrapping,
) -> (f32, f32) {
    use iced_tiny_skia::core::text::{self, Paragraph as _};
    let p = iced_tiny_skia::graphics::text::Paragraph::with_text(text::Text {
        content,
        bounds: iced::Size::new(width, f32::INFINITY),
        size: iced::Pixels(size),
        line_height: text::LineHeight::default(),
        font,
        align_x: text::Alignment::Default,
        align_y: iced::alignment::Vertical::Top,
        shaping: text::Shaping::default(),
        wrapping,
    });
    let b = p.min_bounds();
    (b.width, b.height)
}

/// Every text whose ink is wider than its own layout box. iced clamps a text's box to the
/// room its parent gives it, so a word too long for its button keeps a box INSIDE the
/// button while the glyphs run past the edge — invisible to a bounds check. This
/// re-lays each text out at its box's width in every face and half-pixel size from 8 to
/// 32 px whose wrapped height reproduces the box's height (that is how the face and size
/// are recovered: the finder reports only content and bounds), wrapped by word and
/// unwrapped. A text is flagged when at least one reproduction exists and none of them
/// fits the width. A box whose height matches no reproduction (a fixed-height text) is
/// skipped, never guessed at. Every laid-out text counts, on screen or scrolled away —
/// and a text squeezed to a 0 px box (no visible bounds at all: "12h" in the 320 px
/// Report header) most of all.
pub(crate) fn overflowing_texts(sim: &mut iced_test::Simulator<'_, Message>) -> Vec<String> {
    use iced::widget::text::Wrapping;
    let mut texts = Vec::new();
    let _ = sim.find(|c: Candidate<'_>| {
        if let Candidate::Text {
            content, bounds, ..
        } = c
        {
            if !content.trim().is_empty() {
                texts.push((content.to_string(), bounds));
            }
        }
        None::<()>
    });
    let line_h = iced::widget::text::LineHeight::default();
    let mut out = Vec::new();
    for (content, b) in texts {
        let mut reproduced = false;
        let mut fits = false;
        for half in 16..=64 {
            let size = half as f32 / 2.0;
            let one = line_h.to_absolute(iced::Pixels(size)).0;
            let lines = (b.height / one).round();
            if fits || lines < 1.0 || (lines * one - b.height).abs() > 0.05 {
                continue;
            }
            for font in FACES {
                for wrapping in [Wrapping::Word, Wrapping::None, Wrapping::WordOrGlyph] {
                    let (w, h) = measure(&content, font, size, b.width, wrapping);
                    if (h - b.height).abs() <= 0.05 {
                        reproduced = true;
                        fits |= w <= b.width + 0.5;
                    }
                }
            }
        }
        if reproduced && !fits {
            out.push(format!("{content:?} ink wider than its box {b:?}"))
        }
    }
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
            for c in overflowing_texts(&mut sim) {
                failures.push(format!("{w}x{h} {name}: overflows its box {c}"));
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
            for c in overflowing_texts(&mut sim) {
                failures.push(format!("{w}x{h} {name}: overflows its box {c}"));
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

/// Every pair of reference label chips that touch (closer than the gap), and every chip a
/// reference line runs through (its own line only counts closer than 1 px).
fn ref_label_collisions(chips: &[Option<iced::Rectangle>], ys: &[Option<f32>]) -> Vec<String> {
    use crate::chart::REF_LABEL_GAP;
    let mut out = Vec::new();
    for (i, a) in chips.iter().enumerate() {
        let Some(a) = a else { continue };
        for b in chips[i + 1..].iter().flatten() {
            let apart = a.y >= b.y + b.height + REF_LABEL_GAP - 0.01
                || b.y >= a.y + a.height + REF_LABEL_GAP - 0.01
                || a.x >= b.x + b.width
                || b.x >= a.x + a.width;
            if !apart {
                out.push(format!("chips {a:?} and {b:?} overlap"));
            }
        }
        for (j, y) in ys.iter().enumerate() {
            let Some(y) = *y else { continue };
            let room = if j == i { 1.0 } else { REF_LABEL_GAP } - 0.01;
            if y > a.y - room && y < a.y + a.height + room {
                out.push(format!("line {j} at y {y} runs through chip {i} {a:?}"));
            }
        }
    }
    out
}

/// Cycle-3 grading (2.1): on the 320×240 Live hero "slowdown 84 °C" and "limit 450 W"
/// were drawn on top of each other and the limit's dashed line ran through its label —
/// each label was placed alone. Now they are laid out together: two lines a few px apart
/// keep one label (the other is hidden), a line never crosses a chip, and the hero at
/// every size draws its labels clear of each other.
#[test]
fn reference_labels_never_overlap_each_other_or_a_line() {
    use crate::chart::{layout_ref_labels, REF_LABEL_H};
    let plot = iced::Rectangle {
        x: 34.0,
        y: 4.0,
        width: 250.0,
        height: 70.0,
    };
    let ys_of = |lines: &[(f32, Option<f32>)]| -> Vec<Option<f32>> {
        lines.iter().map(|l| Some(l.0)).collect()
    };
    // The 320×240 case: the 450 W limit 2 px under the top, the 84 °C slowdown just
    // below it. Placed alone, both chips went below their lines at y 8 and 12.
    let lines = [(6.0f32, Some(80.0f32)), (10.0, Some(90.0))];
    let chips = layout_ref_labels(&lines, plot);
    assert_eq!(
        ref_label_collisions(&chips, &ys_of(&lines)),
        Vec::<String>::new()
    );
    assert_eq!(chips.iter().flatten().count(), 1, "{chips:?}");
    // Room for both: both drawn, each above its own line.
    let lines = [(20.0f32, Some(80.0f32)), (60.0, Some(90.0))];
    let chips = layout_ref_labels(&lines, plot);
    assert_eq!(chips[0].map(|r| r.y), Some(20.0 - 2.0 - REF_LABEL_H));
    assert_eq!(chips[1].map(|r| r.y), Some(60.0 - 2.0 - REF_LABEL_H));
    // Close but not touching: the second goes below its line instead of over the first.
    let lines = [(30.0f32, Some(80.0f32)), (40.0, Some(90.0))];
    let chips = layout_ref_labels(&lines, plot);
    assert_eq!(
        ref_label_collisions(&chips, &ys_of(&lines)),
        Vec::<String>::new()
    );
    assert_eq!(chips[1].map(|r| r.y), Some(42.0));
    // A label wider than the plot is hidden, not drawn across the value axis.
    assert_eq!(layout_ref_labels(&[(40.0, Some(400.0))], plot), vec![None]);
    // Seeded: any set of lines lays out without a collision, every chip in the plot.
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..2_000 {
        let n = (next() % 6) as usize;
        let lines: Vec<(f32, Option<f32>)> = (0..n)
            .map(|_| {
                let y = plot.y + (next() % 700) as f32 / 10.0;
                let w = (next() % 3 != 0).then(|| 20.0 + (next() % 200) as f32);
                (y, w)
            })
            .collect();
        let chips = layout_ref_labels(&lines, plot);
        let bad = ref_label_collisions(&chips, &ys_of(&lines));
        assert!(bad.is_empty(), "{lines:?}: {bad:?}");
        for (c, l) in chips.iter().zip(&lines) {
            if let Some(c) = c {
                assert!(l.1.is_some(), "a chip for an unlabelled line");
                assert!(c.y >= plot.y && c.y + c.height <= plot.y + plot.height);
                assert!(c.x >= plot.x && c.x + c.width <= plot.x + plot.width);
            }
        }
    }

    // The real hero, at every size the layout test covers.
    let mut labelled = 0;
    for (w, h) in [
        (320.0f32, 240.0f32),
        (640.0, 400.0),
        (1280.0, 800.0),
        (1920.0, 1080.0),
    ] {
        let mut app = app_on(Screen::Live, false);
        app.win_w = w;
        let mut sim = simulator((w, h), view::view(&app));
        let (b, _) = crate::ux_tests::hero_chart(&mut sim).expect("the hero chart");
        let chart = view::dashboard::hero_time_chart(&app, &view::dashboard::live(&app));
        let map = chart.layout(b.size());
        let chips = chart.ref_label_chips(&map);
        let ys = chart.ref_ys(&map);
        labelled += chart.refs.iter().filter(|r| !r.label.is_empty()).count();
        let bad = ref_label_collisions(&chips, &ys);
        assert!(bad.is_empty(), "{w}x{h} hero {b:?}: {}", bad.join("\n"));
        if w >= 1280.0 {
            assert!(
                chips.iter().flatten().count() >= 1,
                "{w}x{h}: no label drawn"
            );
        }
    }
    assert!(
        labelled >= 8,
        "the fixture's hero must carry labelled reference lines"
    );
}

/// The detector itself: a button label squeezed narrower than its longest word ("Rewind"
/// in a 51 px button — the cycle-3 Record header) is flagged even though iced keeps its
/// box inside the button; the same label with room, a wrapped paragraph whose words all
/// fit, and a fixed-height text it cannot reproduce are not.
#[test]
fn the_overflow_detector_sees_ink_past_a_buttons_edge() {
    use iced::widget::{button, column, container, text};
    use view::widgets::{semi, t};
    let label = "Rewind to 03:25 onset →";
    let pal = crate::theme::Pal::for_dark(true);
    let page = column![
        container(button(semi(label, 13.0, pal.text)).padding([7, 14])).width(51),
        container(button(semi(label, 13.0, pal.text)).padding([7, 14])).width(320),
        container(t("a wrapped paragraph whose words all fit", 12.0, pal.text)).width(90),
        text("fixed").size(12).height(40),
    ];
    let mut sim = simulator((400.0, 400.0), page);
    let bad = overflowing_texts(&mut sim);
    assert_eq!(bad.len(), 1, "{bad:?}");
    assert!(bad[0].starts_with(&format!("{label:?}")), "{bad:?}");
}

/// Every screen at every width from 320 px to a 2880 px (4K at ×1.33) window, every 80
/// px: no text's ink past its box. The one-line/stacked switches (`RECORD_HEAD_WIDE_W`,
/// `REPORT_HEAD_WIDE_W`, `SETTINGS_LINE_WIDE_W`, `TL_STRIP_HEAD_WIDE_W`,
/// `REPLAY_BAR_ONE_LINE_W`) are estimates of label widths; this pins them on both sides.
#[test]
fn no_text_overflows_its_box_at_any_width() {
    let mut failures = Vec::new();
    let screens = [
        Screen::Live,
        Screen::Overview,
        Screen::Timeline,
        Screen::Replay,
        Screen::Record,
        Screen::Report,
        Screen::Settings,
    ];
    let widths = (320..=1440).step_by(80).chain([1920, 2880]);
    for w in widths {
        let w = w as f32;
        for s in screens {
            let mut app = app_on(s, false);
            app.win_w = w;
            let mut sim = simulator((w, 720.0), view::view(&app));
            for c in overflowing_texts(&mut sim) {
                failures.push(format!("{w} {s:?}: {c}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// CI windows-latest: Settings' file paths ran past a 320 px window's edge — a Windows
/// path has no space and no break opportunity after `\`, so word wrapping cannot fold it.
/// The path rows wrap by word-or-glyph; this pins both halves at the 280 px box they get.
#[test]
fn a_windows_path_wraps_inside_a_narrow_settings_box() {
    use iced::widget::text::Wrapping;
    let path = r"Settings file: C:\Users\runneradmin\AppData\Roaming\gpuviewer\config.toml";
    for font in FACES {
        let (word, _) = measure(path, font, 12.0, 280.0, Wrapping::Word);
        assert!(
            word > 280.5,
            "the test must bite: word wrapping overflows ({word} px)"
        );
        let (w, _) = measure(path, font, 12.0, 280.0, view::settings::PATH_WRAP);
        assert!(w <= 280.5, "{font:?}: a path row is {w} px in a 280 px box");
    }
}

/// Verification (row 2.1, real RTX 4090 Laptop at 320×240): the overview card read
/// "NVID" — cut mid-word, no ellipsis — beside the "IDLE · low-power cadence" badge. The
/// name was asked for 6 characters at the least ("NVIDI…") where only ~3 fit, and the
/// clip then cut that. The mock never reached the idle badge, so no suite saw it. A real
/// name beside the longest badges, at every width from 320 px: the name is drawn whole
/// or ends in "…", keeps a readable stem, its ink fits its box, nothing is cut, and the
/// badge is drawn whole.
#[test]
fn a_long_gpu_name_beside_the_idle_badge_is_ellipsized_never_cut() {
    use crate::live::tests::{frame, sample};
    use crate::procs::Feed;
    use crate::snapshots::fully_visible;
    const NAME: &str = "NVIDIA GeForce RTX 4090 Laptop GPU";
    const BADGE: &str = "IDLE · low-power cadence";
    let mut failures = Vec::new();
    for w in (320..=1040).step_by(40).chain([1440]) {
        let w = w as f32;
        let h = 240.0;
        let mut app = app_on(Screen::Overview, false);
        app.model = Default::default();
        app.win_w = w;
        // An idle GPU on the collector's announced low-power cadence: the idle badge.
        for i in 0..3u64 {
            let ts = app.now() + i * 5_000;
            let mut f = frame(ts, Some(sample(ts, 1.0, Some(false), 210)), Some(vec![]));
            f.devices[0].name = NAME.into();
            f.cadence_ms = Some(5_000);
            let _ = app.update(Message::Feed(Feed::Line(crate::wire::Line::Frame(
                Box::new(f),
            ))));
        }
        let mut sim = simulator((w, h), view::view(&app));
        assert!(
            fully_visible(&mut sim, BADGE, w, h + 400.0),
            "{w}: the idle badge is drawn whole (precondition)"
        );
        let mut name = None;
        let _ = sim.find(|c: Candidate<'_>| {
            if let Candidate::Text { content, .. } = c {
                if content.starts_with("NVID") {
                    name = Some(content.to_string());
                }
            }
            None::<()>
        });
        let name = name.expect("the GPU name is drawn");
        if name != NAME {
            let stem = name.strip_suffix('…');
            match stem {
                Some(s) if NAME.starts_with(s) && s.chars().count() >= 8 => {}
                _ => failures.push(format!("{w}: name drawn as {name:?}")),
            }
        }
        for c in clipped_sideways(&mut sim, w) {
            failures.push(format!("{w}: cut {c}"));
        }
        for c in overflowing_texts(&mut sim) {
            failures.push(format!("{w}: overflows {c}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
