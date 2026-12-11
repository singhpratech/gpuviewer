use super::*;

fn pts(v: &[(u64, Option<f64>)]) -> Vec<Pt> {
    v.iter().map(|&(t, v)| Pt::new(t, v)).collect()
}

/// Break-it (time): a window starting at the u64 edge overflowed `t0 + 1`.
#[test]
fn a_window_at_the_u64_edge_never_overflows() {
    let c = TimeChart::<()>::new(u64::MAX, u64::MAX, Pal::DARK, Units::default());
    assert!(c.t1 > c.t0);
    let c = TimeChart::<()>::new(0, 0, Pal::DARK, Units::default());
    assert_eq!((c.t0, c.t1), (0, 1));
}

#[test]
fn lines_break_on_none_and_on_gaps_longer_than_the_bridge() {
    let p = pts(&[
        (0, Some(1.0)),
        (1000, Some(2.0)),
        (2000, None),
        (3000, Some(3.0)),
        (3000 + GAP_BRIDGE_MS, Some(4.0)), // exactly the bridge: still joined
        (3000 + 2 * GAP_BRIDGE_MS + 1, Some(5.0)), // longer: a hole
    ]);
    let segs = segments(&p, GAP_BRIDGE_MS);
    assert_eq!(segs.len(), 3);
    assert_eq!(segs[0], vec![(0, 1.0), (1000, 2.0)]);
    assert_eq!(segs[1].len(), 2);
    assert_eq!(segs[2], vec![(3000 + 2 * GAP_BRIDGE_MS + 1, 5.0)]);
    // NaN is not a reading either.
    assert_eq!(
        segments(&pts(&[(0, Some(f64::NAN))]), GAP_BRIDGE_MS).len(),
        0
    );
}

#[test]
fn hatching_stays_inside_its_hole() {
    let r = Rectangle {
        x: 300.0,
        y: 20.0,
        width: 40.0,
        height: 100.0,
    };
    let lines = hatch_lines(r, 7.0);
    assert!(
        lines.len() >= 15,
        "a narrow tall hole is still covered: {}",
        lines.len()
    );
    let inside = |p: Point| {
        p.x >= r.x - 1e-3
            && p.x <= r.x + r.width + 1e-3
            && p.y >= r.y - 1e-3
            && p.y <= r.y + r.height + 1e-3
    };
    assert!(
        lines.iter().all(|&(a, b)| inside(a) && inside(b)),
        "never leaks out of the hole"
    );
    assert!(hatch_lines(Rectangle { width: 0.0, ..r }, 7.0).is_empty());
}

#[test]
fn holes_cover_unrecorded_edges_and_gaps() {
    let h = holes(&[100_000, 110_000, 200_000], 0, 260_000, GAP_BRIDGE_MS);
    assert_eq!(
        h,
        vec![(0, 100_000), (110_000, 200_000), (200_000, 260_000)]
    );
    assert_eq!(holes(&[], 0, 10, GAP_BRIDGE_MS), vec![(0, 10)]);
    assert!(holes(&[0, 10_000, 20_000], 0, 20_000, GAP_BRIDGE_MS).is_empty());
}

#[test]
fn throttle_shading_is_observed_true_only() {
    let f = [
        (0, Some(false)),
        (1000, Some(true)),
        (2000, Some(true)),
        (3000, None), // blind: ends the span, never extends it
        (4000, Some(true)),
        (60_000, Some(false)), // too far: the span does not bridge
    ];
    assert_eq!(
        throttle_spans(&f, GAP_BRIDGE_MS),
        vec![(1000, 3000), (4000, 4000)]
    );
    assert!(throttle_spans(&[(0, None), (1, None)], GAP_BRIDGE_MS).is_empty());
    assert_eq!(
        merge_spans(vec![(10, 20), (0, 10), (30, 40)]),
        vec![(0, 20), (30, 40)]
    );
}

#[test]
fn y_scaling_is_nice_and_mapping_is_inverted() {
    assert_eq!(nice_ceil(87.0), 100.0);
    assert_eq!(nice_ceil(160.0), 200.0);
    assert_eq!(nice_ceil(2.2), 2.5);
    assert_eq!(nice_ceil(0.0), 1.0);
    assert_eq!(
        auto_range([148_000.0, 150_000.0].into_iter(), 0.0, 1.0, 1.1),
        (0.0, 200_000.0)
    );
    assert_eq!(
        auto_range(std::iter::empty(), 0.0, 100.0, 1.0),
        (0.0, 100.0)
    );
    let m = Map {
        t0: 0,
        t1: 100,
        plot: Rectangle::new(Point::new(10.0, 0.0), Size::new(100.0, 50.0)),
    };
    assert_eq!(m.x(0), 10.0);
    assert_eq!(m.x(100), 110.0);
    assert_eq!(m.y(0.0, 0.0, 100.0), 50.0, "zero at the bottom");
    assert_eq!(m.y(100.0, 0.0, 100.0), 0.0);
    assert_eq!(m.y(250.0, 0.0, 100.0), 0.0, "clamped, never drawn outside");
    assert_eq!(m.t_at(60.0), 50);
}

/// A multi-series chart: each series keeps its own y-range, a second, differently
/// scaled series gets the right axis, and a reference line is drawn in the scale it
/// names — never in whichever series happens to be first.
#[test]
fn independent_scales_get_their_own_axis_and_refs() {
    let mut c: TimeChart<()> = TimeChart::new(0, 100, Pal::DARK, Units::default());
    c.y_labels = true;
    let some = pts(&[(10, Some(1.0)), (50, Some(2.0))]);
    c.series.push(Series::line(
        "util",
        Pal::DARK.util,
        some.clone(),
        0.0,
        100.0,
        Fmt::Pct,
    ));
    assert!(c.right_axis().is_none(), "one series: one axis");
    c.series.push(Series::line(
        "power",
        Pal::DARK.amber,
        some.clone(),
        0.0,
        200_000.0,
        Fmt::Watts,
    ));
    assert_eq!(c.right_axis().map(|s| s.label.as_str()), Some("power"));
    let limit = RefLine {
        v: 150_000.0,
        color: Pal::DARK.muted,
        dash: Dash::Dashed,
        label: String::new(),
        scale: Some((0.0, 200_000.0)),
    };
    assert_eq!(limit.range(c.series.first()), Some((0.0, 200_000.0)));
    let bare = RefLine {
        scale: None,
        ..limit
    };
    assert_eq!(bare.range(c.series.first()), Some((0.0, 100.0)));
    assert_eq!(bare.range(None), None);
    let narrow = c.layout(Size::new(500.0, 100.0)).plot.width;
    c.y_labels = false;
    assert!(
        c.layout(Size::new(500.0, 100.0)).plot.width > narrow,
        "the right axis takes a gutter"
    );
}

#[test]
fn hover_reads_exact_values_and_says_why_when_absent() {
    let mut c: TimeChart<()> = TimeChart::new(0, 100_000, Pal::DARK, Units::default());
    c.series.push(Series::line(
        "util",
        Pal::DARK.util,
        pts(&[(10_000, Some(42.0)), (11_000, None)]),
        0.0,
        100.0,
        Fmt::Pct,
    ));
    c.holes = vec![(50_000, 90_000)];
    let at10 = c.tooltip_lines(10_200, None);
    assert!(at10[1].0.ends_with("42%"), "{at10:?}");
    let at11 = c.tooltip_lines(11_000, None);
    assert!(at11[1].0.contains("not reported"), "{at11:?}");
    let hole = c.tooltip_lines(70_000, None);
    assert!(hole[1].0.contains("not recorded"), "{hole:?}");
    assert_eq!(nearest(&c.series[0].pts, 30_000, 5000), None);
}

/// Review regression: at 320×240 the middle tick's "09:17" ran into "09:25 now".
#[test]
fn time_labels_never_overlap() {
    // The 320×240 chart (plot 112..265): "09:10", "09:17", "09:25 now" (63 px).
    let narrow = [(112.0, 147.0), (170.5, 205.5), (202.0, 265.0)];
    assert_eq!(keep_labels(&narrow), vec![true, false, true]);
    // Room for all of them.
    let wide = [(0.0, 35.0), (282.5, 317.5), (537.0, 600.0)];
    assert_eq!(keep_labels(&wide), vec![true, true, true]);
    // So narrow even the first collides with the last: the last ("now") wins.
    assert_eq!(keep_labels(&[(0.0, 35.0), (-3.0, 60.0)]), vec![false, true]);
    assert!(keep_labels(&[]).is_empty());
    // Kept labels never overlap, whatever the layout.
    let mut x: u64 = 0x9e37_79b9;
    for _ in 0..500 {
        let mut ext = Vec::new();
        for _ in 0..(x % 7 + 1) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let l = (x % 600) as f32;
            ext.push((l, l + 20.0 + (x % 50) as f32));
        }
        let keep = keep_labels(&ext);
        let kept: Vec<_> = ext.iter().zip(&keep).filter(|(_, k)| **k).collect();
        for (i, a) in kept.iter().enumerate() {
            for b in &kept[i + 1..] {
                assert!(a.0 .1 <= b.0 .0 || b.0 .1 <= a.0 .0, "{ext:?} {keep:?}");
            }
        }
    }
}

#[test]
fn gesture_math_zooms_at_the_cursor_and_never_past_now() {
    let h = 3_600_000;
    // Zoom in 2x with the cursor at 3/4 of the window: that moment stays at 3/4.
    let (a, b) = apply_gesture(
        (h, 2 * h),
        Gesture::Zoom {
            at: h + 3 * h / 4,
            factor: 0.5,
        },
        10 * h,
    )
    .unwrap();
    assert_eq!(b - a, h / 2);
    assert_eq!((h + 3 * h / 4 - a) * 4, 3 * (b - a));
    // Never narrower than MIN_SPAN_MS, never wider than MAX_SPAN_MS.
    let (a, b) = apply_gesture(
        (0, h),
        Gesture::Zoom {
            at: 0,
            factor: 1e-9,
        },
        h,
    )
    .unwrap();
    assert_eq!(b - a, MIN_SPAN_MS);
    let (a, b) = apply_gesture((0, h), Gesture::Zoom { at: 0, factor: 1e9 }, u64::MAX).unwrap();
    assert_eq!(b - a, MAX_SPAN_MS);
    // NaN/negative factors are ignored, not propagated.
    assert_eq!(
        apply_gesture(
            (h, 2 * h),
            Gesture::Zoom {
                at: h,
                factor: f64::NAN
            },
            3 * h
        ),
        Some((h, 2 * h))
    );
    // Zooming out at the right edge slides back instead of showing the future.
    let (a, b) = apply_gesture(
        (h, 2 * h),
        Gesture::Zoom {
            at: 2 * h,
            factor: 2.0,
        },
        2 * h,
    )
    .unwrap();
    assert_eq!((a, b), (0, 2 * h));
    // Select in either direction; a sliver widens to MIN_SPAN_MS around its middle.
    assert_eq!(
        apply_gesture((0, 4 * h), Gesture::Select(3 * h, h), 4 * h),
        Some((h, 3 * h))
    );
    let (a, b) = apply_gesture((0, 4 * h), Gesture::Select(h, h + 2), 4 * h).unwrap();
    assert_eq!(b - a, MIN_SPAN_MS);
    assert!(a <= h && b >= h + 2);
    // Pan keeps the span; it stops at 0 and at the edge.
    assert_eq!(
        apply_gesture((h, 2 * h), Gesture::Pan(-(h as i64) / 2), 3 * h),
        Some((h / 2, 3 * h / 2))
    );
    assert_eq!(
        apply_gesture((h, 2 * h), Gesture::Pan(-10 * h as i64), 3 * h),
        Some((0, h))
    );
    assert_eq!(
        apply_gesture((h, 2 * h), Gesture::Pan(10 * h as i64), 3 * h),
        Some((2 * h, 3 * h))
    );
    assert_eq!(apply_gesture((h, 2 * h), Gesture::Reset, 3 * h), None);
}

#[derive(Debug, PartialEq)]
enum M {
    G(Gesture),
    Click(u64),
}

fn gesture_chart() -> TimeChart<M> {
    let mut c: TimeChart<M> = TimeChart::new(0, 100_000, Pal::DARK, Units::default());
    c.on_gesture = Some(Box::new(M::G));
    c
}

fn msg(a: Option<canvas::Action<M>>) -> Option<M> {
    a.and_then(|a| a.into_inner().0)
}

/// 100 px of plot between the two `STROKE_ROOM` gutters; `at(x)` is x px into the plot.
const B: Rectangle = Rectangle {
    x: 0.0,
    y: 0.0,
    width: 104.0,
    height: 60.0,
};

fn at(x: f32) -> mouse::Cursor {
    mouse::Cursor::Available(Point::new(x + STROKE_ROOM, 20.0))
}

fn moved(x: f32) -> Event {
    Event::Mouse(mouse::Event::CursorMoved {
        position: Point::new(x + STROKE_ROOM, 20.0),
    })
}

const PRESS: Event = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
const RELEASE: Event = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));

/// The main chart's mouse model: the wheel zooms at the cursor, a drag selects the
/// range to zoom to, shift-drag and middle-drag pan, double-click resets — and on the
/// replay chart a plain click still moves the cursor.
#[test]
fn mouse_gestures_publish_zoom_select_pan_and_reset() {
    let c = gesture_chart();
    let mut s = ChartState::default();
    // The plot is 100 px wide: at(50) is t=50 s.
    let wheel = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: 1.0 },
    });
    // Ctrl/Cmd+wheel zooms (a plain wheel is the page's: see wheel_scrolls_the_page…).
    let _ = c.handle(
        &mut s,
        &Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::COMMAND,
        )),
        B,
        at(50.0),
    );
    assert_eq!(
        msg(c.handle(&mut s, &wheel, B, at(50.0))),
        Some(M::G(Gesture::Zoom {
            at: 50_000,
            factor: 0.8
        }))
    );
    assert_eq!(msg(c.handle(&mut s, &wheel, B, at(500.0))), None, "outside");
    let _ = c.handle(
        &mut s,
        &Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::empty(),
        )),
        B,
        at(50.0),
    );
    // Drag-select 20 → 60 px.
    assert!(msg(c.handle(&mut s, &PRESS, B, at(20.0))).is_none());
    let _ = c.handle(&mut s, &moved(40.0), B, at(40.0));
    let _ = c.handle(&mut s, &moved(60.0), B, at(60.0));
    assert_eq!(
        msg(c.handle(&mut s, &RELEASE, B, at(60.0))),
        Some(M::G(Gesture::Select(20_000, 60_000)))
    );
    // Shift-drag pans: dragging right by 10 px shows 10 s earlier.
    let _ = c.handle(
        &mut s,
        &Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::SHIFT,
        )),
        B,
        at(50.0),
    );
    assert!(msg(c.handle(&mut s, &PRESS, B, at(50.0))).is_none());
    assert_eq!(
        msg(c.handle(&mut s, &moved(60.0), B, at(60.0))),
        Some(M::G(Gesture::Pan(-10_000)))
    );
    assert_eq!(msg(c.handle(&mut s, &RELEASE, B, at(60.0))), None);
    let _ = c.handle(
        &mut s,
        &Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::empty(),
        )),
        B,
        at(50.0),
    );
    // Middle-drag pans too.
    let mid = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Middle));
    let _ = c.handle(&mut s, &mid, B, at(50.0));
    assert_eq!(
        msg(c.handle(&mut s, &moved(45.0), B, at(45.0))),
        Some(M::G(Gesture::Pan(5_000)))
    );
    let _ = c.handle(
        &mut s,
        &Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Middle)),
        B,
        at(45.0),
    );
    // Double-click resets.
    let mut s = ChartState::default();
    let _ = c.handle(&mut s, &PRESS, B, at(30.0));
    let _ = c.handle(&mut s, &RELEASE, B, at(30.0));
    assert_eq!(
        msg(c.handle(&mut s, &PRESS, B, at(30.0))),
        Some(M::G(Gesture::Reset))
    );
    // Replay: a click (no drag) moves the cursor, on release.
    let mut r = gesture_chart();
    r.on_click = Some(Box::new(M::Click));
    let mut s = ChartState::default();
    assert!(msg(r.handle(&mut s, &PRESS, B, at(25.0))).is_none());
    assert_eq!(
        msg(r.handle(&mut s, &RELEASE, B, at(25.0))),
        Some(M::Click(25_000))
    );
    // A chart without gestures ignores the wheel (the page scrolls instead).
    let plain: TimeChart<M> = TimeChart::new(0, 100_000, Pal::DARK, Units::default());
    assert!(plain
        .handle(&mut ChartState::default(), &wheel, B, at(50.0))
        .is_none());
}

/// The static layer is cached: the same content is never re-tessellated (hover only
/// redraws the overlay), and any change to what it draws invalidates it.
#[test]
fn the_static_layer_is_rebuilt_only_when_its_content_changes() {
    let mk = |last: f64| {
        let mut c: TimeChart<()> = TimeChart::new(0, 100_000, Pal::DARK, Units::default());
        c.series.push(Series::line(
            "util",
            Pal::DARK.util,
            pts(&[(10_000, Some(1.0)), (20_000, Some(last))]),
            0.0,
            100.0,
            Fmt::Pct,
        ));
        c
    };
    let s = ChartState::default();
    let size = Size::new(300.0, 80.0);
    assert!(mk(5.0).stale_cache(&s, size), "first draw builds");
    assert!(
        !mk(5.0).stale_cache(&s, size),
        "a rebuilt view with the same data reuses it"
    );
    assert!(mk(6.0).stale_cache(&s, size), "a new value invalidates");
    assert!(!mk(6.0).stale_cache(&s, size));
    assert!(
        mk(6.0).stale_cache(&s, Size::new(301.0, 80.0)),
        "a resize too"
    );
    let mut light = mk(6.0);
    light.pal = Pal::LIGHT;
    assert!(
        light.stale_cache(&s, Size::new(301.0, 80.0)),
        "a theme switch too"
    );
}

/// Cycle-1 grading: series were not clipped to the plot. After a zoom/pan (and with
/// rollup backfill before t0) lines and fills were drawn under the y-axis labels and over
/// the right axis. Differential: the same chart rendered with its series spilling a
/// minute past BOTH edges and with the series cut to the window must be pixel-identical
/// everywhere outside the plot (the axis labels are the same in both), and the spill
/// must still be drawn inside it.
#[test]
fn series_never_draw_outside_the_plot() {
    use crate::app::Message;
    const MAGENTA: Color = Color::from_rgb(1.0, 0.0, 1.0);
    const CYAN: Color = Color::from_rgb(0.0, 1.0, 1.0);
    let (t0, t1) = (1_000_000u64, 1_300_000u64);
    let wide: Vec<Pt> = (0..=420u64)
        // Half a second off the grid: no sample sits exactly on an edge, so the clipped
        // spill (cut AT the edge) differs from the in-window points (starting inside it).
        .map(|i| Pt::new(t0 - 60_000 + 500 + i * 1_000, Some(40.0 + (i % 40) as f64)))
        .collect();
    let size = Size::new(420.0, 220.0);
    let render = |pts: Vec<Pt>| {
        let mut c: TimeChart<Message> = TimeChart::new(t0, t1, Pal::DARK, Units::default());
        c.y_labels = true;
        c.axis = true;
        c.series
            .push(Series::line("util", MAGENTA, pts.clone(), 0.0, 100.0, Fmt::Pct).filled());
        // A second, different scale: the right-axis gutter exists and must stay clean too.
        c.series
            .push(Series::line("power", CYAN, pts, 0.0, 400_000.0, Fmt::Watts));
        let map = c.layout(size);
        let el: iced::Element<'_, Message> = c.view(iced::Length::Fill, iced::Length::Fill);
        let mut sim = crate::snapshots::simulator(size, el);
        let snap = sim.snapshot(&Pal::DARK.iced_theme()).unwrap();
        (map, crate::snapshots::pixels(&snap))
    };
    let inside_only: Vec<Pt> = wide
        .iter()
        .copied()
        .filter(|p| p.t >= t0 && p.t <= t1)
        .collect();
    let (map, (w, h, spill)) = render(wide);
    let (_, (_, _, cut)) = render(inside_only);
    let scale = w as f32 / size.width;
    let (left, right) = (map.plot.x * scale, (map.plot.x + map.plot.width) * scale);
    let mut differ_inside = 0;
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let same = spill[i..i + 4] == cut[i..i + 4];
            let xf = x as f32;
            if xf < left - 1.5 || xf > right + 1.5 {
                assert!(
                    same,
                    "a series pixel at ({x},{y}) lies outside the plot [{left}..{right}]"
                );
            } else if !same {
                differ_inside += 1;
            }
        }
    }
    // Control: the spilled points DO change the plot's own edge columns (the line enters
    // from the edge), so the test would see an unclipped draw.
    assert!(differ_inside > 0, "the spill reaches the plot edge");
}

/// Render one chart alone and return its layout plus its RGBA pixels.
fn render_chart(c: TimeChart<crate::app::Message>, size: Size) -> (Map, (u32, u32, Vec<u8>)) {
    let map = c.layout(size);
    let el: iced::Element<'_, crate::app::Message> = c.view(iced::Length::Fill, iced::Length::Fill);
    let mut sim = crate::snapshots::simulator(size, el);
    let snap = sim.snapshot(&Pal::DARK.iced_theme()).unwrap();
    (map, crate::snapshots::pixels(&snap))
}

/// Logical-pixel positions of every strongly magenta pixel.
fn magenta(px: &(u32, u32, Vec<u8>), size: Size) -> Vec<(f32, f32)> {
    let (w, h, buf) = px;
    let scale = *w as f32 / size.width;
    let mut out = Vec::new();
    for y in 0..*h {
        for x in 0..*w {
            let i = ((y * w + x) * 4) as usize;
            let (r, g, b) = (buf[i], buf[i + 1], buf[i + 2]);
            if r > 170 && b > 170 && g < 90 {
                out.push(((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale));
            }
        }
    }
    out
}

/// Cycle-2 grading: `with_clip` + a compensating translate drew every series 34 px left
/// and 4 px up of its axes on wgpu (and unclipped on tiny-skia). A known step must land
/// exactly where the map puts it: its ends at the plot edges, its rise at map.x(step),
/// its levels at map.y(v) — on whichever backend renders.
#[test]
fn a_series_is_drawn_where_the_axes_say() {
    use crate::app::Message;
    const MAGENTA: Color = Color::from_rgb(1.0, 0.0, 1.0);
    let (t0, t1) = (1_000_000u64, 1_300_000u64);
    let step = t0 + 150_000;
    let pts: Vec<Pt> = (0..=300u64)
        .map(|i| {
            let t = t0 + i * 1_000;
            Pt::new(t, Some(if t < step { 20.0 } else { 80.0 }))
        })
        .collect();
    let size = Size::new(420.0, 220.0);
    let mut c: TimeChart<Message> = TimeChart::new(t0, t1, Pal::DARK, Units::default());
    c.y_labels = true;
    c.axis = true;
    c.series
        .push(Series::line("util", MAGENTA, pts, 0.0, 100.0, Fmt::Pct));
    let (map, px) = render_chart(c, size);
    let m = magenta(&px, size);
    assert!(!m.is_empty(), "the line is drawn");
    let min_x = m.iter().map(|p| p.0).fold(f32::MAX, f32::min);
    let max_x = m.iter().map(|p| p.0).fold(f32::MIN, f32::max);
    assert!(
        (min_x - map.x(t0)).abs() <= 2.0,
        "the line starts at the plot's left edge {}: {min_x}",
        map.x(t0)
    );
    assert!(
        (max_x - map.x(t1)).abs() <= 2.0,
        "the line ends at the plot's right edge {}: {max_x}",
        map.x(t1)
    );
    // The rise: the pixels between the two levels.
    let (y_lo, y_hi) = (map.y(20.0, 0.0, 100.0), map.y(80.0, 0.0, 100.0));
    let rise: Vec<f32> = m
        .iter()
        .filter(|p| p.1 < y_lo - 10.0 && p.1 > y_hi + 10.0)
        .map(|p| p.0)
        .collect();
    assert!(!rise.is_empty(), "the step's rise is drawn");
    let rise_x = rise.iter().sum::<f32>() / rise.len() as f32;
    // The rise runs between the last 20% point and the first 80% one (1 s apart).
    let want = (map.x(step - 1_000) + map.x(step)) / 2.0;
    assert!(
        (rise_x - want).abs() <= 2.0,
        "the rise sits at map.x(step) {want}: {rise_x}"
    );
    // The levels.
    let level = |x: f32| -> f32 {
        let ys: Vec<f32> = m
            .iter()
            .filter(|p| (p.0 - x).abs() < 1.0)
            .map(|p| p.1)
            .collect();
        ys.iter().sum::<f32>() / ys.len().max(1) as f32
    };
    let q1 = map.x(t0 + 75_000);
    let q3 = map.x(t0 + 225_000);
    assert!(
        (level(q1) - y_lo).abs() <= 2.0,
        "20% at {y_lo}: {}",
        level(q1)
    );
    assert!(
        (level(q3) - y_hi).abs() <= 2.0,
        "80% at {y_hi}: {}",
        level(q3)
    );
}

/// Cycle-2 grading: values above ~80% vanished from the small sparklines (the translate
/// pushed them above the clip). A 96% value inside a 28 px tile must be drawn, at
/// map.y(96), from the left edge.
#[test]
fn a_top_of_range_value_shows_in_a_sparkline() {
    use crate::app::Message;
    const MAGENTA: Color = Color::from_rgb(1.0, 0.0, 1.0);
    let (t0, t1) = (1_000_000u64, 1_060_000u64);
    let pts: Vec<Pt> = (0..=60u64)
        .map(|i| Pt::new(t0 + i * 1_000, Some(96.0)))
        .collect();
    let size = Size::new(90.0, 28.0);
    let mut c: TimeChart<Message> = TimeChart::new(t0, t1, Pal::DARK, Units::default());
    c.hover = false;
    let mut s = Series::line("util", MAGENTA, pts, 0.0, 100.0, Fmt::Pct);
    s.width = 1.5;
    c.series.push(s);
    let (map, px) = render_chart(c, size);
    let m = magenta(&px, size);
    assert!(!m.is_empty(), "a 96% line is drawn in a sparkline");
    let y = m.iter().map(|p| p.1).sum::<f32>() / m.len() as f32;
    let want = map.y(96.0, 0.0, 100.0);
    assert!((y - want).abs() <= 1.5, "at map.y(96) {want}: {y}");
    let min_x = m.iter().map(|p| p.0).fold(f32::MAX, f32::min);
    assert!(min_x <= map.x(t0) + 2.0, "from the left edge: {min_x}");
}

#[test]
fn clip_x_cuts_at_the_edges_with_the_entering_slope() {
    let p = |x: f32, y: f32| Point::new(x, y);
    // Enters from the left, leaves at the right.
    let out = clip_x(
        &[p(0.0, 0.0), p(20.0, 20.0), p(40.0, 40.0), p(60.0, 60.0)],
        10.0,
        50.0,
    );
    assert_eq!(
        out,
        vec![p(10.0, 10.0), p(20.0, 20.0), p(40.0, 40.0), p(50.0, 50.0)]
    );
    // One segment spanning the whole band.
    assert_eq!(
        clip_x(&[p(0.0, 0.0), p(100.0, 100.0)], 10.0, 50.0),
        vec![p(10.0, 10.0), p(50.0, 50.0)]
    );
    // Entirely outside: nothing.
    assert!(clip_x(&[p(0.0, 0.0), p(5.0, 5.0)], 10.0, 50.0).is_empty());
    assert!(clip_x(&[p(60.0, 0.0), p(70.0, 5.0)], 10.0, 50.0).is_empty());
    // A point on the edge is kept once.
    assert_eq!(
        clip_x(&[p(5.0, 0.0), p(10.0, 2.0), p(20.0, 2.0)], 10.0, 50.0),
        vec![p(10.0, 2.0), p(20.0, 2.0)]
    );
}

/// Cycle-2 grading (real i915): a VRAM series whose total was never reported and that
/// had no reading drew a right axis "0M / 0M / 0". A series with nothing in view gets no
/// axis; the next one that has readings takes it.
#[test]
fn a_series_with_nothing_in_view_gets_no_axis() {
    let mut c: TimeChart<()> = TimeChart::new(0, 100, Pal::DARK, Units::default());
    c.y_labels = true;
    let none = pts(&[(10, None), (50, None)]);
    let some = pts(&[(10, Some(1.0)), (50, Some(2.0))]);
    c.series.push(Series::line(
        "util",
        Pal::DARK.util,
        none.clone(),
        0.0,
        100.0,
        Fmt::Pct,
    ));
    c.series.push(Series::line(
        "VRAM",
        Pal::DARK.vram,
        none,
        0.0,
        1.0,
        Fmt::Bytes,
    ));
    assert!(
        c.left_axis().is_none() && c.right_axis().is_none(),
        "nothing to read against"
    );
    c.series.push(Series::line(
        "power",
        Pal::DARK.amber,
        some.clone(),
        0.0,
        200_000.0,
        Fmt::Watts,
    ));
    assert_eq!(c.left_axis().map(|s| s.label.as_str()), Some("power"));
    assert!(c.right_axis().is_none());
    c.series.push(Series::line(
        "temp",
        Pal::DARK.red,
        some,
        30.0,
        100.0,
        Fmt::Temp,
    ));
    assert_eq!(c.right_axis().map(|s| s.label.as_str()), Some("temp"));
    // Readings outside the window do not count.
    let mut late: TimeChart<()> = TimeChart::new(0, 100, Pal::DARK, Units::default());
    late.y_labels = true;
    late.series.push(Series::line(
        "u",
        Pal::DARK.util,
        pts(&[(500, Some(3.0))]),
        0.0,
        100.0,
        Fmt::Pct,
    ));
    assert!(late.left_axis().is_none());
}

/// Cycle-2 grading: the live hero's event dots were not clickable (only Replay had a
/// click). A click on a dot publishes its event's time; a click elsewhere publishes
/// nothing; a drag across a dot still selects.
#[test]
fn a_click_on_an_event_dot_reaches_its_event() {
    #[derive(Debug, PartialEq)]
    enum N {
        G(Gesture),
        Marker(u64),
    }
    let mut c: TimeChart<N> = TimeChart::new(0, 100_000, Pal::DARK, Units::default());
    c.on_gesture = Some(Box::new(N::G));
    c.on_marker = Some(Box::new(N::Marker));
    c.markers.push(Marker {
        t: 40_000,
        color: Pal::DARK.red,
        label: "GPU0 began throttling".into(),
    });
    let m = |a: Option<canvas::Action<N>>| a.and_then(|a| a.into_inner().0);
    // x=40 is t=40 s (100 px plot); a click 3 px off still hits it — in the event lane
    // under the plot (60 px chart: 4 px top + 40 px plot, the lane from y=44), where the
    // dots are drawn. Checklist cycle 2: the same x in the plot above is not a dot.
    let lane = |x: f32| mouse::Cursor::Available(Point::new(x + STROKE_ROOM, 53.0));
    let mut s = ChartState::default();
    assert!(m(c.handle(&mut s, &PRESS, B, lane(43.0))).is_none());
    assert_eq!(
        m(c.handle(&mut s, &RELEASE, B, lane(43.0))),
        Some(N::Marker(40_000))
    );
    let mut s = ChartState::default();
    let _ = c.handle(&mut s, &PRESS, B, at(43.0));
    assert!(
        m(c.handle(&mut s, &RELEASE, B, at(43.0))).is_none(),
        "the plot above a dot"
    );
    // Far from any dot: nothing (no on_click on the live chart).
    let mut s = ChartState::default();
    let _ = c.handle(&mut s, &PRESS, B, lane(80.0));
    assert!(m(c.handle(&mut s, &RELEASE, B, lane(80.0))).is_none());
    // Checklist cycle 2: a click IN THE PLOT above the dot's time is a click on the
    // chart, not on the dot — it rewound the live chart into Replay from anywhere within
    // 6 px of any event's time. It publishes nothing and engages the chart, so the
    // wheel hint's "(or click the chart first)" holds on Live: a plain wheel now zooms.
    let mut s = ChartState::default();
    let _ = c.handle(&mut s, &PRESS, B, at(41.0));
    assert!(m(c.handle(&mut s, &RELEASE, B, at(41.0))).is_none());
    assert!(s.engaged, "a plain click engages the live chart");
    let wheel = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
    });
    assert!(matches!(
        m(c.handle(&mut s, &wheel, B, at(41.0))),
        Some(N::G(Gesture::Zoom { .. }))
    ));
    // The pointer turns into a hand only over the dot itself.
    let s = ChartState::default();
    assert_eq!(
        c.interaction(&s, B, lane(40.0)),
        mouse::Interaction::Pointer
    );
    assert_ne!(c.interaction(&s, B, at(40.0)), mouse::Interaction::Pointer);
    // A drag that starts on the dot is a selection, not a click.
    let mut s = ChartState::default();
    let _ = c.handle(&mut s, &PRESS, B, lane(40.0));
    let _ = c.handle(&mut s, &moved(70.0), B, lane(70.0));
    assert!(matches!(
        m(c.handle(&mut s, &RELEASE, B, lane(70.0))),
        Some(N::G(Gesture::Select(..)))
    ));
}

/// Cycle-2 grading: at 320×240 the empty note "Nothing recorded in this window" ran over
/// the "50%" and "0M" axis labels. The note wraps inside the plot, and an empty chart
/// draws no y labels: the left gutter stays blank.
#[test]
fn an_empty_note_stays_inside_a_small_plot() {
    use crate::app::Message;
    let size = Size::new(240.0, 120.0);
    let mut c: TimeChart<Message> = TimeChart::new(0, 900_000, Pal::DARK, Units::default());
    c.y_labels = true;
    c.axis = true;
    c.series.push(Series::line(
        "util",
        Pal::DARK.util,
        pts(&[(1000, None)]),
        0.0,
        100.0,
        Fmt::Pct,
    ));
    c.empty_note = Some("This GPU reports none of the shown readings: utilization".into());
    let (map, (w, h, px)) = render_chart(c, size);
    let scale = w as f32 / size.width;
    let gutter = ((map.plot.x - 1.0) * scale) as u32;
    let bg = &px[0..4];
    let mut ink = 0;
    for y in 0..((map.plot.y + map.plot.height) * scale) as u32 {
        for x in 0..gutter {
            let i = ((y * w + x) * 4) as usize;
            if &px[i..i + 4] != bg {
                ink += 1;
            }
        }
    }
    assert!(h > 0);
    assert_eq!(
        ink, 0,
        "nothing drawn in the left gutter (plot from {})",
        map.plot.x
    );
    // The note IS drawn (inside the plot).
    let inside = (0..h)
        .flat_map(|y| (gutter + 4..w - 4).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let i = ((y * w + x) * 4) as usize;
            px[i] > 90 && px[i + 1] > 90 && px[i + 2] > 90
        })
        .count();
    assert!(inside > 50, "the note's glyphs are in the plot: {inside}");
}

/// Cycle-3 grading: rolling the wheel to scroll the dashboard zoomed the hero the moment
/// it passed under the pointer (and silently held Live on a past window). A plain wheel
/// over a chart is now the page's — not captured, no gesture, a "Ctrl+wheel zooms" hint —
/// until the chart is clicked; Ctrl/Cmd+wheel always zooms. Leaving the chart (or a wheel
/// elsewhere) disengages it again.
#[test]
fn a_plain_wheel_scrolls_the_page_until_the_chart_is_clicked() {
    use iced::event::Status;
    let c = gesture_chart();
    let mut s = ChartState::default();
    let wheel = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
    });
    let parts = |a: Option<canvas::Action<M>>| a.map(|a| a.into_inner());
    // Plain wheel, chart not engaged: nothing published, NOT captured (the scrollable
    // gets it), the hint is up.
    let (m, _, st) = parts(c.handle(&mut s, &wheel, B, at(50.0))).expect("a redraw for the hint");
    assert!(m.is_none() && st == Status::Ignored);
    assert!(s.hint_until.is_some());
    // The hint clears itself on the redraw it scheduled.
    let later = std::time::Instant::now() + WHEEL_HINT + std::time::Duration::from_millis(1);
    let _ = c.handle(
        &mut s,
        &Event::Window(iced::window::Event::RedrawRequested(later)),
        B,
        at(50.0),
    );
    assert!(s.hint_until.is_none());
    // A click engages it: the plain wheel zooms, captured.
    let _ = c.handle(&mut s, &PRESS, B, at(50.0));
    let _ = c.handle(&mut s, &RELEASE, B, at(50.0));
    let (m, _, st) = parts(c.handle(&mut s, &wheel, B, at(50.0))).unwrap();
    assert!(matches!(m, Some(M::G(Gesture::Zoom { .. }))) && st == Status::Captured);
    // Leaving the chart disengages.
    let _ = c.handle(&mut s, &moved(500.0), B, at(500.0));
    assert!(msg(c.handle(&mut s, &wheel, B, at(50.0))).is_none());
    // The page scrolling (a wheel elsewhere) disengages too.
    let _ = c.handle(&mut s, &PRESS, B, at(50.0));
    let _ = c.handle(&mut s, &RELEASE, B, at(50.0));
    let _ = c.handle(&mut s, &wheel, B, at(500.0));
    assert!(msg(c.handle(&mut s, &wheel, B, at(50.0))).is_none());
    // Ctrl/Cmd+wheel always zooms.
    let _ = c.handle(
        &mut s,
        &Event::Keyboard(keyboard::Event::ModifiersChanged(
            keyboard::Modifiers::COMMAND,
        )),
        B,
        at(50.0),
    );
    assert!(matches!(
        msg(c.handle(&mut s, &wheel, B, at(50.0))),
        Some(M::G(Gesture::Zoom { .. }))
    ));
}

/// A resize moves the chart under a pointer that did not move: the hover (crosshair and
/// tooltip) is dropped instead of staying frozen at its old position.
#[test]
fn a_resize_clears_the_hover() {
    let c = gesture_chart();
    let mut s = ChartState::default();
    let _ = c.handle(&mut s, &moved(40.0), B, at(40.0));
    assert!(s.at.is_some());
    let r = c.handle(
        &mut s,
        &Event::Window(iced::window::Event::Resized(Size::new(900.0, 600.0))),
        B,
        at(40.0),
    );
    assert!(r.is_some(), "redraws without the tooltip");
    assert!(s.at.is_none());
}

/// Cycle-5 verification (a real window, xdotool): a plain wheel over the hero scrolled
/// the PAGE, and the hover tooltip stayed drawn where the pointer had been — over the
/// drawer that had scrolled under it — until the pointer moved. A wheel the page takes
/// drops the hover like a resize does; the next pointer move restores it.
#[test]
fn a_page_scroll_under_the_pointer_clears_the_hover() {
    let c = gesture_chart();
    let mut s = ChartState::default();
    let wheel = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
    });
    let _ = c.handle(&mut s, &moved(40.0), B, at(40.0));
    assert!(s.at.is_some());
    let r = c.handle(&mut s, &wheel, B, at(40.0));
    assert!(r.is_some(), "redraws without the tooltip");
    assert!(s.at.is_none(), "the page scrolls: no frozen tooltip");
    // A second wheel while the hint is up still drops a hover a move brought back.
    let _ = c.handle(&mut s, &moved(30.0), B, at(30.0));
    assert!(s.at.is_some());
    assert!(c.handle(&mut s, &wheel, B, at(30.0)).is_some());
    assert!(s.at.is_none());
    // A wheel elsewhere (another part of the page) drops a stale hover too.
    s.at = Some(Point::new(10.0, 10.0));
    assert!(c.handle(&mut s, &wheel, B, at(500.0)).is_some());
    assert!(s.at.is_none());
    // An engaged chart zooms and keeps its hover.
    let _ = c.handle(&mut s, &PRESS, B, at(50.0));
    let _ = c.handle(&mut s, &RELEASE, B, at(50.0));
    let _ = c.handle(&mut s, &moved(50.0), B, at(50.0));
    assert!(matches!(
        msg(c.handle(&mut s, &wheel, B, at(50.0))),
        Some(M::G(Gesture::Zoom { .. }))
    ));
    assert!(s.at.is_some());
}

/// Cycle-3 grading: canvas text (x-axis labels, the empty-state note) was drawn over the
/// hover tooltip ("fan — not rec00:19ded"): a renderer draws a layer's text after all
/// its shapes. The tooltip is in its own layer now. Differential: the tooltip's box must
/// be pixel-identical whether or not the chart under it draws axis labels / a note.
#[test]
fn nothing_the_chart_draws_shows_through_the_tooltip() {
    use crate::app::Message;
    let size = Size::new(420.0, 160.0);
    let render = |axis: bool, note: bool, hover: Point| {
        let mut c: TimeChart<Message> = TimeChart::new(0, 300_000, Pal::DARK, Units::default());
        c.axis = axis;
        c.on_gesture = Some(Box::new(Message::Chart));
        if note {
            c.empty_note = Some("Nothing recorded in this window — a long note".into());
        }
        c.series.push(Series::line(
            "util",
            Pal::DARK.util,
            Vec::new(),
            0.0,
            100.0,
            Fmt::Pct,
        ));
        let lines = c.tooltip_lines(c.layout(size).t_at(hover.x), None);
        let bx = tooltip_box(&lines, hover, size);
        let el: iced::Element<'_, Message> = c.view(iced::Length::Fill, iced::Length::Fill);
        let mut sim = crate::snapshots::simulator(size, el);
        sim.point_at(hover);
        let _ = sim.simulate([iced::Event::Mouse(mouse::Event::CursorMoved {
            position: hover,
        })]);
        let snap = sim.snapshot(&Pal::DARK.iced_theme()).unwrap();
        (bx, crate::snapshots::pixels(&snap))
    };
    let region = |(bx, by, w, h): (f32, f32, f32, f32), px: &(u32, u32, Vec<u8>)| {
        let scale = px.0 as f32 / size.width;
        let mut out = Vec::new();
        // 2 px inside the border (its anti-aliasing is shared with what is under it).
        for y in ((by + 2.0) * scale) as u32..((by + h - 2.0) * scale) as u32 {
            for x in ((bx + 2.0) * scale) as u32..((bx + w - 2.0) * scale) as u32 {
                let i = ((y * px.0 + x) * 4) as usize;
                out.extend_from_slice(&px.2[i..i + 4]);
            }
        }
        out
    };
    // Near the bottom: the box covers the x-axis labels.
    let low = Point::new(30.0, 150.0);
    let (b1, with_axis) = render(true, false, low);
    let (b2, without) = render(false, false, low);
    assert_eq!(b1, b2);
    assert!(
        region(b1, &with_axis) == region(b2, &without),
        "axis labels show through the tooltip"
    );
    // In the middle: the box covers the centred empty note.
    let mid = Point::new(150.0, 70.0);
    let (b1, with_note) = render(false, true, mid);
    let (b2, without) = render(false, false, mid);
    assert!(
        region(b1, &with_note) == region(b2, &without),
        "the empty note shows through the tooltip"
    );
}

/// Grading cycle 4: on the shipped process-record screenshot the last two lane pills,
/// "31" and "4", touched and read "314". Clusters start a new group 28 px from their
/// FIRST dot, but a pill sits at its cluster's MIDPOINT (and the right-edge clamp pushes
/// it further left). The drawn marks now never come within `LANE_GAP_PX`; every event
/// is still counted exactly once.
#[test]
fn lane_pills_never_touch_and_every_event_is_counted_once() {
    use super::lane::{lane_width, LANE_GAP_PX};
    let size = Size::new(400.0, 200.0);
    let span = 1_000_000u64;
    let mut c: TimeChart<()> = TimeChart::new(0, span, Pal::DARK, Units::default());
    c.axis = true;
    let plot = c.layout(size).plot;
    let at = |dx: f32| (f64::from(dx / plot.width) * span as f64) as u64;
    let mk = |xs: Vec<f32>| -> Vec<Marker> {
        xs.into_iter()
            .map(|dx| Marker {
                t: at(dx),
                color: Pal::DARK.amber,
                label: String::new(),
            })
            .collect()
    };
    let check = |c: &TimeChart<()>, what: &str| {
        let map = c.layout(size);
        let marks = c.lane_marks(&map);
        let counted: usize = marks.iter().map(|m| m.members.len()).sum();
        assert_eq!(counted, c.markers.len(), "{what}: every event counted once");
        for m in &marks {
            let (l, r) = m.extent();
            assert!(
                l >= plot.x - 0.01 && r <= plot.x + plot.width + 0.01,
                "{what}: {m:?}"
            );
            assert!((m.w - lane_width(m.members.len())).abs() < 1e-3);
        }
        for pair in marks.windows(2) {
            assert!(
                pair[1].extent().0 >= pair[0].extent().1 + LANE_GAP_PX - 0.01,
                "{what}: {:?} touches {:?}",
                pair[0],
                pair[1]
            );
        }
        marks
    };
    // The screenshot's shape: 31 events across 28 px, then 4 just past the cluster.
    let mut xs: Vec<f32> = (0..31).map(|i| 100.0 + i as f32 * 28.0 / 30.0).collect();
    xs.extend([128.2, 128.3, 128.4, 128.5]);
    c.markers = mk(xs);
    // The fixture reproduces the bug: drawn at the raw cluster midpoints, the pills
    // would overlap.
    let map = c.layout(size);
    let raw = c.marker_clusters(&map);
    assert_eq!(raw.len(), 2);
    let (w0, w1) = (lane_width(raw[0].1.len()), lane_width(raw[1].1.len()));
    assert!(
        raw[1].0 - w1 / 2.0 < raw[0].0 + w0 / 2.0,
        "the old layout overlapped"
    );
    let marks = check(&c, "31 then 4");
    assert_eq!(marks.len(), 1, "merged into one counted pill");
    assert_eq!(marks[0].label(), "35");
    // The checklist's dots at plot-relative 0, 27 and 28.5.
    c.markers = mk(vec![0.0, 27.0, 28.5]);
    check(&c, "0/27/28.5");
    // The right edge: the clamp used to push the last pill onto its neighbour.
    let w = plot.width;
    c.markers = mk(vec![w - 30.0, w - 29.0, w - 6.0, w - 3.0, w - 1.0, w]);
    check(&c, "right edge");
    c.markers = mk(vec![0.0, 0.5, 1.0, 14.0, 15.0]);
    check(&c, "left edge");
    // Seeded dense and sparse runs, up to "99+" pills.
    let mut x: u64 = 0xC1A5;
    for round in 0..200 {
        let n = 1 + (round * 7) % 400;
        c.markers = mk((0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % 10_000) as f32 / 10_000.0 * w
            })
            .collect());
        check(&c, &format!("round {round}"));
    }
}

/// Cycle-1 grading: the "Ctrl+wheel zooms (or click the chart first)" hint never showed on
/// the hero chart — `draw_top` drew it only with no hover, and the pointer that turned the
/// wheel is always hovering. Rendered for real: hover, then a plain wheel; the hint box
/// appears centred in the plot (and the tooltip, which would overlap it, steps aside).
#[test]
fn the_wheel_hint_shows_while_the_pointer_hovers() {
    use crate::app::Message;
    let size = Size::new(800.0, 300.0);
    let (t0, t1) = (1_000_000u64, 1_600_000u64);
    let mut c: TimeChart<Message> = TimeChart::new(t0, t1, Pal::DARK, Units::default());
    c.axis = true;
    c.y_labels = true;
    c.series.push(Series::line(
        "util",
        Pal::DARK.util,
        (0..=600u64)
            .map(|i| Pt::new(t0 + i * 1000, Some(10.0)))
            .collect(),
        0.0,
        100.0,
        Fmt::Pct,
    ));
    c.on_gesture = Some(Box::new(Message::Chart));
    let map = c.layout(size);
    // The pointer near the plot's left edge: its tooltip sits well left of the centre.
    let p = Point::new(map.plot.x + 20.0, map.plot.y + map.plot.height * 0.8);
    let el: iced::Element<'_, Message> = c.view(iced::Length::Fill, iced::Length::Fill);
    let mut sim = crate::snapshots::simulator(size, el);
    sim.point_at(p);
    let _ = sim.simulate([Event::Mouse(mouse::Event::CursorMoved { position: p })]);
    let hover = crate::snapshots::pixels(&sim.snapshot(&Pal::DARK.iced_theme()).unwrap());
    let _ = sim.simulate([Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: -1.0 },
    })]);
    let hinted = crate::snapshots::pixels(&sim.snapshot(&Pal::DARK.iced_theme()).unwrap());
    let (w, _, a) = &hover;
    let (_, _, b) = &hinted;
    let scale = *w as f32 / size.width;
    // The centre band of the plot, where the hint box is drawn.
    let cx = map.plot.x + map.plot.width / 2.0;
    let cy = map.plot.y + map.plot.height / 2.0;
    let mut changed = 0;
    for y in ((cy - 10.0) * scale) as u32..((cy + 10.0) * scale) as u32 {
        for x in ((cx - 120.0) * scale) as u32..((cx + 120.0) * scale) as u32 {
            let i = ((y * w + x) * 4) as usize;
            if a[i..i + 4] != b[i..i + 4] {
                changed += 1;
            }
        }
    }
    assert!(
        changed > 500,
        "the hint box is drawn over the hovered chart ({changed} px changed)"
    );
}
