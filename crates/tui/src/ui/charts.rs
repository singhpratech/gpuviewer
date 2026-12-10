//! Live and replay charts: four chart sets cycled with `v` (util and VRAM, power vs
//! limit and temperatures, clocks and fan, media/memory and per-engine), the throttle
//! strip, and the step/wave segment builders that keep recording gaps visible as holes.
//!
//! Live reads the RAM ring — plus the 10s rollups where the zoomed window reaches past it
//! (`App::live_backfill`) — and replay reads the cached rollup window around the cursor.
//! One rule holds for every series in both: a metric the source never reported is NOT
//! drawn, and its legend says why ("n/a on this device", or "live only" where the rollups
//! do not record it). A flat line at zero would be a reading nobody took.

use gpuviewer_core::{fmt_bytes, DynamicSample, StaticInfo};
use gpuviewer_history::{SampleRollup, Tier};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph};
use ratatui::Frame;

use super::gauges::{bucket_throttling, render_gauges, GaugeValues};
use super::{fmt_span, GIB};
use crate::app::{App, ChartPanel, ChartStyle, ReplayWindow, CHART_ZOOMS};
use crate::collector::Shared;

/// Seconds either side of the cursor shown in replay charts (matches the queried window).
const REPLAY_WINDOW_S: f64 = 300.0;
/// The x-axis labels replay draws under every chart.
const REPLAY_X_LABELS: [&str; 3] = ["-5m", "cursor", "+5m"];
/// Width of one 10s rollup bucket, in chart x-units (seconds).
const BUCKET_W_S: f64 = Tier::TenSec.width_ms() as f64 / 1000.0;
/// Trail of the newest live sample (the configured 1s cadence) — see [`step_segments`].
const LIVE_SAMPLE_W_S: f64 = 1.0;
/// Per-engine lines drawn at most; the rest are named "+N more" in the legend.
const MAX_ENGINE_LINES: usize = 6;
const ENGINE_COLORS: [Color; MAX_ENGINE_LINES] = [
    Color::Cyan,
    Color::Yellow,
    Color::Magenta,
    Color::Green,
    Color::LightBlue,
    Color::LightRed,
];

pub(super) fn render_charts(
    f: &mut Frame,
    area: Rect,
    app: &App,
    shared: &Shared,
    info: &StaticInfo,
) {
    let latest = shared.latest.get(app.selected).and_then(Option::as_ref);
    // A pane that is mostly "—" says WHY on a line of its own, right where the dashes
    // are — not only behind the 'i' panel.
    let why = latest.and_then(|s| absence_summary(&info.backend, s));
    let [top_a, bottom_a, why_a, gauges_a] = chart_layout_why(area, why.is_some());
    if let Some(text) = why {
        f.render_widget(
            Line::styled(text, Style::default().fg(Color::Yellow)),
            why_a,
        );
    }

    let now_ms = gpuviewer_core::now_ms() as f64;

    // Once the collector is dead — or THIS device stopped answering (device_lost) —
    // these headlines describe a frozen snapshot, not the present — tag them the way
    // replay tags its panes, so the values cannot read as current (the audit's
    // tick-panic frozen-UI hole, rendering half; same shape per-device).
    let device_lost = shared.lost.get(app.selected).copied().flatten().is_some();
    let stale_tag = if shared.stopped.is_some() || device_lost {
        " STALE"
    } else {
        ""
    };

    let window = live_window(app, shared, info, now_ms);
    let at = latest.map(|s| row_from_sample(s, now_ms));
    let zoom = CHART_ZOOMS[app.chart_zoom].label;
    let ctx = PanelCtx {
        rows: &window.rows,
        at: at.as_ref(),
        info,
        tag: stale_tag,
        x: XAxis {
            bounds: [window.x_lo, 0.0],
            labels: &[],
            trail_s: LIVE_SAMPLE_W_S,
            style: app.chart_style,
        },
        hint: panel_hint(app, &format!("+/-:{zoom}{}", window.note)),
        live: true,
        // When the source's utilization is an engine headline (WDDM busiest engine),
        // the engine's name rides with the number — "Copy 97%" reads differently from
        // "3D 97%".
        util_engine: latest.and_then(|s| s.util_engine.as_deref()),
        mem_headline: latest
            .and_then(|s| s.mem_used_bytes)
            .map(fmt_bytes)
            .unwrap_or_else(|| "—".into()),
    };
    render_panel(f, top_a, bottom_a, app.chart_panel, &ctx);

    // Gauge row reads the latest tick's sample.
    render_gauges(
        f,
        gauges_a,
        &GaugeValues {
            power_mw: latest.and_then(|s| s.power_mw),
            // The limit the driver enforces NOW (it can change mid-run); the startup
            // value only when this tick could not read it.
            power_limit_mw: latest
                .and_then(|s| s.power_limit_mw)
                .or(info.power_limit_mw),
            temp_c: latest.and_then(|s| s.temp_c),
            temp_slowdown_c: info.temp_slowdown_c,
            // None = this source cannot observe throttling (§5.4) — rendered as an
            // explicit "throttle n/a", never as an implied "not throttling".
            throttling: latest.and_then(|s| s.throttle).map(|t| t.any()),
            fan_pct: latest.and_then(|s| s.fan_pct),
            sm_clock_mhz: latest.and_then(|s| s.sm_clock_mhz),
            pcie: latest.and_then(|s| s.pcie_gen.zip(s.pcie_width)),
            pstate: latest.and_then(|s| s.pstate),
        },
    );
}

/// Replay charts: the 10s rollup window, x-axis in seconds relative to the cursor. The
/// chart titles carry the cursor bucket's value plus " REPLAY" so recorded data is never
/// mistaken for live. Metrics the rollups do not record read "live only".
pub(super) fn render_charts_replay(
    f: &mut Frame,
    area: Rect,
    app: &App,
    w: &ReplayWindow,
    info: &StaticInfo,
) {
    let [top_a, bottom_a, gauges_a] = chart_layout(area);

    let cursor = app.cursor_ms as f64;
    let samples: &[SampleRollup] = w
        .samples
        .get(app.selected)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let rows: Vec<Row> = samples.iter().map(|r| row_from_rollup(r, cursor)).collect();
    let at_rollup = bucket_at(samples, app.cursor_ms);
    let at = at_rollup.map(|r| row_from_rollup(r, cursor));
    let ctx = PanelCtx {
        rows: &rows,
        at: at.as_ref(),
        info,
        tag: " REPLAY",
        x: XAxis {
            bounds: [-REPLAY_WINDOW_S, REPLAY_WINDOW_S],
            labels: &REPLAY_X_LABELS,
            trail_s: BUCKET_W_S,
            style: app.chart_style,
        },
        hint: panel_hint(app, "±5m"),
        live: false,
        util_engine: None,
        mem_headline: at_rollup
            .and_then(|r| r.mem_avg)
            .map(fmt_bytes)
            .unwrap_or_else(|| "—".into()),
    };
    render_panel(f, top_a, bottom_a, app.chart_panel, &ctx);

    // Gauge row reads the bucket at the cursor. Three states, not two: `throttle_n > 0`
    // is an observed throttle (fact); zero WITH observations is an observed all-clear;
    // zero with NO observations is a blind spot, and must render "n/a" exactly as live
    // does — flagging on `throttle_n > 0` alone reported every unobservable source as
    // quiet, which is the one thing replay must never do.
    render_gauges(
        f,
        gauges_a,
        &GaugeValues {
            power_mw: at_rollup.and_then(|r| r.power_avg_mw),
            power_limit_mw: info.power_limit_mw,
            temp_c: at_rollup.and_then(|r| r.temp_max_c),
            temp_slowdown_c: info.temp_slowdown_c,
            throttling: at_rollup
                .and_then(|r| bucket_throttling(r.throttle_n, r.throttle_observed_n)),
            fan_pct: at_rollup.and_then(|r| r.fan_max_pct),
            sm_clock_mhz: at_rollup.and_then(|r| r.sm_clock_avg),
            // Not in the rollups: a link width or a P-state is a state, not a quantity
            // to average.
            pcie: None,
            pstate: None,
        },
    );
}

/// The live layout, plus a one-row strip above the gauges for the absence summary when
/// there is one (and the pane is tall enough to spare the row).
fn chart_layout_why(area: Rect, why: bool) -> [Rect; 4] {
    if !why || area.height < 12 {
        let [a, b, g] = chart_layout(area);
        return [a, b, Rect::default(), g];
    }
    Layout::vertical([
        Constraint::Percentage(45),
        Constraint::Percentage(40),
        Constraint::Length(1),
        Constraint::Length(3),
    ])
    .areas(area)
}

/// The metrics that count toward "mostly unavailable" — every per-tick reading except
/// `util engine`, which only the WDDM source headlines.
/// "13/23 readings unavailable (i: every reason) · power, temp, fan +5: no Intel hwmon
/// here…" — when at least half of this tick's readings are absent, the reason shared by
/// the MOST of them (first-listed on a tie), from the same table `doctor` and the 'i'
/// panel use. `None` when most readings are present: a couple of dashes need no banner.
pub(super) fn absence_summary(backend: &str, s: &DynamicSample) -> Option<String> {
    let groups = gpuviewer_core::absence::absent_grouped(backend, s);
    let absent: usize = groups.iter().map(|(_, ms)| ms.len()).sum();
    // Out of the readings THIS source could ever give: NVIDIA-only BAR1/MIG/NVLink are
    // not "unavailable" on an Intel iGPU, so they must not inflate either side.
    let total = gpuviewer_core::absence::applicable_count(backend);
    if absent * 2 < total {
        return None;
    }
    let mut top: Option<&(&str, Vec<&str>)> = None;
    for g in &groups {
        if top.is_none_or(|t| g.1.len() > t.1.len()) {
            top = Some(g);
        }
    }
    let (why, metrics) = top?;
    let shown = metrics
        .iter()
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .join(", ");
    let more = match metrics.len().saturating_sub(3) {
        0 => String::new(),
        n => format!(" +{n}"),
    };
    Some(format!(
        " {absent}/{total} readings unavailable (i: every reason) · {shown}{more}: {why} "
    ))
}

fn chart_layout(area: Rect) -> [Rect; 3] {
    Layout::vertical([
        Constraint::Percentage(45),
        Constraint::Percentage(40),
        Constraint::Length(3),
    ])
    .areas(area)
}

/// The right-aligned top-chart hint: which set is showing, its place in the `v` cycle,
/// and the window (live: the `+`/`-` zoom rung and any ring/rollup note).
fn panel_hint(app: &App, window: &str) -> Line<'static> {
    // The place in the cycle `v` actually walks — the panels the setup screen left on.
    let (i, n) = app.layout.panel_ordinal(app.chart_panel);
    Line::styled(
        format!(" v:{} {i}/{n} · {window} ", app.chart_panel.label()),
        Style::default().fg(Color::DarkGray),
    )
}

// ---- normalized rows ----------------------------------------------------------------

/// One chart-ready reading, normalized from either a live ring sample or a 10s rollup,
/// with `x` in seconds relative to the anchor (now, or the replay cursor). A rollup row
/// carries only what the rollups record; everything else stays `None` — and
/// [`availability`] tells "the rollups never record this" apart from "the device never
/// reported it".
#[derive(Clone, Debug, Default)]
struct Row {
    x: f64,
    /// True for a 10s rollup bucket (replay, or the live backfill).
    rollup: bool,
    util: Option<f64>,
    mem_gib: Option<f64>,
    power_w: Option<f64>,
    limit_w: Option<f64>,
    temp: Option<f64>,
    temp_junction: Option<f64>,
    temp_mem: Option<f64>,
    sm_clock: Option<f64>,
    mem_clock: Option<f64>,
    fan: Option<f64>,
    enc: Option<f64>,
    dec: Option<f64>,
    mem_bw: Option<f64>,
    engines: Option<Vec<(String, f64)>>,
    /// `Some(true)` throttling observed, `Some(false)` observed quiet, `None` unobserved.
    throttle: Option<bool>,
}

fn row_from_sample(s: &DynamicSample, anchor_ms: f64) -> Row {
    Row {
        x: (s.ts_ms as f64 - anchor_ms) / 1000.0,
        rollup: false,
        util: s.util_pct.map(f64::from),
        mem_gib: s.mem_used_bytes.map(|m| m as f64 / GIB),
        power_w: s.power_mw.map(|p| p as f64 / 1000.0),
        limit_w: s.power_limit_mw.map(|p| p as f64 / 1000.0),
        temp: s.temp_c.map(f64::from),
        temp_junction: s.temp_junction_c.map(f64::from),
        temp_mem: s.temp_mem_c.map(f64::from),
        sm_clock: s.sm_clock_mhz.map(f64::from),
        mem_clock: s.mem_clock_mhz.map(f64::from),
        fan: s.fan_pct.map(f64::from),
        enc: s.encoder_pct.map(f64::from),
        dec: s.decoder_pct.map(f64::from),
        mem_bw: s.mem_bw_util_pct.map(f64::from),
        engines: s.engines.as_ref().map(|es| {
            es.iter()
                .map(|e| (e.name.clone(), f64::from(e.pct)))
                .collect()
        }),
        throttle: s.throttle.map(|t| t.any()),
    }
}

/// A rollup as a row. Temperature is the bucket MAX (the replay gauge reads the same
/// field — the hottest frame is the one that matters for a slowdown); the other metrics
/// are bucket averages.
fn row_from_rollup(r: &SampleRollup, anchor_ms: f64) -> Row {
    Row {
        x: (r.bucket_ms as f64 - anchor_ms) / 1000.0,
        rollup: true,
        util: r.util_avg.map(f64::from),
        mem_gib: r.mem_avg.map(|m| m as f64 / GIB),
        power_w: r.power_avg_mw.map(|p| p as f64 / 1000.0),
        temp: r.temp_max_c.map(f64::from),
        sm_clock: r.sm_clock_avg.map(f64::from),
        fan: r.fan_max_pct.map(f64::from),
        throttle: bucket_throttling(r.throttle_n, r.throttle_observed_n),
        ..Row::default()
    }
}

/// The scalar series a chart can draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Metric {
    Util,
    Power,
    Limit,
    Temp,
    TempJunction,
    TempMem,
    SmClock,
    MemClock,
    Fan,
    Enc,
    Dec,
    MemBw,
}

impl Metric {
    fn get(self, r: &Row) -> Option<f64> {
        match self {
            Metric::Util => r.util,
            Metric::Power => r.power_w,
            Metric::Limit => r.limit_w,
            Metric::Temp => r.temp,
            Metric::TempJunction => r.temp_junction,
            Metric::TempMem => r.temp_mem,
            Metric::SmClock => r.sm_clock,
            Metric::MemClock => r.mem_clock,
            Metric::Fan => r.fan,
            Metric::Enc => r.enc,
            Metric::Dec => r.dec,
            Metric::MemBw => r.mem_bw,
        }
    }

    /// Whether the 10s rollups record this metric at all (see `SampleRollup`).
    fn in_rollups(self) -> bool {
        matches!(
            self,
            Metric::Util | Metric::Power | Metric::Temp | Metric::SmClock | Metric::Fan
        )
    }
}

/// Why a series is (or is not) on the chart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Avail {
    /// At least one reading in the window — drawn.
    Data,
    /// The window holds no rows at all (nothing recorded yet / a recording gap).
    NoData,
    /// Rows exist and none carries this metric: the source does not report it.
    NotOnDevice,
    /// Only rollup rows exist and the rollups never record this metric.
    LiveOnly,
}

impl Avail {
    fn why(self) -> &'static str {
        match self {
            Avail::Data => "",
            Avail::NoData => "no data",
            Avail::NotOnDevice => "n/a on this device",
            Avail::LiveOnly => "live only",
        }
    }
}

/// Classify a series over the window's rows. "Live only" needs every row to be a rollup
/// AND the rollups to never carry the metric; any live row lacking it is evidence about
/// the device itself.
fn availability(rows: &[Row], present: impl Fn(&Row) -> bool, in_rollups: bool) -> Avail {
    if rows.iter().any(present) {
        Avail::Data
    } else if rows.is_empty() {
        Avail::NoData
    } else if !in_rollups && rows.iter().all(|r| r.rollup) {
        Avail::LiveOnly
    } else {
        Avail::NotOnDevice
    }
}

// ---- the live window ----------------------------------------------------------------

/// The live chart window: rows (rollup backfill first, then the ring), the left x bound
/// (`-window`, or the ring's reach when clamped), and the title note explaining either.
struct LiveWindow {
    rows: Vec<Row>,
    x_lo: f64,
    note: String,
}

/// A span for the title: whole minutes from a minute up (a ring reaching back 29m59s
/// holds "30m"), seconds below.
fn fmt_reach(ms: u64) -> String {
    if ms >= 60_000 {
        fmt_span((ms + 30_000) / 60_000 * 60_000)
    } else {
        fmt_span(ms)
    }
}

fn live_window(app: &App, shared: &Shared, info: &StaticInfo, now_ms: f64) -> LiveWindow {
    let window_s = CHART_ZOOMS[app.chart_zoom].span_ms as f64 / 1000.0;
    let hist = shared.history.device(&info.id);
    let ring_oldest = hist.and_then(|h| h.iter().next()).map(|s| s.ts_ms);
    let ring_full = hist.is_some_and(|h| h.capacity() > 0 && h.len() >= h.capacity());
    // How far back the ring reaches, when that is short of the window.
    let reach_ms = ring_oldest.map(|o| (now_ms - o as f64).max(0.0) as u64);
    let window_exceeds_ring = ring_full && reach_ms.is_some_and(|r| (r as f64) < window_s * 1e3);

    let backfill = app.live_backfill();
    let mut rows = Vec::new();
    if let Some(bf) = backfill.and_then(|b| b.samples.get(app.selected)) {
        // Only buckets that START before the ring does: the ring is the finer source
        // for everything it still holds. A bucket straddling the ring's start is kept —
        // its step holds only until the first ring sample, so nothing is drawn twice,
        // and dropping it would leave a hole of up to 10s over time that WAS recorded.
        rows.extend(
            bf.iter()
                .filter(|r| ring_oldest.is_none_or(|o| r.bucket_ms < o))
                .map(|r| row_from_rollup(r, now_ms))
                .filter(|r| r.x + BUCKET_W_S > -window_s),
        );
    }
    let backfilled = !rows.is_empty();
    if let Some(h) = hist {
        rows.extend(
            h.iter()
                .map(|s| row_from_sample(s, now_ms))
                .filter(|r| r.x >= -window_s),
        );
    }

    let mut x_lo = -window_s;
    let mut note = String::new();
    let reach = reach_ms.map(fmt_reach).unwrap_or_default();
    match (backfill.is_some(), backfilled) {
        // No store behind the window: clamp to what the ring holds, and say so — the
        // missing part was never held, so it must not render as a recording gap.
        (false, _) if window_exceeds_ring => {
            x_lo = -(reach_ms.unwrap_or(0) as f64 / 1000.0);
            note = format!(" (ring holds {reach})");
        }
        (true, true) if reach.is_empty() => note = " · 10s rollups".into(),
        (true, true) => note = format!(" · before -{reach}: 10s rollups"),
        (true, false) if window_exceeds_ring => {
            note = format!(" (ring holds {reach}; nothing older recorded)")
        }
        _ => {}
    }
    LiveWindow { rows, x_lo, note }
}

// ---- panels -------------------------------------------------------------------------

/// The x axis every chart in one frame shares.
struct XAxis<'a> {
    bounds: [f64; 2],
    labels: &'a [&'a str],
    /// How long the newest point of a segment is held (its real width).
    trail_s: f64,
    style: ChartStyle,
}

/// Everything a chart set needs, identical in shape for live and replay.
struct PanelCtx<'a> {
    rows: &'a [Row],
    /// The headline row: the latest tick live, the cursor's bucket in replay.
    at: Option<&'a Row>,
    info: &'a StaticInfo,
    /// " STALE" / " REPLAY" / "".
    tag: &'a str,
    x: XAxis<'a>,
    hint: Line<'static>,
    live: bool,
    util_engine: Option<&'a str>,
    mem_headline: String,
}

/// One drawable (or explained-away) line.
struct Series {
    name: String,
    color: Color,
    pts: Vec<(f64, f64)>,
    avail: Avail,
    /// The headline reading, formatted; `None` renders "—".
    value: Option<String>,
}

/// A horizontal reference line (slowdown threshold, a static limit) — drawn as a thin
/// braille rule beneath the data, named in the legend with a "━".
struct HLine {
    y: f64,
    color: Color,
    label: String,
}

/// One chart in a set.
struct Pane {
    name: &'static str,
    series: Vec<Series>,
    hlines: Vec<HLine>,
    /// Legend notes that are not series (e.g. "slowdown n/a").
    notes: Vec<String>,
    y_bounds: [f64; 2],
    y_labels: Vec<String>,
    bottom: Option<Line<'static>>,
    /// The throttle strip under the plot (util and power panes).
    strip: bool,
    /// The full title, overriding the generated "name + legend" one.
    title_override: Option<String>,
}

fn metric_series(
    ctx: &PanelCtx,
    m: Metric,
    name: &str,
    color: Color,
    fmt: fn(f64) -> String,
) -> Series {
    Series {
        name: name.into(),
        color,
        pts: ctx
            .rows
            .iter()
            .filter_map(|r| m.get(r).map(|v| (r.x, v)))
            .collect(),
        avail: availability(ctx.rows, |r| m.get(r).is_some(), m.in_rollups()),
        value: ctx.at.and_then(|r| m.get(r)).map(fmt),
    }
}

fn fmt_pct(v: f64) -> String {
    format!("{v:.0}%")
}
fn fmt_w(v: f64) -> String {
    format!("{v:.0}W")
}
fn fmt_c(v: f64) -> String {
    format!("{v:.0}°C")
}
fn fmt_mhz(v: f64) -> String {
    format!("{v:.0}MHz")
}

/// A 0..top axis over everything drawn, rounded up to `step`; `None` when nothing is
/// drawn — an empty chart gets no scale rather than an invented one.
fn y_scale(series: &[Series], hlines: &[HLine], step: f64) -> Option<f64> {
    let max = series
        .iter()
        .filter(|s| s.avail == Avail::Data)
        .flat_map(|s| s.pts.iter().map(|p| p.1))
        .chain(hlines.iter().map(|h| h.y))
        .reduce(f64::max)?;
    Some(((max / step).ceil() * step).max(step))
}

fn pct_axis() -> ([f64; 2], Vec<String>) {
    ([0.0, 100.0], vec!["0".into(), "50".into(), "100".into()])
}

fn scaled_axis(top: Option<f64>, unit: &str) -> ([f64; 2], Vec<String>) {
    match top {
        Some(t) => ([0.0, t], vec!["0".into(), format!("{t:.0}{unit}")]),
        None => ([0.0, 1.0], Vec::new()),
    }
}

fn render_panel(f: &mut Frame, top: Rect, bottom: Rect, panel: ChartPanel, ctx: &PanelCtx) {
    match panel {
        ChartPanel::UtilVram => {
            render_pane(f, top, &util_pane(ctx), ctx, true);
            let vram_pts: Vec<(f64, f64)> = ctx
                .rows
                .iter()
                .filter_map(|r| r.mem_gib.map(|m| (r.x, m)))
                .collect();
            render_vram_chart(
                f,
                bottom,
                ctx.info,
                &vram_pts,
                &VramChartCtx {
                    headline: &ctx.mem_headline,
                    x_bounds: ctx.x.bounds,
                    title_tag: ctx.tag,
                    sample_w_s: ctx.x.trail_s,
                    style: ctx.x.style,
                },
            );
        }
        ChartPanel::PowerTemp => {
            render_pane(f, top, &power_pane(ctx), ctx, true);
            render_pane(f, bottom, &temp_pane(ctx), ctx, false);
        }
        ChartPanel::ClocksFan => {
            render_pane(f, top, &clock_pane(ctx), ctx, true);
            render_pane(f, bottom, &fan_pane(ctx), ctx, false);
        }
        ChartPanel::Engines => {
            render_pane(f, top, &media_pane(ctx), ctx, true);
            render_pane(f, bottom, &engine_pane(ctx), ctx, false);
        }
    }
}

fn util_pane(ctx: &PanelCtx) -> Pane {
    let s = metric_series(ctx, Metric::Util, "util", Color::Cyan, fmt_pct);
    let engine = ctx
        .util_engine
        .map(|e| format!(" ({e})"))
        .unwrap_or_default();
    let headline = s.value.clone().unwrap_or_else(|| "—".into());
    let why = match s.avail {
        Avail::NotOnDevice | Avail::LiveOnly => format!(" {}", s.avail.why()),
        Avail::Data | Avail::NoData => String::new(),
    };
    let (y_bounds, y_labels) = pct_axis();
    Pane {
        name: "util",
        title_override: Some(format!(" util {headline}{engine}{why}{} ", ctx.tag)),
        series: vec![s],
        hlines: Vec::new(),
        notes: Vec::new(),
        y_bounds,
        y_labels,
        bottom: Some(duty_cycle_caveat()),
        strip: true,
    }
}

fn power_pane(ctx: &PanelCtx) -> Pane {
    let draw = metric_series(ctx, Metric::Power, "draw", Color::Yellow, fmt_w);
    let limit = metric_series(ctx, Metric::Limit, "limit", Color::LightRed, fmt_w);
    let mut hlines = Vec::new();
    let mut series = vec![draw];
    // Live, per-tick limit unreadable but known from startup: draw that as a rule, named
    // as the startup value it is. Replay never borrows today's limit for the past — the
    // rollups do not record it, so it reads "live only".
    match (ctx.live, limit.avail, ctx.info.power_limit_mw) {
        (true, Avail::NotOnDevice | Avail::NoData, Some(mw)) => {
            let w = mw as f64 / 1000.0;
            hlines.push(HLine {
                y: w,
                color: Color::LightRed,
                label: format!("limit {} (startup)", fmt_w(w)),
            });
        }
        _ => series.push(limit),
    }
    let (y_bounds, y_labels) = scaled_axis(y_scale(&series, &hlines, 50.0), "W");
    Pane {
        name: "power",
        series,
        hlines,
        notes: Vec::new(),
        y_bounds,
        y_labels,
        bottom: None,
        strip: true,
        title_override: None,
    }
}

fn temp_pane(ctx: &PanelCtx) -> Pane {
    let series = vec![
        metric_series(ctx, Metric::Temp, "edge", Color::Green, fmt_c),
        metric_series(
            ctx,
            Metric::TempJunction,
            "junction",
            Color::LightRed,
            fmt_c,
        ),
        metric_series(ctx, Metric::TempMem, "mem", Color::Magenta, fmt_c),
    ];
    let mut hlines = Vec::new();
    let mut notes = Vec::new();
    // The slowdown threshold is a static device property, so it is as true in replay
    // as live; drawn only when the driver reported one — never an assumed 95 °C.
    match ctx.info.temp_slowdown_c.filter(|t| *t > 0.0) {
        Some(t) => hlines.push(HLine {
            y: f64::from(t),
            color: Color::Red,
            label: format!("slowdown {}", fmt_c(f64::from(t))),
        }),
        None => notes.push("slowdown n/a".into()),
    }
    let (y_bounds, y_labels) = scaled_axis(y_scale(&series, &hlines, 10.0), "°C");
    Pane {
        name: "temp",
        series,
        hlines,
        notes,
        y_bounds,
        y_labels,
        bottom: None,
        strip: false,
        title_override: None,
    }
}

fn clock_pane(ctx: &PanelCtx) -> Pane {
    let series = vec![
        metric_series(ctx, Metric::SmClock, "sm", Color::Cyan, fmt_mhz),
        metric_series(ctx, Metric::MemClock, "mem", Color::Magenta, fmt_mhz),
    ];
    let hlines: Vec<HLine> = ctx
        .info
        .max_sm_clock_mhz
        .map(|m| HLine {
            y: f64::from(m),
            color: Color::DarkGray,
            label: format!("sm max {}", fmt_mhz(f64::from(m))),
        })
        .into_iter()
        .collect();
    let (y_bounds, y_labels) = scaled_axis(y_scale(&series, &hlines, 500.0), "");
    Pane {
        name: "clocks",
        series,
        hlines,
        notes: Vec::new(),
        y_bounds,
        y_labels,
        bottom: None,
        strip: false,
        title_override: None,
    }
}

fn fan_pane(ctx: &PanelCtx) -> Pane {
    let series = vec![metric_series(ctx, Metric::Fan, "fan", Color::Blue, fmt_pct)];
    let (y_bounds, y_labels) = pct_axis();
    Pane {
        name: "fan",
        series,
        hlines: Vec::new(),
        notes: Vec::new(),
        y_bounds,
        y_labels,
        bottom: None,
        strip: false,
        title_override: None,
    }
}

fn media_pane(ctx: &PanelCtx) -> Pane {
    let series = vec![
        metric_series(ctx, Metric::Enc, "enc", Color::Green, fmt_pct),
        metric_series(ctx, Metric::Dec, "dec", Color::Yellow, fmt_pct),
        metric_series(ctx, Metric::MemBw, "mem-bw", Color::Magenta, fmt_pct),
    ];
    let (y_bounds, y_labels) = pct_axis();
    Pane {
        name: "media·mem",
        series,
        hlines: Vec::new(),
        notes: Vec::new(),
        y_bounds,
        y_labels,
        bottom: Some(Line::styled(
            " busy % = time with work, not saturation ",
            Style::default().fg(Color::DarkGray).italic(),
        )),
        strip: false,
        title_override: None,
    }
}

/// Per-engine lines, in order of first appearance across the window, at most
/// [`MAX_ENGINE_LINES`] — the rest are counted, never silently dropped.
fn engine_pane(ctx: &PanelCtx) -> Pane {
    let mut names: Vec<&str> = Vec::new();
    for r in ctx.rows {
        for (n, _) in r.engines.iter().flatten() {
            if !names.contains(&n.as_str()) {
                names.push(n);
            }
        }
    }
    let avail = availability(ctx.rows, |r| r.engines.is_some(), false);
    let mut series: Vec<Series> = names
        .iter()
        .take(MAX_ENGINE_LINES)
        .zip(ENGINE_COLORS)
        .map(|(name, color)| {
            let pick = |r: &Row| {
                r.engines
                    .iter()
                    .flatten()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| *v)
            };
            Series {
                name: (*name).to_string(),
                color,
                pts: ctx
                    .rows
                    .iter()
                    .filter_map(|r| pick(r).map(|v| (r.x, v)))
                    .collect(),
                avail: Avail::Data,
                value: ctx.at.and_then(pick).map(fmt_pct),
            }
        })
        .collect();
    let mut notes = Vec::new();
    if names.len() > MAX_ENGINE_LINES {
        notes.push(format!("+{} more", names.len() - MAX_ENGINE_LINES));
    }
    // No engine list anywhere in the window: one explained-away entry, not N blanks.
    // (A source that reports an EMPTY list has engines, just none named — still nothing
    // to draw, and "n/a on this device" would be wrong, so it says "none reported".)
    if series.is_empty() {
        match avail {
            Avail::Data => notes.push("none reported".into()),
            other => series.push(Series {
                name: "engine list".into(),
                color: Color::DarkGray,
                pts: Vec::new(),
                avail: other,
                value: None,
            }),
        }
    }
    let (y_bounds, y_labels) = pct_axis();
    Pane {
        name: "per-engine",
        series,
        hlines: Vec::new(),
        notes,
        y_bounds,
        y_labels,
        bottom: None,
        strip: false,
        title_override: None,
    }
}

/// " name ■a 1W ■b 2W ━rule x  c, d n/a on this device  e live only TAG " — drawn series
/// first with their headline reading, then rules, then the explained-away series grouped
/// by reason so "n/a" never repeats across a row of missing sensors.
fn pane_title(pane: &Pane, tag: &str) -> Line<'static> {
    if let Some(t) = &pane.title_override {
        return Line::from(t.clone());
    }
    let dim = Style::default().fg(Color::DarkGray);
    let mut spans = vec![Span::raw(format!(" {} ", pane.name))];
    for s in pane.series.iter().filter(|s| s.avail == Avail::Data) {
        spans.push(Span::styled("■", Style::default().fg(s.color)));
        spans.push(Span::raw(format!(
            "{} {} ",
            s.name,
            s.value.as_deref().unwrap_or("—")
        )));
    }
    for h in &pane.hlines {
        spans.push(Span::styled("━", Style::default().fg(h.color)));
        spans.push(Span::raw(format!("{} ", h.label)));
    }
    for why in [Avail::NotOnDevice, Avail::LiveOnly, Avail::NoData] {
        let names: Vec<&str> = pane
            .series
            .iter()
            .filter(|s| s.avail == why)
            .map(|s| s.name.as_str())
            .collect();
        if !names.is_empty() {
            spans.push(Span::styled(
                format!("{} {} ", names.join(", "), why.why()),
                dim,
            ));
        }
    }
    for n in &pane.notes {
        spans.push(Span::styled(format!("{n} "), dim));
    }
    if !tag.is_empty() {
        spans.push(Span::raw(format!("{} ", tag.trim_start())));
    }
    Line::from(spans)
}

/// Draw one chart of a set. The `top` chart carries the set's hint (name, `v` position,
/// window) and, in replay, the x-axis labels — the lower chart shares its axis.
fn render_pane(f: &mut Frame, area: Rect, pane: &Pane, ctx: &PanelCtx, top: bool) {
    let x_labels: &[&str] = if top { ctx.x.labels } else { &[] };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .title(pane_title(pane, ctx.tag));
    if top {
        block = block.title(ctx.hint.clone().right_aligned());
    }
    if let Some(b) = &pane.bottom {
        block = block.title_bottom(b.clone());
    }
    let inner = block.inner(area);
    f.render_widget(block, area);

    // The strip needs a plot row above it to be worth drawing.
    let (chart_a, strip_a) = if pane.strip && inner.height >= 3 {
        let [c, s] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
        (c, Some(s))
    } else {
        (inner, None)
    };

    let gutter = graph_left_offset(chart_a.width, &pane.y_labels, x_labels);
    let rule_pts: Vec<Vec<(f64, f64)>> = pane
        .hlines
        .iter()
        .map(|h| dotted_rule(ctx.x.bounds, h.y, chart_a.width.saturating_sub(gutter)))
        .collect();
    let drawn: Vec<&Series> = pane
        .series
        .iter()
        .filter(|s| s.avail == Avail::Data)
        .collect();
    let segs: Vec<Vec<Vec<(f64, f64)>>> = drawn
        .iter()
        .map(|s| wave_segments(&s.pts, ctx.x.trail_s, ctx.x.style))
        .collect();
    let mut ds: Vec<Dataset> = Vec::new();
    for (s, segs) in drawn.iter().zip(&segs) {
        ds.extend(style_datasets(segs, ctx.x.style, s.color));
    }
    // Rules LAST and dotted: every dataset is its own canvas layer and a later layer
    // replaces a cell outright, so a solid rule drawn first vanished wherever a series
    // shared its cell row (and drawn last it would hide the series). Every other cell
    // keeps both visible.
    ds.extend(rule_pts.iter().zip(&pane.hlines).map(|(pts, h)| {
        Dataset::default()
            .marker(symbols::Marker::Braille)
            .graph_type(GraphType::Scatter)
            .style(Style::default().fg(h.color))
            .data(pts)
    }));
    let chart = Chart::new(ds)
        .legend_position(None)
        .x_axis(
            Axis::default()
                .bounds(ctx.x.bounds)
                .labels(x_labels.iter().copied()),
        )
        .y_axis(
            Axis::default()
                .bounds(pane.y_bounds)
                .labels(pane.y_labels.iter().map(String::as_str)),
        );
    f.render_widget(chart, chart_a);

    if let Some(sa) = strip_a {
        render_throttle_strip(
            f,
            sa,
            gutter,
            ctx.x.bounds,
            &strip_rows(ctx.rows, ctx.x.trail_s),
        );
    }
}

/// Points for a dashed horizontal rule at `y`: both braille sub-columns of every other
/// plot column — see the layering note in [`render_pane`]. Braille keeps the rule at the
/// same 4-dots-per-row precision as the series it is read against.
fn dotted_rule(bounds: [f64; 2], y: f64, plot_w: u16) -> Vec<(f64, f64)> {
    let cols = plot_w.max(1) as usize;
    let col_w = (bounds[1] - bounds[0]) / cols as f64;
    (0..cols)
        .step_by(2)
        .flat_map(|c| [0.25, 0.75].map(|o| (bounds[0] + (c as f64 + o) * col_w, y)))
        .collect()
}

// ---- the throttle strip -------------------------------------------------------------

/// Columns between a chart's left edge and its plot area, mirroring ratatui's Chart
/// layout: the widest y label (or the first x label hanging left of the axis — Left
/// alignment, the Axis default — minus the axis column it may overlap), capped at a third
/// of the width, plus the y-axis line itself. The strip uses it to sit under the plot
/// column-for-column.
fn graph_left_offset(width: u16, y_labels: &[String], x_labels: &[&str]) -> u16 {
    let has_y = !y_labels.is_empty();
    let mut w = y_labels
        .iter()
        .map(|l| Line::from(l.as_str()).width())
        .max()
        .unwrap_or(0) as u16;
    if let Some(first) = x_labels.first() {
        w = w.max((Line::from(*first).width() as u16).saturating_sub(u16::from(has_y)));
    }
    let w = w.min(width / 3);
    if has_y && w + 1 < width {
        w + 1
    } else {
        w
    }
}

/// `(x, hold, throttle)` per row: each reading holds until the next one when that is
/// within [`GAP_BRIDGE_S`] — the same hold the chart line draws — else for its own width.
fn strip_rows(rows: &[Row], trail_s: f64) -> Vec<(f64, f64, Option<bool>)> {
    rows.iter()
        .enumerate()
        .map(|(i, r)| {
            let own = if r.rollup { BUCKET_W_S } else { trail_s };
            let hold = match rows.get(i + 1) {
                Some(n) if n.x - r.x <= GAP_BRIDGE_S => n.x - r.x,
                _ => own,
            };
            (r.x, hold, r.throttle)
        })
        .collect()
}

/// Fold readings into `width` strip columns over `bounds`. A column takes the strongest
/// OBSERVED state overlapping it — `Some(true)` (throttling) beats `Some(false)`
/// (observed quiet) — and stays `None` when nothing overlapping it could see the
/// throttle bits: a blind span is left unmarked, never painted as quiet.
fn throttle_strip_cols(
    rows: &[(f64, f64, Option<bool>)],
    bounds: [f64; 2],
    width: usize,
) -> Vec<Option<bool>> {
    let mut cols = vec![None; width];
    let span = bounds[1] - bounds[0];
    if width == 0 || span <= 0.0 {
        return cols;
    }
    let col_w = span / width as f64;
    for &(x, hold, state) in rows {
        let Some(state) = state else { continue };
        let lo = x.max(bounds[0]);
        let hi = (x + hold).min(bounds[1]);
        if hi <= lo {
            continue;
        }
        let c0 = (((lo - bounds[0]) / col_w).floor() as usize).min(width - 1);
        let c1 = (((hi - bounds[0]) / col_w).ceil() as usize).clamp(c0 + 1, width);
        for c in &mut cols[c0..c1] {
            *c = Some(c.unwrap_or(false) || state);
        }
    }
    cols
}

/// The one-row strip under the util/power plot: red `█` where throttling was observed,
/// a dim `·` where the bits were readable and quiet, blank where nothing could see them
/// (or nothing was recorded). A window with no observation at all says so in words.
fn render_throttle_strip(
    f: &mut Frame,
    area: Rect,
    gutter: u16,
    bounds: [f64; 2],
    rows: &[(f64, f64, Option<bool>)],
) {
    let dim = Style::default().fg(Color::DarkGray);
    let label = if gutter >= 4 {
        format!("{:<w$}", "thr", w = gutter as usize)
    } else {
        " ".repeat(gutter as usize)
    };
    let mut spans = vec![Span::styled(label, dim)];
    let plot_w = area.width.saturating_sub(gutter) as usize;
    if !rows.is_empty() && rows.iter().all(|r| r.2.is_none()) {
        spans.push(Span::styled("throttle unobserved in this window", dim));
    } else {
        let cols = throttle_strip_cols(rows, bounds, plot_w);
        let mut text = String::with_capacity(plot_w * 3);
        let mut run: Option<Option<bool>> = None;
        for c in cols {
            if run.is_some_and(|r| r != c) {
                spans.push(strip_span(std::mem::take(&mut text), run.flatten()));
            }
            run = Some(c);
            text.push(match c {
                Some(true) => '█',
                Some(false) => '·',
                None => ' ',
            });
        }
        if let Some(r) = run {
            spans.push(strip_span(text, r));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn strip_span(text: String, state: Option<bool>) -> Span<'static> {
    let color = if state == Some(true) {
        Color::Red
    } else {
        Color::DarkGray
    };
    Span::styled(text, Style::default().fg(color))
}

// ---- segments -----------------------------------------------------------------------

/// Consecutive points farther apart than this are not bridged: the trace breaks and the
/// blank stays, because a hole in the recording must look like a hole. Covers both the
/// 10s rollup spacing and the live cadence at its maximum idle-backoff stretch (10s).
const GAP_BRIDGE_S: f64 = 15.0;

/// Square-wave outline from sampled points: each value holds flat until the next sample,
/// then steps vertically — no diagonal interpolation smearing a 0→95 transition. Points
/// farther apart than [`GAP_BRIDGE_S`] start a new segment (rendered as separate
/// datasets), and each segment's last value is held for `trail_s`, the sample's real
/// width, so the newest bucket is drawn as wide as it actually is.
fn step_segments(pts: &[(f64, f64)], trail_s: f64) -> Vec<Vec<(f64, f64)>> {
    let mut segs: Vec<Vec<(f64, f64)>> = Vec::new();
    let mut cur: Vec<(f64, f64)> = Vec::new();
    for &(x, y) in pts {
        match cur.last().copied() {
            Some((px, py)) if x - px <= GAP_BRIDGE_S => {
                cur.push((x, py)); // hold the previous value to here…
                cur.push((x, y)); // …then step vertically
            }
            Some((px, py)) => {
                cur.push((px + trail_s, py));
                segs.push(std::mem::take(&mut cur));
                cur.push((x, y));
            }
            None => cur.push((x, y)),
        }
    }
    if let Some(&(px, py)) = cur.last() {
        cur.push((px + trail_s, py));
        segs.push(cur);
    }
    segs
}

/// Sub-point spacing when densifying a square wave for Bar paint, in x-units (seconds).
const SOLID_STEP_S: f64 = 2.0;

/// The square wave for `pts` in the active style. [`step_segments`] builds the
/// hold-then-step wave with its gap breaks for both styles; Solid additionally expands
/// each segment's horizontal holds into sub-points every [`SOLID_STEP_S`], because Bar
/// paints each point as an isolated column and without them the fill would show phantom
/// blank columns between samples that read as recording gaps. Sub-points never cross a
/// segment boundary, so real gaps stay exactly as blank as the outline draws them — the
/// two styles differ only in paint, never in values or gap semantics.
fn wave_segments(pts: &[(f64, f64)], trail_s: f64, style: ChartStyle) -> Vec<Vec<(f64, f64)>> {
    let segs = step_segments(pts, trail_s);
    match style {
        ChartStyle::Braille => segs,
        ChartStyle::Solid => segs
            .iter()
            .map(|seg| {
                let mut out: Vec<(f64, f64)> = Vec::with_capacity(seg.len() * 2);
                for pair in seg.windows(2) {
                    let ((x0, y0), (x1, _)) = (pair[0], pair[1]);
                    out.push((x0, y0));
                    // Fill the horizontal run; vertical steps (x1 == x0) add nothing.
                    let mut x = x0 + SOLID_STEP_S;
                    while x < x1 {
                        out.push((x, y0));
                        x += SOLID_STEP_S;
                    }
                }
                if let Some(&last) = seg.last() {
                    out.push(last);
                }
                out
            })
            .collect(),
    }
}

/// One dataset per gap-separated segment, painted per the chosen style: the braille step
/// outline, or commit 5352249's filled half-block columns.
fn style_datasets<'a>(
    segs: &'a [Vec<(f64, f64)>],
    style: ChartStyle,
    color: Color,
) -> Vec<Dataset<'a>> {
    let (marker, graph_type) = match style {
        ChartStyle::Braille => (symbols::Marker::Braille, GraphType::Line),
        ChartStyle::Solid => (symbols::Marker::HalfBlock, GraphType::Bar),
    };
    segs.iter()
        .map(|seg| {
            Dataset::default()
                .marker(marker)
                .graph_type(graph_type)
                .style(Style::default().fg(color))
                .data(seg)
        })
        .collect()
}

/// The 10s rollup covering `cursor_ms`, if recorded. Exact-bucket only: a cursor sitting
/// in a gap shows "—" on every gauge rather than a neighboring bucket's values.
fn bucket_at(samples: &[SampleRollup], cursor_ms: u64) -> Option<&SampleRollup> {
    let key = cursor_ms - cursor_ms % Tier::TenSec.width_ms();
    samples.iter().find(|r| r.bucket_ms == key)
}

/// Per-mode inputs to the shared VRAM chart: live and replay differ only in these.
struct VramChartCtx<'a> {
    headline: &'a str,
    x_bounds: [f64; 2],
    title_tag: &'a str,
    sample_w_s: f64,
    style: ChartStyle,
}

/// The mandatory duty-cycle qualifier for the util chart.
///
/// Every vendor's "utilization" here means *the fraction of time at least one kernel was
/// resident* — not how much of the GPU's capacity was used. A device sitting at "100%"
/// can be nowhere near compute- or bandwidth-bound. The number is honest; presenting it
/// bare as "util" is what misleads, so the qualifier renders with the chart rather than
/// living only in the README.
fn duty_cycle_caveat() -> Line<'static> {
    Line::styled(
        " duty-cycle: time ≥1 kernel resident, not saturation ",
        Style::default().fg(Color::DarkGray).italic(),
    )
}

/// The VRAM chart, shared by live (raw ring samples) and replay (bucket averages): only
/// the points and the per-mode context differ.
fn render_vram_chart(
    f: &mut Frame,
    area: Rect,
    info: &StaticInfo,
    pts: &[(f64, f64)],
    ctx: &VramChartCtx,
) {
    let total_gib = info.mem_total_bytes.map(|b| b as f64 / GIB).unwrap_or(0.0);
    let total_label = info
        .mem_total_bytes
        .map(fmt_bytes)
        .unwrap_or_else(|| "?".into());
    let segs = wave_segments(pts, ctx.sample_w_s, ctx.style);
    let ds = style_datasets(&segs, ctx.style, Color::Magenta);
    let y_max = if total_gib > 0.0 { total_gib } else { 1.0 };
    let y_max_label = format!("{y_max:.0}G");
    let mut block = Block::default().borders(Borders::ALL).title(format!(
        " vram {} / {total_label}{} ",
        ctx.headline, ctx.title_tag
    ));
    // The §5.4 mandatory honesty label, rendered exactly where the qualified number is:
    // on Apple the "total" is a unified-memory working-set budget, on WDDM the headline
    // util is a busiest-engine duty-cycle — without this line the chart would mislabel.
    if let Some(caveat) = &info.source_caveat {
        block = block.title_bottom(Line::styled(
            format!(" {caveat} "),
            Style::default().fg(Color::DarkGray).italic(),
        ));
    }
    let chart = Chart::new(ds)
        .block(block)
        .x_axis(Axis::default().bounds(ctx.x_bounds))
        .y_axis(
            Axis::default()
                .bounds([0.0, y_max])
                .labels(["0", y_max_label.as_str()]),
        );
    f.render_widget(chart, area);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    use gpuviewer_core::{DeviceId, DynamicSample, EngineUtil, StaticInfo, ThrottleReasons};
    use gpuviewer_history::{Recorder, SqliteStore};
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::Terminal;

    use super::*;
    use crate::app::{App, Mode, CHART_ZOOMS};
    use crate::collector::{test_collector, Shared};

    fn draw(app: &App, shared: &Arc<Mutex<Shared>>) -> String {
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        terminal.backend().to_string()
    }

    /// Push `n` 1s samples ending now into device 0's ring (`make(i, ts)`), the last one
    /// also becoming the latest tick.
    fn fill_ring(shared: &Arc<Mutex<Shared>>, n: u64, make: impl Fn(u64, u64) -> DynamicSample) {
        let now = gpuviewer_core::now_ms();
        let mut sh = shared.lock().unwrap();
        let id = sh.infos[0].id.clone();
        for i in 0..n {
            let s = make(i, now - (n - 1 - i) * 1000);
            sh.history.push_sample(&id, s.clone());
            sh.latest[0] = Some(s);
        }
    }

    fn util_sample(ts_ms: u64) -> DynamicSample {
        DynamicSample {
            ts_ms,
            util_pct: Some(50.0),
            mem_used_bytes: Some(1 << 30),
            ..Default::default()
        }
    }

    fn scratch_path() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "gpuviewer-charts-test-{}-{n}.db",
            std::process::id()
        ))
    }

    fn cleanup(path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        for ext in ["-wal", "-shm", ".lock"] {
            let mut p = path.as_os_str().to_os_string();
            p.push(ext);
            let _ = std::fs::remove_file(p);
        }
    }

    /// Record `frames` into a fresh store at `path` for `dev` and flush.
    fn seed(path: &PathBuf, dev: &DeviceId, frames: &[DynamicSample]) {
        let (store, _) = SqliteStore::open(path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(dev, "Seeded GPU", gpuviewer_core::Vendor::Unknown, None)
            .unwrap();
        for f in frames {
            rec.observe(dev, f, &[]);
        }
        rec.flush();
    }

    fn mock_info() -> StaticInfo {
        test_collector(None).shared.lock().unwrap().infos[0].clone()
    }

    /// Render one pane alone into a `w`×`h` buffer.
    fn render_one(pane: &Pane, ctx: &PanelCtx, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        terminal
            .draw(|f| render_pane(f, f.area(), pane, ctx, true))
            .unwrap();
        terminal.backend().to_string()
    }

    fn ctx_over<'a>(rows: &'a [Row], at: Option<&'a Row>, info: &'a StaticInfo) -> PanelCtx<'a> {
        PanelCtx {
            rows,
            at,
            info,
            tag: "",
            x: XAxis {
                bounds: [-300.0, 0.0],
                labels: &[],
                trail_s: LIVE_SAMPLE_W_S,
                style: ChartStyle::Braille,
            },
            hint: Line::from(""),
            live: true,
            util_engine: None,
            mem_headline: "—".into(),
        }
    }

    fn has_braille(screen: &str) -> bool {
        screen
            .chars()
            .any(|c| ('\u{2801}'..='\u{28FF}').contains(&c))
    }

    /// `v` walks the four chart sets in order and wraps, in live AND replay, and the
    /// active set is named in the chart title every time — never a guess.
    #[test]
    fn v_cycles_the_four_panel_sets_and_names_them() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        assert_eq!(
            app.chart_panel,
            ChartPanel::UtilVram,
            "util·vram is the default"
        );
        for expect in [
            "v:util·vram 1/4",
            "v:power·temp 2/4",
            "v:clocks·fan 3/4",
            "v:engines 4/4",
            "v:util·vram 1/4",
        ] {
            let screen = draw(&app, &shared);
            assert!(screen.contains(expect), "missing {expect:?}:\n{screen}");
            app.handle_key(KeyCode::Char('v'));
        }

        // Replay cycles the same sets over the rollups.
        let path = scratch_path();
        let dev = DeviceId("0000:0a:00.0".into());
        let base = 1_000_000_080_000;
        seed(&path, &dev, &[util_sample(base + 1_000)]);
        let infos = vec![StaticInfo {
            id: dev.clone(),
            ..mock_info()
        }];
        let collector = crate::collector::Collector::stationary(infos, Some(path.clone()));
        let shared = Arc::clone(&collector.shared);
        let store = SqliteStore::open_readonly(&path).unwrap();
        let mut app = App::viewer(collector, store, "x.gpvr".into());
        assert_eq!(app.mode, Mode::Replay);
        app.handle_key(KeyCode::Char('v'));
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("v:power·temp 2/4 · ±5m"),
            "replay names the set and its fixed window:\n{screen}"
        );
        drop(app);
        cleanup(&path);
    }

    /// `[` widens and `]` narrows the live window along 1m · 5m · 15m · 1h, clamping at
    /// both ends; the title always names the rung.
    #[test]
    fn zoom_steps_the_ladder_and_clamps_at_both_ends() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        assert!(draw(&app, &shared).contains("+/-:5m"), "5m is the default");
        for _ in 0..3 {
            app.handle_key(KeyCode::Char('+'));
        }
        assert_eq!(app.chart_zoom, 0, "'+' clamps at the narrowest rung");
        assert!(draw(&app, &shared).contains("+/-:1m"));
        for _ in 0..6 {
            app.handle_key(KeyCode::Char('-'));
        }
        assert_eq!(app.chart_zoom, CHART_ZOOMS.len() - 1, "'-' clamps at 1h");
        assert!(draw(&app, &shared).contains("+/-:1h"));
    }

    /// The RAM ring holds 1800 samples — 30 minutes at 1s. With no store to read the
    /// older part from, a 1h window must clamp to what the ring holds and SAY so, not
    /// draw a half-empty hour as if the first 30 minutes were a recording gap.
    #[test]
    fn wide_zoom_without_a_store_clamps_to_the_ring_and_says_so() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        fill_ring(&shared, 1800, |_, ts| util_sample(ts));

        app.handle_key(KeyCode::Char('-'));
        let screen = draw(&app, &shared);
        assert!(screen.contains("+/-:15m"));
        assert!(
            !screen.contains("ring holds"),
            "15m fits the ring:\n{screen}"
        );

        app.handle_key(KeyCode::Char('-'));
        assert!(app.live_backfill().is_none(), "no db path = no backfill");
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("+/-:1h (ring holds 30m)"),
            "an hour the ring cannot hold must be labeled:\n{screen}"
        );
        let sh = shared.lock().unwrap();
        let info = sh.infos[0].clone();
        let w = live_window(&app, &sh, &info, gpuviewer_core::now_ms() as f64);
        assert!(
            w.x_lo > -1810.0 && w.x_lo < -1790.0,
            "the axis clamps to the ring's reach, got {}",
            w.x_lo
        );
        drop(sh);

        // A ring that is NOT full has not evicted anything: its start is the session's
        // start, the rest of the hour is simply unrecorded — a hole, with no clamp and
        // no claim about what the ring "holds".
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        fill_ring(&shared, 120, |_, ts| util_sample(ts));
        app.handle_key(KeyCode::Char('-'));
        app.handle_key(KeyCode::Char('-'));
        let screen = draw(&app, &shared);
        assert!(!screen.contains("ring holds"), "{screen}");
        let sh = shared.lock().unwrap();
        let info = sh.infos[0].clone();
        let w = live_window(&app, &sh, &info, gpuviewer_core::now_ms() as f64);
        assert_eq!(w.x_lo, -3600.0);
    }

    /// With a store behind the session, the part of a 1h window older than the ring is
    /// read from the 10s rollups (read-only) — only buckets starting before the ring —
    /// and the title says where that part came from.
    #[test]
    fn wide_zoom_reads_the_older_part_from_the_rollups() {
        let path = scratch_path();
        let collector = test_collector(Some(path.clone()));
        let shared = Arc::clone(&collector.shared);
        let dev = shared.lock().unwrap().infos[0].id.clone();
        let now = gpuviewer_core::now_ms();
        // 15 minutes recorded 35–50 minutes ago (a frame every 5s), util 77.
        let frames: Vec<DynamicSample> = (0..180u64)
            .map(|i| DynamicSample {
                util_pct: Some(77.0),
                ..util_sample(now - 50 * 60_000 + i * 5_000)
            })
            .collect();
        seed(&path, &dev, &frames);
        let mut app = App::new(collector);
        fill_ring(&shared, 1800, |_, ts| util_sample(ts));

        app.handle_key(KeyCode::Char('-'));
        app.handle_key(KeyCode::Char('-'));
        assert!(
            app.live_backfill().is_some(),
            "the zoom key queries the rollups"
        );
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("before -30m: 10s rollups"),
            "the rollup-backed part must be named:\n{screen}"
        );
        assert!(!screen.contains("ring holds"), "{screen}");

        let sh = shared.lock().unwrap();
        let info = sh.infos[0].clone();
        let w = live_window(&app, &sh, &info, gpuviewer_core::now_ms() as f64);
        assert_eq!(w.x_lo, -3600.0, "the full hour is on the axis");
        let ring_start = w.rows.iter().find(|r| !r.rollup).unwrap().x;
        let rolled: Vec<&Row> = w.rows.iter().filter(|r| r.rollup).collect();
        assert!(!rolled.is_empty(), "older rollups must be in the window");
        assert!(
            rolled
                .iter()
                .all(|r| r.x < ring_start && r.util == Some(77.0)),
            "only buckets older than the ring's start"
        );
        drop(sh);
        drop(app);
        cleanup(&path);
    }

    /// A metric the device never reported is NOT drawn — no flat zero line — and the
    /// legend says "n/a on this device"; missing sensors are grouped, not repeated.
    #[test]
    fn all_none_series_is_not_drawn_and_the_legend_says_na() {
        let info = mock_info();
        let rows: Vec<Row> = (0..60)
            .map(|i| Row {
                x: -60.0 + i as f64,
                util: Some(40.0),
                temp: Some(65.0),
                ..Row::default()
            })
            .collect();
        let ctx = ctx_over(&rows, rows.last(), &info);

        let screen = render_one(&fan_pane(&ctx), &ctx, 70, 12);
        assert!(screen.contains("fan n/a on this device"), "{screen}");
        assert!(!has_braille(&screen), "nothing may be plotted:\n{screen}");

        let screen = render_one(&temp_pane(&ctx), &ctx, 120, 12);
        assert!(
            screen.contains("junction, mem n/a on this device"),
            "absent sensors grouped under one reason:\n{screen}"
        );
        assert!(screen.contains("■edge 65°C"), "{screen}");

        // Control: once the metric is reported, it is drawn.
        let rows: Vec<Row> = rows
            .into_iter()
            .map(|r| Row {
                fan: Some(30.0),
                ..r
            })
            .collect();
        let ctx = ctx_over(&rows, rows.last(), &info);
        let screen = render_one(&fan_pane(&ctx), &ctx, 70, 12);
        assert!(has_braille(&screen), "{screen}");
        assert!(screen.contains("■fan 30%"), "{screen}");

        // No rows at all is "no data", not a claim about the device — and no scale.
        let ctx = ctx_over(&[], None, &info);
        let pane = clock_pane(&PanelCtx {
            info: &StaticInfo {
                max_sm_clock_mhz: None,
                ..info.clone()
            },
            ..ctx_over(&[], None, &info)
        });
        assert!(pane.y_labels.is_empty(), "an empty chart invents no scale");
        let screen = render_one(&pane, &ctx, 90, 12);
        assert!(screen.contains("sm, mem no data"), "{screen}");
        assert!(!screen.contains("n/a on this device"), "{screen}");
    }

    #[test]
    fn availability_tells_device_gaps_from_tier_gaps() {
        let live = Row::default();
        let rolled = Row {
            rollup: true,
            ..Row::default()
        };
        let none = |_: &Row| false;
        assert_eq!(availability(&[], none, false), Avail::NoData);
        assert_eq!(
            availability(std::slice::from_ref(&live), none, false),
            Avail::NotOnDevice
        );
        assert_eq!(
            availability(std::slice::from_ref(&rolled), none, false),
            Avail::LiveOnly
        );
        assert_eq!(
            availability(std::slice::from_ref(&rolled), none, true),
            Avail::NotOnDevice,
            "a metric the rollups DO carry, absent from them, is the device's gap"
        );
        assert_eq!(
            availability(&[rolled, live], none, false),
            Avail::NotOnDevice,
            "a live row lacking it is evidence about the device"
        );
    }

    /// The per-engine chart draws one line per engine, caps the count, and names the
    /// rest as "+N more" rather than dropping them silently.
    #[test]
    fn engine_lines_are_capped_with_a_count_of_the_rest() {
        let info = mock_info();
        let engines: Vec<EngineUtil> = (0..8)
            .map(|i| EngineUtil {
                name: format!("e{i}"),
                pct: 10.0 * i as f32,
            })
            .collect();
        let s = DynamicSample {
            engines: Some(engines),
            ..util_sample(1_000)
        };
        let rows = vec![row_from_sample(&s, 2_000.0)];
        let ctx = ctx_over(&rows, rows.last(), &info);
        let pane = engine_pane(&ctx);
        assert_eq!(pane.series.len(), MAX_ENGINE_LINES);
        assert_eq!(pane.notes, vec!["+2 more".to_string()]);
        let screen = render_one(&pane, &ctx, 160, 10);
        assert!(screen.contains("■e5 50%"), "{screen}");
        assert!(screen.contains("+2 more"), "{screen}");
    }

    /// The strip marks only what was OBSERVED: throttling beats quiet within a column,
    /// and a span nobody could see stays blank — never painted as quiet.
    #[test]
    fn throttle_strip_marks_only_observed_spans() {
        assert_eq!(
            throttle_strip_cols(
                &[
                    (0.0, 10.0, Some(true)),
                    (10.0, 10.0, None),
                    (20.0, 10.0, Some(false)),
                ],
                [0.0, 30.0],
                3
            ),
            vec![Some(true), None, Some(false)]
        );
        assert_eq!(
            throttle_strip_cols(
                &[(0.0, 10.0, Some(false)), (10.0, 10.0, Some(true))],
                [0.0, 20.0],
                1
            ),
            vec![Some(true)],
            "one throttled reading in a column marks the column"
        );
        assert_eq!(
            throttle_strip_cols(&[(-50.0, 10.0, Some(true))], [0.0, 30.0], 3),
            vec![None, None, None],
            "out-of-window readings mark nothing"
        );

        // Rendered: a mixed window shows both marks with the blind third blank between
        // them; an all-blind window says so in words and paints neither.
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        fill_ring(&shared, 300, |i, ts| DynamicSample {
            throttle: match i / 100 {
                0 => Some(ThrottleReasons {
                    thermal: true,
                    ..Default::default()
                }),
                1 => None,
                _ => Some(ThrottleReasons::default()),
            },
            ..util_sample(ts)
        });
        let screen = draw(&app, &shared);
        let strip = screen.lines().find(|l| l.contains("thr ")).unwrap();
        let marks: String = strip
            .chars()
            .filter(|c| matches!(c, '█' | '·' | ' '))
            .collect();
        let marks = marks.trim();
        assert!(
            marks.starts_with('█') && marks.ends_with('·'),
            "throttled first, quiet last: {strip}"
        );
        assert!(
            marks.contains("█ ") && marks.contains(" ·"),
            "the unobserved third is blank between the marks: {strip}"
        );

        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        fill_ring(&shared, 60, |_, ts| util_sample(ts)); // throttle: None throughout
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("throttle unobserved in this window"),
            "{screen}"
        );
        let strip = screen.lines().find(|l| l.contains("thr ")).unwrap();
        assert!(!strip.contains('·') && !strip.contains('█'), "{strip}");
    }

    /// The strip sits under the plot column-for-column: its gutter equals the chart's
    /// own y-axis column, for both the live (no x labels) and replay (x labels) shapes.
    #[test]
    fn strip_gutter_matches_the_chart_axis_column() {
        let cases: [(Vec<String>, &[&str]); 3] = [
            (vec!["0".into(), "50".into(), "100".into()], &[]),
            (vec!["0".into(), "250W".into()], &REPLAY_X_LABELS),
            (vec!["0".into(), "9500".into()], &[]),
        ];
        for (y_labels, x_labels) in cases {
            let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
            terminal
                .draw(|f| {
                    let chart = Chart::new(Vec::new())
                        .x_axis(
                            Axis::default()
                                .bounds([0.0, 1.0])
                                .labels(x_labels.iter().copied()),
                        )
                        .y_axis(
                            Axis::default()
                                .bounds([0.0, 1.0])
                                .labels(y_labels.iter().map(String::as_str)),
                        );
                    f.render_widget(chart, f.area());
                })
                .unwrap();
            let buf = terminal.backend().buffer();
            let axis_col = (0..60u16).find(|&x| buf[(x, 0)].symbol() == "│").unwrap();
            assert_eq!(
                graph_left_offset(60, &y_labels, x_labels),
                axis_col + 1,
                "labels {y_labels:?} / {x_labels:?}"
            );
        }
    }

    /// Replay draws the same sets over the 10s rollups; a metric the rollups never
    /// record reads "live only" — even when the device reported it live — instead of a
    /// fake line or a false "n/a on this device".
    #[test]
    fn replay_labels_metrics_the_rollups_do_not_carry_as_live_only() {
        let path = scratch_path();
        let dev = DeviceId("0000:0b:00.0".into());
        let base = 1_000_000_080_000;
        let full = |ts: u64| DynamicSample {
            power_mw: Some(150_000),
            power_limit_mw: Some(250_000),
            temp_c: Some(65.0),
            temp_junction_c: Some(80.0),
            fan_pct: Some(45.0),
            sm_clock_mhz: Some(1600),
            mem_clock_mhz: Some(8000),
            encoder_pct: Some(12.0),
            mem_bw_util_pct: Some(30.0),
            throttle: Some(ThrottleReasons::default()),
            engines: Some(vec![EngineUtil {
                name: "render".into(),
                pct: 50.0,
            }]),
            ..util_sample(ts)
        };
        seed(&path, &dev, &[full(base + 1_000), full(base + 11_000)]);
        let infos = vec![StaticInfo {
            id: dev.clone(),
            temp_slowdown_c: Some(84.0),
            ..mock_info()
        }];
        let collector = crate::collector::Collector::stationary(infos, Some(path.clone()));
        let shared = Arc::clone(&collector.shared);
        let store = SqliteStore::open_readonly(&path).unwrap();
        let mut app = App::viewer(collector, store, "x.gpvr".into());

        app.handle_key(KeyCode::Char('v'));
        let screen = draw(&app, &shared);
        assert!(screen.contains("■draw 150W"), "{screen}");
        assert!(screen.contains("limit live only"), "{screen}");
        assert!(screen.contains("junction, mem live only"), "{screen}");
        assert!(
            screen.contains("━slowdown 84°C"),
            "a static threshold holds in replay:\n{screen}"
        );
        assert!(screen.contains("REPLAY"), "{screen}");
        assert!(
            screen.contains("thr "),
            "replay keeps the throttle strip:\n{screen}"
        );

        app.handle_key(KeyCode::Char('v'));
        let screen = draw(&app, &shared);
        assert!(screen.contains("■sm 1600MHz"), "{screen}");
        assert!(screen.contains("mem live only"), "{screen}");
        assert!(screen.contains("■fan 45%"), "{screen}");

        app.handle_key(KeyCode::Char('v'));
        let screen = draw(&app, &shared);
        assert!(screen.contains("enc, dec, mem-bw live only"), "{screen}");
        assert!(screen.contains("engine list live only"), "{screen}");
        assert!(
            !screen.contains("n/a on this device"),
            "a tier gap is not a device gap:\n{screen}"
        );
        drop(app);
        cleanup(&path);
    }

    /// The fan · clock gauge carries the P-state when the source reports one.
    #[test]
    fn gauge_row_shows_pstate_when_known() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        fill_ring(&shared, 5, |_, ts| DynamicSample {
            sm_clock_mhz: Some(1410),
            pstate: Some(2),
            ..util_sample(ts)
        });
        let screen = draw(&app, &shared);
        assert!(screen.contains("1410 MHz · P2"), "{screen}");
        shared.lock().unwrap().latest[0].as_mut().unwrap().pstate = None;
        let screen = draw(&app, &shared);
        assert!(!screen.contains(" · P"), "{screen}");
    }

    /// A sample carrying nearly every reading (the dev RTX 4090 Laptop's shape).
    fn rich_sample(ts: u64) -> DynamicSample {
        DynamicSample {
            power_mw: Some(30_000),
            power_limit_mw: Some(80_000),
            temp_c: Some(50.0),
            sm_clock_mhz: Some(1410),
            mem_clock_mhz: Some(8001),
            encoder_pct: Some(0.0),
            decoder_pct: Some(0.0),
            throttle: Some(ThrottleReasons::default()),
            pcie_gen: Some(4),
            pcie_width: Some(8),
            mem_bw_util_pct: Some(3.0),
            energy_mj: Some(1),
            pstate: Some(8),
            // What the dev board also reads since 0.3's vendor metrics (BAR1, the
            // graphics/video clocks); ECC, MIG, NVLink and fan stay absent there.
            bar1_used_bytes: Some(8 << 20),
            bar1_total_bytes: Some(16 << 30),
            graphics_clock_mhz: Some(1815),
            video_clock_mhz: Some(1785),
            ..util_sample(ts)
        }
    }

    /// The real Intel iGPU case: the live pane is mostly "—", and the TOP reason is
    /// printed inline on the dashboard — not only behind 'i'. A mostly-present source
    /// (NVIDIA) gets no banner for its few dashes.
    #[test]
    fn a_mostly_dashed_pane_says_why_inline() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        shared.lock().unwrap().infos[0].backend = "intel".into();
        fill_ring(&shared, 3, |_, ts| util_sample(ts));
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("· power, power limit, temp +4: no Intel hwmon"),
            "{screen}"
        );
        assert!(
            screen.contains("21/23 readings unavailable (i: every reason)"),
            "{screen}"
        );

        shared.lock().unwrap().infos[0].backend = "nvidia".into();
        fill_ring(&shared, 3, |_, ts| rich_sample(ts));
        let screen = draw(&app, &shared);
        assert!(!screen.contains("readings unavailable"), "{screen}");
    }

    #[test]
    fn absence_summary_threshold_and_top_reason() {
        let s = util_sample(0);
        let line = absence_summary("intel", &s).expect("21 of 23 absent");
        assert!(line.starts_with(" 21/23 readings unavailable"), "{line}");
        assert!(line.contains("hwmon"), "{line}");
        assert_eq!(absence_summary("nvidia", &rich_sample(0)), None);
        // Exactly half absent is "mostly": the banner shows.
        let half = DynamicSample {
            fan_pct: Some(10.0),
            ..rich_sample(0)
        };
        let absent = gpuviewer_core::absence::absent_with_reasons("nvidia", &half).len();
        assert_eq!(
            absence_summary("nvidia", &half).is_some(),
            absent * 2 >= gpuviewer_core::absence::applicable_count("nvidia")
        );
    }
}
