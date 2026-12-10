//! Dashboard rendering: device tabs · charts · gauges · process table · the story feed.
//! Two modes share the layout: Live draws the RAM ring + latest tick, Replay draws the
//! cached rollup window around the cursor (see `app.rs`) — same panes, different source,
//! and every replay surface says so ("REPLAY") so recorded data is never mistaken for live.
//! The third mode, the timeline overview, swaps the panes for hour-scale strips with an
//! event lane (labeled "TIMELINE" with the same insistence).
//!
//! Module map: `tabs` (device strip), `charts` (live/replay util + VRAM charts and the
//! step/wave segment builders), `gauges` (power · temp · fan/clock row), `procs` (process
//! tables), `story` (event feeds), `timeline` (the overview mode), `footer` (key hints and
//! banners), `overview` (the 'o' multi-GPU screen and the inline "why" badge), `info`
//! (the 'i' device info panel), `help` (the `?` overlay). Shared formatting helpers live
//! here, plus the screen-size policy (too-small notice, compact layout), mouse
//! hit-testing, and the no-color pass.

mod charts;
mod footer;
mod gauges;
pub(crate) mod help;
mod info;
mod overview;
mod procs;
mod setup;
pub(crate) mod story;
mod tabs;
mod timeline;

use chrono::{Local, TimeZone};
use gpuviewer_core::{Severity, Vendor};
use gpuviewer_history::Tier;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Clear, Paragraph};
use ratatui::Frame;

use crate::app::{App, Focus};
use crate::collector::Shared;
use charts::{render_charts, render_charts_replay};
use footer::render_footer;
pub(crate) use procs::shown_proc_sorts;
use procs::{render_processes, render_processes_replay};
use story::{render_story, render_story_replay};
use tabs::render_tabs;
use timeline::render_timeline;
pub(crate) use timeline::timeline_strip_cols;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// "▸ " in the title of the pane the arrows act on (live and replay), "" elsewhere.
fn focus_mark(app: &App, pane: Focus) -> &'static str {
    if app.focus == pane {
        "▸ "
    } else {
        ""
    }
}

/// A bordered pane whose border is cyan + bold while it has focus (the title's "▸"
/// carries the same meaning without color).
fn pane_block(app: &App, pane: Focus) -> ratatui::widgets::Block<'static> {
    let block = ratatui::widgets::Block::default().borders(ratatui::widgets::Borders::ALL);
    if app.focus == pane {
        block.border_style(
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        block
    }
}

fn vendor_color(v: Vendor) -> Color {
    match v {
        Vendor::Nvidia => Color::Green,
        Vendor::Amd => Color::Red,
        Vendor::Intel => Color::Blue,
        Vendor::Apple => Color::White,
        Vendor::Unknown => Color::Gray,
    }
}

/// Below this size nothing renders but a "terminal too small" notice. 60 columns is the
/// narrowest the gauge row (three gauges of ~20 cells: "power 312/450 W") and the
/// footer's essential keys stay legible; 16 rows is tabs + footer + a 4-row story pane +
/// the 10 rows the chart column needs to plot anything at all (two bordered charts with
/// at least one data row each, plus the 3-row gauge strip). Below that the panes
/// collapse into bare borders that would read as "no data", which is a lie.
pub const MIN_W: u16 = 60;
pub const MIN_H: u16 = 16;
/// At or above this size the full dashboard layout applies; between [`MIN_W`]×[`MIN_H`]
/// and this, the compact layout (shorter story pane; side-by-side processes from 80
/// columns, stacked or hidden-with-a-note below that).
pub const FULL_W: u16 = 100;
pub const FULL_H: u16 = 30;
/// Narrowest width that keeps the process pane beside the charts in the compact layout.
const SIDE_BY_SIDE_W: u16 = 80;
/// Main-area height from which a narrow terminal stacks the process pane under the charts
/// instead of hiding it.
const STACK_MIN_H: u16 = 20;

/// Where the dashboard's panes go at a given frame size. `procs` is `None` when the
/// terminal is too narrow and short for a process pane; `note` is then the one-row strip
/// that says so (a hidden list must never pass for an empty one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DashLayout {
    pub tabs: Rect,
    pub charts: Rect,
    pub procs: Option<Rect>,
    pub note: Option<Rect>,
    pub story: Rect,
    pub footer: Rect,
}

pub(crate) fn dashboard_layout(area: Rect) -> DashLayout {
    if area.width >= FULL_W && area.height >= FULL_H {
        // The full layout — unchanged from 0.2 so every existing size keeps its panes.
        let [tabs, main, story, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(12),
            Constraint::Length(9),
            Constraint::Length(1),
        ])
        .areas(area);
        let [charts, procs] =
            Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)])
                .areas(main);
        return DashLayout {
            tabs,
            charts,
            procs: Some(procs),
            note: None,
            story,
            footer,
        };
    }
    // Compact: the story pane gives rows back first (2..7 visible events).
    let story_h = (area.height / 4).clamp(4, 9);
    let [tabs, main, story, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(10),
        Constraint::Length(story_h),
        Constraint::Length(1),
    ])
    .areas(area);
    let (charts, procs, note) = if area.width >= SIDE_BY_SIDE_W {
        let [c, p] = Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
            .areas(main);
        (c, Some(p), None)
    } else if main.height >= STACK_MIN_H {
        let [c, p] =
            Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(main);
        (c, Some(p), None)
    } else {
        let [c, n] = Layout::vertical([Constraint::Min(9), Constraint::Length(1)]).areas(main);
        (c, None, Some(n))
    };
    DashLayout {
        tabs,
        charts,
        procs,
        note,
        story,
        footer,
    }
}

pub fn render(f: &mut Frame, app: &App, shared: &Shared) {
    let area = f.area();
    if area.width < MIN_W || area.height < MIN_H {
        render_too_small(f, area);
    } else {
        render_screen(f, app, shared);
        setup::render_setup(f, app);
        // The help overlay draws last so it sits above every pane (and any other popup).
        if app.help_open {
            help::render_help(f, app);
        }
    }
    if !app.color {
        strip_color(f.buffer_mut());
    }
}

/// A short centered notice instead of a dashboard squeezed into illegibility. Three
/// short lines, not one long one: a 40-column terminal must still read the whole
/// message, including the size it needs and how to leave.
fn render_too_small(f: &mut Frame, area: Rect) {
    let lines = vec![
        Line::from("terminal too small"),
        Line::from(format!(
            "{}x{} — need ≥ {MIN_W}x{MIN_H}",
            area.width, area.height
        )),
        Line::from("q quits"),
    ];
    let h = (lines.len() as u16).min(area.height);
    let rect = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(h) / 2,
        width: area.width,
        height: h,
    };
    f.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(ratatui::widgets::Wrap { trim: true })
            .style(Style::default().add_modifier(Modifier::BOLD)),
        rect,
    );
}

fn render_screen(f: &mut Frame, app: &App, shared: &Shared) {
    // The timeline overview replaces the whole dashboard below the tabs; like
    // `replay_window()`, the accessor is `Some` only in its own mode.
    if let Some(w) = app.timeline_window() {
        render_timeline(f, app, shared, w);
        return;
    }
    // The multi-GPU overview ('o') is live-only and full-screen, like the timeline.
    if app.overview_active() {
        overview::render_overview(f, app, shared);
        return;
    }

    let lay = dashboard_layout(f.area());
    render_tabs(f, lay.tabs, app, shared);
    // The 'i' panel sits beside the charts, or takes their column when it is narrow.
    let (charts_a, info_a) = info::split_for_info(lay.charts, app.info_open);

    // `replay_window()` is `Some` only in replay mode, so a stale cache can never shadow
    // the live panes.
    let replay = app.replay_window();
    if let Some(info) = shared.infos.get(app.selected) {
        match replay {
            Some(w) => {
                render_charts_replay(f, charts_a, app, w, info);
                young_history(f, charts_a, app, w.recorded_since);
                if let Some(p) = lay.procs {
                    render_processes_replay(f, p, app, w, info);
                }
            }
            None => {
                render_charts(f, charts_a, app, shared, info);
                if let Some(p) = lay.procs {
                    render_processes(f, p, app, shared, info);
                }
            }
        }
        if let Some(a) = info_a {
            let sample = shared.latest.get(app.selected).and_then(Option::as_ref);
            let fresh = if replay.is_some() {
                info::Freshness::Replay
            } else {
                info::Freshness::live(shared, app.selected, app.paused())
            };
            // Replay: what the recording kept for the cursor's bucket (schema v5).
            let recorded = replay.and_then(|w| {
                let rows = w.samples.get(app.selected)?;
                let key = app.cursor_ms - app.cursor_ms % Tier::TenSec.width_ms();
                rows.iter().find(|r| r.bucket_ms == key).map(|r| r.extra)
            });
            let max = info::render_info(
                f,
                a,
                info,
                sample,
                recorded.as_ref(),
                fresh,
                info::Scroll {
                    offset: app.info_scroll,
                    focused: app.focus == Focus::Info,
                },
            );
            app.info_max_scroll.set(max);
        }
    }
    if let Some(n) = lay.note {
        f.render_widget(
            Line::from(" processes hidden at this size (need ≥80 cols or ≥29 rows)")
                .style(Style::default().fg(Color::DarkGray)),
            n,
        );
    }

    match replay {
        Some(w) => render_story_replay(f, lay.story, app, w),
        None => render_story(f, lay.story, app, shared),
    }
    render_footer(f, lay.footer, app, shared);
    // The process detail popup (Space) draws over every pane; only help sits above it.
    procs::render_proc_popup(f, app, shared);
    story::render_event_popup(f, app);
}

/// What a mouse position lands on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hit {
    /// A device tab, by index.
    Tab(usize),
    /// The story feed; `Some(index)` when the pointer is on an event row (the index
    /// `App::story_selected` uses in the current mode).
    Story(Option<usize>),
    /// The process pane; `Some(index into ProcRows::all)` on a row.
    Procs(Option<usize>),
    /// A timeline strip/lane column, as the timestamp the column owns.
    TimelineAt(u64),
    /// The `i` info panel.
    Info,
    Nothing,
}

/// Map a terminal cell to the pane drawn there, using the same layout functions the
/// renderer uses (so a click can never disagree with what is on screen).
pub(crate) fn hit_test(app: &App, shared: &Shared, area: Rect, x: u16, y: u16) -> Hit {
    let inside = |r: Rect| x >= r.x && x < r.right() && y >= r.y && y < r.bottom();
    if area.width < MIN_W || area.height < MIN_H || !inside(area) {
        return Hit::Nothing;
    }
    if let Some(w) = app.timeline_window() {
        if y == area.y {
            let strip = Rect { height: 1, ..area };
            return tabs::tab_at(app, shared, strip, x).map_or(Hit::Nothing, Hit::Tab);
        }
        // Strips and the event lane: every row below the tabs down to the lane (the
        // bottom three rows are lane, status, footer — the lane counts).
        let ncols = timeline_strip_cols(area.width) as u64;
        let col_x = x.saturating_sub(area.x + 1) as u64;
        if y < area.bottom().saturating_sub(2) && x > area.x && col_x < ncols {
            let span = w.to_ms.saturating_sub(w.from_ms).max(1);
            // Ceil, so the renderer's floor mapping lands back on this very column.
            let off = (col_x * span).div_ceil(ncols);
            return Hit::TimelineAt((w.from_ms + off).min(w.to_ms));
        }
        return Hit::Nothing;
    }
    // The full-screen overview has no tab strip or panes under the pointer.
    if app.overview_active() {
        return Hit::Nothing;
    }
    let lay = dashboard_layout(area);
    if let (_, Some(info_a)) = info::split_for_info(lay.charts, app.info_open) {
        if inside(info_a) {
            return Hit::Info;
        }
    }
    if inside(lay.tabs) {
        return tabs::tab_at(app, shared, lay.tabs, x).map_or(Hit::Nothing, Hit::Tab);
    }
    if inside(lay.story) {
        let cap = lay.story.height.saturating_sub(2) as usize;
        let row = (y > lay.story.y && y < lay.story.bottom().saturating_sub(1))
            .then(|| usize::from(y - lay.story.y - 1));
        let idx = row.and_then(|r| match app.replay_window() {
            Some(w) => {
                let (rows, skip) = story::replay_story_rows(app, w, cap);
                rows.get(skip + r).copied().flatten()
            }
            None => {
                let i = story::live_story_skip(app, cap) + r;
                let n = shared
                    .history
                    .events()
                    .iter()
                    .filter(|e| app.story_filter.admits(e))
                    .count();
                (i < n).then_some(i)
            }
        });
        return Hit::Story(idx);
    }
    if let Some(p) = lay.procs.filter(|&p| inside(p)) {
        let rows = match app.replay_window() {
            Some(w) => app.procs.replay_rows(w, app.selected),
            None => app.procs.live_rows(shared, app.selected),
        };
        let sel = rows.position(app.procs.selected);
        return Hit::Procs(procs::proc_row_at(p, &rows, sel, y));
    }
    Hit::Nothing
}

/// The no-color pass (`NO_COLOR`, `--color never`): every color leaves the buffer, and
/// the meaning colors carried moves to modifiers — colored backgrounds (tab badges,
/// gauge fills) become reverse video, red/yellow text (LOST, THROTTLING, critical and
/// warning rows) becomes bold, dark gray stays dim. Done once over the finished frame so
/// every pane, present and future, is covered without each one branching on it.
fn strip_color(buf: &mut Buffer) {
    for cell in buf.content.iter_mut() {
        let mut m = cell.modifier;
        if cell.bg != Color::Reset {
            m.insert(Modifier::REVERSED);
        }
        match cell.fg {
            Color::Red | Color::LightRed | Color::Yellow | Color::LightYellow | Color::Magenta => {
                m.insert(Modifier::BOLD)
            }
            Color::DarkGray => m.insert(Modifier::DIM),
            _ => {}
        }
        cell.modifier = m;
        cell.fg = Color::Reset;
        cell.bg = Color::Reset;
    }
}

/// Compact duration label: "45s", "2m", "1h30m", "7d". Sub-second spans (a very narrow
/// column at a very short window) say "<1s" rather than rounding up to a lie.
fn fmt_span(ms: u64) -> String {
    if ms < 1000 {
        return "<1s".into();
    }
    let s = ms / 1000;
    let (d, h, m, rs) = (s / 86_400, s % 86_400 / 3_600, s % 3_600 / 60, s % 60);
    if d > 0 {
        if h > 0 {
            format!("{d}d{h}h")
        } else {
            format!("{d}d")
        }
    } else if h > 0 {
        if m > 0 {
            format!("{h}h{m:02}m")
        } else {
            format!("{h}h")
        }
    } else if m > 0 {
        if rs > 0 {
            format!("{m}m{rs:02}s")
        } else {
            format!("{m}m")
        }
    } else {
        format!("{s}s")
    }
}

/// Story-feed severity → (icon, color); shared by the feed rows and the timeline lane.
fn severity_marker(s: Severity) -> (&'static str, Color) {
    match s {
        Severity::Critical => ("✖", Color::Red),
        Severity::Warning => ("⚠", Color::Yellow),
        Severity::Info => ("·", Color::DarkGray),
    }
}

/// Severity ordering for merged lane markers (the enum is wire-ordered, not `Ord`).
fn severity_rank(s: Severity) -> u8 {
    match s {
        Severity::Info => 0,
        Severity::Warning => 1,
        Severity::Critical => 2,
    }
}

/// Wall HH:MM:SS for event rows and the replay cursor.
/// "2026-12-09 14:02:11" in local time — the event popup's full timestamp.
fn fmt_datetime(ms: u64) -> String {
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "—".into())
}

/// The first-run note ([`App::young_history_note`]) over the first row inside `area`'s
/// border — one line, so the chart under it stays readable.
pub(super) fn young_history(f: &mut Frame, area: Rect, app: &App, since: Option<u64>) {
    let Some((full, compact)) = app.young_history_note(since) else {
        return;
    };
    if area.width < 4 || area.height < 3 {
        return;
    }
    let row = Rect::new(area.x + 1, area.y + 1, area.width - 2, 1);
    let fits = |s: &str| s.chars().count() < usize::from(row.width);
    let note = if fits(&full) { full } else { compact };
    f.render_widget(Clear, row);
    f.render_widget(
        Paragraph::new(Line::from(format!(" {note}"))).style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        row,
    );
}

pub(crate) fn fmt_clock(ms: u64) -> String {
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "--:--:--".into())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::Duration;

    use gpuviewer_core::{DynamicSample, ProcessKind, ProcessSample, ThrottleReasons};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use super::fmt_span;
    use crate::app::App;
    use crate::collector::{test_collector, Collector, CollectorStop, Engine, EngineConfig};

    #[test]
    fn fmt_span_is_compact_and_honest_below_a_second() {
        assert_eq!(fmt_span(500), "<1s");
        assert_eq!(fmt_span(45_000), "45s");
        assert_eq!(fmt_span(120_000), "2m");
        assert_eq!(fmt_span(130_000), "2m10s");
        assert_eq!(fmt_span(5_400_000), "1h30m");
        assert_eq!(fmt_span(48 * 3_600_000), "2d");
        assert_eq!(fmt_span(7 * 24 * 3_600_000), "7d");
    }

    /// A mock engine that does not persist (tests never touch the on-disk store here).
    fn mock_engine() -> Engine {
        Engine::new(EngineConfig {
            force_mock: true,
            ..Default::default()
        })
    }

    /// Every 0.3 surface — the four chart panel sets, the info panel, the overview, the
    /// process detail popup and the help overlay, alone and stacked — renders without a
    /// panic from the minimum size up through the compact and full layouts, and the
    /// too-small notice wins below the minimum. Merge guard: these were built in
    /// parallel, each against its own layout.
    #[test]
    fn every_surface_renders_at_every_size() {
        use crate::app::ChartPanel;
        use ratatui::crossterm::event::KeyCode;
        let collector = Collector::start(mock_engine(), Duration::from_secs(3600), false);
        let shared = Arc::clone(&collector.shared);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while shared.lock().unwrap().latest.iter().all(Option::is_none) {
            assert!(
                std::time::Instant::now() < deadline,
                "first tick never landed"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let mut app = App::new(collector);
        let sizes = [
            (60, 16),
            (72, 20),
            (80, 24),
            (90, 40),
            (99, 29),
            (100, 30),
            (144, 32),
            (220, 60),
        ];
        let draw = |app: &App, w: u16, h: u16| {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            let sh = shared.lock().unwrap();
            t.draw(|f| super::render(f, app, &sh)).unwrap();
            t.backend().to_string()
        };
        for _ in ChartPanel::ALL {
            for info in [false, true] {
                for popup in [false, true] {
                    if info != app.info_open {
                        app.handle_key(KeyCode::Char('i'));
                    }
                    if popup {
                        app.handle_key(KeyCode::Char(' '));
                    }
                    for (w, h) in sizes {
                        let screen = draw(&app, w, h);
                        assert!(!screen.trim().is_empty(), "blank at {w}x{h}");
                        app.handle_key(KeyCode::Char('?'));
                        let _ = draw(&app, w, h);
                        app.handle_key(KeyCode::Esc);
                    }
                    if popup {
                        app.handle_key(KeyCode::Esc);
                    }
                    assert!(app.procs.popup.is_none());
                }
            }
            app.handle_key(KeyCode::Char('v'));
        }
        app.handle_key(KeyCode::Char('o'));
        assert!(app.overview_active());
        for (w, h) in sizes {
            let _ = draw(&app, w, h);
        }
        // Below the minimum: only the notice, whatever is open.
        let small = draw(&app, 50, 12);
        assert!(small.contains("terminal too small"), "{small}");
    }

    /// The processes pane must surface `StaticInfo::process_hint` (the WSL2 / privilege
    /// wall explanation) when present, and render unchanged when it is `None` — the mock
    /// sets `None`, so only this test exercises the `Some` branch.
    #[test]
    fn process_hint_renders_in_processes_pane() {
        // Long interval: the collector thread stays quiet while we drive draws by hand.
        let collector = Collector::start(mock_engine(), Duration::from_secs(3600), false);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();

        // Baseline: no hint (mock default) renders without it.
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, &app, &sh)).unwrap();
        }
        let screen = terminal.backend().to_string();
        assert!(screen.contains("processes"));
        assert!(!screen.contains("your processes only"));

        // With a hint on the selected device, the pane shows it.
        shared.lock().unwrap().infos[0].process_hint = Some("your processes only".into());
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, &app, &sh)).unwrap();
        }
        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("your processes only"),
            "process_hint missing from processes pane:\n{screen}"
        );
    }

    /// `StaticInfo::source_caveat` (§5.4 — the Apple working-set-budget label, the WDDM
    /// duty-cycle wording) must render on the VRAM chart, right where the qualified
    /// number is; the mock sets `None`, so only this test exercises the `Some` branch.
    #[test]
    fn source_caveat_renders_on_the_vram_chart() {
        let collector = Collector::start(mock_engine(), Duration::from_secs(3600), false);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();

        // Baseline: no caveat (mock default) renders without it.
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, &app, &sh)).unwrap();
        }
        let screen = terminal.backend().to_string();
        assert!(!screen.contains("working-set budget"));

        shared.lock().unwrap().infos[0].source_caveat =
            Some("unified-memory working-set budget".into());
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, &app, &sh)).unwrap();
        }
        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("unified-memory working-set budget"),
            "source_caveat missing from the chart area:\n{screen}"
        );
    }

    /// CLAUDE.md's standing rule: utilization is duty-cycle, never presented as capacity.
    /// The qualifier belongs on the chart, not only in the README.
    #[test]
    fn util_chart_carries_the_duty_cycle_qualifier() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("duty-cycle"),
            "the util chart must label what the number actually measures:\n{screen}"
        );
    }

    /// A source that cannot observe throttling (`throttle: None`, §5.4) must read
    /// "throttle n/a" on the temp gauge — an explicit blind spot, never an implied
    /// "not throttling".
    #[test]
    fn unobservable_throttle_reads_na_not_quiet() {
        // Stationary collector: no tick thread to overwrite the injected sample.
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);

        // A sample with a temperature but no throttle observability (the wddm shape —
        // synthetic here because the mock always observes).
        shared.lock().unwrap().latest[0] = Some(DynamicSample {
            ts_ms: gpuviewer_core::now_ms(),
            util_pct: Some(50.0),
            util_engine: None,
            mem_used_bytes: Some(1 << 30),
            power_mw: None,
            temp_c: Some(60.0),
            fan_pct: None,
            sm_clock_mhz: None,
            mem_clock_mhz: None,
            encoder_pct: None,
            decoder_pct: None,
            throttle: None,
            power_limit_mw: None,
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            energy_mj: None,
            pstate: None,
            fan_rpm: None,
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            engines: None,
            ..Default::default()
        });
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("throttle n/a"),
            "unobservable throttle must be labeled n/a:\n{screen}"
        );
        assert!(!screen.contains("THROTTLING"));

        // Observed-quiet: no n/a label, no flag — the plain reading.
        shared.lock().unwrap().latest[0].as_mut().unwrap().throttle =
            Some(ThrottleReasons::default());
        let screen = draw(&app, &shared);
        assert!(!screen.contains("throttle n/a"));
        assert!(!screen.contains("THROTTLING"));
    }

    /// The footer's "(mock data)" tag must track the actual data source — it was once
    /// hardcoded, calling live NVML data mock. The mock engine asserts the tag; then
    /// flipping `Shared::mock` (what a real backend produces) asserts its absence.
    #[test]
    fn footer_mock_tag_tracks_data_source() {
        let collector = Collector::start(mock_engine(), Duration::from_secs(3600), false);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();

        // Mock engine: the footer says so.
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, &app, &sh)).unwrap();
        }
        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("(mock data)"),
            "mock data must be labeled mock:\n{screen}"
        );

        // Live data must never carry the mock tag.
        shared.lock().unwrap().mock = false;
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, &app, &sh)).unwrap();
        }
        let screen = terminal.backend().to_string();
        assert!(
            !screen.contains("(mock data)"),
            "live data must not be labeled mock:\n{screen}"
        );
        assert!(screen.contains("gpuviewer"), "footer brand text missing");
    }

    /// The tray handoff in the footer: a session that lost the recording lock to
    /// gpuviewer-tray says who records; one that lost it to any other gpuviewer says it
    /// is not recording. Neither may look like a recording session.
    #[test]
    fn footer_names_who_records_when_this_session_does_not() {
        let collector = crate::collector::test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        assert!(!draw(&app, &shared).contains("recorded by"));
        shared.lock().unwrap().recorded_by = Some("gpuviewer-tray".into());
        let screen = draw(&app, &shared);
        assert!(screen.contains("recorded by gpuviewer-tray"), "{screen}");
        shared.lock().unwrap().recorded_by = Some("gpuviewer".into());
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("not recording (another gpuviewer holds the history)"),
            "{screen}"
        );
    }

    fn draw(app: &App, shared: &Arc<std::sync::Mutex<crate::collector::Shared>>) -> String {
        draw_sized(app, shared, 200, 40).0
    }

    /// Render at `w`×`h`; returns the screen text and the raw buffer.
    fn draw_sized(
        app: &App,
        shared: &Arc<std::sync::Mutex<crate::collector::Shared>>,
        w: u16,
        h: u16,
    ) -> (String, ratatui::buffer::Buffer) {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, app, &sh)).unwrap();
        }
        (
            terminal.backend().to_string(),
            terminal.backend().buffer().clone(),
        )
    }

    /// Below the minimum size only the notice renders — with the actual and the needed
    /// size — never a dashboard crushed into borders that would read as "no data".
    #[test]
    fn too_small_terminal_says_so_instead_of_drawing() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        let (screen, _) = draw_sized(&app, &shared, 59, 20);
        assert!(
            screen.contains("terminal too small")
                && screen.contains("59x20 — need ≥ 60x16")
                && screen.contains("q quits"),
            "{screen}"
        );
        // A 40-column terminal reads the WHOLE notice — nothing cut off at the edge.
        let (screen, _) = draw_sized(&app, &shared, 40, 10);
        assert!(
            screen.contains("40x10 — need ≥ 60x16") && screen.contains("q quits"),
            "{screen}"
        );
        assert!(
            !screen.contains("story"),
            "no panes below the minimum:\n{screen}"
        );
        let (screen, _) = draw_sized(&app, &shared, 80, 15);
        assert!(screen.contains("80x15 — need"), "{screen}");
        // Exactly the minimum renders the dashboard.
        let (screen, _) = draw_sized(&app, &shared, 60, 16);
        assert!(!screen.contains("too small"), "{screen}");
    }

    /// The layout policy: the full layout from 100x30 up (the existing test sizes keep
    /// their panes), side-by-side processes in the compact layout from 80 columns, a
    /// stacked process pane on narrow-but-tall terminals, and an explicit "hidden" note
    /// when there is room for neither.
    #[test]
    fn compact_layout_keeps_or_announces_the_process_pane() {
        use super::{dashboard_layout, Rect};
        let full = dashboard_layout(Rect::new(0, 0, 200, 40));
        assert_eq!(full.story.height, 9);
        assert_eq!(full.charts.width, 124, "62% of 200 — unchanged from 0.2");
        assert!(full.procs.is_some() && full.note.is_none());
        assert_eq!(
            dashboard_layout(Rect::new(0, 0, 144, 32)).story.height,
            9,
            "the screenshot size keeps the full layout"
        );

        let classic = dashboard_layout(Rect::new(0, 0, 80, 24));
        let p = classic.procs.expect("80 columns keep the process pane");
        assert_eq!(p.y, classic.charts.y, "side by side");
        assert_eq!(classic.story.height, 6);

        let tall_narrow = dashboard_layout(Rect::new(0, 0, 70, 40));
        let p = tall_narrow
            .procs
            .expect("tall terminals stack the process pane");
        assert!(p.y > tall_narrow.charts.y, "stacked under the charts");

        let tiny = dashboard_layout(Rect::new(0, 0, 60, 16));
        assert!(tiny.procs.is_none());
        assert!(
            tiny.note.is_some(),
            "a hidden pane is announced, never silent"
        );
        assert!(tiny.charts.height >= 9);

        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        let (screen, _) = draw_sized(&app, &shared, 60, 16);
        assert!(screen.contains("processes hidden at this size"), "{screen}");
        let (screen, _) = draw_sized(&app, &shared, 80, 24);
        assert!(screen.contains("processes"), "{screen}");
        assert!(!screen.contains("processes hidden"), "{screen}");
    }

    /// The live footer fits an 80-column terminal with "? help" and the quit key on it,
    /// even with the mock tag; the full key map lives in the help overlay.
    #[test]
    fn footer_fits_eighty_columns_and_points_at_help() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);
        let (screen, _) = draw_sized(&app, &shared, 80, 24);
        let footer = screen.lines().last().unwrap();
        for needle in ["? help", "q quit", "r replay", "t timeline", "gpuviewer"] {
            assert!(footer.contains(needle), "footer lacks {needle:?}: {footer}");
        }
    }

    /// No-color mode: no cell keeps a color, and the meaning moves to modifiers — a lost
    /// device's LOST flag (red) turns bold, tab badges (colored background) turn reverse.
    #[test]
    fn no_color_mode_strips_colors_but_keeps_emphasis() {
        use ratatui::style::{Color, Modifier};
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let mut app = App::new(collector);
        shared.lock().unwrap().lost[1] = Some(1_000_000_000_000);

        let (_, colored) = draw_sized(&app, &shared, 120, 32);
        assert!(
            colored.content.iter().any(|c| c.fg != Color::Reset),
            "precondition: the default render uses color"
        );

        app.color = false;
        let (_, buf) = draw_sized(&app, &shared, 120, 32);
        assert!(
            buf.content
                .iter()
                .all(|c| c.fg == Color::Reset && c.bg == Color::Reset),
            "no-color mode must leave no colored cell"
        );
        let row0: Vec<_> = (0..buf.area.width).map(|x| &buf[(x, 0)]).collect();
        let lost_at = row0
            .windows(4)
            .position(|w| w.iter().map(|c| c.symbol()).collect::<String>() == "LOST")
            .expect("LOST flag on the tab strip");
        assert!(
            row0[lost_at].modifier.contains(Modifier::BOLD),
            "LOST stays emphasized without color"
        );
        assert!(
            row0.iter().any(|c| c.modifier.contains(Modifier::REVERSED)),
            "tab badges become reverse video"
        );
    }

    /// The LIVE process table carries the cpu column and shows the container after the
    /// name ("ollama [docker:3f2a9c1b]") — the same shape replay renders from rollups.
    #[test]
    fn live_process_table_shows_cpu_and_container() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);

        shared.lock().unwrap().processes[0] = vec![ProcessSample {
            pid: 7,
            name: "ollama".into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(3 << 30),
            util_pct: Some(80.0),
            cpu_pct: Some(42.0),
            container: Some("docker:3f2a9c1b".into()),
            cmdline: None,
            user: None,
            start_ms: None,
            ppid: None,
            host_mem_bytes: None,
            enc_pct: None,
            dec_pct: None,
            mem_bw_util_pct: None,
            gpu_sysmem_bytes: None,
            absence: None,
        }];
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("cpu"),
            "cpu column header missing:\n{screen}"
        );
        assert!(
            screen.contains("ollama [docker:3f2a9c1b]"),
            "container must follow the process name:\n{screen}"
        );
        assert!(screen.contains("42%"), "cpu_pct value missing:\n{screen}");
    }

    /// The footer announces the stretched cadence while low-power backoff is active, and
    /// stays quiet at the configured interval — a sparser chart must be explained, never
    /// left to read as missing data.
    #[test]
    fn footer_shows_low_power_cadence_when_backed_off() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);

        // At the configured cadence: no label.
        let screen = draw(&app, &shared);
        assert!(!screen.contains("low-power cadence"));

        // Backed off to 5s: the footer says so.
        shared
            .lock()
            .unwrap()
            .effective_interval_ms
            .store(5000, Ordering::Relaxed);
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("low-power cadence 5s"),
            "active backoff must be announced:\n{screen}"
        );
    }

    /// The rendering half of the tick-panic frozen-UI fix: once `Shared::stopped` is set,
    /// the footer must state COLLECTION STOPPED with the time and the panic summary, and
    /// the live panes must read stale — charts tagged like replay tags its panes, the
    /// process table flagged — never as current data.
    #[test]
    fn stopped_collector_banner_and_stale_tags() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);

        // Alive: no banner, no stale tags anywhere.
        let screen = draw(&app, &shared);
        assert!(!screen.contains("COLLECTION STOPPED"));
        assert!(!screen.contains("STALE"));

        shared.lock().unwrap().stopped = Some(CollectorStop {
            at_ms: 1_000_000_000_000,
            reason: "attempt to multiply with overflow".into(),
        });
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("COLLECTION STOPPED"),
            "the footer must state the stop:\n{screen}"
        );
        assert!(
            screen.contains("attempt to multiply with overflow"),
            "the panic summary must be on screen:\n{screen}"
        );
        assert!(
            screen.contains("STALE"),
            "chart headlines must read stale, not current:\n{screen}"
        );
        assert!(
            screen.contains("stale — collection stopped"),
            "the process pane must flag its list as stale:\n{screen}"
        );
    }

    /// The per-device flavor of the staleness affordances: a LOST device's panes read
    /// stale (chart STALE tags, a process-pane flag carrying the loss time and the data
    /// age, a tab-strip marker) while the footer does NOT claim collection stopped — the
    /// other devices are still live. Recovery clears every marker.
    #[test]
    fn lost_device_panes_read_stale_without_stop_banner() {
        let collector = test_collector(None);
        let shared = Arc::clone(&collector.shared);
        let app = App::new(collector);

        // Give the selected device a last good sample so "last data … ago" has an age.
        shared.lock().unwrap().latest[0] = Some(DynamicSample {
            ts_ms: gpuviewer_core::now_ms().saturating_sub(34_000),
            util_pct: Some(72.0),
            util_engine: None,
            mem_used_bytes: Some(4 << 30),
            power_mw: None,
            temp_c: None,
            fan_pct: None,
            sm_clock_mhz: None,
            mem_clock_mhz: None,
            encoder_pct: None,
            decoder_pct: None,
            throttle: Some(ThrottleReasons::default()),
            power_limit_mw: None,
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            energy_mj: None,
            pstate: None,
            fan_rpm: None,
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            engines: None,
            ..Default::default()
        });

        // Alive: no stale affordances anywhere.
        let screen = draw(&app, &shared);
        assert!(!screen.contains("STALE"));
        assert!(!screen.contains("LOST"));
        assert!(!screen.contains("device lost"));

        shared.lock().unwrap().lost[0] = Some(1_000_000_000_000);
        let screen = draw(&app, &shared);
        assert!(
            screen.contains("STALE"),
            "a lost device's chart headlines must read stale, not current:\n{screen}"
        );
        assert!(
            screen.contains("LOST"),
            "the tab strip must flag the lost device:\n{screen}"
        );
        assert!(
            screen.contains("stale — device lost"),
            "the process pane must carry the loss flag:\n{screen}"
        );
        assert!(
            screen.contains("last data"),
            "the affordance must carry the age of the last good data:\n{screen}"
        );
        assert!(
            !screen.contains("COLLECTION STOPPED"),
            "one lost device is not a collector stop — other devices are live:\n{screen}"
        );

        // Recovery clears every marker.
        shared.lock().unwrap().lost[0] = None;
        let screen = draw(&app, &shared);
        assert!(!screen.contains("STALE"));
        assert!(!screen.contains("LOST"));
        assert!(!screen.contains("device lost"));
    }
}
