//! The chart panel set: one pane per metric (util, power, temp, clock, fan, media,
//! engines), their scales and titles, and drawing a pane into its area.

use super::*;

/// The x axis every chart in one frame shares.
pub(super) struct XAxis<'a> {
    pub(super) bounds: [f64; 2],
    pub(super) labels: &'a [&'a str],
    /// How long the newest point of a segment is held (its real width).
    pub(super) trail_s: f64,
    pub(super) style: ChartStyle,
}

/// Everything a chart set needs, identical in shape for live and replay.
pub(super) struct PanelCtx<'a> {
    pub(super) rows: &'a [Row],
    /// The headline row: the latest tick live, the cursor's bucket in replay.
    pub(super) at: Option<&'a Row>,
    pub(super) info: &'a StaticInfo,
    /// " STALE" / " REPLAY" / "".
    pub(super) tag: &'a str,
    pub(super) x: XAxis<'a>,
    pub(super) hint: PanelHint,
    pub(super) live: bool,
    /// The device's latest live sample (its observed absence causes). Live: the reason
    /// legends give. Replay: only today's cause, labeled "now" (`None` when the device is
    /// not being collected).
    pub(super) latest: Option<&'a DynamicSample>,
    pub(super) util_engine: Option<&'a str>,
    pub(super) mem_headline: String,
}

/// One drawable (or explained-away) line.
pub(super) struct Series {
    pub(super) name: String,
    pub(super) color: Color,
    pub(super) pts: Vec<(f64, f64)>,
    pub(super) avail: Avail,
    /// The headline reading, formatted; `None` renders "—".
    pub(super) value: Option<String>,
}

/// A horizontal reference line (slowdown threshold, a static limit) — drawn as a thin
/// braille rule beneath the data, named in the legend with a "━".
pub(super) struct HLine {
    pub(super) y: f64,
    pub(super) color: Color,
    pub(super) label: String,
}

/// One chart in a set.
pub(super) struct Pane {
    pub(super) name: &'static str,
    pub(super) series: Vec<Series>,
    pub(super) hlines: Vec<HLine>,
    /// Legend notes that are not series (e.g. "slowdown n/a").
    pub(super) notes: Vec<String>,
    pub(super) y_bounds: [f64; 2],
    pub(super) y_labels: Vec<String>,
    /// The bottom-border caveat, longest first: the longest that fits is drawn.
    pub(super) bottom: Vec<Line<'static>>,
    /// The throttle strip under the plot (util and power panes).
    pub(super) strip: bool,
    /// The full title (without the tag), overriding the generated "name + legend" one.
    pub(super) title_override: Option<String>,
}

pub(super) fn metric_series(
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
        avail: ctx.explain(
            availability(ctx.rows, |r| m.get(r).is_some(), m.in_rollups()),
            m.absence_name(),
        ),
        value: ctx.at.and_then(|r| m.get(r)).map(fmt),
    }
}

impl PanelCtx<'_> {
    /// [`explain`] with this frame's backend, latest sample and mode.
    pub(super) fn explain(&self, avail: Avail, metric: &str) -> Avail {
        explain(avail, metric, &self.info.backend, self.latest, self.live)
    }
}

pub(super) fn fmt_pct(v: f64) -> String {
    format!("{v:.0}%")
}
pub(super) fn fmt_w(v: f64) -> String {
    format!("{v:.0}W")
}
pub(super) fn fmt_c(v: f64) -> String {
    format!("{v:.0}°C")
}
pub(super) fn fmt_mhz(v: f64) -> String {
    format!("{v:.0}MHz")
}

/// A 0..top axis over everything drawn, rounded up to `step`; `None` when nothing is
/// drawn — an empty chart gets no scale rather than an invented one.
pub(super) fn y_scale(series: &[Series], hlines: &[HLine], step: f64) -> Option<f64> {
    let max = series
        .iter()
        .filter(|s| s.avail == Avail::Data)
        .flat_map(|s| s.pts.iter().map(|p| p.1))
        .chain(hlines.iter().map(|h| h.y))
        .reduce(f64::max)?;
    Some(((max / step).ceil() * step).max(step))
}

pub(super) fn pct_axis() -> ([f64; 2], Vec<String>) {
    ([0.0, 100.0], vec!["0".into(), "50".into(), "100".into()])
}

pub(super) fn scaled_axis(top: Option<f64>, unit: &str) -> ([f64; 2], Vec<String>) {
    match top {
        Some(t) => ([0.0, t], vec!["0".into(), format!("{t:.0}{unit}")]),
        None => ([0.0, 1.0], Vec::new()),
    }
}

pub(super) fn render_panel(
    f: &mut Frame,
    top: Rect,
    bottom: Rect,
    panel: ChartPanel,
    ctx: &PanelCtx,
) {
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
                    absent: {
                        let avail = ctx.explain(
                            availability(ctx.rows, |r| r.mem_gib.is_some(), true),
                            "vram used",
                        );
                        if avail.is_absent() || avail == Avail::NoData {
                            avail.why().into_owned()
                        } else {
                            String::new()
                        }
                    },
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

pub(super) fn util_pane(ctx: &PanelCtx) -> Pane {
    let s = metric_series(ctx, Metric::Util, "util", Color::Cyan, fmt_pct);
    let engine = ctx
        .util_engine
        .map(|e| format!(" ({e})"))
        .unwrap_or_default();
    let headline = s.value.clone().unwrap_or_else(|| "—".into());
    let why = match s.avail {
        // No rows at all says so too ("no data"): a replay cursor in a recording gap
        // once read a bare "util — REPLAY", the same as a reading nobody explained.
        Avail::Unreported
        | Avail::Absent(_)
        | Avail::NotRecordedNow(_)
        | Avail::LiveOnly
        | Avail::NoData => format!(" {}", s.avail.why()),
        Avail::Data => String::new(),
    };
    let (y_bounds, y_labels) = pct_axis();
    Pane {
        name: "util",
        title_override: Some(format!(" util {headline}{engine}{why} ")),
        series: vec![s],
        hlines: Vec::new(),
        notes: Vec::new(),
        y_bounds,
        y_labels,
        bottom: duty_cycle_caveat(),
        strip: true,
    }
}

pub(super) fn power_pane(ctx: &PanelCtx) -> Pane {
    let draw = metric_series(ctx, Metric::Power, "draw", Color::Yellow, fmt_w);
    let limit = metric_series(ctx, Metric::Limit, "limit", Color::LightRed, fmt_w);
    let mut hlines = Vec::new();
    let mut series = vec![draw];
    // Live, per-tick limit unreadable but known from startup: draw that as a rule, named
    // as the startup value it is. Replay never borrows today's limit for the past — the
    // rollups do not record it, so it reads "live only".
    match (ctx.live, limit.avail, ctx.info.power_limit_mw) {
        (true, a, Some(mw)) if a.is_absent() || a == Avail::NoData => {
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
        bottom: Vec::new(),
        strip: true,
        title_override: None,
    }
}

pub(super) fn temp_pane(ctx: &PanelCtx) -> Pane {
    let series = vec![
        metric_series(
            ctx,
            Metric::Temp,
            gpuviewer_core::readings::temp_label(&ctx.info.backend, ctx.info.vendor),
            Color::Green,
            fmt_c,
        ),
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
        bottom: Vec::new(),
        strip: false,
        title_override: None,
    }
}

pub(super) fn clock_pane(ctx: &PanelCtx) -> Pane {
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
        bottom: Vec::new(),
        strip: false,
        title_override: None,
    }
}

pub(super) fn fan_pane(ctx: &PanelCtx) -> Pane {
    let series = vec![metric_series(ctx, Metric::Fan, "fan", Color::Blue, fmt_pct)];
    let (y_bounds, y_labels) = pct_axis();
    Pane {
        name: "fan",
        series,
        hlines: Vec::new(),
        notes: Vec::new(),
        y_bounds,
        y_labels,
        bottom: Vec::new(),
        strip: false,
        title_override: None,
    }
}

pub(super) fn media_pane(ctx: &PanelCtx) -> Pane {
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
        bottom: [
            " busy % = time with work, not saturation ",
            " busy %, not saturation ",
        ]
        .map(|t| Line::styled(t, Style::default().fg(Color::DarkGray).italic()))
        .to_vec(),
        strip: false,
        title_override: None,
    }
}

/// Per-engine lines, in order of first appearance across the window, at most
/// [`MAX_ENGINE_LINES`] — the rest are counted, never silently dropped.
pub(super) fn engine_pane(ctx: &PanelCtx) -> Pane {
    let mut names: Vec<&str> = Vec::new();
    for r in ctx.rows {
        for (n, _) in r.engines.iter().flatten() {
            if !names.contains(&n.as_str()) {
                names.push(n);
            }
        }
    }
    let avail = ctx.explain(
        availability(ctx.rows, |r| r.engines.is_some(), false),
        "engines",
    );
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
    // to draw, and an absence reason would be wrong, so it says "none reported".)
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
        bottom: Vec::new(),
        strip: false,
        title_override: None,
    }
}

/// " name ■a 1W ■b 2W ━rule x  c, d no fan  e live only TAG " — drawn series
/// first with their headline reading, then rules, then the explained-away series grouped
/// by reason so "n/a" never repeats across a row of missing sensors. Fitted to `width`
/// columns by [`fit_title`]: the tag stays whole, the reasons give way first.
pub(super) fn pane_title(pane: &Pane, tag: &str, width: usize) -> Line<'static> {
    if let Some(t) = &pane.title_override {
        return fit_title(vec![Span::raw(t.clone())], tag, width);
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
    // Absent series grouped by their reason (first-appearance order), then the tier
    // and window gaps.
    let mut whys: Vec<Avail> = Vec::new();
    for s in &pane.series {
        if s.avail.is_absent() && !whys.contains(&s.avail) {
            whys.push(s.avail);
        }
    }
    whys.extend([Avail::LiveOnly, Avail::NoData]);
    for why in whys {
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
    fit_title(spans, tag, width)
}

/// Draw one chart of a set. The `top` chart carries the set's hint (name, `v` position,
/// window) and, in replay, the x-axis labels — the lower chart shares its axis.
///
/// The title has priority on the top border: the hint gets only the columns it leaves
/// (one border cell between them) and degrades to fit — see [`PanelHint::fit`]; a window
/// note it cannot keep moves to the bottom border beside the caveat.
pub(super) fn render_pane(f: &mut Frame, area: Rect, pane: &Pane, ctx: &PanelCtx, top: bool) {
    let x_labels: &[&str] = if top { ctx.x.labels } else { &[] };
    let inner_w = usize::from(area.width.saturating_sub(2));
    let title = pane_title(pane, ctx.tag, inner_w);
    let title_w = title.width();
    let mut block = Block::default().borders(Borders::ALL).title(title);
    let mut moved_note = None;
    if top {
        let (hint, moved) = ctx.hint.fit(inner_w.saturating_sub(title_w + 1));
        if let Some(h) = hint {
            block =
                block.title(Line::styled(h, Style::default().fg(Color::DarkGray)).right_aligned());
        }
        moved_note = moved;
    }
    let (caveat, note) = fit_bottom(&pane.bottom, moved_note.as_deref(), inner_w);
    if let Some(b) = caveat {
        block = block.title_bottom(b);
    }
    if let Some(n) = note {
        block = block.title_bottom(n);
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
