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
//! (the 'i' device info panel). Shared formatting helpers live here.

mod charts;
mod footer;
mod gauges;
mod info;
mod overview;
mod procs;
mod story;
mod tabs;
mod timeline;

use chrono::{Local, TimeZone};
use gpuviewer_core::{Severity, Vendor};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Color;
use ratatui::Frame;

use crate::app::App;
use crate::collector::Shared;
use charts::{render_charts, render_charts_replay};
use footer::render_footer;
use procs::{render_processes, render_processes_replay};
use story::{render_story, render_story_replay};
use tabs::render_tabs;
use timeline::render_timeline;
pub(crate) use timeline::timeline_strip_cols;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn vendor_color(v: Vendor) -> Color {
    match v {
        Vendor::Nvidia => Color::Green,
        Vendor::Amd => Color::Red,
        Vendor::Intel => Color::Blue,
        Vendor::Apple => Color::White,
        Vendor::Unknown => Color::Gray,
    }
}

pub fn render(f: &mut Frame, app: &App, shared: &Shared) {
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

    let [tabs_a, main_a, story_a, footer_a] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(12),
        Constraint::Length(9),
        Constraint::Length(1),
    ])
    .areas(f.area());

    render_tabs(f, tabs_a, app, shared);

    let [charts_a, procs_a] =
        Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)]).areas(main_a);
    // The 'i' panel sits beside the charts, or takes their column when it is narrow.
    let (charts_a, info_a) = info::split_for_info(charts_a, app.info_open);

    // `replay_window()` is `Some` only in replay mode, so a stale cache can never shadow
    // the live panes.
    let replay = app.replay_window();
    if let Some(info) = shared.infos.get(app.selected) {
        match replay {
            Some(w) => {
                render_charts_replay(f, charts_a, app, w, info);
                render_processes_replay(f, procs_a, app, w, info);
            }
            None => {
                render_charts(f, charts_a, app, shared, info);
                render_processes(f, procs_a, app, shared, info);
            }
        }
        if let Some(a) = info_a {
            let sample = shared.latest.get(app.selected).and_then(Option::as_ref);
            info::render_info(f, a, info, sample, replay.is_some());
        }
    }

    match replay {
        Some(w) => render_story_replay(f, story_a, app, w),
        None => render_story(f, story_a, app, shared),
    }
    render_footer(f, footer_a, app, shared);
    // The process detail popup (Space) draws over everything else.
    procs::render_proc_popup(f, app, shared);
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
fn fmt_clock(ms: u64) -> String {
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

    fn draw(app: &App, shared: &Arc<std::sync::Mutex<crate::collector::Shared>>) -> String {
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();
        {
            let sh = shared.lock().unwrap();
            terminal.draw(|f| super::render(f, app, &sh)).unwrap();
        }
        terminal.backend().to_string()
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
