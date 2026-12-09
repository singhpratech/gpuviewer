//! Time-series charts on iced's canvas: anti-aliased lines, filled areas, observed-only
//! throttle shading, hatched holes for unrecorded time, dashed reference lines, event
//! markers on the time axis, and a hover crosshair with exact values and timestamps.
//!
//! Honesty rules (CLAUDE.md "Backoff policy" / ui GAP_BRIDGE_S): a line is never bridged
//! across a gap longer than [`GAP_BRIDGE_MS`] or across a `None` — unrecorded or
//! unreported time is a hole, never a zero, never an interpolation.

use iced::mouse;
use iced::widget::canvas::{self, Event, Frame, Geometry, LineDash, Path, Stroke, Text};
use iced::{alignment, Color, Pixels, Point, Rectangle, Renderer, Size, Theme};

use crate::fmt::{self, Units};
use crate::theme::Pal;

/// Charts never bridge a gap longer than this (the TUI's `GAP_BRIDGE_S`, derived from
/// the collector's 10s backoff cap).
pub const GAP_BRIDGE_MS: u64 = 15_000;

/// One plotted reading: `v: None` means "not reported at t" — it breaks the line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pt {
    pub t: u64,
    pub v: Option<f64>,
}

impl Pt {
    pub fn new(t: u64, v: Option<f64>) -> Self {
        Self { t, v }
    }
}

/// Split time-ordered points into drawable runs: a run ends at a `None` and at any step
/// longer than `gap_ms`. Single isolated points form one-point runs (drawn as dots).
pub fn segments(pts: &[Pt], gap_ms: u64) -> Vec<Vec<(u64, f64)>> {
    let mut out: Vec<Vec<(u64, f64)>> = Vec::new();
    let mut cur: Vec<(u64, f64)> = Vec::new();
    let mut last_t: Option<u64> = None;
    for p in pts {
        let gap = last_t.is_some_and(|lt| p.t.saturating_sub(lt) > gap_ms);
        match p.v {
            Some(v) if v.is_finite() => {
                if gap && !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
                cur.push((p.t, v));
            }
            _ => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
        }
        last_t = Some(p.t);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Spans with no data inside `[t0, t1]`: before the first point, after the last, and
/// between consecutive points further apart than `gap_ms`. `times` must be sorted.
pub fn holes(times: &[u64], t0: u64, t1: u64, gap_ms: u64) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    let inside: Vec<u64> = times
        .iter()
        .copied()
        .filter(|&t| t >= t0 && t <= t1)
        .collect();
    let Some((&first, &last)) = inside.first().zip(inside.last()) else {
        if t1 > t0 {
            out.push((t0, t1));
        }
        return out;
    };
    if first.saturating_sub(t0) > gap_ms {
        out.push((t0, first));
    }
    for w in inside.windows(2) {
        if w[1] - w[0] > gap_ms {
            out.push((w[0], w[1]));
        }
    }
    if t1.saturating_sub(last) > gap_ms {
        out.push((last, t1));
    }
    out
}

/// Throttle shading from per-sample flags: only OBSERVED `Some(true)` shades. A span
/// runs from the first throttled sample to the next sample's time (when within
/// `gap_ms`), so a single throttled tick still has width; `None` (unobservable) and gaps
/// end a span — a blind spot is never shaded as either state.
pub fn throttle_spans(flags: &[(u64, Option<bool>)], gap_ms: u64) -> Vec<(u64, u64)> {
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (i, &(t, f)) in flags.iter().enumerate() {
        if f != Some(true) {
            continue;
        }
        let end = flags
            .get(i + 1)
            .map(|&(nt, _)| nt)
            .filter(|&nt| nt - t <= gap_ms)
            .unwrap_or(t);
        match out.last_mut() {
            Some(last) if last.1 >= t => last.1 = last.1.max(end),
            _ => out.push((t, end)),
        }
    }
    out
}

/// Merge spans that touch or overlap (bucketed sources produce adjacent spans).
pub fn merge_spans(mut spans: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    spans.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The next "nice" axis ceiling ≥ `v` (1, 2, 2.5, 5 × 10^k).
pub fn nice_ceil(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        return 1.0;
    }
    let mag = 10f64.powf(v.log10().floor());
    for m in [1.0, 2.0, 2.5, 5.0, 10.0] {
        if m * mag >= v - 1e-9 {
            return m * mag;
        }
    }
    10.0 * mag
}

/// y-range over the visible values: `[lo_floor, nice_ceil(max × headroom)]`, never
/// below `min_hi` (so a flat-zero series still gets an axis, and is drawn as zero ONLY
/// because zero was reported).
pub fn auto_range(
    values: impl Iterator<Item = f64>,
    lo: f64,
    min_hi: f64,
    headroom: f64,
) -> (f64, f64) {
    let max = values
        .filter(|v| v.is_finite())
        .fold(f64::NEG_INFINITY, f64::max);
    let hi = if max.is_finite() {
        nice_ceil((max * headroom).max(min_hi))
    } else {
        nice_ceil(min_hi)
    };
    (lo, hi.max(lo + 1e-6))
}

/// Linear time/value → pixel mapping inside a plot rectangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Map {
    pub t0: u64,
    pub t1: u64,
    pub plot: Rectangle,
}

impl Map {
    pub fn x(&self, t: u64) -> f32 {
        let span = (self.t1.saturating_sub(self.t0)).max(1) as f64;
        self.plot.x + ((t as f64 - self.t0 as f64) / span * self.plot.width as f64) as f32
    }

    pub fn y(&self, v: f64, lo: f64, hi: f64) -> f32 {
        let f = ((v - lo) / (hi - lo).max(1e-9)).clamp(0.0, 1.0);
        self.plot.y + self.plot.height - (f as f32) * self.plot.height
    }

    pub fn t_at(&self, x: f32) -> u64 {
        let f = ((x - self.plot.x) / self.plot.width.max(1.0)).clamp(0.0, 1.0) as f64;
        self.t0 + (f * (self.t1.saturating_sub(self.t0)) as f64) as u64
    }
}

/// 45° hatch strokes filling `r`, clipped to it analytically (no clip layer: every
/// endpoint lies inside or on the rectangle). Lines run bottom-left → top-right, `step`
/// pixels apart.
pub fn hatch_lines(r: Rectangle, step: f32) -> Vec<(Point, Point)> {
    let mut out = Vec::new();
    if r.width <= 0.0 || r.height <= 0.0 || step <= 0.0 {
        return out;
    }
    let h = r.height;
    let mut k = -h;
    while k < r.width {
        let x0 = r.x + k;
        let t_min = (r.x - x0).max(0.0);
        let t_max = (r.x + r.width - x0).min(h);
        if t_min < t_max {
            out.push((
                Point::new(x0 + t_min, r.y + h - t_min),
                Point::new(x0 + t_max, r.y + h - t_max),
            ));
        }
        k += step;
    }
    out
}

/// The point nearest `t` within `max_dist` (a hole under the cursor yields `None`).
pub fn nearest(pts: &[Pt], t: u64, max_dist: u64) -> Option<Pt> {
    let i = pts.partition_point(|p| p.t < t);
    let cands = [i.checked_sub(1), Some(i)];
    cands
        .into_iter()
        .flatten()
        .filter_map(|j| pts.get(j))
        .filter(|p| p.t.abs_diff(t) <= max_dist)
        .min_by_key(|p| p.t.abs_diff(t))
        .copied()
}

/// How a series' raw value reads in the tooltip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fmt {
    Pct,
    Bytes,
    /// Raw milliwatts.
    Watts,
    /// Raw °C (shown in the user's unit).
    Temp,
    Mhz,
    Rpm,
}

impl Fmt {
    pub fn show(self, v: f64, u: Units) -> String {
        match self {
            Fmt::Pct => format!("{v:.0}%"),
            Fmt::Bytes => u.bytes(v.max(0.0) as u64),
            Fmt::Watts => format!("{:.0} W", v / 1000.0),
            Fmt::Temp => u.temp(v as f32),
            Fmt::Mhz => format!("{v:.0} MHz"),
            Fmt::Rpm => format!("{v:.0} rpm"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dash {
    Solid,
    Dashed,
    Dotted,
}

impl Dash {
    fn segments(self) -> &'static [f32] {
        match self {
            Dash::Solid => &[],
            Dash::Dashed => &[5.0, 4.0],
            Dash::Dotted => &[2.0, 3.0],
        }
    }
}

#[derive(Clone, Debug)]
pub struct Series {
    pub label: String,
    pub color: Color,
    pub pts: Vec<Pt>,
    pub lo: f64,
    pub hi: f64,
    pub fill: bool,
    pub dash: Dash,
    pub width: f32,
    pub fmt: Fmt,
    /// Longest step still drawn as a line ([`GAP_BRIDGE_MS`] for per-tick data; wider
    /// for rollups, whose buckets are 10s/1m apart by construction).
    pub gap_ms: u64,
}

impl Series {
    pub fn line(
        label: impl Into<String>,
        color: Color,
        pts: Vec<Pt>,
        lo: f64,
        hi: f64,
        fmt: Fmt,
    ) -> Self {
        Self {
            label: label.into(),
            color,
            pts,
            lo,
            hi,
            fill: false,
            dash: Dash::Solid,
            width: 2.0,
            fmt,
            gap_ms: GAP_BRIDGE_MS,
        }
    }

    pub fn gap(mut self, gap_ms: u64) -> Self {
        self.gap_ms = gap_ms.max(GAP_BRIDGE_MS);
        self
    }

    pub fn filled(mut self) -> Self {
        self.fill = true;
        self
    }

    pub fn dashed(mut self, d: Dash) -> Self {
        self.dash = d;
        self.width = 1.5;
        self
    }
}

/// A horizontal reference (limit, slowdown temperature, pre-throttle clock), drawn in
/// `scale` — the `(lo, hi)` of the series it belongs to — or, when `None`, in the FIRST
/// series' scale. A multi-series chart must name the scale: series have independent
/// y-ranges, so a limit in watts drawn against a 0–100% scale would be a lie.
#[derive(Clone, Debug)]
pub struct RefLine {
    pub v: f64,
    pub color: Color,
    pub dash: Dash,
    pub label: String,
    pub scale: Option<(f64, f64)>,
}

impl RefLine {
    /// The y-range this line is drawn in: its own scale, else the first series'.
    pub fn range(&self, first: Option<&Series>) -> Option<(f64, f64)> {
        self.scale.or_else(|| first.map(|s| (s.lo, s.hi)))
    }
}

/// An event on the time axis.
#[derive(Clone, Debug)]
pub struct Marker {
    pub t: u64,
    pub color: Color,
    pub label: String,
}

/// A chart as data; implements [`canvas::Program`].
pub struct TimeChart<Message> {
    pub t0: u64,
    pub t1: u64,
    pub series: Vec<Series>,
    pub throttle: Vec<(u64, u64)>,
    pub holes: Vec<(u64, u64)>,
    pub refs: Vec<RefLine>,
    pub markers: Vec<Marker>,
    /// A vertical cursor (replay position).
    pub cursor: Option<u64>,
    pub pal: Pal,
    pub units: Units,
    /// Time labels under the plot.
    pub axis: bool,
    /// Value labels at the left edge (first series' scale).
    pub y_labels: bool,
    /// Label the right-most tick "now".
    pub now_label: bool,
    /// What a click at time t means (drill into replay, move the replay cursor).
    pub on_click: Option<Box<dyn Fn(u64) -> Message>>,
    /// Shown centered when no series has a single value in view.
    pub empty_note: Option<String>,
    /// Hover tooltips (off for tiny sparklines inside clickable rows).
    pub hover: bool,
}

impl<Message> TimeChart<Message> {
    pub fn new(t0: u64, t1: u64, pal: Pal, units: Units) -> Self {
        // A stamp at the u64 edge (a clock set absurdly far ahead) made `t0 + 1` overflow;
        // keep the span non-empty without wrapping.
        let t0 = t0.min(u64::MAX - 1);
        Self {
            t0,
            t1: t1.max(t0 + 1),
            series: Vec::new(),
            throttle: Vec::new(),
            holes: Vec::new(),
            refs: Vec::new(),
            markers: Vec::new(),
            cursor: None,
            pal,
            units,
            axis: false,
            y_labels: false,
            now_label: false,
            on_click: None,
            empty_note: None,
            hover: true,
        }
    }

    /// The series whose scale labels the right axis: the second one, when its scale or
    /// unit differs from the first's.
    pub fn right_axis(&self) -> Option<&Series> {
        if !self.y_labels {
            return None;
        }
        let (a, b) = (self.series.first()?, self.series.get(1)?);
        (a.fmt != b.fmt || a.lo != b.lo || a.hi != b.hi).then_some(b)
    }

    fn layout(&self, size: Size) -> Map {
        let left = if self.y_labels { 34.0 } else { 0.0 };
        let right = if self.right_axis().is_some() {
            40.0
        } else {
            2.0
        };
        let lane = if self.markers.is_empty() { 0.0 } else { 16.0 };
        let axis = if self.axis { 16.0 } else { 0.0 };
        let top = 4.0;
        Map {
            t0: self.t0,
            t1: self.t1,
            plot: Rectangle {
                x: left,
                y: top,
                width: (size.width - left - right).max(1.0),
                height: (size.height - lane - axis - top).max(1.0),
            },
        }
    }

    fn has_data(&self) -> bool {
        self.series.iter().any(|s| {
            s.pts
                .iter()
                .any(|p| p.v.is_some() && p.t >= self.t0 && p.t <= self.t1)
        })
    }

    fn draw_static(&self, frame: &mut Frame, map: &Map) {
        let p = &self.pal;
        let plot = map.plot;
        // Grid.
        for i in 1..4 {
            let y = plot.y + plot.height * i as f32 / 4.0;
            frame.stroke(
                &Path::line(Point::new(plot.x, y), Point::new(plot.x + plot.width, y)),
                Stroke::default().with_color(p.grid).with_width(1.0),
            );
        }
        // Unrecorded spans: hatched.
        for &(a, b) in &self.holes {
            let (xa, xb) = (map.x(a.max(self.t0)), map.x(b.min(self.t1)));
            if xb - xa < 1.0 {
                continue;
            }
            let r = Rectangle {
                x: xa,
                y: plot.y,
                width: xb - xa,
                height: plot.height,
            };
            frame.fill_rectangle(r.position(), r.size(), Pal::alpha(p.muted, 0.06));
            let hatch = Path::new(|b| {
                for (a, z) in hatch_lines(r, 7.0) {
                    b.move_to(a);
                    b.line_to(z);
                }
            });
            frame.stroke(
                &hatch,
                Stroke::default()
                    .with_color(Pal::alpha(p.muted, if p.dark { 0.32 } else { 0.38 }))
                    .with_width(1.2),
            );
        }
        // Observed throttling.
        for &(a, b) in &self.throttle {
            let (xa, xb) = (map.x(a.max(self.t0)), map.x(b.min(self.t1)));
            if xb < plot.x || xa > plot.x + plot.width {
                continue;
            }
            frame.fill_rectangle(
                Point::new(xa, plot.y),
                Size::new((xb - xa).max(2.0), plot.height),
                Pal::alpha(p.red, if p.dark { 0.14 } else { 0.12 }),
            );
        }
        // Series: every area first, then every line on top.
        for pass in [true, false] {
            for s in &self.series {
                if pass && !s.fill {
                    continue;
                }
                let segs = segments(&s.pts, s.gap_ms);
                for seg in &segs {
                    let pts: Vec<Point> = seg
                        .iter()
                        .filter(|(t, _)| *t + s.gap_ms >= self.t0 && *t <= self.t1 + s.gap_ms)
                        .map(|&(t, v)| Point::new(map.x(t), map.y(v, s.lo, s.hi)))
                        .collect();
                    if pts.is_empty() {
                        continue;
                    }
                    if pts.len() == 1 {
                        if !pass {
                            frame.fill(&Path::circle(pts[0], s.width.max(1.5)), s.color);
                        }
                        continue;
                    }
                    if pass {
                        let base = plot.y + plot.height;
                        let area = Path::new(|b| {
                            b.move_to(Point::new(pts[0].x, base));
                            for q in &pts {
                                b.line_to(*q);
                            }
                            b.line_to(Point::new(pts[pts.len() - 1].x, base));
                            b.close();
                        });
                        frame.fill(&area, Pal::alpha(s.color, if p.dark { 0.13 } else { 0.14 }));
                        continue;
                    }
                    let line = Path::new(|b| {
                        b.move_to(pts[0]);
                        for q in &pts[1..] {
                            b.line_to(*q);
                        }
                    });
                    frame.stroke(
                        &line,
                        Stroke {
                            line_dash: LineDash {
                                segments: s.dash.segments(),
                                offset: 0,
                            },
                            ..Stroke::default().with_color(s.color).with_width(s.width)
                        },
                    );
                }
            }
        }
        // Reference lines, each in its own series' scale.
        {
            for r in &self.refs {
                let Some((lo, hi)) = r.range(self.series.first()) else {
                    continue;
                };
                let y = map.y(r.v, lo, hi);
                frame.stroke(
                    &Path::line(Point::new(plot.x, y), Point::new(plot.x + plot.width, y)),
                    Stroke {
                        line_dash: LineDash {
                            segments: r.dash.segments(),
                            offset: 0,
                        },
                        ..Stroke::default().with_color(r.color).with_width(1.2)
                    },
                );
                if !r.label.is_empty() {
                    frame.fill_text(Text {
                        content: r.label.clone(),
                        position: Point::new(plot.x + plot.width - 4.0, y - 3.0),
                        color: r.color,
                        size: Pixels(10.0),
                        align_x: iced::alignment::Horizontal::Right.into(),
                        align_y: alignment::Vertical::Bottom,
                        font: iced::Font::MONOSPACE,
                        ..Text::default()
                    });
                }
            }
        }
        // Baseline.
        let base = plot.y + plot.height;
        frame.stroke(
            &Path::line(
                Point::new(plot.x, base),
                Point::new(plot.x + plot.width, base),
            ),
            Stroke::default().with_color(p.border).with_width(1.0),
        );
        // Replay cursor.
        if let Some(c) = self.cursor.filter(|&c| c >= self.t0 && c <= self.t1) {
            let x = map.x(c);
            frame.stroke(
                &Path::line(Point::new(x, plot.y), Point::new(x, base)),
                Stroke::default().with_color(p.text).with_width(1.5),
            );
        }
        // Event lane.
        if !self.markers.is_empty() {
            let y = base + 9.0;
            for m in &self.markers {
                if m.t < self.t0 || m.t > self.t1 {
                    continue;
                }
                frame.fill(&Path::circle(Point::new(map.x(m.t), y), 4.5), m.color);
            }
        }
        // Y labels: the first series' scale on the left; a second, differently scaled
        // series gets its own axis on the right in its color (and the left axis takes the
        // first series' color, so neither can be read against the wrong line).
        if self.y_labels {
            let right = self.right_axis();
            if let Some(s) = right {
                for i in 0..=2 {
                    let v = s.lo + (s.hi - s.lo) * i as f64 / 2.0;
                    frame.fill_text(Text {
                        content: axis_value(s.fmt, v, self.units),
                        position: Point::new(plot.x + plot.width + 4.0, map.y(v, s.lo, s.hi)),
                        color: s.color,
                        size: Pixels(10.0),
                        align_x: iced::alignment::Horizontal::Left.into(),
                        align_y: alignment::Vertical::Center,
                        font: iced::Font::MONOSPACE,
                        ..Text::default()
                    });
                }
            }
            if let Some(first) = self.series.first() {
                let color = if right.is_some() {
                    first.color
                } else {
                    p.muted
                };
                for i in 0..=2 {
                    let v = first.lo + (first.hi - first.lo) * i as f64 / 2.0;
                    let y = map.y(v, first.lo, first.hi);
                    frame.fill_text(Text {
                        content: axis_value(first.fmt, v, self.units),
                        position: Point::new(plot.x - 4.0, y),
                        color,
                        size: Pixels(10.0),
                        align_x: iced::alignment::Horizontal::Right.into(),
                        align_y: alignment::Vertical::Center,
                        font: iced::Font::MONOSPACE,
                        ..Text::default()
                    });
                }
            }
        }
        // Time labels.
        if self.axis {
            let n = ((plot.width / 120.0) as usize).clamp(2, 6);
            let span = self.t1.saturating_sub(self.t0);
            let label = |t: u64| {
                if span > 36 * 3_600_000 {
                    fmt::date_hm(t)
                } else if span > 10 * 60_000 {
                    fmt::hm(t)
                } else {
                    fmt::clock(t)
                }
            };
            let y = size_bottom(frame) - 1.0;
            for i in 0..=n {
                let t = self.t0 + span * i as u64 / n as u64;
                let mut s = label(t);
                if i == n && self.now_label {
                    s.push_str(" now");
                }
                let align = if i == 0 {
                    iced::alignment::Horizontal::Left.into()
                } else if i == n {
                    iced::alignment::Horizontal::Right.into()
                } else {
                    iced::alignment::Horizontal::Center.into()
                };
                frame.fill_text(Text {
                    content: s,
                    position: Point::new(map.x(t), y),
                    color: p.muted,
                    size: Pixels(11.0),
                    align_x: align,
                    align_y: alignment::Vertical::Bottom,
                    font: iced::Font::MONOSPACE,
                    ..Text::default()
                });
            }
        }
        if !self.has_data() {
            if let Some(note) = &self.empty_note {
                frame.fill_text(Text {
                    content: note.clone(),
                    position: Point::new(plot.x + plot.width / 2.0, plot.y + plot.height / 2.0),
                    color: p.muted,
                    size: Pixels(12.0),
                    align_x: iced::alignment::Horizontal::Center.into(),
                    align_y: alignment::Vertical::Center,
                    ..Text::default()
                });
            }
        }
    }

    /// Tooltip lines for a hover at time `t`: the timestamp, each series' value (or why it
    /// has none), and any event markers within a few pixels.
    pub fn tooltip_lines(&self, t: u64, marker_px: Option<(f32, &Map)>) -> Vec<(String, Color)> {
        let p = &self.pal;
        let mut lines = vec![(fmt::day_clock(t), p.muted)];
        let in_hole = self.holes.iter().any(|&(a, b)| t > a && t < b);
        for s in &self.series {
            let v = nearest(&s.pts, t, s.gap_ms / 2);
            let text = match v.and_then(|p| p.v) {
                Some(v) => format!("{}  {}", s.label, s.fmt.show(v, self.units)),
                None if in_hole || v.is_none() => format!("{}  — not recorded", s.label),
                None => format!("{}  — not reported", s.label),
            };
            lines.push((text, s.color));
        }
        if self.throttle.iter().any(|&(a, b)| t >= a && t <= b) {
            lines.push(("throttling (observed)".into(), p.red_text));
        }
        if let Some((x, map)) = marker_px {
            for m in &self.markers {
                if (map.x(m.t) - x).abs() <= 6.0 {
                    lines.push((
                        format!("{}  {}", fmt::clock(m.t), fmt::ellipsize(&m.label, 70)),
                        m.color,
                    ));
                }
            }
        }
        lines
    }
}

fn size_bottom(frame: &Frame) -> f32 {
    frame.height()
}

fn axis_value(f: Fmt, v: f64, u: Units) -> String {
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

/// Hover state: the cursor position inside the chart, if any.
#[derive(Default)]
pub struct Hover {
    at: Option<Point>,
}

impl<Message> canvas::Program<Message> for TimeChart<Message> {
    type State = Hover;

    fn update(
        &self,
        state: &mut Hover,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) if self.hover => {
                let at = cursor.position_in(bounds);
                if at != state.at {
                    state.at = at;
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                state.at.take().map(|_| canvas::Action::request_redraw())
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let f = self.on_click.as_ref()?;
                let at = cursor.position_in(bounds)?;
                let map = self.layout(bounds.size());
                Some(canvas::Action::publish(f(map.t_at(at.x))).and_capture())
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        state: &Hover,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut frame = Frame::new(renderer, bounds.size());
        let map = self.layout(bounds.size());
        self.draw_static(&mut frame, &map);
        if let Some(at) = state.at.filter(|a| a.x >= map.plot.x) {
            let t = map.t_at(at.x);
            let x = map.x(t);
            let p = &self.pal;
            frame.stroke(
                &Path::line(
                    Point::new(x, map.plot.y),
                    Point::new(x, map.plot.y + map.plot.height),
                ),
                Stroke::default()
                    .with_color(Pal::alpha(p.text, 0.45))
                    .with_width(1.0),
            );
            for s in &self.series {
                if let Some(Pt { t, v: Some(v) }) = nearest(&s.pts, t, s.gap_ms / 2) {
                    frame.fill(
                        &Path::circle(Point::new(map.x(t), map.y(v, s.lo, s.hi)), 3.5),
                        s.color,
                    );
                }
            }
            let lines = self.tooltip_lines(t, Some((at.x, &map)));
            let w = lines
                .iter()
                .map(|(l, _)| l.chars().count() as f32 * 6.6)
                .fold(0.0, f32::max)
                + 16.0;
            let h = lines.len() as f32 * 15.0 + 10.0;
            let mut bx = at.x + 12.0;
            if bx + w > bounds.width {
                bx = (at.x - 12.0 - w).max(0.0);
            }
            let by = (at.y - h / 2.0).clamp(0.0, (bounds.height - h).max(0.0));
            let bg = Path::rounded_rectangle(Point::new(bx, by), Size::new(w, h), 6.0.into());
            frame.fill(
                &bg,
                if p.dark {
                    Color::from_rgb8(0x1c, 0x21, 0x28)
                } else {
                    Color::WHITE
                },
            );
            frame.stroke(&bg, Stroke::default().with_color(p.border).with_width(1.0));
            for (i, (l, c)) in lines.into_iter().enumerate() {
                frame.fill_text(Text {
                    content: l,
                    position: Point::new(bx + 8.0, by + 5.0 + i as f32 * 15.0),
                    color: c,
                    size: Pixels(11.0),
                    font: iced::Font::MONOSPACE,
                    ..Text::default()
                });
            }
        }
        vec![frame.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        _state: &Hover,
        bounds: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if self.on_click.is_some() && cursor.is_over(bounds) {
            mouse::Interaction::Pointer
        } else if self.hover && cursor.is_over(bounds) {
            mouse::Interaction::Crosshair
        } else {
            mouse::Interaction::default()
        }
    }
}

#[cfg(test)]
mod tests {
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
        c.series.push(Series::line(
            "util",
            Pal::DARK.util,
            vec![],
            0.0,
            100.0,
            Fmt::Pct,
        ));
        assert!(c.right_axis().is_none(), "one series: one axis");
        c.series.push(Series::line(
            "power",
            Pal::DARK.amber,
            vec![],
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
}
