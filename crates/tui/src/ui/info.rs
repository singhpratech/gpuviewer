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
//! the device's static facts only: the live-only readings are not in the recording, and
//! showing the present's values beside a past cursor would mix two times.
//!
//! Staleness ([`Freshness`]): when the device is LOST, collection STOPPED, or the user
//! PAUSED, the latest sample is the last good one, not the present — the title says so
//! (the same STALE/LOST words the charts and process pane use) and every live reading is
//! dimmed. The tag lives on the panel itself because on a narrow terminal the panel takes
//! the chart column and the charts' own STALE tag is not drawn at all.

use gpuviewer_core::{fmt_bytes, DynamicSample, StaticInfo};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;

/// Width of the info panel when it sits beside the charts.
const PANEL_W: u16 = 46;
/// The chart column must be at least this wide to keep the charts next to the panel.
const SIDE_BY_SIDE_MIN_W: u16 = PANEL_W + 50;
/// Label column width.
const LABEL_W: usize = 12;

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
    /// Replay: the live readings are not shown at all (they are not recorded).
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

    /// The panel title, carrying the staleness words where the eye lands.
    fn title(self) -> String {
        match self {
            Freshness::Current => " info (i close) ".into(),
            Freshness::Replay => " info — REPLAY: static facts only (i close) ".into(),
            Freshness::Paused => " info — PAUSED: frozen readings (i close) ".into(),
            Freshness::Lost(at) => format!(
                " info — STALE · LOST since {} (i close) ",
                super::fmt_clock(at)
            ),
            Freshness::Stopped => " info — STALE: collection stopped (i close) ".into(),
        }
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

/// Greedy word wrap to `width` columns (by chars — the panel text is ASCII-ish prose).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let need = if cur.is_empty() { 0 } else { 1 } + word.chars().count();
        if !cur.is_empty() && cur.chars().count() + need > width {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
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
        "edge {} · jct {} · mem {}",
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
        row(
            "ECC uncorr.",
            dash(s.and_then(|s| s.ecc_uncorrected), |n| n.to_string()),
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
    // Why each "—" above is a dash: the source's structural reason, grouped. A dash
    // with no reason reads as a broken device; this says which absences are normal.
    if let Some(s) = s {
        for (k, (why, metrics)) in gpuviewer_core::absence::absent_grouped(&info.backend, s)
            .into_iter()
            .enumerate()
        {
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

/// Draw the panel. [`Freshness::Replay`] hides the live readings (they are not recorded)
/// and says so; a frozen freshness (paused/lost/stopped) tags the title and dims them.
pub(super) fn render_info(
    f: &mut Frame,
    area: Rect,
    info: &StaticInfo,
    sample: Option<&DynamicSample>,
    fresh: Freshness,
) {
    let replay = fresh == Freshness::Replay;
    let block = Block::default()
        .borders(Borders::ALL)
        .title(Line::styled(fresh.title(), fresh.title_style()));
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
    // A clipped list says how much it hides.
    let h = inner.height as usize;
    if lines.len() > h && h > 0 {
        let hidden = lines.len() - (h - 1);
        lines.truncate(h - 1);
        lines.push(Line::styled(
            format!("+{hidden} more (taller terminal)"),
            Style::default().fg(Color::DarkGray),
        ));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpuviewer_core::{DeviceId, DynamicSample, StaticInfo, Vendor};
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::Terminal;

    use super::{fmt_pcie, render_info, split_for_info, Freshness};
    use crate::app::{App, KeyOutcome};
    use crate::collector::test_collector;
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
        }
    }

    fn render_panel(info: &StaticInfo, s: Option<&DynamicSample>, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_info(f, f.area(), info, s, Freshness::Current))
            .unwrap();
        t.backend().to_string()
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
            assert!(screen.contains("ECC uncorr."), "{screen}");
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
        let screen = render_panel(&info, Some(&s), 60, 60);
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
            source_caveat: Some("unified-memory working-set budget, not VRAM".into()),
            process_hint: Some("your processes only".into()),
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
        let screen = render_panel(&info, Some(&s), 46, 30);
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
        // An observed zero is a real zero.
        assert!(screen.contains("ECC uncorr. 0"), "{screen}");

        // Too short: the cut is counted.
        let short = render_panel(&info, Some(&s), 46, 8);
        assert!(short.contains("more (taller terminal)"), "{short}");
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

        // Esc closes an open panel instead of quitting; with it closed Esc quits again.
        app.handle_key(KeyCode::Char('i'));
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert!(!app.info_open);
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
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
            t.draw(|f| render_info(f, f.area(), &info, Some(&s), fresh))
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
