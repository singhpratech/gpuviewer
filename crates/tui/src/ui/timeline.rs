//! The timeline overview: hour-scale strips, the event lane, and the cursor readout.

use gpuviewer_core::{fmt_bytes, Confidence, Event, Severity};
use gpuviewer_history::SampleRollup;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Axis, Block, Borders, Chart, Dataset, GraphType};
use ratatui::Frame;

use super::footer::render_footer;
use super::story::event_line;
use super::tabs::render_tabs;
use super::{fmt_clock, fmt_span, severity_marker, severity_rank, GIB};
use crate::app::{App, TimelineWindow};
use crate::collector::Shared;

/// Columns the timeline strips span at `frame_width`: the frame minus the strips' side
/// borders. The event loop calls this too (see `App::timeline_cols`), so a cursor step is
/// exactly one rendered column.
pub(crate) fn timeline_strip_cols(frame_width: u16) -> usize {
    frame_width.saturating_sub(2).max(1) as usize
}

/// Fold tier buckets into per-column peaks for the timeline strips. Column `c` owns the
/// time range `[from + c·span/n, from + (c+1)·span/n)`; every bucket overlapping that
/// range contributes, and the column takes the MAX — forensics wants the peaks, a mean
/// would iron out the very spikes worth scrolling back for. `None` means the column's
/// whole range holds nothing recorded — rendered blank, because unrecorded time must look
/// like a hole, never like zero (a bucket whose metric is absent also paints nothing:
/// "unavailable" is not zero either).
///
/// Mapping buckets→columns by range overlap (not nearest-column rounding) is what kills
/// the quantization trap: with N buckets across M columns, a naive x-mapping leaves
/// periodic one-column blanks indistinguishable from real recording gaps.
pub(crate) fn timeline_columns(
    samples: &[SampleRollup],
    from_ms: u64,
    to_ms: u64,
    bucket_w_ms: u64,
    ncols: usize,
    metric: impl Fn(&SampleRollup) -> Option<f64>,
) -> Vec<Option<f64>> {
    let mut cols: Vec<Option<f64>> = vec![None; ncols];
    let span = to_ms.saturating_sub(from_ms);
    if span == 0 || ncols == 0 {
        return cols;
    }
    for r in samples {
        // The slice of the bucket `[bucket_ms, bucket_ms + width)` inside the window.
        let b0 = r.bucket_ms.max(from_ms);
        let b1 = r.bucket_ms.saturating_add(bucket_w_ms).min(to_ms);
        if b1 <= b0 {
            continue;
        }
        let Some(v) = metric(r) else { continue };
        // First and last column whose range the slice overlaps (floor mapping, end
        // exclusive — hence b1 - 1).
        let c0 = ((b0 - from_ms) * ncols as u64 / span) as usize;
        let c1 = (((b1 - 1) - from_ms) * ncols as u64 / span) as usize;
        for col in cols.iter_mut().take(c1.min(ncols - 1) + 1).skip(c0) {
            *col = Some(col.map_or(v, |prev| prev.max(v)));
        }
    }
    cols
}

/// The column owning timestamp `ts_ms`, under the same floor mapping as
/// [`timeline_columns`], clamped into range. `ncols` must be ≥ 1.
fn timeline_col_of(ts_ms: u64, from_ms: u64, span_ms: u64, ncols: usize) -> usize {
    ((ts_ms.saturating_sub(from_ms) * ncols as u64 / span_ms.max(1)) as usize).min(ncols - 1)
}

/// The timeline overview: hours of recorded history per screen — the altitude above
/// replay. For the selected device, a solid util strip stacked on a solid VRAM strip
/// (always solid regardless of the chart-style toggle: at minutes per column, fill reads
/// as shape and an outline reads as noise), then a one-row event lane and a cursor
/// readout. Columns with nothing recorded stay blank — a hole, never a zero.
pub(super) fn render_timeline(f: &mut Frame, app: &App, shared: &Shared, w: &TimelineWindow) {
    let [tabs_a, util_a, vram_a, lane_a, status_a, footer_a] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Fill(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());

    render_tabs(f, tabs_a, app, shared);

    let ncols = timeline_strip_cols(f.area().width);
    let span_ms = w.to_ms.saturating_sub(w.from_ms).max(1);
    let bucket_w_ms = w.tier.width_ms();
    let col_ms = (span_ms / ncols as u64).max(1);
    // A column finer than the tier's bucket does not resolve finer than the bucket:
    // say the real resolution beside it rather than imply "<1s" detail.
    let col_label = if col_ms < bucket_w_ms {
        format!("{} · {} buckets", fmt_span(col_ms), fmt_span(bucket_w_ms))
    } else {
        fmt_span(col_ms)
    };
    let samples: &[SampleRollup] = w
        .samples
        .get(app.selected)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let cursor_col = timeline_col_of(app.timeline_cursor_ms, w.from_ms, span_ms, ncols);
    // Columns holding ANY recorded bucket, whatever it carries: a recorded column with no
    // value is not a hole, and must not be drawn as one (checklist row 5).
    let recorded_cols: Vec<bool> =
        timeline_columns(samples, w.from_ms, w.to_ms, bucket_w_ms, ncols, |_| {
            Some(0.0)
        })
        .iter()
        .map(Option::is_some)
        .collect();
    let info = shared.infos.get(app.selected);
    let backend = info.map_or("", |i| i.backend.as_str());
    let now = super::live_now(shared, app.selected);
    let why = |metric: &str| super::recorded::recorded_why(backend, metric, now);
    let strip_w = util_a.width.saturating_sub(2) as usize;

    // util strip: per-column peak of each bucket's recorded max.
    let util_cols = timeline_columns(samples, w.from_ms, w.to_ms, bucket_w_ms, ncols, |r| {
        r.util_max.map(f64::from)
    });
    let util_top = util_cols.iter().flatten().copied().fold(100.0, f64::max);
    let util_title = super::clip::pick(
        &[
            format!(" util % — peak per col, 1 col ≈ {col_label} — TIMELINE "),
            format!(" util % — 1 col ≈ {col_label} — TIMELINE "),
            " util % — TIMELINE ".into(),
            " util TIMELINE ".into(),
        ],
        strip_w,
    );
    render_timeline_strip(
        f,
        util_a,
        &Strip {
            cols: &util_cols,
            recorded: &recorded_cols,
            absent: absent_note(&util_cols, &recorded_cols, || {
                super::recorded::long(why("util"), "util")
            }),
        },
        util_top,
        Color::Cyan,
        util_title,
        None,
    );

    // VRAM strip, scaled to the device total — but never below the observed peak: a
    // value painted off the top of the chart would vanish, and a vanished column reads
    // as a recording gap.
    let total_label = info
        .and_then(|i| i.mem_total_bytes)
        .map(fmt_bytes)
        .unwrap_or_else(|| "?".into());
    let total_gib = info
        .and_then(|i| i.mem_total_bytes)
        .map(|b| b as f64 / GIB)
        .unwrap_or(0.0);
    let vram_cols = timeline_columns(samples, w.from_ms, w.to_ms, bucket_w_ms, ncols, |r| {
        r.mem_max.map(|m| m as f64 / GIB)
    });
    let vram_top = vram_cols
        .iter()
        .flatten()
        .copied()
        .fold(total_gib.max(1.0), f64::max);
    let vram_title = super::clip::pick(
        &[
            format!(" vram / {total_label} — peak per col, 1 col ≈ {col_label} — TIMELINE "),
            format!(" vram / {total_label} — 1 col ≈ {col_label} — TIMELINE "),
            format!(" vram / {total_label} — TIMELINE "),
            " vram TIMELINE ".into(),
        ],
        strip_w,
    );
    render_timeline_strip(
        f,
        vram_a,
        &Strip {
            cols: &vram_cols,
            recorded: &recorded_cols,
            absent: absent_note(&vram_cols, &recorded_cols, || {
                super::recorded::long(why("vram used"), "vram")
            }),
        },
        vram_top,
        Color::Magenta,
        vram_title,
        // Same §5.4 label as the live/replay chart — the qualified number is the same.
        info.and_then(|i| i.source_caveat.as_deref()),
    );

    super::young_history(f, util_a, app, w.recorded_since);
    render_timeline_lane(f, lane_a, w, ncols, cursor_col);
    let readout = |cols: &[Option<f64>], fmt: &dyn Fn(f64) -> String, metric: &str| {
        match cols.get(cursor_col).copied().flatten() {
            Some(v) => fmt(v),
            // Recorded, but no value: say what is known about why, as replay does.
            None if recorded_cols.get(cursor_col).copied().unwrap_or(false) => {
                format!("— {}", super::recorded::short(why(metric)))
            }
            // Nothing recorded here: a gap stays a gap, even in text.
            None => "—".into(),
        }
    };
    let util = readout(&util_cols, &|v| format!("{v:.0}%"), "util");
    let vram = readout(&vram_cols, &|v| format!("{v:.1} GiB"), "vram used");
    render_timeline_status(f, status_a, app, w, &util, &vram);
    render_footer(f, footer_a, app, shared);
}

/// One strip's columns: the metric per column, which columns hold any recorded bucket,
/// and — when the recorded ones ALL lack the metric — the sentence saying why.
struct Strip<'a> {
    cols: &'a [Option<f64>],
    recorded: &'a [bool],
    absent: Option<String>,
}

/// The "recorded, but no util reading — …" sentence when the window holds recorded
/// columns and none carries a value; `None` otherwise (a value somewhere, or nothing
/// recorded at all — a plain hole).
fn absent_note(
    cols: &[Option<f64>],
    recorded: &[bool],
    why: impl FnOnce() -> String,
) -> Option<String> {
    (recorded.iter().any(|&r| r) && cols.iter().all(Option::is_none)).then(why)
}

/// One solid strip: each rendered column is an independent half-block bar (commit
/// 5352249's filled technique), so a blank column means exactly one thing — nothing was
/// recorded in the time it owns. `x_bounds [0, ncols-1]` with one point per column index
/// maps data columns 1:1 onto terminal columns (the painter scales by resolution − 1),
/// so no quantization can fake a gap or paper over one; the axes carry no labels because
/// a label gutter would shrink the paint area and break that mapping. A recorded zero
/// still paints the bottom half-block — visibly different from a hole.
///
/// A column that holds a recorded bucket WITHOUT this metric is not a hole: it gets a
/// dim "·" on the baseline, and when every recorded column lacks the metric the strip
/// says why in words (`Strip::absent`) — an iGPU's VRAM strip once looked exactly like a
/// recording gap.
fn render_timeline_strip(
    f: &mut Frame,
    area: Rect,
    strip: &Strip,
    y_max: f64,
    color: Color,
    title: String,
    caveat: Option<&str>,
) {
    let cols = strip.cols;
    let pts: Vec<(f64, f64)> = cols
        .iter()
        .enumerate()
        .filter_map(|(c, v)| v.map(|v| (c as f64, v)))
        .collect();
    let ds = vec![Dataset::default()
        .marker(symbols::Marker::HalfBlock)
        .graph_type(GraphType::Bar)
        .style(Style::default().fg(color))
        .data(&pts)];
    let mut block = Block::default().borders(Borders::ALL).title(title);
    if let Some(caveat) = caveat {
        block = block.title_bottom(Line::styled(
            format!(" {caveat} "),
            Style::default().fg(Color::DarkGray).italic(),
        ));
    }
    let chart = Chart::new(ds)
        .block(block)
        .x_axis(Axis::default().bounds([0.0, (cols.len().max(2) - 1) as f64]))
        .y_axis(Axis::default().bounds([0.0, y_max.max(1.0)]));
    f.render_widget(chart, area);

    let inner = Block::default().borders(Borders::ALL).inner(area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let dim = Style::default().fg(Color::DarkGray);
    let base_y = inner.bottom() - 1;
    for (c, v) in cols.iter().enumerate().take(inner.width as usize) {
        if v.is_none() && strip.recorded.get(c).copied().unwrap_or(false) {
            let x = inner.x + c as u16;
            if let Some(cell) = f.buffer_mut().cell_mut((x, base_y)) {
                cell.set_symbol("·").set_style(dim);
            }
        }
    }
    if let Some(note) = &strip.absent {
        let text = super::clip::fit_str(note, inner.width.saturating_sub(2) as usize);
        let row = Rect {
            y: inner.y + inner.height.saturating_sub(1) / 2,
            height: 1,
            ..inner
        };
        f.render_widget(
            ratatui::widgets::Paragraph::new(Line::styled(text, dim.italic()))
                .alignment(ratatui::layout::Alignment::Center),
            row,
        );
    }
}

/// The event lane: one marker cell per strip column. Facts keep their story-feed
/// severity icon; "likely" inferences show an italic '?' — the one-cell echo of the
/// feed's italic "likely" tag. Columns holding several events merge into a count ('+'
/// past 9) in the most severe member's color. The cursor cell is REVERSED, like every
/// other selection in the UI (cyan when it sits on empty time).
fn render_timeline_lane(
    f: &mut Frame,
    area: Rect,
    w: &TimelineWindow,
    ncols: usize,
    cursor_col: usize,
) {
    let span_ms = w.to_ms.saturating_sub(w.from_ms).max(1);
    let mut cells: Vec<Vec<&Event>> = vec![Vec::new(); ncols];
    for e in &w.events {
        if e.ts_ms < w.from_ms || e.ts_ms > w.to_ms {
            continue;
        }
        cells[timeline_col_of(e.ts_ms, w.from_ms, span_ms, ncols)].push(e);
    }
    // One left-margin space keeps lane cell `i` under strip column `i` (the strips sit
    // inside a one-cell border).
    let mut spans: Vec<Span> = Vec::with_capacity(ncols + 1);
    spans.push(Span::raw(" "));
    for (c, evs) in cells.iter().enumerate() {
        let (label, mut style) = match evs.as_slice() {
            [] => (" ".to_string(), Style::default()),
            [e] => lane_marker(e),
            many => {
                let sev = many
                    .iter()
                    .map(|e| e.severity)
                    .max_by_key(|s| severity_rank(*s))
                    .unwrap_or(Severity::Info);
                let label = if many.len() <= 9 {
                    many.len().to_string()
                } else {
                    "+".to_string()
                };
                let (_, color) = severity_marker(sev);
                (
                    label,
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                )
            }
        };
        if c == cursor_col {
            if evs.is_empty() {
                style = style.fg(Color::Cyan);
            }
            style = style.add_modifier(Modifier::REVERSED);
        }
        spans.push(Span::styled(label, style));
    }
    f.render_widget(Line::from(spans), area);
}

/// A single event's lane cell.
fn lane_marker(e: &Event) -> (String, Style) {
    let (icon, color) = severity_marker(e.severity);
    if e.confidence == Confidence::Likely {
        ("?".to_string(), Style::default().fg(color).italic())
    } else {
        (icon.to_string(), Style::default().fg(color))
    }
}

/// Cursor readout under the lane: wall-clock, the strips' values at the cursor column
/// (`util`/`vram`, already worded: a value, "—" for a gap, or why a recorded column has
/// none), and the window's nearest event rendered with its story-feed styling (so
/// "likely" stays labeled). Fitted to the row: cut between whole words with "…", the
/// nearest event going first — a hard clip once read "ollama (pid 777" for pid 7777.
fn render_timeline_status(
    f: &mut Frame,
    area: Rect,
    app: &App,
    w: &TimelineWindow,
    util: &str,
    vram: &str,
) {
    f.render_widget(timeline_status_line(app, w, util, vram, area.width), area);
}

/// [`render_timeline_status`]'s line, fitted to `width` columns.
pub(super) fn timeline_status_line(
    app: &App,
    w: &TimelineWindow,
    util: &str,
    vram: &str,
    width: u16,
) -> Line<'static> {
    let mut spans = vec![
        Span::styled(
            format!(" cursor {} ", fmt_clock(app.timeline_cursor_ms)),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("· util {util} · vram {vram} ")),
    ];
    let nearest = w
        .events
        .iter()
        .min_by_key(|e| e.ts_ms.abs_diff(app.timeline_cursor_ms));
    if let Some(e) = nearest {
        spans.push(Span::styled(
            "· nearest ",
            Style::default().fg(Color::DarkGray),
        ));
        spans.extend(event_line(e).spans);
    }
    super::clip::fit_spans(spans, width as usize, Style::default())
}

#[cfg(test)]
mod tests {
    use gpuviewer_core::DeviceId;
    use gpuviewer_history::SampleRollup;

    use super::timeline_columns;

    /// A rollup row carrying only a bucket key and a util peak — everything else absent,
    /// the way a sparse recording looks.
    fn bucket(bucket_ms: u64, util_max: Option<f32>) -> SampleRollup {
        SampleRollup {
            device_id: DeviceId("test".into()),
            bucket_ms,
            n: 1,
            util_min: None,
            util_avg: None,
            util_max,
            mem_avg: None,
            mem_max: None,
            power_avg_mw: None,
            power_max_mw: None,
            temp_avg_c: None,
            temp_max_c: None,
            fan_max_pct: None,
            sm_clock_min: None,
            sm_clock_avg: None,
            sm_clock_max: None,
            throttle_n: 0,
            throttle_observed_n: 0,
            extra: Default::default(),
            throttle_thermal_n: 0,
            throttle_power_n: 0,
            throttle_hw_n: 0,
        }
    }

    fn util(r: &SampleRollup) -> Option<f64> {
        r.util_max.map(f64::from)
    }

    /// Several buckets landing in one column aggregate by MAX — the timeline shows
    /// peaks, not means — and columns whose whole range is unrecorded stay `None`.
    #[test]
    fn timeline_columns_take_max_and_leave_gaps_blank() {
        // Window 0..100s, 10s buckets, 5 columns: each column owns two bucket slots.
        let samples = [
            bucket(0, Some(10.0)),
            bucket(10_000, Some(90.0)),
            bucket(20_000, Some(50.0)), // 30s slot missing — column still has data
        ];
        let cols = timeline_columns(&samples, 0, 100_000, 10_000, 5, util);
        assert_eq!(cols[0], Some(90.0), "two buckets fold to their max");
        assert_eq!(cols[1], Some(50.0), "a half-empty column keeps its bucket");
        assert_eq!(
            &cols[2..],
            &[None, None, None],
            "unrecorded columns stay blank — never zero"
        );
    }

    /// The quantization trap: N buckets across M columns with naive x-mapping leaves
    /// periodic one-column blanks that read as recording gaps. Range-overlap ownership
    /// must keep a CONTINUOUS recording continuous at any cols:buckets ratio — and keep
    /// a REAL gap exactly where it is.
    #[test]
    fn timeline_columns_no_phantom_gaps_at_awkward_ratios() {
        // 10 contiguous buckets over 100s.
        let full: Vec<SampleRollup> = (0..10).map(|i| bucket(i * 10_000, Some(50.0))).collect();
        for ncols in [3, 7, 10, 33, 64] {
            let cols = timeline_columns(&full, 0, 100_000, 10_000, ncols, util);
            assert!(
                cols.iter().all(Option::is_some),
                "continuous recording must paint every one of {ncols} columns"
            );
        }

        // Same recording with the 50–60s bucket missing: only columns owned entirely
        // by that hole go blank.
        let gappy: Vec<SampleRollup> = (0..10)
            .filter(|i| *i != 5)
            .map(|i| bucket(i * 10_000, Some(50.0)))
            .collect();
        let cols = timeline_columns(&gappy, 0, 100_000, 10_000, 33, util);
        let blanks: Vec<usize> = (0..33).filter(|&c| cols[c].is_none()).collect();
        assert_eq!(
            blanks,
            vec![17, 18],
            "exactly the columns inside the real gap are blank"
        );
    }

    /// More buckets than columns: every bucket lands somewhere, each column is the max
    /// of all buckets overlapping its range.
    #[test]
    fn timeline_columns_fold_many_buckets_per_column() {
        let samples: Vec<SampleRollup> = (0..40)
            .map(|i| bucket(i * 10_000, Some(i as f32)))
            .collect();
        let cols = timeline_columns(&samples, 0, 400_000, 10_000, 4, util);
        assert_eq!(
            cols,
            vec![Some(9.0), Some(19.0), Some(29.0), Some(39.0)],
            "each column is the peak of its ten buckets"
        );
    }

    /// A recorded bucket whose metric is absent paints nothing: "unavailable" is not
    /// zero. And a bucket straddling a column boundary feeds both columns.
    #[test]
    fn timeline_columns_absent_metric_and_straddling_bucket() {
        let cols = timeline_columns(&[bucket(0, None)], 0, 20_000, 10_000, 2, util);
        assert_eq!(cols, vec![None, None], "absent metric stays blank");

        // Bucket [5s, 15s) overlaps both columns of a 2-column 20s window.
        let cols = timeline_columns(&[bucket(5_000, Some(42.0))], 0, 20_000, 10_000, 2, util);
        assert_eq!(cols, vec![Some(42.0), Some(42.0)]);

        // A bucket entirely outside the window contributes nowhere.
        let cols = timeline_columns(&[bucket(30_000, Some(99.0))], 0, 20_000, 10_000, 2, util);
        assert_eq!(cols, vec![None, None]);
    }
}
