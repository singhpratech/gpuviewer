//! The one-line footer: key hints, mode banner, and the collector-stopped banner.

use std::sync::atomic::Ordering;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::Frame;

use super::{fmt_clock, fmt_span};
use crate::app::{App, Mode, ReplayBlock, TIMELINE_ZOOMS};
use crate::collector::Shared;

pub(super) fn render_footer(f: &mut Frame, area: Rect, app: &App, shared: &Shared) {
    // "(mock data)" must appear exactly when the data IS mock: a footer that calls
    // live NVML data mock (or vice versa) is the confidently-wrong labeling this
    // product exists to avoid. The rule holds in replay too — a mock run records to
    // the mock database, so its replay is also mock data.
    let mock_tag = if shared.mock { " (mock data)" } else { "" };
    // A dead collector outranks every hint: in the live mode the panes are frozen at the
    // stop, so the footer becomes the stop banner — when, why, and what the panes now
    // mean. (Replay and the timeline already label their data as recorded history; the
    // live view is the one place stale data could masquerade as current.)
    if app.mode == Mode::Live {
        if let Some(stop) = &shared.stopped {
            let line = Line::from(format!(
                " ✖ COLLECTION STOPPED {} — collector panicked: {} — panes show the last \
                 data before the stop · q quit{mock_tag}",
                fmt_clock(stop.at_ms),
                stop.reason
            ))
            .style(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
            .alignment(Alignment::Left);
            f.render_widget(line, area);
            return;
        }
    }
    let text = match app.mode {
        // The file viewer has no live mode behind the recording, so the "esc live" hint
        // would be a dead key dressed as a feature — the file's name and the read-only
        // promise take its place. Provenance is unstated, so no mock/live claim either.
        // Key hints name the letter aliases, not pgup/pgdn/home/end: the letters exist
        // on every keyboard (Mac laptops have none of those four keys), the legacy keys
        // still work, and the README documents the full matrix.
        Mode::Replay => match app.view_file() {
            Some(file) => format!(
                " REPLAY {}  viewing {file} (read-only) · q quit · enter jump to event · \
                 ←→/ad scrub 10s · A/D 5m · g/G ends · t timeline · c style · f filter",
                fmt_clock(app.cursor_ms)
            ),
            None => format!(
                " REPLAY {}  esc live · enter jump to event · ←→/ad scrub 10s · A/D 5m · \
                 g/G ends · t timeline · c style · f filter  (10s rollups, 48h retention){mock_tag}",
                fmt_clock(app.cursor_ms)
            ),
        },
        Mode::Timeline => {
            // Esc backs out to where 't' was pressed from — except in the file viewer,
            // which is pinned to replay (no live view exists behind a recording).
            let back = if app.view_file().is_some() {
                "replay"
            } else {
                "live"
            };
            let viewing = app
                .view_file()
                .map(|file| format!("  viewing {file} (read-only)"))
                .unwrap_or_default();
            let zoom = TIMELINE_ZOOMS[app.timeline_zoom].label;
            // A recording younger than the zoom window: say what is actually on screen.
            let span_note = app
                .timeline_window()
                .filter(|w| w.clamped)
                .map(|w| {
                    format!(
                        " ({} recorded)",
                        fmt_span(w.to_ms.saturating_sub(w.from_ms))
                    )
                })
                .unwrap_or_default();
            format!(
                " TIMELINE {zoom}{span_note}{viewing}  t/esc {back} · +/- zoom · ←→/ad cursor · \
                 A/D jump · g/G ends · enter drill to replay · q quit{mock_tag}"
            )
        }
        Mode::Live => {
            let paused = if app.paused() { " · PAUSED" } else { "" };
            // Surface the stretched cadence whenever low-power backoff is active, so a
            // sparser chart is explained rather than mistaken for missing data.
            let eff = shared.effective_interval_ms.load(Ordering::Relaxed);
            let cadence = if eff > shared.interval_ms {
                if eff.is_multiple_of(1000) {
                    format!(" · low-power cadence {}s", eff / 1000)
                } else {
                    format!(" · low-power cadence {:.1}s", eff as f64 / 1000.0)
                }
            } else {
                String::new()
            };
            // Name the actual cause. Printing "--no-persist is set" for an unreadable
            // database would assert a flag the user never passed.
            let hint = match app.replay_hint {
                Some(ReplayBlock::NoPersistence) => {
                    " · replay needs persistence (--no-persist is set)"
                }
                Some(ReplayBlock::Unreadable) => " · replay unavailable (history db unreadable)",
                None => "",
            };
            format!(
                " q quit · ←→/ad/tab device · p pause{paused} · ↑↓/ws story · enter/r replay · \
                 t timeline · c style · f filter{cadence}{hint}  —  gpuviewer{mock_tag}"
            )
        }
    };
    let line = Line::from(text)
        .style(Style::default().fg(Color::DarkGray))
        .alignment(Alignment::Left);
    f.render_widget(line, area);
}
