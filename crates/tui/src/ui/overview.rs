//! The multi-GPU overview ('o', live only): one card per device — vendor-colored name,
//! util and VRAM bars, temp, power/limit, fan, SM clock, process count, LOST/STALE status
//! and the inline "why" badge, then a history line of util and VRAM sparklines over the
//! last 5 minutes (time-bucketed: a gap is a hole, never a zero) — under a host line (CPU
//! %, RAM used/total). Enter opens the highlighted GPU on the dashboard.
//!
//! Also home of [`why_badge`], the short cause shown next to a device's numbers (here, and
//! beside the selected tab). Its rules follow the two-tier event contract: an observed
//! throttle bit is a FACT and reads plainly ("THERMAL THROTTLE"); anything inferred
//! carries "(likely)" and is only shown while the inference's premise still holds in the
//! latest sample; an unobservable source (`throttle: None`) gets no badge at all — never an
//! implied all-clear, never an invented cause.
//!
//! Honesty rules for the cards: a `None` metric renders "—" with an EMPTY bar slot (an
//! empty bar next to "—" reads as "unknown", a bar at zero would read as "idle"); the VRAM
//! bar only draws against a reported total (no fabricated scale); a device list longer
//! than the screen scrolls with "+N more above/below" markers, never a silent cut.

use gpuviewer_core::session::{verdict, DeviceFacts, VerdictKind};
use gpuviewer_core::{fmt_bytes, DynamicSample, Event, StaticInfo};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};
use ratatui::Frame;
use std::sync::atomic::Ordering;

use super::footer::{render_footer, with_hints};
use super::{fmt_clock, vendor_color};
use crate::app::App;
use crate::collector::Shared;

/// Width of the text bars in the overview cards.
const BAR_W: usize = 10;
/// Inner width at which a card's metrics fit on one line; narrower terminals get two.
const TWO_LINE_CARD_MIN_W: u16 = 112;
/// The history line's window: the last 5 minutes of the RAM ring, time-bucketed.
const HISTORY_SPAN_MS: u64 = 300_000;

/// How a "why" badge is painted — the label's own confidence tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BadgeKind {
    /// Read straight off the driver (a throttle bit): plain, loud.
    Fact,
    /// An inference narrated by the event engine whose premise still holds: always
    /// carries "(likely)" in its text.
    Likely,
    /// The collector's own observed state (low-power cadence): informational.
    Idle,
}

/// One short cause next to a device's numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WhyBadge {
    pub text: String,
    pub kind: BadgeKind,
}

impl WhyBadge {
    pub(crate) fn style(&self) -> Style {
        match self.kind {
            BadgeKind::Fact => Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            BadgeKind::Likely => Style::default().fg(Color::Yellow),
            BadgeKind::Idle => Style::default().fg(Color::DarkGray),
        }
    }
}

/// The short "why" for one device, from its latest sample and the recent event log.
///
/// Priority: observed throttle bits (fact) → inferences still holding (likely: hang,
/// PCIe generation, VRAM pressure, CPU-bound) → low-power cadence → nothing.
///
/// * `sample: None` (no reading yet, or a lost device) → no badge: there is nothing to
///   explain, and the status column already says why.
/// * `throttle: None` means the source cannot observe throttling — it yields NO throttle
///   badge (unobservable is not "not throttling", and not "throttling" either).
/// * A "likely" badge needs BOTH a narrated event for this device within
///   [`gpuviewer_core::session::WHY_EVENT_WINDOW_MS`] AND the premise still visible in `sample` (e.g. the link
///   still below its max generation) — a stale narration never labels a recovered device.
/// * `low_power`: the collector has stretched its cadence because every device read idle
///   (a fact about the collector, not an inference about the workload).
pub(crate) fn why_badge(
    sample: Option<&DynamicSample>,
    info: &StaticInfo,
    events: &[Event],
    now_ms: u64,
    low_power: bool,
) -> Option<WhyBadge> {
    let s = sample?;
    // The verdict (ranking, premises, event window) is shared with the GUI's card badge
    // and banner: `core::session::why`.
    let v = verdict(
        s,
        DeviceFacts {
            id: &info.id,
            pcie_max_gen: info.pcie_max_gen,
            mem_total_bytes: info.mem_total_bytes,
        },
        events,
        now_ms,
        low_power,
    )?;
    let kind = match v.kind {
        VerdictKind::Throttle => BadgeKind::Fact,
        VerdictKind::IdleBackoff => BadgeKind::Idle,
        _ => BadgeKind::Likely,
    };
    Some(WhyBadge {
        text: v.badge,
        kind,
    })
}

/// [`why_badge`] for device `i` of the live state.
pub(crate) fn live_badge(shared: &Shared, i: usize, now_ms: u64) -> Option<WhyBadge> {
    let info = shared.infos.get(i)?;
    if shared.lost.get(i).copied().flatten().is_some() || shared.stopped.is_some() {
        // Frozen data explains nothing about the present.
        return None;
    }
    // The shared rule (`session::low_power_cadence`) the GUI's banner applies too.
    let low_power = gpuviewer_core::session::low_power_cadence(
        shared.effective_interval_ms.load(Ordering::Relaxed),
        shared.interval_ms,
    );
    why_badge(
        shared.latest.get(i).and_then(Option::as_ref),
        info,
        shared.history.events(),
        now_ms,
        low_power,
    )
}

/// The `[start, end)` slice of `n` cards that fits `inner_h` rows at `card_h` rows each,
/// keeping `sel` visible. When everything fits there are no marker rows; otherwise one
/// row is reserved at each end for the "+N more" markers.
pub(super) fn visible_cards(n: usize, sel: usize, inner_h: usize, card_h: usize) -> (usize, usize) {
    if n == 0 {
        return (0, 0);
    }
    let card_h = card_h.max(1);
    if n * card_h <= inner_h {
        return (0, n);
    }
    let cap = (inner_h.saturating_sub(2) / card_h).max(1);
    let sel = sel.min(n - 1);
    let start = (sel + 1).saturating_sub(cap).min(n - cap.min(n));
    (start, (start + cap).min(n))
}

/// A `BAR_W`-cell text bar, or blank cells when there is no ratio to draw.
fn bar(ratio: Option<f64>, color: Color) -> Vec<Span<'static>> {
    match ratio {
        Some(r) => {
            let full = ((r.clamp(0.0, 1.0) * BAR_W as f64).round() as usize).min(BAR_W);
            vec![
                Span::styled("█".repeat(full), Style::default().fg(color)),
                Span::styled(
                    "░".repeat(BAR_W - full),
                    Style::default().fg(Color::DarkGray),
                ),
            ]
        }
        None => vec![Span::raw(" ".repeat(BAR_W))],
    }
}

/// Time-bucket `samples` into `cols` columns over `[now - span, now)`: each column is
/// the mean of the values `f` observed in it, `None` where nothing was observed — so a
/// collection gap or an unreadable metric renders as a hole, never as a zero bar.
pub(super) fn history_columns(
    samples: &[&DynamicSample],
    now_ms: u64,
    span_ms: u64,
    cols: usize,
    f: impl Fn(&DynamicSample) -> Option<f64>,
) -> Vec<Option<f64>> {
    let mut sum = vec![0.0; cols];
    let mut n = vec![0u32; cols];
    let from = now_ms.saturating_sub(span_ms);
    if cols == 0 || span_ms == 0 {
        return Vec::new();
    }
    for s in samples {
        if s.ts_ms < from || s.ts_ms >= now_ms.saturating_add(1) {
            continue;
        }
        let c = (((s.ts_ms - from) as u128 * cols as u128) / span_ms as u128) as usize;
        let c = c.min(cols - 1);
        if let Some(v) = f(s).filter(|v| v.is_finite()) {
            sum[c] += v;
            n[c] += 1;
        }
    }
    (0..cols)
        .map(|c| (n[c] > 0).then(|| sum[c] / n[c] as f64))
        .collect()
}

/// The card's history line: util and VRAM sparklines over the last 5 minutes. VRAM
/// draws only against a reported total (no fabricated scale), like its bar.
fn history_line(
    info: &StaticInfo,
    samples: &[&DynamicSample],
    now_ms: u64,
    width: u16,
    shared_ram: bool,
) -> Vec<Span<'static>> {
    // indent 5 + "util " 5 + "   vram " 8 + "   last 5m" 10 = 28 cells of labels.
    let w = (usize::from(width).saturating_sub(28) / 2).clamp(4, 60);
    let util = history_columns(samples, now_ms, HISTORY_SPAN_MS, w, |s| {
        s.util_pct.map(f64::from)
    });
    let mut v = vec![
        Span::raw("     "),
        dim("util "),
        Span::styled(
            format!("{:<w$}", super::procs::sparkline(&util, w, 100.0)),
            Style::default().fg(Color::Cyan),
        ),
        dim("   vram "),
    ];
    match info.mem_total_bytes.filter(|t| *t > 0) {
        Some(total) => {
            let vram = history_columns(samples, now_ms, HISTORY_SPAN_MS, w, |s| {
                s.mem_used_bytes.map(|b| b as f64)
            });
            v.push(Span::styled(
                format!("{:<w$}", super::procs::sparkline(&vram, w, total as f64)),
                Style::default().fg(Color::Magenta),
            ));
        }
        // An iGPU has no VRAM to chart: say so, rather than "no total reported" (which
        // reads as a reading that failed).
        None if shared_ram => v.push(dim(format!("{:<w$}", "— iGPU: shares system RAM"))),
        None => v.push(dim(format!("{:<w$}", "— no total reported"))),
    }
    v.push(dim("   last 5m"));
    v
}

fn dim(s: impl Into<String>) -> Span<'static> {
    Span::styled(s.into(), Style::default().fg(Color::DarkGray))
}

/// The device's VRAM is absent because it is an integrated GPU sharing system RAM (the
/// backend's observed cause) — not a reading that failed or a total never reported.
fn shares_system_ram(info: &StaticInfo, s: Option<&DynamicSample>) -> bool {
    info.mem_total_bytes.is_none()
        && s.is_some_and(|s| {
            s.mem_used_bytes.is_none()
                && s.absence_cause("mem_used_bytes")
                    == Some(gpuviewer_core::absence::cause::INTEGRATED)
        })
}

/// The fields of one card's metric lines: (util+vram spans, rest spans).
fn card_metrics(
    info: &StaticInfo,
    s: Option<&DynamicSample>,
    procs: usize,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let util = s.and_then(|s| s.util_pct);
    let mut a = vec![dim("util ")];
    a.extend(bar(util.map(|u| u as f64 / 100.0), Color::Cyan));
    a.push(Span::raw(match util {
        Some(u) => format!(" {u:>3.0}%"),
        None => "    —".into(),
    }));

    let used = s.and_then(|s| s.mem_used_bytes);
    let total = info.mem_total_bytes.filter(|t| *t > 0);
    a.push(dim("   vram "));
    if shares_system_ram(info, s) {
        // "— / ?" read as two failed readings; an iGPU simply has no VRAM of its own.
        a.extend(bar(None, Color::Magenta));
        a.push(dim(" iGPU: shares system RAM"));
    } else {
        // No reported total = no scale: the bar stays empty rather than inventing one.
        a.extend(bar(
            used.zip(total).map(|(u, t)| u as f64 / t as f64),
            Color::Magenta,
        ));
        a.push(Span::raw(format!(
            " {} / {}",
            used.map(fmt_bytes).unwrap_or_else(|| "—".into()),
            total.map(fmt_bytes).unwrap_or_else(|| "?".into())
        )));
    }

    let temp = s
        .and_then(|s| s.temp_c)
        .map(|t| format!("{t:.0}°C"))
        .unwrap_or_else(|| "—".into());
    let power_now = s.and_then(|s| s.power_mw);
    let limit = s.and_then(|s| s.power_limit_mw).or(info.power_limit_mw);
    let power = match (power_now, limit) {
        (Some(p), Some(l)) => format!("{:.0} / {:.0} W", p as f64 / 1000.0, l as f64 / 1000.0),
        (Some(p), None) => format!("{:.0} W", p as f64 / 1000.0),
        (None, Some(l)) => format!("— / {:.0} W", l as f64 / 1000.0),
        (None, None) => "—".into(),
    };
    let fan = match (s.and_then(|s| s.fan_pct), s.and_then(|s| s.fan_rpm)) {
        (Some(p), _) => format!("{p:.0}%"),
        (None, Some(r)) => format!("{r} rpm"),
        (None, None) => "—".into(),
    };
    let clk = s
        .and_then(|s| s.sm_clock_mhz)
        .map(|c| format!("{c} MHz"))
        .unwrap_or_else(|| "—".into());
    // A process hint means the list is known to be partial (privilege wall, WSL2, macOS):
    // the count is flagged so it never reads as the whole story.
    let partial = if info.process_hint.is_some() { "*" } else { "" };
    // Before the first reading the empty list means "not collected yet", not "none".
    let procs = match s {
        Some(_) => format!("{procs}{partial}"),
        None => "—".into(),
    };
    let b = vec![
        dim("temp "),
        Span::raw(temp),
        dim("   power "),
        Span::raw(power),
        dim("   fan "),
        Span::raw(fan),
        dim("   clock "),
        Span::raw(clk),
        dim("   procs "),
        Span::raw(procs),
    ];
    (a, b)
}

/// The full-screen multi-GPU overview.
pub(super) fn render_overview(f: &mut Frame, app: &App, shared: &Shared) {
    let [host_a, list_a, footer_a] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(f.area());

    // Host line: whole-machine CPU and RAM; "—" when the host could not be read.
    let host = shared.host.as_ref();
    let cpu = host
        .and_then(|h| h.cpu_pct)
        .map(|c| format!("{c:.0}%"))
        .unwrap_or_else(|| "—".into());
    let ram = match host.map(|h| (h.mem_used_bytes, h.mem_total_bytes)) {
        Some((Some(u), Some(t))) => format!("{} / {}", fmt_bytes(u), fmt_bytes(t)),
        Some((Some(u), None)) => format!("{} / ?", fmt_bytes(u)),
        Some((None, Some(t))) => format!("— / {}", fmt_bytes(t)),
        _ => "—".into(),
    };
    let paused = if app.paused() { "   PAUSED" } else { "" };
    f.render_widget(
        Line::from(vec![
            Span::styled(" HOST ", Style::default().add_modifier(Modifier::BOLD)),
            dim(" cpu "),
            Span::raw(cpu),
            dim("   ram "),
            Span::raw(ram),
            Span::styled(paused, Style::default().fg(Color::Yellow)),
        ]),
        host_a,
    );

    let n = shared.infos.len();
    let partial_note = if shared.infos.iter().any(|i| i.process_hint.is_some()) {
        " · * process list partial — open the GPU for why "
    } else {
        ""
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(
            " OVERVIEW — live · {n} GPU{} ",
            if n == 1 { "" } else { "s" }
        ))
        .title_bottom(dim(partial_note));
    let inner = block.inner(list_a);
    f.render_widget(block, list_a);

    // Head, metrics (one line when wide, two when narrow), then the history line.
    let card_h = if inner.width >= TWO_LINE_CARD_MIN_W {
        3
    } else {
        4
    };
    let (start, end) = visible_cards(n, app.selected, inner.height as usize, card_h);
    let scrolling = start > 0 || end < n;
    let now = app.now();

    let mut lines: Vec<Line> = Vec::new();
    if scrolling {
        lines.push(if start > 0 {
            Line::from(dim(format!("  ↑ +{start} more above")))
        } else {
            Line::from("")
        });
    }
    for i in start..end {
        let info = &shared.infos[i];
        let s = shared.latest.get(i).and_then(Option::as_ref);
        let selected = i == app.selected;
        let mut head = vec![
            Span::styled(
                if selected { "▶ " } else { "  " },
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {i} "),
                Style::default()
                    .fg(Color::Black)
                    .bg(vendor_color(info.vendor)),
            ),
            Span::styled(
                format!(" {} ", info.name),
                Style::default()
                    .fg(vendor_color(info.vendor))
                    .add_modifier(if selected {
                        Modifier::BOLD | Modifier::UNDERLINED
                    } else {
                        Modifier::BOLD
                    }),
            ),
        ];
        let red = Style::default().fg(Color::Red).add_modifier(Modifier::BOLD);
        if let Some(at) = shared.lost.get(i).copied().flatten() {
            head.push(Span::styled(format!(" LOST since {} ", fmt_clock(at)), red));
        } else if shared.stopped.is_some() {
            head.push(Span::styled(" STALE — collection stopped ", red));
        } else if s.is_none() {
            head.push(dim(" no data yet "));
        }
        if let Some(b) = live_badge(shared, i, now) {
            head.push(Span::raw(" "));
            head.push(Span::styled(b.text.clone(), b.style()));
        }
        lines.push(Line::from(head));

        let procs = shared.processes.get(i).map_or(0, Vec::len);
        let (mut a, b) = card_metrics(info, s, procs);
        let indent = Span::raw("     ");
        if card_h == 3 {
            a.insert(0, indent);
            a.push(Span::raw("   "));
            a.extend(b);
            lines.push(Line::from(a));
        } else {
            a.insert(0, indent.clone());
            lines.push(Line::from(a));
            let mut b = b;
            b.insert(0, indent);
            lines.push(Line::from(b));
        }
        let ring: Vec<&DynamicSample> = shared
            .history
            .device(&info.id)
            .map(|h| h.iter().collect())
            .unwrap_or_default();
        let shared_ram = shares_system_ram(info, s);
        lines.push(Line::from(history_line(
            info,
            &ring,
            now,
            inner.width,
            shared_ram,
        )));
    }
    if scrolling && end < n {
        // Pad to the bottom row so the marker sits on the frame's last inner line.
        let target = inner.height.saturating_sub(1) as usize;
        while lines.len() < target {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(dim(format!("  ↓ +{} more below", n - end))));
    }
    f.render_widget(Paragraph::new(lines), inner);

    // A dead collector outranks the key hints (the shared footer owns that banner).
    if shared.stopped.is_some() {
        render_footer(f, footer_a, app, shared);
        return;
    }
    // State first, then whole key hints as they fit: at 80 columns the hints once
    // pushed "(mock data)" off the line and cut "p pause" to "p pau".
    f.render_widget(
        Line::from(overview_footer(shared.mock, usize::from(footer_a.width)))
            .style(Style::default().fg(Color::DarkGray)),
        footer_a,
    );
}

/// The overview's footer at `width` columns: the honesty label never truncates, the key
/// hints are whole or absent.
fn overview_footer(mock: bool, width: usize) -> String {
    let mock_tag = if mock { " (mock data)" } else { "" };
    with_hints(
        &format!(" OVERVIEW{mock_tag}"),
        "o/esc dashboard · ↑↓/ws select · enter open · q quit · 0-9 jump to GPU · p pause",
        width,
    )
}

/// Height the overview needs per device at `width` — exposed for tests.
#[cfg(test)]
fn card_height(width: u16) -> usize {
    if width.saturating_sub(2) >= TWO_LINE_CARD_MIN_W {
        3
    } else {
        4
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use gpuviewer_core::{
        Confidence, DeviceId, DynamicSample, Event, EventKind, HostSample, Severity, StaticInfo,
        ThrottleReasons, Vendor,
    };
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::Terminal;

    use super::{card_height, card_metrics, history_line, visible_cards, why_badge, BadgeKind};
    use crate::app::{App, KeyOutcome, Mode};
    use crate::collector::{test_collector, Collector, Shared};

    const NOW: u64 = 1_000_000_000_000;

    /// Found by the 80×24 goldens (checklist 1.5): the overview's footer put its key
    /// hints before "(mock data)", so 80 columns cut the honesty label off and left
    /// "p pau". The label now leads and the hints are whole or absent, at any width.
    #[test]
    fn overview_footer_keeps_the_mock_label_and_whole_hints() {
        for width in 0..=120usize {
            let f = super::overview_footer(true, width);
            assert!(f.starts_with(" OVERVIEW (mock data)"), "{width}: {f}");
            for seg in f.split(" · ").skip(1) {
                assert!(
                    [
                        "o/esc dashboard",
                        "↑↓/ws select",
                        "enter open",
                        "q quit",
                        "0-9 jump to GPU",
                        "p pause"
                    ]
                    .contains(&seg),
                    "{width}: cut hint {seg:?} in {f}"
                );
            }
            if width >= 21 {
                assert!(f.chars().count() <= width, "{width}: {f}");
            }
        }
        let wide = super::overview_footer(false, 200);
        assert!(!wide.contains("mock"), "{wide}");
        assert!(wide.contains("p pause"), "{wide}");
        assert!(super::overview_footer(true, 80).contains("q quit"));
    }

    fn info(i: usize) -> StaticInfo {
        StaticInfo {
            id: DeviceId(format!("0000:{:02x}:00.0", i + 1)),
            vendor: if i.is_multiple_of(2) {
                Vendor::Nvidia
            } else {
                Vendor::Amd
            },
            name: format!("Test GPU {i}"),
            backend: "test".into(),
            mem_total_bytes: Some(24 << 30),
            power_limit_mw: Some(450_000),
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            driver_version: None,
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: Some(4),
            pcie_max_width: Some(16),
            limits: Default::default(),
        }
    }

    fn sample(util: f32) -> DynamicSample {
        DynamicSample {
            ts_ms: NOW,
            util_pct: Some(util),
            mem_used_bytes: Some(4 << 30),
            throttle: Some(ThrottleReasons::default()),
            pcie_gen: Some(4),
            pcie_width: Some(16),
            ..Default::default()
        }
    }

    fn event(kind: EventKind, dev: &DeviceId, ts_ms: u64) -> Event {
        Event {
            ts_ms,
            device: dev.clone(),
            kind,
            severity: Severity::Warning,
            confidence: Confidence::Likely,
            title: "t".into(),
            evidence: "e".into(),
        }
    }

    fn text(b: Option<super::WhyBadge>) -> Option<String> {
        b.map(|b| b.text)
    }

    /// Cycle-3 regression: an iGPU's card read "vram — / ?" and its history "— no total
    /// reported", as if two readings had failed. With the backend's observed cause
    /// (integrated: shares system RAM) the card says that instead; a discrete card whose
    /// total is merely unreported keeps the honest "?".
    #[test]
    fn igpu_card_says_it_shares_system_ram() {
        let text = |v: Vec<ratatui::text::Span<'static>>| -> String {
            v.iter().map(|s| s.content.as_ref()).collect()
        };
        let igpu = StaticInfo {
            mem_total_bytes: None,
            ..info(0)
        };
        let mut s = DynamicSample {
            mem_used_bytes: None,
            ..sample(5.0)
        };
        s.note_absent("mem_used_bytes", gpuviewer_core::absence::cause::INTEGRATED);
        let (a, _) = card_metrics(&igpu, Some(&s), 0);
        let a = text(a);
        assert!(a.contains("iGPU: shares system RAM"), "{a}");
        assert!(!a.contains('?'), "{a}");
        let h = text(history_line(&igpu, &[&s], NOW, 100, true));
        assert!(
            h.contains("shares system RAM") && !h.contains("no total"),
            "{h}"
        );
        // No such cause: the unreported total stays "?" — not explained away.
        let plain = DynamicSample {
            mem_used_bytes: None,
            ..sample(5.0)
        };
        let (a, _) = card_metrics(&igpu, Some(&plain), 0);
        assert!(text(a).contains("— / ?"));
    }

    /// A badge's "still holds now" premise flips exactly at the event engine's own
    /// threshold (shared through `core::session`), so the badge and the narration it
    /// summarizes cannot drift apart when a constant in events.rs moves.
    #[test]
    fn badge_premises_flip_at_the_event_thresholds() {
        use gpuviewer_core::session::{HANG_DEVICE_UTIL_PCT, SPILLOVER_MAX_MEAN_UTIL_PCT};
        let inf = info(0);
        let dev = inf.id.clone();
        let hang = [event(EventKind::HangSuspected, &dev, NOW - 1_000)];
        let at = sample(HANG_DEVICE_UTIL_PCT);
        let above = sample(HANG_DEVICE_UTIL_PCT + 0.5);
        assert!(why_badge(Some(&at), &inf, &hang, NOW, false).is_some());
        assert_eq!(why_badge(Some(&above), &inf, &hang, NOW, false), None);

        let cpu = [event(EventKind::CpuSpillover, &dev, NOW - 1_000)];
        let edge = SPILLOVER_MAX_MEAN_UTIL_PCT as f32;
        assert!(why_badge(Some(&sample(edge - 0.5)), &inf, &cpu, NOW, false).is_some());
        assert_eq!(why_badge(Some(&sample(edge)), &inf, &cpu, NOW, false), None);
    }

    /// The badge table: facts plain, inferences "(likely)" and only while their premise
    /// still holds, an unobservable source never badged, idle cadence last.
    #[test]
    fn why_badge_table() {
        let inf = info(0);
        let dev = inf.id.clone();
        let throttled = |t: ThrottleReasons| DynamicSample {
            throttle: Some(t),
            ..sample(90.0)
        };

        // No sample: nothing to explain.
        assert_eq!(why_badge(None, &inf, &[], NOW, true), None);
        // Observed quiet, not backed off: no badge.
        assert_eq!(why_badge(Some(&sample(90.0)), &inf, &[], NOW, false), None);

        // Facts, each bit alone.
        let cases = [
            (
                ThrottleReasons {
                    thermal: true,
                    ..Default::default()
                },
                "THERMAL THROTTLE",
            ),
            (
                ThrottleReasons {
                    power_cap: true,
                    ..Default::default()
                },
                "POWER CAP",
            ),
            (
                ThrottleReasons {
                    hw_slowdown: true,
                    ..Default::default()
                },
                "HW SLOWDOWN",
            ),
            (
                ThrottleReasons {
                    sync_boost: true,
                    ..Default::default()
                },
                "SYNC BOOST",
            ),
            (
                ThrottleReasons {
                    other: true,
                    ..Default::default()
                },
                "THROTTLE (other)",
            ),
        ];
        for (t, want) in cases {
            let b = why_badge(Some(&throttled(t)), &inf, &[], NOW, true).unwrap();
            assert_eq!(b.text, want);
            assert_eq!(b.kind, BadgeKind::Fact, "{want} is a fact");
            assert!(!b.text.contains("likely"), "facts read plainly: {want}");
        }
        // Several bits: the loudest plus a count, never silently dropped.
        let both = ThrottleReasons {
            thermal: true,
            power_cap: true,
            ..Default::default()
        };
        assert_eq!(
            text(why_badge(Some(&throttled(both)), &inf, &[], NOW, false)).as_deref(),
            Some("THERMAL THROTTLE +1")
        );

        // Unobservable throttling: no throttle badge — and no fake all-clear either.
        let blind = DynamicSample {
            throttle: None,
            ..sample(90.0)
        };
        assert_eq!(why_badge(Some(&blind), &inf, &[], NOW, false), None);

        // PCIe: needs the narrated event AND the link still below its max generation.
        let slow_link = DynamicSample {
            pcie_gen: Some(3),
            pcie_width: Some(8),
            ..sample(90.0)
        };
        assert_eq!(
            why_badge(Some(&slow_link), &inf, &[], NOW, false),
            None,
            "a low gen without the sustained-load narration is no story (link power mgmt)"
        );
        let pcie_ev = [event(EventKind::PcieLinkDegraded, &dev, NOW - 60_000)];
        let b = why_badge(Some(&slow_link), &inf, &pcie_ev, NOW, false).unwrap();
        assert_eq!(b.text, "PCIe below max gen (likely)");
        assert_eq!(b.kind, BadgeKind::Likely);
        assert_eq!(
            why_badge(Some(&sample(90.0)), &inf, &pcie_ev, NOW, false),
            None,
            "the link recovered to its max gen: the old narration no longer explains it"
        );
        let old = [event(EventKind::PcieLinkDegraded, &dev, NOW - 3_600_000)];
        assert_eq!(why_badge(Some(&slow_link), &inf, &old, NOW, false), None);
        let other_dev = [event(
            EventKind::PcieLinkDegraded,
            &DeviceId("other".into()),
            NOW,
        )];
        assert_eq!(
            why_badge(Some(&slow_link), &inf, &other_dev, NOW, false),
            None,
            "another device's narration never badges this one"
        );
        // A width below max with gen at max is never judged.
        let narrow = DynamicSample {
            pcie_width: Some(8),
            ..sample(90.0)
        };
        assert_eq!(why_badge(Some(&narrow), &inf, &pcie_ev, NOW, false), None);

        // Hang: narrated and still idle.
        let hang = [event(EventKind::HangSuspected, &dev, NOW - 1_000)];
        assert_eq!(
            text(why_badge(Some(&sample(1.0)), &inf, &hang, NOW, false)).as_deref(),
            Some("HANG suspected (likely)")
        );
        assert_eq!(
            why_badge(Some(&sample(60.0)), &inf, &hang, NOW, false),
            None
        );

        // VRAM pressure: narrated and still ≥85% of the total.
        let full = DynamicSample {
            mem_used_bytes: Some(22 << 30),
            ..sample(90.0)
        };
        let vram = [event(EventKind::VramPressure, &dev, NOW - 1_000)];
        assert_eq!(
            text(why_badge(Some(&full), &inf, &vram, NOW, false)).as_deref(),
            Some("VRAM pressure (likely)")
        );
        assert_eq!(
            why_badge(Some(&sample(90.0)), &inf, &vram, NOW, false),
            None
        );

        // CPU-bound: narrated and the GPU still mostly idle.
        let cpu = [event(EventKind::CpuSpillover, &dev, NOW - 1_000)];
        assert_eq!(
            text(why_badge(Some(&sample(5.0)), &inf, &cpu, NOW, false)).as_deref(),
            Some("CPU-bound (likely)")
        );

        // Every inference badge says "likely".
        for evs in [&pcie_ev[..], &hang, &vram, &cpu] {
            for s in [&slow_link, &sample(1.0), &full, &sample(5.0)] {
                if let Some(b) = why_badge(Some(s), &inf, evs, NOW, false) {
                    assert!(b.text.ends_with("(likely)"), "{}", b.text);
                }
            }
        }

        // Low-power cadence: the fallback, and a throttle fact still outranks it.
        let idle = why_badge(Some(&sample(0.0)), &inf, &[], NOW, true).unwrap();
        assert_eq!(idle.text, "IDLE — low-power cadence");
        assert_eq!(idle.kind, BadgeKind::Idle);
        assert_eq!(
            text(why_badge(
                Some(&throttled(ThrottleReasons {
                    thermal: true,
                    ..Default::default()
                })),
                &inf,
                &[],
                NOW,
                true
            ))
            .as_deref(),
            Some("THERMAL THROTTLE")
        );
    }

    #[test]
    fn visible_cards_keeps_selection_in_view() {
        assert_eq!(visible_cards(0, 0, 20, 2), (0, 0));
        assert_eq!(visible_cards(3, 2, 20, 2), (0, 3), "all fit: no scrolling");
        // 9 cards × 3 rows into 14 rows: 4 per screen after the two marker rows.
        assert_eq!(visible_cards(9, 0, 14, 3), (0, 4));
        assert_eq!(visible_cards(9, 5, 14, 3), (2, 6));
        assert_eq!(visible_cards(9, 8, 14, 3), (5, 9));
        // Too short for even one card: still shows the selected one.
        assert_eq!(visible_cards(9, 4, 2, 3), (4, 5));
    }

    fn stationary(n: usize) -> Collector {
        Collector::stationary((0..n).map(info).collect(), None)
    }

    fn draw_at(app: &App, shared: &Arc<Mutex<Shared>>, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        terminal.backend().to_string()
    }

    fn open_overview(n: usize) -> (App, Arc<Mutex<Shared>>) {
        let collector = stationary(n);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        assert_eq!(app.handle_key(KeyCode::Char('o')), KeyOutcome::Continue);
        assert!(app.overview_active());
        (app, shared)
    }

    #[test]
    fn overview_renders_one_gpu_with_dashes_for_missing_data() {
        let (app, shared) = open_overview(1);
        let screen = draw_at(&app, &shared, 200, 40);
        assert!(screen.contains("OVERVIEW — live · 1 GPU "), "{screen}");
        assert!(screen.contains("Test GPU 0"), "{screen}");
        assert!(screen.contains("no data yet"), "{screen}");
        assert!(
            screen.contains("cpu —") && screen.contains("ram —"),
            "unread host reads —, never zero:\n{screen}"
        );
        assert!(!screen.contains("more below"), "{screen}");
        assert!(
            !screen.contains("0%"),
            "no sample must never read as 0%:\n{screen}"
        );
        assert!(!screen.contains("0 MHz"), "{screen}");
    }

    #[test]
    fn overview_renders_two_gpus_with_metrics_status_and_badge() {
        let (app, shared) = open_overview(2);
        {
            let mut sh = shared.lock().unwrap();
            sh.latest[0] = Some(DynamicSample {
                util_pct: Some(82.0),
                mem_used_bytes: Some(12 << 30),
                temp_c: Some(86.0),
                power_mw: Some(300_000),
                fan_pct: Some(45.0),
                sm_clock_mhz: Some(1800),
                throttle: Some(ThrottleReasons {
                    thermal: true,
                    ..Default::default()
                }),
                ..sample(82.0)
            });
            sh.lost[1] = Some(NOW);
            sh.host = Some(HostSample {
                ts_ms: NOW,
                cpu_pct: Some(37.0),
                mem_used_bytes: Some(12 << 30),
                mem_total_bytes: Some(64 << 30),
            });
            sh.processes[0] = vec![Default::default(), Default::default()];
        }
        let screen = draw_at(&app, &shared, 200, 40);
        assert!(screen.contains("2 GPUs"), "{screen}");
        assert!(screen.contains("82%"), "{screen}");
        assert!(screen.contains("12.0 GiB / 24.0 GiB"), "{screen}");
        assert!(screen.contains("86°C"), "{screen}");
        assert!(screen.contains("300 / 450 W"), "{screen}");
        assert!(screen.contains("fan 45%"), "{screen}");
        assert!(screen.contains("1800 MHz"), "{screen}");
        assert!(screen.contains("procs 2"), "{screen}");
        assert!(screen.contains("THERMAL THROTTLE"), "{screen}");
        assert!(screen.contains("LOST since"), "{screen}");
        assert!(screen.contains("cpu 37%"), "{screen}");
        assert!(screen.contains("12.0 GiB / 64.0 GiB"), "{screen}");
        // Narrow terminal: four-line cards, nothing hidden for two GPUs.
        let narrow = draw_at(&app, &shared, 80, 24);
        assert_eq!(card_height(80), 4);
        assert!(narrow.contains("Test GPU 1") && !narrow.contains("more below"));
    }

    /// Each card carries the device's recent history, not only bars: util and VRAM
    /// sparklines over the last 5 minutes of the ring.
    #[test]
    fn overview_cards_show_per_gpu_history_sparklines() {
        let (app, shared) = open_overview(2);
        let now = gpuviewer_core::now_ms();
        {
            let mut sh = shared.lock().unwrap();
            let id = sh.infos[0].id.clone();
            for k in 0..120u64 {
                let util = if k < 60 { 5.0 } else { 95.0 };
                let s = DynamicSample {
                    ts_ms: now - (119 - k) * 1000,
                    mem_used_bytes: Some(12 << 30),
                    ..sample(util)
                };
                sh.history.push_sample(&id, s.clone());
                sh.latest[0] = Some(s);
            }
        }
        let screen = draw_at(&app, &shared, 200, 40);
        assert!(screen.contains("last 5m"), "{screen}");
        let line = screen
            .lines()
            .find(|l| l.contains("last 5m") && l.contains('█'))
            .unwrap_or_else(|| panic!("GPU 0's history line shows the busy minute: {screen}"));
        assert!(line.contains('▁'), "…and the quiet one before it: {line}");
    }

    /// Time-bucketing: a stretch with no samples (or an unreadable metric) is a hole —
    /// `None` — never a zero; values average within a column.
    #[test]
    fn history_columns_leave_unobserved_time_blank() {
        let mk = |ts: u64, util: Option<f32>| DynamicSample {
            ts_ms: ts,
            util_pct: util,
            ..Default::default()
        };
        let samples = [
            mk(1_000, Some(10.0)),
            mk(1_500, Some(30.0)),
            mk(2_500, None),
            mk(3_500, Some(80.0)),
            mk(99_000, Some(1.0)), // outside the window: ignored
        ];
        let refs: Vec<&DynamicSample> = samples.iter().collect();
        let cols = super::history_columns(&refs, 4_000, 4_000, 4, |s| s.util_pct.map(f64::from));
        assert_eq!(cols, vec![None, Some(20.0), None, Some(80.0)]);
        assert!(super::history_columns(&refs, 4_000, 4_000, 0, |_| Some(1.0)).is_empty());
    }

    #[test]
    fn overview_nine_gpus_scrolls_with_more_markers() {
        let (mut app, shared) = open_overview(9);
        // Large terminal: all nine, no markers.
        let screen = draw_at(&app, &shared, 200, 40);
        assert!(screen.contains("9 GPUs"));
        for i in 0..9 {
            assert!(screen.contains(&format!("Test GPU {i}")), "{screen}");
        }
        assert!(!screen.contains("more"), "{screen}");

        // Small terminal: a marker counts what is hidden below.
        let small = draw_at(&app, &shared, 80, 16);
        assert!(
            small.contains("↓ +"),
            "hidden cards must be counted:\n{small}"
        );
        assert!(!small.contains("more above"));

        // Select the last: it scrolls into view, with a marker above.
        app.handle_key(KeyCode::Char('8'));
        let small = draw_at(&app, &shared, 80, 16);
        assert!(small.contains("Test GPU 8"), "{small}");
        assert!(small.contains("more above"), "{small}");
    }

    #[test]
    fn overview_keys_select_and_return_to_dashboard() {
        let (mut app, shared) = open_overview(3);
        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Down);
        assert_eq!(app.selected, 2, "Down clamps at the last row");
        app.handle_key(KeyCode::Char('k'));
        assert_eq!(app.selected, 1);
        assert_eq!(
            app.handle_key(KeyCode::Esc),
            KeyOutcome::Continue,
            "Esc closes the overview, never quits"
        );
        assert!(!app.overview_active());
        app.handle_key(KeyCode::Char('o'));
        app.handle_key(KeyCode::Up);
        assert_eq!(app.handle_key(KeyCode::Enter), KeyOutcome::Continue);
        assert!(
            !app.overview_active(),
            "Enter opens the GPU on the dashboard"
        );
        assert_eq!(app.selected, 0);
        let screen = draw_at(&app, &shared, 200, 40);
        assert!(!screen.contains("OVERVIEW"), "{screen}");
        app.handle_key(KeyCode::Char('o'));
        assert_eq!(app.handle_key(KeyCode::Char('q')), KeyOutcome::Quit);
    }

    #[test]
    fn overview_badges_low_power_cadence() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        app.handle_key(KeyCode::Char('o'));
        {
            let mut sh = shared.lock().unwrap();
            sh.latest[0] = Some(sample(0.0));
            sh.effective_interval_ms.store(5000, Ordering::Relaxed);
        }
        let screen = draw_at(&app, &shared, 200, 40);
        assert!(screen.contains("IDLE — low-power cadence"), "{screen}");
        assert!(screen.contains("(mock data)"), "{screen}");
    }

    /// Digits jump to the GPU with that index in live, replay and timeline; out-of-range
    /// digits are ignored.
    #[test]
    fn digit_keys_jump_in_every_mode() {
        let path = std::env::temp_dir().join(format!(
            "gpuviewer-overview-digits-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        drop(gpuviewer_history::SqliteStore::open(&path).unwrap());
        let collector = test_collector(Some(path.clone()));
        let mut app = App::new(collector);

        // Live (the mock has two devices: 0 and 1).
        app.handle_key(KeyCode::Char('1'));
        assert_eq!(app.selected, 1);
        app.handle_key(KeyCode::Char('7'));
        assert_eq!(app.selected, 1, "out of range is ignored");
        app.handle_key(KeyCode::Char('0'));
        assert_eq!(app.selected, 0);

        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Replay);
        app.handle_key(KeyCode::Char('1'));
        assert_eq!(app.selected, 1, "digits work in replay");
        app.handle_key(KeyCode::Char('9'));
        assert_eq!(app.selected, 1);

        app.handle_key(KeyCode::Char('t'));
        assert_eq!(app.mode, Mode::Timeline);
        app.handle_key(KeyCode::Char('0'));
        assert_eq!(app.selected, 0, "digits work in the timeline");
        app.handle_key(KeyCode::Char('5'));
        assert_eq!(app.selected, 0);

        // The overview is live-only: 'o' is inert elsewhere, and leaving live closes it.
        app.handle_key(KeyCode::Char('o'));
        assert!(!app.overview_active());
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.mode, Mode::Live);
        app.handle_key(KeyCode::Char('o'));
        app.handle_key(KeyCode::Char('1'));
        assert_eq!(app.selected, 1, "digits work inside the overview too");
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Replay);
        assert!(!app.overview_active());
        app.handle_key(KeyCode::Esc);
        assert!(
            !app.overview_active(),
            "returning to live does not reopen it"
        );

        let _ = std::fs::remove_file(&path);
        for ext in ["-wal", "-shm"] {
            let mut p = path.as_os_str().to_os_string();
            p.push(ext);
            let _ = std::fs::remove_file(p);
        }
    }
}
