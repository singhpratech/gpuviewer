//! The chart as an iced `canvas::Program`: the redraw cache key, and the mouse — wheel
//! zoom at the cursor, drag select, shift/middle-drag pan, double-click reset.

use super::*;

pub(super) fn size_bottom(frame: &Frame) -> f32 {
    frame.height()
}

pub(super) fn axis_value(f: Fmt, v: f64, u: Units) -> String {
    match f {
        Fmt::Pct => format!("{v:.0}%"),
        Fmt::Watts => format!("{:.0}W", v / 1000.0),
        Fmt::Temp => format!("{:.0}°", u.temp_value(v)),
        Fmt::Mhz | Fmt::Rpm => format!("{v:.0}"),
        // Compact: the label gutter is narrow.
        Fmt::Bytes => {
            let g = u.gib_value(v.max(0.0) as u64);
            if g >= 1.0 {
                format!("{g:.0}{}", &u.big_unit()[..1])
            } else if v <= 0.0 {
                "0".into()
            } else {
                format!("{:.0}M", v / (1u64 << 20) as f64)
            }
        }
    }
}

/// FNV-1a over bytes (the cache key; not a security boundary).
pub(super) struct Fnv(pub(super) u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    pub(super) fn bytes(&mut self, b: impl IntoIterator<Item = u8>) {
        for b in b {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
    pub(super) fn u(&mut self, v: u64) {
        self.bytes(v.to_le_bytes());
    }
    pub(super) fn f(&mut self, v: f32) {
        self.u(u64::from(v.to_bits()));
    }
    pub(super) fn c(&mut self, c: Color) {
        self.bytes(c.into_rgba8());
    }
    pub(super) fn s(&mut self, s: &str) {
        self.u(s.len() as u64);
        self.bytes(s.bytes());
    }
}

/// A button held on the chart: a selection drag, or a pan.
#[derive(Clone, Copy, Debug)]
pub(super) struct Press {
    pub(super) x0: f32,
    /// Where the press landed vertically: only a press in the event lane hits a dot.
    pub(super) y0: f32,
    pub(super) last_x: f32,
    pub(super) pan: bool,
    pub(super) moved: bool,
}

/// Two presses this close in time (and within 6 px) are a double-click.
pub(super) const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

/// Drags shorter than this (px) are clicks.
pub(super) const DRAG_PX: f32 = 4.0;

/// Per-chart widget state: hover, an active drag, the click history (double-click), the
/// held modifiers (shift-drag pans), and the cached static layer with its content key.
#[derive(Default)]
pub struct ChartState {
    pub(super) at: Option<Point>,
    pub(super) press: Option<Press>,
    /// The last left press (time, x): a second one close by is a double-click.
    pub(super) last_click: Option<(std::time::Instant, Point)>,
    pub(super) modifiers: keyboard::Modifiers,
    pub(super) cache: canvas::Cache,
    pub(super) key: Cell<Option<u64>>,
    /// The chart was clicked and the pointer has not left it since: a plain wheel then
    /// zooms. Otherwise only Ctrl/Cmd+wheel does — a page scrolled under a resting
    /// pointer must scroll, never zoom whichever chart passes under it.
    pub(super) engaged: bool,
    /// A plain wheel over a chart that is not engaged: show "Ctrl+wheel zooms" until
    /// this instant (cleared on the redraw it schedules).
    pub(super) hint_until: Option<std::time::Instant>,
}

/// How long the "Ctrl+wheel zooms" hint stays up after a plain wheel over a chart.
pub(super) const WHEEL_HINT: std::time::Duration = std::time::Duration::from_millis(1600);

/// The hint a plain wheel over a chart shows (the platform's command key).
pub const WHEEL_HINT_TEXT: &str = if cfg!(target_os = "macos") {
    "\u{2318}+wheel zooms (or click the chart first)"
} else {
    "Ctrl+wheel zooms (or click the chart first)"
};

impl<Message> TimeChart<Message> {
    pub(super) fn local(cursor: mouse::Cursor, bounds: Rectangle) -> Option<Point> {
        cursor
            .position()
            .map(|p| Point::new(p.x - bounds.x, p.y - bounds.y))
    }

    /// Whether the cached static layer must be rebuilt for `size` (and remember the
    /// new key). Hover, drags and redraws that change nothing the layer draws reuse it.
    pub(super) fn stale_cache(&self, state: &ChartState, size: Size) -> bool {
        let key = self.content_key(size);
        let stale = state.key.get() != Some(key);
        state.key.set(Some(key));
        stale
    }

    /// The input handling of [`canvas::Program::update`], callable without a renderer.
    pub fn handle(
        &self,
        state: &mut ChartState,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        let map = self.layout(bounds.size());
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => {
                state.modifiers = *m;
                None
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let mut out = None;
                if let (Some(p), Some(pos)) = (state.press.as_mut(), Self::local(cursor, bounds)) {
                    if (pos.x - p.x0).abs() > DRAG_PX {
                        p.moved = true;
                    }
                    if p.pan {
                        let dx = pos.x - p.last_x;
                        p.last_x = pos.x;
                        let per_px = self.t1.saturating_sub(self.t0) as f64
                            / f64::from(map.plot.width.max(1.0));
                        // Dragging right brings earlier time into view.
                        let ms = -(f64::from(dx) * per_px) as i64;
                        if let (Some(f), true) = (&self.on_gesture, ms != 0) {
                            out = Some(canvas::Action::publish(f(Gesture::Pan(ms))).and_capture());
                        }
                    } else {
                        p.last_x = pos.x;
                        out = Some(canvas::Action::request_redraw().and_capture());
                    }
                }
                if state.press.is_none() && cursor.position_in(bounds).is_none() {
                    state.engaged = false;
                }
                if self.hover {
                    let at = cursor.position_in(bounds);
                    if at != state.at {
                        state.at = at;
                        out = out.or(Some(canvas::Action::request_redraw()));
                    }
                }
                out
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                state.engaged = false;
                state.at.take().map(|_| canvas::Action::request_redraw())
            }
            // A resize moves the chart under a pointer that did not move: the old hover
            // (crosshair + tooltip) would stay frozen where it was.
            Event::Window(iced::window::Event::Resized(_)) => {
                state.engaged = false;
                let had = state.at.take().is_some() | state.press.take().is_some();
                had.then(canvas::Action::request_redraw)
            }
            Event::Window(iced::window::Event::RedrawRequested(now)) => {
                let until = state.hint_until?;
                if *now >= until {
                    state.hint_until = None;
                    Some(canvas::Action::request_redraw())
                } else {
                    Some(canvas::Action::request_redraw_at(until))
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(
                b @ (mouse::Button::Left | mouse::Button::Middle),
            )) => {
                let pos = cursor.position_in(bounds)?;
                let gestures = self.on_gesture.is_some();
                state.engaged = gestures;
                state.hint_until = None;
                if *b == mouse::Button::Middle {
                    if !gestures {
                        return None;
                    }
                    state.press = Some(Press {
                        x0: pos.x,
                        y0: pos.y,
                        last_x: pos.x,
                        pan: true,
                        moved: false,
                    });
                    return Some(canvas::Action::capture());
                }
                let now = std::time::Instant::now();
                let double = state.last_click.is_some_and(|(t, p)| {
                    now.duration_since(t) <= DOUBLE_CLICK && p.distance(pos) < 6.0
                });
                state.last_click = (!double).then_some((now, pos));
                if let (Some(f), true) = (&self.on_gesture, double) {
                    state.press = None;
                    return Some(canvas::Action::publish(f(Gesture::Reset)).and_capture());
                }
                if !gestures && self.on_click.is_none() && self.on_marker.is_none() {
                    return None;
                }
                state.press = Some(Press {
                    x0: pos.x,
                    y0: pos.y,
                    last_x: pos.x,
                    pan: gestures && state.modifiers.shift(),
                    moved: false,
                });
                Some(canvas::Action::capture())
            }
            Event::Mouse(mouse::Event::ButtonReleased(
                mouse::Button::Left | mouse::Button::Middle,
            )) => {
                let p = state.press.take()?;
                if p.pan {
                    return Some(canvas::Action::request_redraw().and_capture());
                }
                if p.moved {
                    if let Some(f) = &self.on_gesture {
                        let (a, b) = (map.t_at(p.x0), map.t_at(p.last_x));
                        return Some(
                            canvas::Action::publish(f(Gesture::Select(a, b))).and_capture(),
                        );
                    }
                    return Some(canvas::Action::request_redraw());
                }
                if let Some(f) = &self.on_marker {
                    if let Some(m) = self.marker_hit(p.x0, p.y0, &map) {
                        return Some(canvas::Action::publish(f(m.t)).and_capture());
                    }
                }
                let f = self.on_click.as_ref()?;
                Some(canvas::Action::publish(f(map.t_at(p.x0))).and_capture())
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let f = self.on_gesture.as_ref()?;
                let Some(pos) = cursor.position_in(bounds) else {
                    // The wheel turned elsewhere (the page scrolling): a later wheel
                    // that finds this chart under the pointer is still the page's.
                    state.engaged = false;
                    return state.at.take().map(|_| canvas::Action::request_redraw());
                };
                if !state.modifiers.command() && !state.engaged {
                    // Not captured: the page scrolls. Say how to zoom instead. The chart
                    // moves under a pointer that did not: drop the hover (crosshair and
                    // tooltip) — it stayed drawn where the pointer USED to be, over the
                    // drawer, until the pointer moved again. The next move restores it.
                    let shown = state.hint_until.is_some();
                    let hovered = state.at.take().is_some();
                    state.hint_until = Some(std::time::Instant::now() + WHEEL_HINT);
                    return (!shown || hovered).then(canvas::Action::request_redraw);
                }
                let lines = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => *y,
                    mouse::ScrollDelta::Pixels { y, .. } => *y / 40.0,
                };
                if lines == 0.0 || !lines.is_finite() {
                    return None;
                }
                // Wheel up (away from the user) zooms in, as in maps and browsers.
                let factor = 0.8f64.powf(f64::from(lines));
                Some(
                    canvas::Action::publish(f(Gesture::Zoom {
                        at: map.t_at(pos.x),
                        factor,
                    }))
                    .and_capture(),
                )
            }
            _ => None,
        }
    }
}

/// Which part of a chart one canvas draws (see [`TimeChart::view`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The cached static layer only (grid, holes, series, axes, notes); no input.
    Base,
    /// The interactive layer only: input, the selection band, the crosshair and the
    /// hover tooltip.
    Top,
    /// Both in one canvas (a chart with no hover and no gestures: a sparkline).
    Whole,
}

/// A canvas over a shared [`TimeChart`]: the base and top of one chart hold the same
/// `Rc`, so the data is built once per view.
pub struct Layer<Message> {
    pub chart: Rc<TimeChart<Message>>,
    pub part: Part,
}

impl<Message: 'static> TimeChart<Message> {
    /// The chart as an element. With hover or gestures it is TWO canvases in a stack: a
    /// renderer draws every text of a layer after all of its shapes, so the axis labels
    /// and the empty-state note of a single canvas were painted OVER the tooltip's box
    /// ("fan — not rec00:19ded"). The stack puts the interactive layer in a layer of its
    /// own, above everything the static one draws.
    pub fn view<'a>(
        self,
        width: impl Into<Length>,
        height: impl Into<Length>,
    ) -> iced::Element<'a, Message> {
        let (w, h) = (width.into(), height.into());
        let interactive = self.hover
            || self.on_gesture.is_some()
            || self.on_click.is_some()
            || self.on_marker.is_some();
        let chart = Rc::new(self);
        if !interactive {
            return iced::widget::canvas(Layer {
                chart,
                part: Part::Whole,
            })
            .width(w)
            .height(h)
            .into();
        }
        iced::widget::stack![
            iced::widget::canvas(Layer {
                chart: chart.clone(),
                part: Part::Base,
            })
            .width(w)
            .height(h),
            iced::widget::canvas(Layer {
                chart,
                part: Part::Top,
            })
            .width(w)
            .height(h),
        ]
        .into()
    }
}

impl<Message> TimeChart<Message> {
    /// The static layer, from the cache unless its content changed.
    pub(super) fn draw_base(
        &self,
        state: &ChartState,
        renderer: &Renderer,
        size: Size,
    ) -> Geometry {
        let map = self.layout(size);
        // Rebuilt only when what it draws changed; hover and drags redraw just the top.
        if self.stale_cache(state, size) {
            state.cache.clear();
        }
        state
            .cache
            .draw(renderer, size, |frame| self.draw_static(frame, &map))
    }

    /// The interactive layer: the selection band, the crosshair with its dots, the hover
    /// tooltip and the wheel hint — drawn last, so nothing the base draws lands on them.
    pub(super) fn draw_top(
        &self,
        state: &ChartState,
        renderer: &Renderer,
        bounds: Rectangle,
    ) -> Geometry {
        let map = self.layout(bounds.size());
        let mut frame = Frame::new(renderer, bounds.size());
        let p = &self.pal;
        // A selection drag in progress: the range it will zoom to.
        if let Some(pr) = state
            .press
            .filter(|pr| !pr.pan && pr.moved && self.on_gesture.is_some())
        {
            let a = pr.x0.min(pr.last_x).max(map.plot.x);
            let b = pr.x0.max(pr.last_x).min(map.plot.x + map.plot.width);
            if b > a {
                frame.fill_rectangle(
                    Point::new(a, map.plot.y),
                    Size::new(b - a, map.plot.height),
                    Pal::alpha(p.util, 0.18),
                );
            }
        }
        let bg_color = if p.dark {
            Color::from_rgb8(0x1c, 0x21, 0x28)
        } else {
            Color::WHITE
        };
        // The pointer is always over the chart when a wheel there raises the hint, so
        // the hint must not depend on "no hover" (it never showed on the hero chart);
        // while it is up it takes the tooltip's place — the two would overlap.
        let hint = state.hint_until.is_some();
        if let Some(at) = state
            .at
            .filter(|a| a.x >= map.plot.x && state.press.is_none())
        {
            let t = map.t_at(at.x);
            let x = map.x(t);
            // A FILLED 1 px column, not a stroked `Path::line`: iced_tiny_skia's damage
            // takes a primitive's PATH bounds without the stroke width, so a vertical
            // line was a zero-width rectangle the CPU renderer's partial redraw never
            // painted — and, once the pointer left, never cleared.
            let top = Point::new(x - 0.5, map.plot.y);
            let line = Size::new(1.0, map.plot.height);
            damage_pad(&mut frame, top, line);
            frame.fill_rectangle(top, line, Pal::alpha(p.text, 0.45));
            for s in &self.series {
                if let Some(Pt { t, v: Some(v) }) = nearest(&s.pts, t, s.gap_ms / 2) {
                    let c = Point::new(map.x(t), map.y(v, s.lo, s.hi));
                    damage_pad(
                        &mut frame,
                        Point::new(c.x - 3.5, c.y - 3.5),
                        Size::new(7.0, 7.0),
                    );
                    frame.fill(&Path::circle(c, 3.5), s.color);
                }
            }
            if !hint {
                let lines = self.tooltip_lines(t, Some((at.x, &map)));
                let (bx, by, w, h) = tooltip_box(&lines, at, bounds.size());
                damage_pad(&mut frame, Point::new(bx, by), Size::new(w, h));
                let bg = Path::rounded_rectangle(Point::new(bx, by), Size::new(w, h), 6.0.into());
                frame.fill(&bg, bg_color);
                frame.stroke(&bg, Stroke::default().with_color(p.border).with_width(1.0));
                for (i, (l, c)) in lines.into_iter().enumerate() {
                    frame.fill_text(Text {
                        content: l,
                        position: Point::new(bx + 8.0, by + 5.0 + i as f32 * 15.0),
                        color: c,
                        size: Pixels(11.0),
                        font: crate::view::widgets::MONO,
                        ..Text::default()
                    });
                }
            }
        }
        if hint {
            // Centered in the plot, over everything (this is the top layer).
            let w = WHEEL_HINT_TEXT.chars().count() as f32 * 6.6 + 20.0;
            let h = 24.0;
            let bx = map.plot.x + ((map.plot.width - w) / 2.0).max(0.0);
            let by = map.plot.y + ((map.plot.height - h) / 2.0).max(0.0);
            damage_pad(&mut frame, Point::new(bx, by), Size::new(w, h));
            let bg = Path::rounded_rectangle(Point::new(bx, by), Size::new(w, h), 6.0.into());
            frame.fill(&bg, bg_color);
            frame.stroke(&bg, Stroke::default().with_color(p.border).with_width(1.0));
            frame.fill_text(Text {
                content: WHEEL_HINT_TEXT.into(),
                position: Point::new(bx + w / 2.0, by + h / 2.0),
                color: p.text,
                size: Pixels(12.0),
                align_x: alignment::Horizontal::Center.into(),
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });
        }
        frame.into_geometry()
    }

    pub(super) fn interaction(
        &self,
        state: &ChartState,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if state.press.is_some_and(|p| p.pan) {
            return mouse::Interaction::Grabbing;
        }
        if !cursor.is_over(bounds) {
            return mouse::Interaction::default();
        }
        if self.on_gesture.is_some() && state.modifiers.shift() {
            mouse::Interaction::Grab
        } else if self.on_click.is_some()
            || (self.on_marker.is_some()
                && cursor.position_in(bounds).is_some_and(|p| {
                    self.marker_hit(p.x, p.y, &self.layout(bounds.size()))
                        .is_some()
                }))
        {
            mouse::Interaction::Pointer
        } else if self.hover || self.on_gesture.is_some() {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::default()
        }
    }
}

/// How far beyond a hover-layer mark its damage reaches, in logical px.
const DAMAGE_PAD: f32 = 2.0;

/// A fully transparent, non-antialiased rectangle `DAMAGE_PAD` px wider than the mark at
/// `top_left`/`size` on every side. It paints nothing; it exists for the CPU renderer's
/// partial redraw, which repaints only the PATH bounds of what changed: the anti-aliased
/// fringe of a circle, a rounded box's 1 px border stroke (half of it outside the path)
/// and glyph ink a pixel outside its text box would otherwise be left behind when the
/// hover moves or ends, until the next live frame forced a whole redraw.
fn damage_pad(frame: &mut Frame, top_left: Point, size: Size) {
    frame.fill_rectangle(
        Point::new(top_left.x - DAMAGE_PAD, top_left.y - DAMAGE_PAD),
        Size::new(
            size.width + 2.0 * DAMAGE_PAD,
            size.height + 2.0 * DAMAGE_PAD,
        ),
        Color::TRANSPARENT,
    );
}

/// The hover tooltip's box `(x, y, w, h)` for `lines` at the pointer `at`: right of the
/// pointer, else left of it, vertically centred on it, always inside `size`.
pub(crate) fn tooltip_box(
    lines: &[(String, Color)],
    at: Point,
    size: Size,
) -> (f32, f32, f32, f32) {
    let w = lines
        .iter()
        .map(|(l, _)| l.chars().count() as f32 * 6.6)
        .fold(0.0, f32::max)
        + 16.0;
    let h = lines.len() as f32 * 15.0 + 10.0;
    let mut bx = at.x + 12.0;
    if bx + w > size.width {
        bx = (at.x - 12.0 - w).max(0.0);
    }
    let by = (at.y - h / 2.0).clamp(0.0, (size.height - h).max(0.0));
    (bx, by, w, h)
}

impl<Message> canvas::Program<Message> for Layer<Message> {
    type State = ChartState;

    fn update(
        &self,
        state: &mut ChartState,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match self.part {
            Part::Base => None,
            Part::Top | Part::Whole => self.chart.handle(state, event, bounds, cursor),
        }
    }

    fn draw(
        &self,
        state: &ChartState,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        match self.part {
            Part::Base => vec![self.chart.draw_base(state, renderer, bounds.size())],
            Part::Top => vec![self.chart.draw_top(state, renderer, bounds)],
            Part::Whole => vec![
                self.chart.draw_base(state, renderer, bounds.size()),
                self.chart.draw_top(state, renderer, bounds),
            ],
        }
    }

    fn mouse_interaction(
        &self,
        state: &ChartState,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match self.part {
            Part::Base => mouse::Interaction::default(),
            Part::Top | Part::Whole => self.chart.interaction(state, bounds, cursor),
        }
    }
}
