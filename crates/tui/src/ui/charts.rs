//! Live and replay charts: utilization, the shared VRAM chart, and the step/wave segment
//! builders that keep recording gaps visible as holes.

use gpuviewer_core::{fmt_bytes, StaticInfo};
use gpuviewer_history::{SampleRollup, Tier};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols;
use ratatui::text::Line;
use ratatui::widgets::{Axis, Block, Borders, Chart, Dataset, GraphType};
use ratatui::Frame;

use super::gauges::{bucket_throttling, render_gauges, GaugeValues};
use super::GIB;
use crate::app::{App, ChartStyle, ReplayWindow};
use crate::collector::Shared;

/// Seconds of history shown in live charts.
const CHART_WINDOW_S: f64 = 300.0;
/// Seconds either side of the cursor shown in replay charts (matches the queried window).
const REPLAY_WINDOW_S: f64 = 300.0;

pub(super) fn render_charts(
    f: &mut Frame,
    area: Rect,
    app: &App,
    shared: &Shared,
    info: &StaticInfo,
) {
    let [util_a, vram_a, gauges_a] = Layout::vertical([
        Constraint::Percentage(45),
        Constraint::Percentage(40),
        Constraint::Length(3),
    ])
    .areas(area);

    let now_ms = gpuviewer_core::now_ms() as f64;
    let hist = shared.history.device(&info.id);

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

    // Utilization chart.
    let util_pts: Vec<(f64, f64)> = hist
        .map(|h| {
            h.iter()
                .filter_map(|s| {
                    s.util_pct
                        .map(|u| ((s.ts_ms as f64 - now_ms) / 1000.0, u as f64))
                })
                .filter(|(x, _)| *x >= -CHART_WINDOW_S)
                .collect()
        })
        .unwrap_or_default();
    let latest_util = shared.latest[app.selected]
        .as_ref()
        .and_then(|s| s.util_pct)
        .map(|u| format!("{u:.0}%"))
        .unwrap_or_else(|| "—".into());
    // When the source's utilization is an engine headline (WDDM busiest engine), the
    // engine's name rides with the number — "Copy 97%" reads differently from "3D 97%".
    let engine_tag = shared.latest[app.selected]
        .as_ref()
        .and_then(|s| s.util_engine.as_deref())
        .map(|e| format!(" ({e})"))
        .unwrap_or_default();
    let util_segs = wave_segments(&util_pts, 1.0, app.chart_style);
    let ds = style_datasets(&util_segs, app.chart_style, Color::Cyan);
    let chart = Chart::new(ds)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" util {latest_util}{engine_tag}{stale_tag} "))
                .title_bottom(duty_cycle_caveat()),
        )
        .x_axis(Axis::default().bounds([-CHART_WINDOW_S, 0.0]))
        .y_axis(
            Axis::default()
                .bounds([0.0, 100.0])
                .labels(["0", "50", "100"]),
        );
    f.render_widget(chart, util_a);

    // VRAM chart.
    let vram_pts: Vec<(f64, f64)> = hist
        .map(|h| {
            h.iter()
                .filter_map(|s| {
                    s.mem_used_bytes
                        .map(|m| ((s.ts_ms as f64 - now_ms) / 1000.0, m as f64 / GIB))
                })
                .filter(|(x, _)| *x >= -CHART_WINDOW_S)
                .collect()
        })
        .unwrap_or_default();
    let latest_mem = shared.latest[app.selected]
        .as_ref()
        .and_then(|s| s.mem_used_bytes)
        .map(fmt_bytes)
        .unwrap_or_else(|| "—".into());
    render_vram_chart(
        f,
        vram_a,
        info,
        &vram_pts,
        &VramChartCtx {
            headline: &latest_mem,
            x_bounds: [-CHART_WINDOW_S, 0.0],
            title_tag: stale_tag,
            sample_w_s: 1.0,
            style: app.chart_style,
        },
    );

    // Gauge row reads the latest tick's sample.
    let latest = shared.latest[app.selected].as_ref();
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
        },
    );
}

/// Replay charts: the 10s rollup window, x-axis in seconds relative to the cursor. The
/// chart titles carry the cursor bucket's value plus " REPLAY" so recorded data is never
/// mistaken for live.
pub(super) fn render_charts_replay(
    f: &mut Frame,
    area: Rect,
    app: &App,
    w: &ReplayWindow,
    info: &StaticInfo,
) {
    let [util_a, vram_a, gauges_a] = Layout::vertical([
        Constraint::Percentage(45),
        Constraint::Percentage(40),
        Constraint::Length(3),
    ])
    .areas(area);

    let cursor = app.cursor_ms as f64;
    let samples: &[SampleRollup] = w
        .samples
        .get(app.selected)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let at = bucket_at(samples, app.cursor_ms);

    // Utilization (bucket averages) across the window.
    let util_pts: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|r| {
            r.util_avg
                .map(|u| ((r.bucket_ms as f64 - cursor) / 1000.0, u as f64))
        })
        .collect();
    let cursor_util = at
        .and_then(|r| r.util_avg)
        .map(|u| format!("{u:.0}%"))
        .unwrap_or_else(|| "—".into());
    let bucket_w_s = Tier::TenSec.width_ms() as f64 / 1000.0;
    let util_segs = wave_segments(&util_pts, bucket_w_s, app.chart_style);
    let ds = style_datasets(&util_segs, app.chart_style, Color::Cyan);
    let chart = Chart::new(ds)
        .block(
            Block::default()
                .borders(Borders::ALL)
                .title(format!(" util {cursor_util} REPLAY "))
                .title_bottom(duty_cycle_caveat()),
        )
        .x_axis(
            Axis::default()
                .bounds([-REPLAY_WINDOW_S, REPLAY_WINDOW_S])
                .labels(["-5m", "cursor", "+5m"]),
        )
        .y_axis(
            Axis::default()
                .bounds([0.0, 100.0])
                .labels(["0", "50", "100"]),
        );
    f.render_widget(chart, util_a);

    // VRAM (bucket averages).
    let vram_pts: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|r| {
            r.mem_avg
                .map(|m| ((r.bucket_ms as f64 - cursor) / 1000.0, m as f64 / GIB))
        })
        .collect();
    let cursor_mem = at
        .and_then(|r| r.mem_avg)
        .map(fmt_bytes)
        .unwrap_or_else(|| "—".into());
    render_vram_chart(
        f,
        vram_a,
        info,
        &vram_pts,
        &VramChartCtx {
            headline: &cursor_mem,
            x_bounds: [-REPLAY_WINDOW_S, REPLAY_WINDOW_S],
            title_tag: " REPLAY",
            sample_w_s: bucket_w_s,
            style: app.chart_style,
        },
    );

    // Gauge row reads the bucket at the cursor. Three states, not two: `throttle_n > 0`
    // is an observed throttle (fact); zero WITH observations is an observed all-clear;
    // zero with NO observations is a blind spot, and must render "n/a" exactly as live
    // does — flagging on `throttle_n > 0` alone reported every unobservable source as
    // quiet, which is the one thing replay must never do.
    render_gauges(
        f,
        gauges_a,
        &GaugeValues {
            power_mw: at.and_then(|r| r.power_avg_mw),
            power_limit_mw: info.power_limit_mw,
            temp_c: at.and_then(|r| r.temp_max_c),
            temp_slowdown_c: info.temp_slowdown_c,
            throttling: at.and_then(|r| bucket_throttling(r.throttle_n, r.throttle_observed_n)),
            fan_pct: at.and_then(|r| r.fan_max_pct),
            sm_clock_mhz: at.and_then(|r| r.sm_clock_avg),
            // Not in the rollups: a link width is a state, not a quantity to average.
            pcie: None,
        },
    );
}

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

/// The VRAM chart, shared by live (raw ring samples) and replay (bucket averages): only
/// the points and the per-mode context differ.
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
