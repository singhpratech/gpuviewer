//! Live and replay charts: four chart sets cycled with `v` (util and VRAM, power vs
//! limit and temperatures, clocks and fan, media/memory and per-engine), the throttle
//! strip, and the step/wave segment builders that keep recording gaps visible as holes.
//!
//! Live reads the RAM ring — plus the 10s rollups where the zoomed window reaches past it
//! (`App::live_backfill`) — and replay reads the cached rollup window around the cursor.
//! One rule holds for every series in both: a metric the source never reported is NOT
//! drawn, and its legend says why: live, the cause the backend observed (the 'i' panel's,
//! in a few words — "GT asleep (RC6)", "needs root (fdinfo)", "n/a on this device" only
//! where the device has no such reading); "live only" where the rollups do not record
//! it; "not recorded" otherwise in replay. A flat line at zero would be a reading nobody
//! took.

use gpuviewer_core::{fmt_bytes, DynamicSample, StaticInfo};
use gpuviewer_history::{SampleRollup, Tier};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, Borders, Chart, Dataset, GraphType, Paragraph};
use ratatui::Frame;

use super::gauges::{bucket_throttling, render_gauges, GaugeThrottle, GaugeValues};
use super::{fmt_span, GIB};
use crate::app::{App, ChartPanel, ChartStyle, ReplayWindow, CHART_ZOOMS};
use crate::collector::Shared;

mod fit;
mod panes;
use fit::*;
use panes::*;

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
    if let Some(why) = why {
        // Fitted to the row: a hard clip once read "… (its te" at 220 columns.
        f.render_widget(
            Line::styled(
                why.fit(why_a.width as usize),
                Style::default().fg(Color::Yellow),
            ),
            why_a,
        );
    }

    let now_ms = app.now() as f64;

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
        hint: PanelHint {
            note: window.note.clone(),
            note_short: window.note_short.clone(),
            ..panel_hint(app, &format!("+/-:{zoom}"))
        },
        live: true,
        latest,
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
            throttle: latest
                .and_then(|s| s.throttle)
                .map(GaugeThrottle::from_reasons),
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
    now: Option<&DynamicSample>,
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
        latest: now,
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
            throttle: at_rollup.and_then(|r| {
                GaugeThrottle::from_bucket(
                    r.throttle_n,
                    r.throttle_observed_n,
                    r.throttle_thermal_n,
                    r.throttle_power_n,
                    r.throttle_hw_n,
                )
            }),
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

/// "22/24 readings unavailable (i: every reason) · power, power limit, temp +6:
/// integrated GPU: no hwmon of its own…" — when at least half of this tick's readings
/// are absent, the reason shared by the MOST of them (first-listed on a tie), from the
/// same table `doctor` and the 'i' panel use. `None` when most readings are present: a
/// couple of dashes need no banner. Fitted to its row by [`AbsenceSummary::fit`].
pub(super) fn absence_summary(backend: &str, s: &DynamicSample) -> Option<AbsenceSummary> {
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
    Some(AbsenceSummary {
        counts: format!("{absent}/{total}"),
        list: format!("{shown}{more}"),
        n: metrics.len(),
        why: (*why).to_string(),
    })
}

/// The absence banner's parts, so it can be worded for the row it gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AbsenceSummary {
    /// "22/24".
    counts: String,
    /// The top group's first metrics, "+N" for the rest: "power, power limit, temp +6".
    list: String,
    /// How many metrics share the top reason.
    n: usize,
    /// The reason they share.
    why: String,
}

/// The fewest columns of the shared reason worth showing cut ("integrated GPU: no…");
/// with less room the banner drops the reason and points at 'i' for it.
const MIN_WHY_COLS: usize = 16;

impl AbsenceSummary {
    /// The whole banner, unfitted.
    pub(super) fn full(&self) -> String {
        format!(
            " {} readings unavailable (i: every reason) · {}: {}",
            self.counts, self.list, self.why
        )
    }

    /// The banner within `cols` columns, most complete form first: the whole line; the
    /// shared reason cut at a word ("…"); the metric list folded to a count; then the
    /// count line alone, shorter each step. Never a mid-word cut, never a silent one.
    pub(super) fn fit(&self, cols: usize) -> String {
        use super::clip::{fit_str, pick, width};
        let full = self.full();
        if width(&full) <= cols {
            return full;
        }
        let head = format!(" {} readings unavailable (i: every reason)", self.counts);
        let list_n = if self.n == 1 {
            "1 of them".to_string()
        } else {
            format!("{} of them", self.n)
        };
        // The reason's first clause — before a parenthesis or a dash — reads as a
        // sentence of its own ("integrated GPU: no hwmon of its own…"); a word cut
        // inside the parenthesis ("… of its own (its…") does not.
        let clause = self
            .why
            .find(" (")
            .into_iter()
            .chain(self.why.find(" — "))
            .min()
            .map(|i| format!("{}{}", &self.why[..i], super::clip::ELLIPSIS));
        for list in [self.list.as_str(), list_n.as_str()] {
            let prefix = format!("{head} · {list}: ");
            let whole = format!("{prefix}{}", self.why);
            if width(&whole) <= cols {
                return whole;
            }
            if let Some(clause) = &clause {
                let short = format!("{prefix}{clause}");
                if width(&short) <= cols {
                    return short;
                }
            }
            if width(&prefix) + MIN_WHY_COLS <= cols {
                let cut = fit_str(&whole, cols);
                // Only when the cut still says some of the reason.
                if cut.starts_with(prefix.trim_end()) && width(&cut) > width(&prefix) + 3 {
                    return cut;
                }
            }
        }
        pick(
            &[
                head,
                format!(" {} readings unavailable (i: why)", self.counts),
                format!(" {} unavailable (i: why)", self.counts),
            ],
            cols,
        )
    }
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
/// and the window (live: the `+`/`-` zoom rung; the caller adds any ring/rollup note).
fn panel_hint(app: &App, window: &str) -> PanelHint {
    // The place in the cycle `v` actually walks — the panels the setup screen left on.
    let (i, n) = app.layout.panel_ordinal(app.chart_panel);
    PanelHint {
        set: app.chart_panel.label().to_string(),
        ord: format!("{i}/{n}"),
        window: window.to_string(),
        ..PanelHint::default()
    }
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

    /// The `gpuviewer_core::absence::METRICS` name — the key of the absence reason.
    fn absence_name(self) -> &'static str {
        match self {
            Metric::Util => "util",
            Metric::Power => "power",
            Metric::Limit => "power limit",
            Metric::Temp => "temp",
            Metric::TempJunction => "junction temp",
            Metric::TempMem => "mem temp",
            Metric::SmClock => "sm clock",
            Metric::MemClock => "mem clock",
            Metric::Fan => "fan",
            Metric::Enc => "encoder",
            Metric::Dec => "decoder",
            Metric::MemBw => "mem busy",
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
    /// Rows exist and none carries this metric: the source did not report it. Turned
    /// into [`Avail::Absent`] with the reason by [`explain`] before it is drawn.
    Unreported,
    /// [`Avail::Unreported`], with the reason the legend shows.
    Absent(&'static str),
    /// Replay: rows exist, none carries it, and the device lacks it NOW too — "not
    /// recorded · now <today's cause>" (see `ui::recorded`).
    NotRecordedNow(&'static str),
    /// Only rollup rows exist and the rollups never record this metric.
    LiveOnly,
}

/// The legend's word for a live absence that no short form can name honestly — the
/// structural reason lists several causes; the 'i' panel shows them all.
const UNAVAILABLE_SEE_INFO: &str = "unavailable (i: why)";
/// Replay: the recording holds no value, and why (then) is not known now.
const NOT_RECORDED: &str = "not recorded";

impl Avail {
    fn why(self) -> std::borrow::Cow<'static, str> {
        match self {
            Avail::Data => "".into(),
            Avail::NoData => "no data".into(),
            Avail::Unreported => UNAVAILABLE_SEE_INFO.into(),
            Avail::Absent(why) => why.into(),
            Avail::NotRecordedNow(now) => format!("{NOT_RECORDED} · now {now}").into(),
            Avail::LiveOnly => "live only".into(),
        }
    }

    /// Drawn nothing because the source did not report it (any reason).
    fn is_absent(self) -> bool {
        matches!(
            self,
            Avail::Unreported | Avail::Absent(_) | Avail::NotRecordedNow(_)
        )
    }
}

/// Give an [`Avail::Unreported`] series its reason: live, the cause the backend
/// observed on the latest sample (the same one the 'i' panel and `doctor` name — a
/// sleeping GT or a privilege wall is not "n/a on this device"), else the structural
/// one where it names a single cause, else a neutral pointer at the 'i' panel. Replay
/// says "not recorded" — the cause observed now need not have held then — plus, where
/// the device is collected now and still lacks it, today's cause labeled "now", or the
/// device fact itself for an integrated GPU (`ui::recorded`). `latest` is the device's
/// live sample in both modes. `metric` is the `absence::METRICS` name.
fn explain(
    avail: Avail,
    metric: &str,
    backend: &str,
    latest: Option<&DynamicSample>,
    live: bool,
) -> Avail {
    match avail {
        Avail::Unreported if live => Avail::Absent(
            gpuviewer_core::absence::short_why_absent(backend, metric, latest)
                .unwrap_or(UNAVAILABLE_SEE_INFO),
        ),
        Avail::Unreported => {
            use super::recorded::{recorded_why, RecordedWhy};
            match recorded_why(backend, metric, latest) {
                RecordedWhy::Device(short, _) => Avail::Absent(short),
                RecordedWhy::Now(Some(now), _) => Avail::NotRecordedNow(now),
                _ => Avail::Absent(NOT_RECORDED),
            }
        }
        other => other,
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
        Avail::Unreported
    }
}

// ---- the live window ----------------------------------------------------------------

/// The live chart window: rows (rollup backfill first, then the ring), the left x bound
/// (`-window`, or the ring's reach when clamped), and the title note explaining either
/// (in full, and in a few words for a narrow chart — see [`PanelHint`]).
struct LiveWindow {
    rows: Vec<Row>,
    x_lo: f64,
    note: String,
    note_short: String,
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
    let reach = reach_ms.map(fmt_reach).unwrap_or_default();
    let (note, note_short) = match (backfill.is_some(), backfilled) {
        // No store behind the window: clamp to what the ring holds, and say so — the
        // missing part was never held, so it must not render as a recording gap.
        (false, _) if window_exceeds_ring => {
            x_lo = -(reach_ms.unwrap_or(0) as f64 / 1000.0);
            (format!(" (ring holds {reach})"), format!("ring {reach}"))
        }
        (true, true) if reach.is_empty() => (" · 10s rollups".into(), "+10s rollups".into()),
        (true, true) => (
            format!(" · before -{reach}: 10s rollups"),
            "+10s rollups".into(),
        ),
        (true, false) if window_exceeds_ring => (
            format!(" (ring holds {reach}; nothing older recorded)"),
            format!("ring {reach} only"),
        ),
        _ => (String::new(), String::new()),
    };
    LiveWindow {
        rows,
        x_lo,
        note,
        note_short,
    }
}

// ---- panels -------------------------------------------------------------------------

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
    /// Why no VRAM line is drawn: the window holds no rows ("no data"), or its rows carry
    /// no VRAM (an iGPU has none; the same reason wording as every other legend). Empty
    /// when there is a line.
    absent: String,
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
/// Longest first; a narrow chart keeps the short form rather than a cut "not sat".
fn duty_cycle_caveat() -> Vec<Line<'static>> {
    [
        " duty-cycle: time ≥1 kernel resident, not saturation ",
        " duty-cycle, not saturation ",
    ]
    .map(|t| Line::styled(t, Style::default().fg(Color::DarkGray).italic()))
    .to_vec()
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
    let body = if ctx.absent.is_empty() {
        vec![Span::raw(format!(
            " vram {} / {total_label} ",
            ctx.headline
        ))]
    } else {
        // Rows, but no VRAM reading in them: say why, rather than an empty chart under
        // "— / ?" that reads like a recording gap.
        vec![
            Span::raw(" vram — "),
            Span::styled(
                format!("{} ", ctx.absent),
                Style::default().fg(Color::DarkGray),
            ),
        ]
    };
    let mut block = Block::default().borders(Borders::ALL).title(fit_title(
        body,
        ctx.title_tag,
        usize::from(area.width.saturating_sub(2)),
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
mod tests;
