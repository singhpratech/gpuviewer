//! Time-series charts on iced's canvas: anti-aliased lines, filled areas, observed-only
//! throttle shading, hatched holes for unrecorded time, dashed reference lines, event
//! markers on the time axis, and a hover crosshair with exact values and timestamps.
//!
//! Honesty rules (CLAUDE.md "Backoff policy" / ui GAP_BRIDGE_S): a line is never bridged
//! across a gap longer than [`GAP_BRIDGE_MS`] or across a `None` — unrecorded or
//! unreported time is a hole, never a zero, never an interpolation.

use std::cell::Cell;
use std::rc::Rc;

use iced::widget::canvas::{self, Event, Frame, Geometry, LineDash, Path, Stroke, Text};
use iced::{alignment, Color, Length, Pixels, Point, Rectangle, Renderer, Size, Theme};
use iced::{keyboard, mouse};

use crate::fmt::{self, Units};
use crate::theme::Pal;

mod lane;
mod program;
pub use program::*;

/// Charts never bridge a gap longer than this (the TUI's `GAP_BRIDGE_S`, derived from
/// the collector's 10s backoff cap).
pub const GAP_BRIDGE_MS: u64 = 15_000;

/// A zoom/pan gesture on the main chart, in chart time (see [`apply_gesture`]).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gesture {
    /// The wheel or `+`/`-`: scale the window by `factor` (below 1 zooms in), keeping the
    /// time `at` (under the cursor) where it is.
    Zoom { at: u64, factor: f64 },
    /// Drag-select: show exactly this range.
    Select(u64, u64),
    /// Shift-drag or middle-drag: move the window by this much (negative = earlier).
    Pan(i64),
    /// Double-click or Ctrl+0: back to the default window.
    Reset,
}

/// The narrowest window a zoom reaches (a few 1 s samples still make a line).
pub const MIN_SPAN_MS: u64 = 20_000;
/// The widest: the 1m rollups' retention.
pub const MAX_SPAN_MS: u64 = 30 * 86_400_000;

/// Width of one character of the 11 px monospace axis labels (a slight overestimate).
const MONO_11_ADVANCE: f32 = 7.0;
/// A click this close (px, horizontally) to an event marker hits it.
pub const MARKER_HIT_PX: f32 = 6.0;

/// Height of the event lane under the plot, where the dots are drawn.
pub const MARKER_LANE_PX: f32 = 16.0;
/// The least room (px) between the plot and the canvas edge: half the widest stroke the
/// chart draws, plus a pixel of antialiasing.
pub const STROKE_ROOM: f32 = 2.0;
/// A reference line label's backing chip height (10 px mono text).
pub const REF_LABEL_H: f32 = 13.0;

/// The top of a reference line's label chip for a line at `y`: 2 px above the line, or
/// 2 px below it when above would cross the plot's top edge (a "limit 450 W" line near
/// the top of a short plot was cut in half at 320×240); `None` when neither fits inside
/// the plot — the dashed line still shows, a half label never does.
pub fn ref_label_top(y: f32, plot: Rectangle) -> Option<f32> {
    let above = y - 2.0 - REF_LABEL_H;
    let below = y + 2.0;
    if above >= plot.y && y <= plot.y + plot.height {
        Some(above)
    } else if below >= plot.y && below + REF_LABEL_H <= plot.y + plot.height {
        Some(below)
    } else {
        None
    }
}
/// The least gap between two time labels.
const LABEL_GAP: f32 = 8.0;
/// Half the height of a 10 px axis label: the top label (centred on the plot's top
/// edge) is moved down this far so it is never cut by the canvas edge.
const LABEL_HALF_H: f32 = 7.0;

/// Which time labels to draw, given each one's `(left, right)` extent: the first and
/// last always (when they collide only the last, which carries "now"), an inner one only
/// where it clears its kept neighbour and the last — never two labels printed over each
/// other on a narrow chart.
pub fn keep_labels(extents: &[(f32, f32)]) -> Vec<bool> {
    let n = extents.len();
    let mut keep = vec![false; n];
    let Some(&(last_l, _)) = extents.last() else {
        return keep;
    };
    keep[n - 1] = true;
    let mut prev_r = f32::NEG_INFINITY;
    for (i, &(l, r)) in extents.iter().enumerate().take(n - 1) {
        if l >= prev_r + LABEL_GAP && r + LABEL_GAP <= last_l {
            keep[i] = true;
            prev_r = r;
        }
    }
    keep
}

/// The window `(t0, t1)` after `g`. `edge` is the newest time there can be data for
/// (now): a window never reaches past it — it slides back, keeping its span. `None` =
/// back to the default window.
pub fn apply_gesture(win: (u64, u64), g: Gesture, edge: u64) -> Option<(u64, u64)> {
    let (t0, t1) = (win.0.min(win.1), win.0.max(win.1));
    let span = t1 - t0;
    let (a, b) = match g {
        Gesture::Reset => return None,
        Gesture::Zoom { at, factor } => {
            let f = if factor.is_finite() && factor > 0.0 {
                factor
            } else {
                1.0
            };
            let new = ((span as f64 * f).round() as u64).clamp(MIN_SPAN_MS, MAX_SPAN_MS);
            let at = at.clamp(t0, t1);
            let frac = (at - t0) as f64 / span.max(1) as f64;
            let a = (at as f64 - frac * new as f64).max(0.0) as u64;
            (a, a.saturating_add(new))
        }
        Gesture::Select(x, y) => {
            let (x, y) = (x.min(y), x.max(y));
            if y - x < MIN_SPAN_MS {
                let a = (x + (y - x) / 2).saturating_sub(MIN_SPAN_MS / 2);
                (a, a + MIN_SPAN_MS)
            } else {
                (x, y.min(x.saturating_add(MAX_SPAN_MS)))
            }
        }
        Gesture::Pan(ms) => {
            let a = (t0 as i64).saturating_add(ms).max(0) as u64;
            (a, a.saturating_add(span))
        }
    };
    if b > edge {
        let span = b - a;
        Some((edge.saturating_sub(span), edge.max(span)))
    } else {
        Some((a, b))
    }
}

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

/// The most event lines a hover tooltip lists (the rest are counted).
pub const TOOLTIP_EVENTS: usize = 5;

/// Event dots within this many px of a cluster's first merge into one counted dot. The
/// drawn pills are then laid out by [`TimeChart::lane_marks`], which merges any that
/// would still touch (a cluster's pill sits at its midpoint, not its first dot).
pub const MARKER_CLUSTER_PX: f32 = 28.0;

/// One column of a dense path: its x, the highest (`top`) and lowest (`bottom`) y in
/// it, and the mean y.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Column {
    pub x: f32,
    pub top: f32,
    pub bottom: f32,
    pub mean: f32,
}

/// More than one sample per pixel of the path's width.
pub fn dense(raw: &[Point]) -> bool {
    match (raw.first(), raw.last()) {
        (Some(a), Some(b)) if raw.len() > 2 => raw.len() as f32 > (b.x - a.x).abs().max(1.0),
        _ => false,
    }
}

/// A dense pixel path (sorted by x) folded into columns about [`COLUMN_PX`] wide, each
/// holding the SAME number of consecutive samples — so the mean line does not zigzag
/// with how many samples happened to land in a pixel (2 vs 3 of an alternating series
/// read 33 % / 67 %, a solid block again).
pub fn pixel_columns(raw: &[Point]) -> Vec<Column> {
    let (Some(a), Some(b)) = (raw.first(), raw.last()) else {
        return Vec::new();
    };
    let cols = ((b.x - a.x).abs() / COLUMN_PX).max(1.0);
    let per = (raw.len() as f32 / cols).ceil().max(1.0) as usize;
    raw.chunks(per)
        .map(|c| {
            let n = c.len() as f32;
            Column {
                x: c.iter().map(|p| p.x).sum::<f32>() / n,
                top: c.iter().map(|p| p.y).fold(f32::INFINITY, f32::min),
                bottom: c.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max),
                mean: c.iter().map(|p| p.y).sum::<f32>() / n,
            }
        })
        .collect()
}

/// A dense path's column width (px).
pub const COLUMN_PX: f32 = 2.0;

/// A marker colour's rank: red (critical) over amber (warning) over the rest.
fn severity_rank(c: Color, p: &Pal) -> u8 {
    if c == p.red || c == p.red_text {
        2
    } else if c == p.amber {
        1
    } else {
        0
    }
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

/// Clip a left-to-right polyline to the vertical band `x_lo..=x_hi`: points outside are
/// dropped and each segment that crosses an edge is cut at it (linear interpolation), so a
/// line enters the plot at its edge with the slope it has there. `pts` must have
/// non-decreasing x (time-ordered); y is left alone ([`Map::y`] already clamps it).
pub fn clip_x(pts: &[Point], x_lo: f32, x_hi: f32) -> Vec<Point> {
    let mut out = Vec::with_capacity(pts.len());
    let lerp = |a: Point, b: Point, x: f32| {
        let f = if b.x == a.x {
            0.0
        } else {
            (x - a.x) / (b.x - a.x)
        };
        Point::new(x, a.y + (b.y - a.y) * f)
    };
    for (i, &p) in pts.iter().enumerate() {
        let inside = p.x >= x_lo && p.x <= x_hi;
        if let Some(&prev) = i.checked_sub(1).and_then(|j| pts.get(j)) {
            // Entering from the left, or crossing the whole band in one step.
            if prev.x < x_lo && p.x > x_lo {
                out.push(lerp(prev, p, x_lo));
            }
            if prev.x < x_hi && p.x > x_hi {
                out.push(lerp(prev, p, x_hi));
            }
        }
        if inside {
            out.push(p);
        }
    }
    out.dedup_by(|a, b| a.x == b.x && a.y == b.y);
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
    /// What a click on an event marker means (its time): checked before `on_click`.
    pub on_marker: Option<Box<dyn Fn(u64) -> Message>>,
    /// Shown centered when no series has a single value in view.
    pub empty_note: Option<String>,
    /// Hover tooltips (off for tiny sparklines inside clickable rows).
    pub hover: bool,
    /// Zoom/pan/select gestures (the main chart): wheel, drag, shift/middle drag,
    /// double-click.
    pub on_gesture: Option<Box<dyn Fn(Gesture) -> Message>>,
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
            on_marker: None,
            empty_note: None,
            hover: true,
            on_gesture: None,
        }
    }

    /// A fingerprint of everything the static layer draws: the cached geometry is reused
    /// until it changes (hover, gestures and unrelated redraws never re-tessellate).
    pub fn content_key(&self, size: Size) -> u64 {
        let mut h = Fnv::default();
        h.u(self.t0);
        h.u(self.t1);
        h.f(size.width);
        h.f(size.height);
        h.u(u64::from(self.pal.dark));
        h.u(u64::from(self.axis) | u64::from(self.y_labels) << 1 | u64::from(self.now_label) << 2);
        h.u(self.cursor.map_or(u64::MAX, |c| c ^ 0x5a5a));
        h.s(&format!("{:?}", self.units));
        for s in &self.series {
            h.s(&s.label);
            h.c(s.color);
            h.u(s.lo.to_bits());
            h.u(s.hi.to_bits());
            h.u(u64::from(s.fill) | (s.dash as u64) << 1);
            h.f(s.width);
            h.u(s.gap_ms);
            h.u(s.pts.len() as u64);
            for p in &s.pts {
                h.u(p.t);
                h.u(p.v.map_or(u64::MAX, f64::to_bits));
            }
        }
        for &(a, b) in self.holes.iter().chain(&self.throttle) {
            h.u(a);
            h.u(b);
        }
        h.u(self.holes.len() as u64);
        for r in &self.refs {
            h.u(r.v.to_bits());
            h.c(r.color);
            h.s(&r.label);
            h.u(r.dash as u64);
            if let Some((lo, hi)) = r.scale {
                h.u(lo.to_bits());
                h.u(hi.to_bits());
            }
        }
        for m in &self.markers {
            h.u(m.t);
            h.c(m.color);
        }
        h.u(self.markers.len() as u64);
        if let Some(n) = &self.empty_note {
            h.s(n);
        }
        h.0
    }

    /// Whether `s` has a reading inside the window.
    fn in_view(&self, s: &Series) -> bool {
        s.pts
            .iter()
            .any(|p| p.v.is_some_and(f64::is_finite) && p.t >= self.t0 && p.t <= self.t1)
    }

    /// The series whose scale labels the left axis: the first one with a reading in
    /// view. A series with nothing in view gets no axis — its scale may be a placeholder
    /// (a VRAM total the driver never reported read "0M / 0M / 0").
    pub fn left_axis(&self) -> Option<&Series> {
        if !self.y_labels {
            return None;
        }
        self.series.iter().find(|s| self.in_view(s))
    }

    /// The series whose scale labels the right axis: the next one after the left axis's
    /// with a reading in view, when its scale or unit differs.
    pub fn right_axis(&self) -> Option<&Series> {
        let a = self.left_axis()?;
        let i = self.series.iter().position(|s| std::ptr::eq(s, a))?;
        let b = self.series[i + 1..].iter().find(|s| self.in_view(s))?;
        (a.fmt != b.fmt || a.lo != b.lo || a.hi != b.hi).then_some(b)
    }

    pub(crate) fn layout(&self, size: Size) -> Map {
        // Every edge keeps at least `STROKE_ROOM` between the plot and the canvas edge:
        // a line at the plot's edge is stroked half outside it, and ink outside the canvas
        // is outside what the CPU renderer's partial redraw clears — a sparkline's dips
        // left specks under it that no later frame erased.
        let left = if self.y_labels { 34.0 } else { STROKE_ROOM };
        let right = if self.right_axis().is_some() {
            40.0
        } else {
            STROKE_ROOM
        };
        let lane = if self.markers.is_empty() {
            0.0
        } else {
            MARKER_LANE_PX
        };
        let axis = if self.axis { 16.0 } else { 0.0 };
        let bottom = if lane + axis > 0.0 { 0.0 } else { STROKE_ROOM };
        let top = 4.0;
        Map {
            t0: self.t0,
            t1: self.t1,
            plot: Rectangle {
                x: left,
                y: top,
                width: (size.width - left - right).max(1.0),
                height: (size.height - lane - axis - top - bottom).max(1.0),
            },
        }
    }

    /// The in-window markers grouped left to right: a new cluster starts when a dot is
    /// more than [`MARKER_CLUSTER_PX`] from the cluster's first. `(centre x, indices)`.
    pub fn marker_clusters(&self, map: &Map) -> Vec<(f32, Vec<usize>)> {
        let mut idx: Vec<usize> = (0..self.markers.len())
            .filter(|&i| (self.t0..=self.t1).contains(&self.markers[i].t))
            .collect();
        idx.sort_by_key(|&i| self.markers[i].t);
        let mut out: Vec<(f32, f32, Vec<usize>)> = Vec::new();
        for i in idx {
            let x = map.x(self.markers[i].t);
            match out.last_mut() {
                Some((x0, _, m)) if x - *x0 <= MARKER_CLUSTER_PX => m.push(i),
                _ => out.push((x, x, vec![i])),
            }
            if let Some(last) = out.last_mut() {
                last.1 = x;
            }
        }
        out.into_iter()
            .map(|(a, b, m)| ((a + b) / 2.0, m))
            .collect()
    }

    /// The event marker drawn under the point `(x, y)`: [`Self::marker_at`] for `x`, but
    /// only when `y` is in the event lane the dots are drawn in (below the plot). A
    /// click in the plot itself is a click on the chart — it engages it (a plain wheel
    /// then zooms) and never rewinds: with x alone, every click within 6 px of ANY
    /// event's time, at any height, jumped the live chart into Replay.
    pub fn marker_hit(&self, x: f32, y: f32, map: &Map) -> Option<&Marker> {
        let base = map.plot.y + map.plot.height;
        let in_lane = (base - 2.0..=base + MARKER_LANE_PX + 2.0).contains(&y);
        in_lane.then(|| self.marker_at(x, map)).flatten()
    }

    /// The event marker within [`MARKER_HIT_PX`] of `x` (the nearest), inside the window.
    pub fn marker_at(&self, x: f32, map: &Map) -> Option<&Marker> {
        self.markers
            .iter()
            .filter(|m| m.t >= self.t0 && m.t <= self.t1)
            .map(|m| (m, (map.x(m.t) - x).abs()))
            .filter(|&(_, d)| d <= MARKER_HIT_PX)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(m, _)| m)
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
            // A single throttled tick still gets 2 px — inside the plot.
            let right = plot.x + plot.width;
            let xb = xb.max(xa + 2.0).min(right);
            let xa = xa.min(xb - 2.0).max(plot.x);
            frame.fill_rectangle(
                Point::new(xa, plot.y),
                Size::new((xb - xa).max(0.0), plot.height),
                Pal::alpha(p.red, if p.dark { 0.14 } else { 0.12 }),
            );
        }
        // Series: every area first, then every line on top — CLIPPED to the plot
        // analytically ([`clip_x`]). The point filter keeps one point past each edge (so a
        // line enters the plot instead of starting inside it) and rollup rows can sit
        // before t0; unclipped, lines and fills ran under the y-axis labels and over the
        // right axis after zoom/pan. iced's `Frame::with_clip` is NOT used: its draft
        // frame keeps absolute coordinates on wgpu (a compensating translate shifted every
        // series 34 px left and 4 px up) and tiny-skia does not honor the clip at all.
        let (x_lo, x_hi) = (plot.x, plot.x + plot.width);
        for pass in [true, false] {
            for s in &self.series {
                if pass && !s.fill {
                    continue;
                }
                for seg in &segments(&s.pts, s.gap_ms) {
                    let raw: Vec<Point> = seg
                        .iter()
                        .filter(|(t, _)| *t + s.gap_ms >= self.t0 && *t <= self.t1 + s.gap_ms)
                        .map(|&(t, v)| Point::new(map.x(t), map.y(v, s.lo, s.hi)))
                        .collect();
                    // A stroke reaches half its width past its path on a steep segment:
                    // lines are cut that much inside the plot, areas at its edge.
                    let inset = if pass { 0.0 } else { s.width / 2.0 };
                    // More samples than pixels (8 h of 10 s rollups in 1000 px): one
                    // column per pixel — its mean as the line/area, its min–max as a
                    // translucent band. Every sample still counts; none is invented.
                    let cols = dense(&raw).then(|| pixel_columns(&raw));
                    let raw = match &cols {
                        Some(c) => c.iter().map(|c| Point::new(c.x, c.mean)).collect(),
                        None => raw,
                    };
                    if let (Some(cols), false) = (&cols, pass) {
                        let band: Vec<&Column> =
                            cols.iter().filter(|c| c.x >= x_lo && c.x <= x_hi).collect();
                        if band.len() > 1 {
                            let path = Path::new(|b| {
                                b.move_to(Point::new(band[0].x, band[0].top));
                                for c in &band[1..] {
                                    b.line_to(Point::new(c.x, c.top));
                                }
                                for c in band.iter().rev() {
                                    b.line_to(Point::new(c.x, c.bottom));
                                }
                                b.close();
                            });
                            frame.fill(&path, Pal::alpha(s.color, 0.28));
                        }
                    }
                    let pts = clip_x(&raw, x_lo + inset, x_hi - inset);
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
                if let Some(top) = ref_label_top(y, plot).filter(|_| !r.label.is_empty()) {
                    // A backing chip in the background colour: the label stays legible
                    // where a data line crosses it (10 px mono ≈ 6.1 px per char).
                    let w = r.label.chars().count() as f32 * 6.1 + 6.0;
                    let right = plot.x + plot.width - 1.0;
                    frame.fill_rectangle(
                        Point::new((right - w).max(plot.x), top),
                        Size::new(w.min(plot.width), REF_LABEL_H),
                        Pal::alpha(p.panel, 0.88),
                    );
                    frame.fill_text(Text {
                        content: r.label.clone(),
                        position: Point::new(plot.x + plot.width - 4.0, top + REF_LABEL_H - 1.0),
                        color: r.color,
                        size: Pixels(10.0),
                        align_x: iced::alignment::Horizontal::Right.into(),
                        align_y: alignment::Vertical::Bottom,
                        font: crate::view::widgets::MONO,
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
        // Event lane: dots closer than a dot's width merge into one with its count
        // (1,090 events over 8 h were one continuous band); a cluster takes the most
        // severe colour in it. The marks are laid out so no two touch (`lane_marks`).
        if !self.markers.is_empty() {
            let y = base + 9.0;
            for mark in self.lane_marks(map) {
                let color = mark
                    .members
                    .iter()
                    .map(|&i| self.markers[i].color)
                    .max_by_key(|c| severity_rank(*c, p))
                    .unwrap_or(p.muted);
                let (x, w) = (mark.x, mark.w);
                if mark.members.len() == 1 {
                    frame.fill(&Path::circle(Point::new(x, y), w / 2.0), color);
                    continue;
                }
                let label = mark.label();
                frame.fill(
                    &Path::rounded_rectangle(
                        Point::new(x - w / 2.0, y - 6.5),
                        Size::new(w, 13.0),
                        6.5.into(),
                    ),
                    color,
                );
                frame.fill_text(Text {
                    content: label,
                    position: Point::new(x, y),
                    color: if p.dark { Color::BLACK } else { Color::WHITE },
                    size: Pixels(9.0),
                    font: crate::view::widgets::MONO,
                    align_x: iced::alignment::Horizontal::Center.into(),
                    align_y: alignment::Vertical::Center,
                    ..Text::default()
                });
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
                        position: Point::new(
                            plot.x + plot.width + 4.0,
                            map.y(v, s.lo, s.hi).max(LABEL_HALF_H),
                        ),
                        color: s.color,
                        size: Pixels(10.0),
                        align_x: iced::alignment::Horizontal::Left.into(),
                        align_y: alignment::Vertical::Center,
                        font: crate::view::widgets::MONO,
                        ..Text::default()
                    });
                }
            }
            if let Some(first) = self.left_axis() {
                let color = if right.is_some() {
                    first.color
                } else {
                    p.muted
                };
                for i in 0..=2 {
                    let v = first.lo + (first.hi - first.lo) * i as f64 / 2.0;
                    let y = map.y(v, first.lo, first.hi).max(LABEL_HALF_H);
                    frame.fill_text(Text {
                        content: axis_value(first.fmt, v, self.units),
                        position: Point::new(plot.x - 4.0, y),
                        color,
                        size: Pixels(10.0),
                        align_x: iced::alignment::Horizontal::Right.into(),
                        align_y: alignment::Vertical::Center,
                        font: crate::view::widgets::MONO,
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
            let labels: Vec<(u64, String)> = (0..=n)
                .map(|i| {
                    let t = self.t0 + span * i as u64 / n as u64;
                    let mut s = label(t);
                    if i == n && self.now_label {
                        s.push_str(" now");
                    }
                    (t, s)
                })
                .collect();
            let extents: Vec<(f32, f32)> = labels
                .iter()
                .enumerate()
                .map(|(i, (t, s))| {
                    let w = s.chars().count() as f32 * MONO_11_ADVANCE;
                    let x = map.x(*t);
                    match i {
                        0 => (x, x + w),
                        i if i == n => (x - w, x),
                        _ => (x - w / 2.0, x + w / 2.0),
                    }
                })
                .collect();
            let keep = keep_labels(&extents);
            for (i, (t, s)) in labels.into_iter().enumerate() {
                if !keep[i] {
                    continue;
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
                    font: crate::view::widgets::MONO,
                    ..Text::default()
                });
            }
        }
        if !self.has_data() {
            if let Some(note) = &self.empty_note {
                // Wrapped to the plot: a long note on a small window never runs over
                // the axis labels.
                frame.fill_text(Text {
                    content: note.clone(),
                    position: Point::new(plot.x + plot.width / 2.0, plot.y + plot.height / 2.0),
                    max_width: (plot.width - 12.0).max(40.0),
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
            let near: Vec<&Marker> = self
                .markers
                .iter()
                .filter(|m| (map.x(m.t) - x).abs() <= 6.0)
                .collect();
            for m in near.iter().take(TOOLTIP_EVENTS) {
                lines.push((
                    format!("{}  {}", fmt::clock(m.t), fmt::ellipsize(&m.label, 70)),
                    m.color,
                ));
            }
            if near.len() > TOOLTIP_EVENTS {
                lines.push((
                    format!(
                        "+{} more events here — zoom in to see them",
                        near.len() - TOOLTIP_EVENTS
                    ),
                    p.muted,
                ));
            }
        }
        lines
    }
}

#[cfg(test)]
mod tests;
