//! The device info panel ('i', live and replay): everything the dashboard has no room
//! for — backend, driver, PCI id, PCIe link vs max, power limit now vs at startup, memory,
//! clocks, encoder/decoder, P-state, memory-controller busy, ECC, the extra temperature
//! sensors, voltage, fan rpm, and the source caveat / process hint spelled out.
//!
//! Placement: it is a side panel on the right of the chart column when that column is at
//! least [`SIDE_BY_SIDE_MIN_W`] wide; on narrower terminals it takes the chart column's
//! place while open (`i` again brings the charts back) — the process table and story feed
//! never move.
//!
//! Every field reads "—" when unread: an absent metric is a normal outcome and is never
//! rendered as zero. The PCIe link width is SHOWN against the reported max, never judged
//! (a laptop RTX 4090 runs x8 against a reported x16 by design). In replay the panel shows
//! the device's static facts plus what the recording keeps for the bucket at the cursor
//! (schema v5: the ECC counters, retired pages, remapped rows, BAR1 and GTT peaks); the
//! other live-only readings are not in the recording, and showing the present's values
//! beside a past cursor would mix two times.
//!
//! The vendor rows (BAR1, GTT, ECC, clocks, PCIe traffic, media, RC6, MIG, NVLink) come
//! from `gpuviewer_core::readings`, the same rows the GUI's chips draw, and appear only
//! for a source that could ever report them.
//!
//! Staleness ([`Freshness`]): when the device is LOST, collection STOPPED, or the user
//! PAUSED, the latest sample is the last good one, not the present — the title says so
//! (the same STALE/LOST words the charts and process pane use) and every live reading is
//! dimmed. The tag lives on the panel itself because on a narrow terminal the panel takes
//! the chart column and the charts' own STALE tag is not drawn at all.

use gpuviewer_core::{fmt_bytes, DynamicSample, StaticInfo};
use gpuviewer_history::SampleExtras;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

/// Width of the info panel when it sits beside the charts.
const PANEL_W: u16 = 46;
/// The chart column must be at least this wide to keep the charts next to the panel.
const SIDE_BY_SIDE_MIN_W: u16 = PANEL_W + 50;
/// Label column width: the longest label ("retired pages", "remapped rows" — 13) plus a
/// one-space gap. At 12, "PCIe traffic—" and "remapped rows—" ran into their values.
const LABEL_W: usize = 14;

/// Split the chart column for the info panel: `(charts, Some(info))` when open. On a
/// narrow column the charts get an empty rect (nothing draws there) and the panel takes
/// the whole column.
pub(super) fn split_for_info(area: Rect, open: bool) -> (Rect, Option<Rect>) {
    if !open {
        return (area, None);
    }
    if area.width >= SIDE_BY_SIDE_MIN_W {
        let [charts, info] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(PANEL_W)]).areas(area);
        (charts, Some(info))
    } else {
        (Rect::new(area.x, area.y, 0, 0), Some(area))
    }
}

/// "Gen4 x8 of Gen4 x16" — current link vs the reported maximum, each half degrading to
/// "—" independently. Width is displayed, never judged.
pub(super) fn fmt_pcie(
    gen: Option<u32>,
    width: Option<u32>,
    max_gen: Option<u32>,
    max_width: Option<u32>,
) -> String {
    let link = |g: Option<u32>, w: Option<u32>| match (g, w) {
        (None, None) => None,
        (g, w) => Some(format!(
            "Gen{} x{}",
            g.map_or("—".into(), |g| g.to_string()),
            w.map_or("—".into(), |w| w.to_string())
        )),
    };
    match (link(gen, width), link(max_gen, max_width)) {
        (Some(c), Some(m)) => format!("{c} of {m}"),
        (Some(c), None) => format!("{c} (max —)"),
        (None, Some(m)) => format!("— of {m}"),
        (None, None) => "—".into(),
    }
}

fn dash<T>(v: Option<T>, f: impl FnOnce(T) -> String) -> String {
    v.map(f).unwrap_or_else(|| "—".into())
}

fn watts(mw: u32) -> String {
    format!("{:.0} W", mw as f64 / 1000.0)
}

/// How current the panel's live readings are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Freshness {
    /// Live and collecting: the latest sample is this tick's.
    Current,
    /// The user paused collection: the readings are frozen at the pause.
    Paused,
    /// This device stopped answering at `.0` (unix ms): the readings are its last good ones.
    Lost(u64),
    /// The collector is dead: every reading is the last one before the stop.
    Stopped,
    /// Replay: the live readings are not shown (they are not recorded); what the
    /// recording keeps for the cursor's bucket is, labeled as recorded.
    Replay,
}

impl Freshness {
    /// The live view's freshness for device `i`. A dead collector outranks a lost device
    /// (nothing is collecting at all), which outranks a pause.
    pub(super) fn live(shared: &crate::collector::Shared, i: usize, paused: bool) -> Self {
        if shared.stopped.is_some() {
            Freshness::Stopped
        } else if let Some(at) = shared.lost.get(i).copied().flatten() {
            Freshness::Lost(at)
        } else if paused {
            Freshness::Paused
        } else {
            Freshness::Current
        }
    }

    /// The panel title, carrying the staleness words where the eye lands — the longest
    /// wording that fits `cols` (a cut "(i c┐" once ended the REPLAY title at 80
    /// columns). Every wording keeps the state word: REPLAY / PAUSED / STALE.
    fn title(self, cols: usize) -> String {
        let forms: Vec<String> = match self {
            Freshness::Current => vec![" info (i close) ".into(), " info ".into()],
            Freshness::Replay => vec![
                " info — REPLAY: static facts + recorded (i close) ".into(),
                " info — REPLAY (i close) ".into(),
                " info — REPLAY ".into(),
                " REPLAY ".into(),
            ],
            Freshness::Paused => vec![
                " info — PAUSED: frozen readings (i close) ".into(),
                " info — PAUSED (i close) ".into(),
                " info — PAUSED ".into(),
                " PAUSED ".into(),
            ],
            Freshness::Lost(at) => {
                let at = super::fmt_clock(at);
                vec![
                    format!(" info — STALE · LOST since {at} (i close) "),
                    format!(" info — STALE · LOST since {at} "),
                    format!(" STALE · LOST {at} "),
                    " STALE ".into(),
                ]
            }
            Freshness::Stopped => vec![
                " info — STALE: collection stopped (i close) ".into(),
                " info — STALE: stopped (i close) ".into(),
                " info — STALE ".into(),
                " STALE ".into(),
            ],
        };
        super::clip::pick(&forms, cols)
    }

    fn title_style(self) -> Style {
        match self {
            Freshness::Current | Freshness::Replay => Style::default(),
            Freshness::Paused => Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
            Freshness::Lost(_) | Freshness::Stopped => {
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
            }
        }
    }

    /// True when the live readings are frozen and must not read as current.
    fn frozen(self) -> bool {
        matches!(
            self,
            Freshness::Paused | Freshness::Lost(_) | Freshness::Stopped
        )
    }
}

/// Word wrap to `width` columns (display width). A word wider than a whole line is cut
/// at a word-safe point and marked "…" ([`super::clip::wrap_words`]) — never clipped
/// silently by the panel's edge.
fn wrap(text: &str, width: usize) -> Vec<String> {
    super::clip::wrap_words(text, width.max(8))
}

/// A `label value` row whose value is wider than the value column wraps onto
/// continuation rows under it (blank label, same style) — a hard clip once showed the
/// driver as "i915 (in-tree, kernel 7.0.0-42-g" with no sign it went on.
fn wrap_row(line: Line<'static>, value_w: usize) -> Vec<Line<'static>> {
    let [label, value] = line.spans.as_slice() else {
        return vec![line];
    };
    if value.width() <= value_w {
        return vec![line];
    }
    let blank = Span::styled(" ".repeat(LABEL_W), label.style);
    wrap(&value.content, value_w)
        .into_iter()
        .enumerate()
        .map(|(k, part)| {
            let l = if k == 0 { label.clone() } else { blank.clone() };
            Line::from(vec![l, Span::styled(part, value.style)])
        })
        .collect()
}

/// The panel's lines for `info` and (live) its latest `sample`, wrapped to `text_w`.
/// Pure so the "never zero for None" contract is testable without a terminal.
pub(super) fn info_lines(
    info: &StaticInfo,
    sample: Option<&DynamicSample>,
    text_w: usize,
) -> Vec<Line<'static>> {
    let s = sample;
    let label = |l: &str| {
        Span::styled(
            format!("{l:<LABEL_W$}"),
            Style::default().fg(Color::DarkGray),
        )
    };
    let row = |l: &str, v: String| Line::from(vec![label(l), Span::raw(v)]);

    let power_limit = match (s.and_then(|s| s.power_limit_mw), info.power_limit_mw) {
        (None, None) => "—".into(),
        (now, start) => format!("{} now · {} at start", dash(now, watts), dash(start, watts)),
    };
    let temps = format!(
        "{} {} · jct {} · mem {}",
        gpuviewer_core::readings::temp_label(&info.backend, info.vendor),
        dash(s.and_then(|s| s.temp_c), |t| format!("{t:.0}°C")),
        dash(s.and_then(|s| s.temp_junction_c), |t| format!("{t:.0}°C")),
        dash(s.and_then(|s| s.temp_mem_c), |t| format!("{t:.0}°C")),
    );
    let fan = format!(
        "{} · {}",
        dash(s.and_then(|s| s.fan_pct), |p| format!("{p:.0}%")),
        dash(s.and_then(|s| s.fan_rpm), |r| format!("{r} rpm")),
    );
    let pct = |v: Option<f32>| dash(v, |p| format!("{p:.0}%"));

    let mut lines = vec![
        row("backend", info.backend.clone()),
        row("driver", dash(info.driver_version.clone(), |d| d)),
        row("id", info.id.0.clone()),
        row(
            "PCIe link",
            fmt_pcie(
                s.and_then(|s| s.pcie_gen),
                s.and_then(|s| s.pcie_width),
                info.pcie_max_gen,
                info.pcie_max_width,
            ),
        ),
        row("power limit", power_limit),
        row(
            "memory",
            dash(info.mem_total_bytes, |b| format!("{} total", fmt_bytes(b))),
        ),
        row(
            "mem clock",
            dash(s.and_then(|s| s.mem_clock_mhz), |c| format!("{c} MHz")),
        ),
        row(
            "sm clock",
            format!(
                "{} (max {})",
                dash(s.and_then(|s| s.sm_clock_mhz), |c| format!("{c} MHz")),
                dash(info.max_sm_clock_mhz, |c| format!("{c} MHz"))
            ),
        ),
        row(
            "enc / dec",
            format!(
                "{} / {}",
                pct(s.and_then(|s| s.encoder_pct)),
                pct(s.and_then(|s| s.decoder_pct))
            ),
        ),
        row(
            "pstate",
            dash(s.and_then(|s| s.pstate), |p| format!("P{p}")),
        ),
        row(
            "mem busy",
            dash(s.and_then(|s| s.mem_bw_util_pct), |p| {
                format!("{p:.0}% (duty-cycle)")
            }),
        ),
        row("temps", temps),
        row(
            "slowdown at",
            dash(info.temp_slowdown_c, |t| format!("{t:.0}°C")),
        ),
        row(
            "voltage",
            dash(s.and_then(|s| s.voltage_mv), |v| format!("{v} mV")),
        ),
        row("fan", fan),
    ];
    // The vendor rows, shared with the GUI: only what this source could ever report.
    let scope = gpuviewer_core::readings::scope_backend(&info.backend, info.vendor);
    if let Some(s) = s {
        for r in gpuviewer_core::readings::vendor_rows(scope, s, &fmt_bytes) {
            lines.push(row(r.label, r.value.unwrap_or_else(|| "—".into())));
        }
    }
    // The once-read limits and thresholds (power-limit range, target / shutdown /
    // critical temperatures, top clocks, persistence / compute mode) — static, so shown
    // in replay too.
    for r in gpuviewer_core::readings::limit_rows(scope, &info.limits) {
        lines.push(row(r.label, r.value.unwrap_or_else(|| "—".into())));
    }
    let note_w = text_w.saturating_sub(LABEL_W);
    for (l, text) in [
        ("caveat", info.source_caveat.as_deref()),
        ("procs note", info.process_hint.as_deref()),
    ] {
        let Some(text) = text else {
            lines.push(row(l, "—".into()));
            continue;
        };
        for (k, part) in wrap(text, note_w).into_iter().enumerate() {
            let lbl = if k == 0 { l } else { "" };
            lines.push(Line::from(vec![
                label(lbl),
                Span::styled(
                    part,
                    Style::default()
                        .fg(Color::DarkGray)
                        .add_modifier(Modifier::ITALIC),
                ),
            ]));
        }
    }
    // Every row so far is `label value`; a value wider than its column wraps.
    let mut lines: Vec<Line<'static>> = lines
        .into_iter()
        .flat_map(|l| wrap_row(l, note_w.max(8)))
        .collect();
    // Why each "—" above is a dash: the source's structural reason, grouped. A dash
    // with no reason reads as a broken device; this says which absences are normal.
    let mut groups: Vec<(String, Vec<&'static str>)> = s
        .map(|s| {
            gpuviewer_core::absence::absent_grouped(&info.backend, s)
                .into_iter()
                .map(|(why, m)| (why.to_string(), m))
                .collect()
        })
        .unwrap_or_default();
    // The static facts' "—" reasons ("slowdown at" included), grouped the same way.
    for (m, why) in gpuviewer_core::absence::static_absent_with_reasons(&info.backend, info) {
        match groups.iter_mut().find(|(w, _)| *w == why) {
            Some((_, ms)) => ms.push(m),
            None => groups.push((why, vec![m])),
        }
    }
    {
        for (k, (why, metrics)) in groups.into_iter().enumerate() {
            let text = format!("{}: {why}", metrics.join(", "));
            for (j, part) in wrap(&text, note_w).into_iter().enumerate() {
                let lbl = if k == 0 && j == 0 { "why —" } else { "" };
                lines.push(Line::from(vec![
                    label(lbl),
                    Span::styled(part, Style::default().fg(Color::DarkGray)),
                ]));
            }
        }
    }
    lines
}

/// What the recording kept for the replay cursor's bucket (schema v5), as rows labeled
/// "recorded" — only the readings the bucket actually holds; a pre-v5 recording or a
/// source without them adds nothing (never a zero for "not recorded").
pub(super) fn recorded_lines(x: &SampleExtras) -> Vec<Line<'static>> {
    let label = |l: &str| {
        Span::styled(
            format!("{l:<LABEL_W$}"),
            Style::default().fg(Color::DarkGray),
        )
    };
    let mut out = Vec::new();
    let mut push = |l: &str, v: Option<String>| {
        if let Some(v) = v {
            out.push(Line::from(vec![label(l), Span::raw(v)]));
        }
    };
    push(
        "ECC",
        match (x.ecc_uncorr_max, x.ecc_corr_max) {
            (None, None) => None,
            (u, c) => Some(format!(
                "uncorr {} · corr {}",
                dash(u, |n| n.to_string()),
                dash(c, |n| n.to_string())
            )),
        },
    );
    push("retired pages", x.retired_pages_max.map(|n| n.to_string()));
    let ecc_recorded = x.ecc_uncorr_max.is_some() || x.ecc_corr_max.is_some();
    push(
        "remapped rows",
        x.remapped_rows_max
            .map(|n| gpuviewer_core::readings::recorded_remap(n, ecc_recorded)),
    );
    push("BAR1 peak", x.bar1_used_max.map(fmt_bytes));
    push("GTT peak", x.gtt_used_max.map(fmt_bytes));
    if !out.is_empty() {
        out.insert(
            0,
            Line::styled(
                "recorded at the cursor (10s max):",
                Style::default().fg(Color::DarkGray),
            ),
        );
    }
    out
}

/// The panel's scroll state: the first line shown, and whether it has focus (↑↓ scroll
/// it then — the hint says so; otherwise it says how to get there).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Scroll {
    pub(super) offset: u16,
    pub(super) focused: bool,
}

/// Draw the panel. [`Freshness::Replay`] hides the live readings (they are not recorded)
/// and says so, showing instead what the recording kept at the cursor (`recorded`); a
/// frozen freshness (paused/lost/stopped) tags the title and dims them. A list taller
/// than the panel SCROLLS (every reading and every "—" reason stays reachable — a cut
/// list with "+N more" hid most absence reasons on a real NVIDIA board at 160×50); the
/// last row then says where the view is and how to move it. Returns the largest useful
/// scroll offset, for the keys to clamp against.
pub(super) fn render_info(
    f: &mut Frame,
    area: Rect,
    info: &StaticInfo,
    sample: Option<&DynamicSample>,
    recorded: Option<&SampleExtras>,
    fresh: Freshness,
    scroll: Scroll,
) -> u16 {
    let replay = fresh == Freshness::Replay;
    // Focused: the same "▸" mark and cyan border the other panes use.
    let mark = if scroll.focused { " ▸" } else { "" };
    let mut block = Block::default()
        .borders(Borders::ALL)
        .title(Line::from(vec![
            Span::styled(mark, Style::default().fg(Color::Cyan)),
            Span::styled(
                fresh.title(
                    (area.width.saturating_sub(2) as usize)
                        .saturating_sub(super::clip::width(mark)),
                ),
                fresh.title_style(),
            ),
        ]));
    if scroll.focused {
        block = block.border_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        );
    }
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines = Vec::new();
    if replay {
        lines.push(Line::styled(
            "live readings are not recorded",
            Style::default().fg(Color::DarkGray),
        ));
    }
    match fresh {
        Freshness::Lost(_) | Freshness::Stopped => lines.push(Line::styled(
            "readings below are the last good ones, not current",
            Style::default()
                .fg(Color::Red)
                .add_modifier(Modifier::ITALIC),
        )),
        Freshness::Paused => lines.push(Line::styled(
            "paused — readings below are frozen at the pause",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::ITALIC),
        )),
        Freshness::Current | Freshness::Replay => {}
    }
    let mut body = info_lines(
        info,
        if replay { None } else { sample },
        inner.width as usize,
    );
    if fresh.frozen() {
        for l in &mut body {
            for span in &mut l.spans {
                span.style = span.style.add_modifier(Modifier::DIM);
            }
        }
    }
    lines.extend(body);
    // The recorded maxima follow the static facts (identity first, as in live).
    if let Some(x) = recorded.filter(|_| replay) {
        lines.extend(recorded_lines(x));
    }
    // Taller than the panel: show a window of `h - 1` lines and a status row saying
    // which lines these are and how to scroll — never a silent cut.
    let h = inner.height as usize;
    let mut max_scroll = 0;
    if lines.len() > h && h > 1 {
        let body = h - 1;
        let total = lines.len();
        max_scroll = total - body;
        let off = (scroll.offset as usize).min(max_scroll);
        let below = total - off - body;
        let mut view: Vec<Line> = lines.into_iter().skip(off).take(body).collect();
        let how = if scroll.focused {
            "↑↓ scroll"
        } else {
            "Tab here, ↑↓ to scroll"
        };
        let arrows = match (off > 0, below > 0) {
            (true, true) => "↑↓ ",
            (true, false) => "↑ ",
            (false, true) => "↓ ",
            (false, false) => "",
        };
        view.push(Line::styled(
            format!(
                "{arrows}lines {}–{} of {total} · +{} more · {how}",
                off + 1,
                off + body,
                off + below
            ),
            Style::default().fg(Color::DarkGray),
        ));
        lines = view;
    } else if lines.len() > h && h == 1 {
        lines.truncate(1);
    }
    f.render_widget(Paragraph::new(lines), inner);
    u16::try_from(max_scroll).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpuviewer_core::{DeviceId, DynamicSample, StaticInfo, Vendor};
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::Terminal;

    use super::{fmt_pcie, info_lines, recorded_lines, render_info, split_for_info, Freshness};
    use crate::app::{App, KeyOutcome};
    use crate::collector::test_collector;
    use gpuviewer_history::SampleExtras;
    use ratatui::layout::Rect;

    fn bare_info() -> StaticInfo {
        StaticInfo {
            id: DeviceId("dev-x".into()),
            vendor: Vendor::Unknown,
            name: "Bare GPU".into(),
            backend: "test".into(),
            mem_total_bytes: None,
            power_limit_mw: None,
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            driver_version: None,
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: None,
            pcie_max_width: None,
            limits: Default::default(),
        }
    }

    fn render_panel(info: &StaticInfo, s: Option<&DynamicSample>, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| {
            render_info(
                f,
                f.area(),
                info,
                s,
                None,
                Freshness::Current,
                super::Scroll::default(),
            );
        })
        .unwrap();
        t.backend().to_string()
    }

    /// Cycle-1 grading: labels longer than the label column ran into their values
    /// ("PCIe traffic—", "retired pages—", "remapped rows—" on the real NVIDIA device).
    /// Every label — the vendor rows included — is followed by at least one space.
    #[test]
    fn every_label_keeps_a_gap_before_its_value() {
        use gpuviewer_core::model::RemappedRows;
        let info = StaticInfo {
            backend: "nvidia".into(),
            ..bare_info()
        };
        let s = DynamicSample {
            retired_pages: Some(0),
            remapped_rows: Some(RemappedRows::default()),
            ..Default::default()
        };
        let x = SampleExtras {
            ecc_uncorr_max: Some(1),
            retired_pages_max: Some(2),
            remapped_rows_max: Some(3),
            bar1_used_max: Some(1 << 20),
            gtt_used_max: Some(1 << 20),
            ..Default::default()
        };
        let mut lines = info_lines(&info, Some(&s), 40);
        lines.extend(recorded_lines(&x));
        let mut labels = 0;
        for l in &lines {
            if l.spans.len() < 2 {
                continue;
            }
            let lbl = l.spans[0].content.as_ref();
            if lbl.trim().is_empty() {
                continue;
            }
            labels += 1;
            assert!(lbl.ends_with(' '), "label {lbl:?} runs into its value");
        }
        assert!(
            labels > 20,
            "the vendor rows were rendered ({labels} labels)"
        );
        let screen = render_panel(&info, Some(&s), 46, 60);
        for joined in ["traffic—", "pages—", "rows—"] {
            assert!(!screen.contains(joined), "{joined}:\n{screen}");
        }
    }

    /// Ship review (cycle 4): a replayed GeForce bucket holds "remapped rows 0" with no
    /// ECC counter beside it; the panel says so, and stays bare beside a recorded ECC.
    #[test]
    fn replayed_remapped_rows_without_ecc_are_tagged() {
        let text = |x: &SampleExtras| -> String {
            recorded_lines(x)
                .iter()
                .map(|l| {
                    l.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        let geforce = SampleExtras {
            remapped_rows_max: Some(0),
            ..Default::default()
        };
        assert!(
            text(&geforce).contains("0 (no ECC counter)"),
            "{}",
            text(&geforce)
        );
        let ecc = SampleExtras {
            ecc_uncorr_max: Some(0),
            remapped_rows_max: Some(0),
            ..Default::default()
        };
        assert!(!text(&ecc).contains("no ECC"), "{}", text(&ecc));
    }

    #[test]
    fn pcie_shows_width_against_max_without_judging() {
        assert_eq!(
            fmt_pcie(Some(4), Some(8), Some(4), Some(16)),
            "Gen4 x8 of Gen4 x16"
        );
        assert_eq!(fmt_pcie(Some(3), None, None, None), "Gen3 x— (max —)");
        assert_eq!(fmt_pcie(None, None, Some(4), Some(16)), "— of Gen4 x16");
        assert_eq!(fmt_pcie(None, None, None, None), "—");
    }

    /// The all-None contract: with nothing read, the panel shows dashes and not a single
    /// digit — a None never becomes a 0 anywhere on it.
    #[test]
    fn all_none_sample_shows_no_zeros() {
        let info = bare_info();
        let empty = DynamicSample::default();
        for s in [None, Some(&empty)] {
            let screen = render_panel(&info, s, 46, 30);
            assert!(screen.contains("PCIe link"), "{screen}");
            assert!(screen.contains("slowdown at"), "{screen}");
            assert!(screen.contains('—'), "{screen}");
            assert!(
                !screen.chars().any(|c| c.is_ascii_digit()),
                "a None rendered as a number:\n{screen}"
            );
            assert!(
                !screen.contains("more"),
                "everything fits at 30 rows:\n{screen}"
            );
        }
    }

    /// An Intel device's dashes come with their reason (no hwmon on an iGPU, no VRAM
    /// counter) — the panel says which absences are normal for the source.
    #[test]
    fn absent_metrics_say_why_for_the_source() {
        let info = StaticInfo {
            backend: "intel".into(),
            ..bare_info()
        };
        let s = DynamicSample {
            util_pct: Some(12.0),
            ..Default::default()
        };
        let screen = render_panel(&info, Some(&s), 72, 60);
        assert!(screen.contains("why —"), "{screen}");
        assert!(screen.contains("no Intel hwmon here"), "{screen}");
        assert!(screen.contains("VRAM-used counter"), "{screen}");
    }

    #[test]
    fn full_sample_and_notes_render() {
        let info = StaticInfo {
            driver_version: Some("580.10".into()),
            power_limit_mw: Some(450_000),
            pcie_max_gen: Some(4),
            pcie_max_width: Some(16),
            limits: Default::default(),
            source_caveat: Some("unified-memory working-set budget, not VRAM".into()),
            process_hint: Some("your processes only".into()),
            backend: "nvidia".into(),
            ..bare_info()
        };
        let s = DynamicSample {
            pcie_gen: Some(4),
            pcie_width: Some(8),
            power_limit_mw: Some(300_000),
            pstate: Some(2),
            ecc_uncorrected: Some(0),
            mem_bw_util_pct: Some(41.0),
            temp_junction_c: Some(95.0),
            voltage_mv: Some(850),
            fan_rpm: Some(1800),
            encoder_pct: Some(3.0),
            ..Default::default()
        };
        let screen = render_panel(&info, Some(&s), 46, 60);
        for want in [
            "580.10",
            "Gen4 x8 of Gen4 x16",
            "300 W now · 450 W at start",
            "P2",
            "41% (duty-cycle)",
            "jct 95°C",
            "850 mV",
            "1800 rpm",
            "3% / —",
            "working-set",
            "your processes only",
        ] {
            assert!(screen.contains(want), "missing {want:?}:\n{screen}");
        }
        // An observed zero is a real zero (and the unread half stays a dash).
        assert!(screen.contains("ECC           uncorr 0 · —"), "{screen}");

        // Too short: the cut is counted and says how to scroll to it.
        let short = render_panel(&info, Some(&s), 46, 8);
        assert!(short.contains("more · Tab here"), "{short}");
    }

    #[test]
    fn split_is_side_by_side_when_wide_and_replaces_charts_when_narrow() {
        let wide = Rect::new(0, 0, 124, 30);
        let (charts, info) = split_for_info(wide, true);
        assert_eq!(info.unwrap().width, 46);
        assert_eq!(charts.width, 124 - 46);
        let narrow = Rect::new(0, 0, 60, 30);
        let (charts, info) = split_for_info(narrow, true);
        assert_eq!(info, Some(narrow));
        assert_eq!(charts.area(), 0);
        assert_eq!(split_for_info(wide, false), (wide, None));
    }

    /// 'i' toggles the panel on the dashboard (live and replay) and it renders beside the
    /// charts at 200 columns.
    #[test]
    fn i_toggles_the_panel_on_the_dashboard() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        let draw = |app: &App| {
            let mut t = Terminal::new(TestBackend::new(200, 40)).unwrap();
            {
                let sh = shared.lock().unwrap();
                t.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
            }
            t.backend().to_string()
        };
        assert!(!draw(&app).contains("info (i close)"));
        app.handle_key(KeyCode::Char('i'));
        let screen = draw(&app);
        assert!(screen.contains("info (i close)"), "{screen}");
        assert!(screen.contains("mock 999.99"), "driver shown:\n{screen}");
        assert!(
            screen.contains("duty-cycle"),
            "charts still drawn:\n{screen}"
        );
        app.handle_key(KeyCode::Char('i'));
        assert!(!draw(&app).contains("info (i close)"));

        // Cycle-2 grading: at 160×50 on a real NVIDIA board the panel ended in "+26 more
        // (taller terminal)" with no way to reach them — most "why —" reasons were
        // unreachable. It scrolls now: 'i' focuses it, ↓ walks to the last line.
        let short = |app: &App| {
            let mut t = Terminal::new(TestBackend::new(200, 24)).unwrap();
            {
                let sh = shared.lock().unwrap();
                t.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
            }
            t.backend().to_string()
        };
        app.handle_key(KeyCode::Char('i'));
        assert_eq!(app.focus, crate::app::Focus::Info, "'i' focuses the panel");
        let top = short(&app);
        assert!(top.contains("↓ lines 1–"), "{top}");
        let max = app.info_max_scroll.get();
        assert!(max > 0, "the list is taller than a 24-row terminal");
        for _ in 0..(max + 5) {
            app.handle_key(KeyCode::Down);
        }
        assert_eq!(app.info_scroll, max, "clamped at the end, never past it");
        let bottom = short(&app);
        assert!(
            bottom.contains("↑ lines") && !bottom.contains("↓ lines"),
            "{bottom}"
        );
        assert!(
            bottom.contains("why —") || bottom.contains("procs note"),
            "{bottom}"
        );
        app.handle_key(KeyCode::Up);
        assert_eq!(
            app.info_scroll,
            max - 1,
            "↑ moves at once after over-scrolling"
        );
        // Tab cycles processes → story → info; closing hands focus back.
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, crate::app::Focus::Procs);
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, crate::app::Focus::Info);
        app.handle_key(KeyCode::Char('i'));
        assert_eq!(app.focus, crate::app::Focus::Procs);
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Tab);
        assert_eq!(
            app.focus,
            crate::app::Focus::Procs,
            "no info stop while closed"
        );

        // Esc closes an open panel instead of quitting; with it closed Esc quits again.
        app.handle_key(KeyCode::Char('i'));
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert!(!app.info_open);
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
    }

    /// Cycle-2 grading: at 160x50 the panel ended "+26 more (taller terminal)" — those
    /// absence reasons were unreachable. `i` now opens it focused and ↑↓ scroll it to the
    /// last line (and no further); Tab cycles focus through it; closing hands the keys
    /// back to the processes.
    #[test]
    fn the_info_panel_scrolls_to_every_line() {
        use crate::app::Focus;
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        let draw = |app: &App| {
            let mut t = Terminal::new(TestBackend::new(160, 24)).unwrap();
            {
                let sh = shared.lock().unwrap();
                t.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
            }
            t.backend().to_string()
        };
        app.handle_key(KeyCode::Char('i'));
        assert_eq!(app.focus, Focus::Info, "i opens the panel focused");
        let first = draw(&app);
        assert!(first.contains("↓ lines 1–"), "the cut is counted:\n{first}");
        assert!(first.contains("↑↓ scroll"), "and how to reach it:\n{first}");
        let max = app.info_max_scroll.get();
        assert!(max > 0);
        for _ in 0..max + 20 {
            app.handle_key(KeyCode::Down);
        }
        assert_eq!(app.info_scroll, max, "↓ stops at the last line");
        let last = draw(&app);
        assert!(!last.contains("↓ lines"), "nothing below the end:\n{last}");
        assert!(last.contains("↑ lines"), "{last}");
        let new_lines = last.lines().filter(|l| !first.contains(l.trim())).count();
        assert!(new_lines > 0, "scrolling revealed hidden lines");
        app.handle_key(KeyCode::Up);
        assert_eq!(app.info_scroll, max - 1);
        // Tab cycles processes → story → info; ⇧Tab goes back.
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Procs);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Story);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Info);
        app.handle_key(KeyCode::BackTab);
        assert_eq!(app.focus, Focus::Story);
        app.handle_key(KeyCode::Tab);
        // Closing hands the arrows back to the processes; Tab skips the closed panel.
        app.handle_key(KeyCode::Char('i'));
        assert_eq!(app.focus, Focus::Procs);
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, Focus::Procs);
    }

    fn draw_full(app: &App, shared: &std::sync::Mutex<crate::collector::Shared>, w: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, 40)).unwrap();
        {
            let sh = shared.lock().unwrap();
            t.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        t.backend().to_string()
    }

    /// The regression: a LOST device, a stopped collector, or a pause froze the latest
    /// sample, yet the panel showed it untagged as if current. At 120 columns the panel
    /// also replaces the charts (whose own STALE tag then never draws), so the tag must
    /// ride on the panel itself.
    #[test]
    fn frozen_readings_are_tagged_on_the_panel_even_when_charts_collapse() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        shared.lock().unwrap().latest[0] = Some(DynamicSample {
            temp_c: Some(71.0),
            ..Default::default()
        });
        let mut app = App::new(collector);
        app.handle_key(KeyCode::Char('i'));
        // 120 columns: the chart column is narrower than the side-by-side minimum, so the
        // panel takes it whole and the charts get a 0x0 rect.
        let screen = draw_full(&app, &shared, 120);
        assert!(screen.contains("info (i close)"), "{screen}");
        assert!(
            !screen.contains("STALE"),
            "a current panel is untagged:\n{screen}"
        );

        shared.lock().unwrap().lost[0] = Some(1_700_000_000_000);
        let screen = draw_full(&app, &shared, 120);
        assert!(screen.contains("info — STALE · LOST since"), "{screen}");
        assert!(screen.contains("not current"), "{screen}");
        assert!(
            screen.contains("71°C"),
            "the last good value is still shown:\n{screen}"
        );

        {
            let mut sh = shared.lock().unwrap();
            sh.lost[0] = None;
            sh.stopped = Some(crate::collector::CollectorStop {
                at_ms: 1_700_000_000_000,
                reason: "boom".into(),
            });
        }
        let screen = draw_full(&app, &shared, 120);
        assert!(
            screen.contains("info — STALE: collection stopped"),
            "{screen}"
        );

        shared.lock().unwrap().stopped = None;
        app.handle_key(KeyCode::Char('p'));
        assert!(app.paused());
        let screen = draw_full(&app, &shared, 120);
        assert!(screen.contains("info — PAUSED"), "{screen}");
    }

    /// The vendor rows (shared with the GUI through `gpuviewer_core::readings`): an
    /// NVIDIA board lists BAR1, the clocks and the ECC family — with "—" and its reason
    /// where unread — and an Intel iGPU lists RC6 but no BAR1/MIG/NVLink noise.
    #[test]
    fn vendor_rows_follow_the_source() {
        let nvidia = StaticInfo {
            backend: "nvidia".into(),
            ..bare_info()
        };
        let s = DynamicSample {
            bar1_used_bytes: Some(9 << 20),
            bar1_total_bytes: Some(16 << 30),
            graphics_clock_mhz: Some(1815),
            video_clock_mhz: Some(1785),
            ..Default::default()
        };
        let screen = render_panel(&nvidia, Some(&s), 72, 70);
        assert!(
            screen.contains("BAR1          9 MiB of 16.0 GiB"),
            "{screen}"
        );
        assert!(
            screen.contains("clocks        gfx 1815 · video 1785 MHz"),
            "{screen}"
        );
        assert!(screen.contains("ECC           —"), "{screen}");
        assert!(screen.contains("MIG           —"), "{screen}");
        assert!(screen.contains("ECC is off or not present"), "{screen}");
        let intel = StaticInfo {
            backend: "intel".into(),
            ..bare_info()
        };
        let s = DynamicSample {
            rc6_pct: Some(100.0),
            ..Default::default()
        };
        let screen = render_panel(&intel, Some(&s), 60, 70);
        assert!(screen.contains("RC6           100% asleep"), "{screen}");
        for absent in ["BAR1", "MIG", "NVLink", "GTT"] {
            assert!(!screen.contains(absent), "{absent}:\n{screen}");
        }
    }

    /// Replay shows what the recording kept at the cursor (schema v5) — and nothing at
    /// all for a bucket without those readings (a pre-v5 file), never zeros.
    #[test]
    fn replay_shows_the_recorded_vendor_maxima_only_when_recorded() {
        let info = bare_info();
        let draw = |x: Option<&SampleExtras>| {
            let mut t = Terminal::new(TestBackend::new(60, 40)).unwrap();
            t.draw(|f| {
                render_info(
                    f,
                    f.area(),
                    &info,
                    None,
                    x,
                    Freshness::Replay,
                    Default::default(),
                );
            })
            .unwrap();
            t.backend().to_string()
        };
        let x = SampleExtras {
            ecc_uncorr_max: Some(5),
            bar1_used_max: Some(41 << 20),
            ..Default::default()
        };
        let screen = draw(Some(&x));
        assert!(screen.contains("recorded at the cursor"), "{screen}");
        assert!(screen.contains("uncorr 5 · corr —"), "{screen}");
        assert!(screen.contains("BAR1 peak     41 MiB"), "{screen}");
        assert!(!screen.contains("GTT"), "{screen}");
        // Identity first: the recorded block follows the static facts.
        assert!(
            screen.find("backend").unwrap() < screen.find("recorded at").unwrap(),
            "{screen}"
        );
        let screen = draw(Some(&SampleExtras::default()));
        assert!(!screen.contains("recorded at"), "{screen}");
    }

    /// Frozen values are dimmed so they cannot pass for live ones at a glance.
    #[test]
    fn frozen_values_are_dimmed() {
        use ratatui::style::Modifier;
        let info = bare_info();
        let s = DynamicSample {
            temp_c: Some(71.0),
            ..Default::default()
        };
        let dimmed = |fresh: Freshness| {
            let mut t = Terminal::new(TestBackend::new(46, 30)).unwrap();
            t.draw(|f| {
                render_info(
                    f,
                    f.area(),
                    &info,
                    Some(&s),
                    None,
                    fresh,
                    Default::default(),
                );
            })
            .unwrap();
            let buf = t.backend().buffer().clone();
            let (x, y) = (0..buf.area.height)
                .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
                .find(|&(x, y)| buf[(x, y)].symbol() == "7" && buf[(x + 1, y)].symbol() == "1")
                .expect("71°C drawn");
            buf[(x, y)].modifier.contains(Modifier::DIM)
        };
        assert!(!dimmed(Freshness::Current));
        assert!(dimmed(Freshness::Lost(1)));
        assert!(dimmed(Freshness::Stopped));
        assert!(dimmed(Freshness::Paused));
    }
}
