//! The one-line footer: key hints, mode banner, and the collector-stopped banner.

use std::sync::atomic::Ordering;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::Frame;

use super::clip::{fit_str, width as text_width};
use super::{fmt_clock, fmt_span};
use crate::app::{App, Focus, Mode, ReplayBlock, TIMELINE_ZOOMS};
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
            let banner = format!(
                " ✖ COLLECTION STOPPED {} — collector panicked: {} — panes show the last \
                 data before the stop · q quit{mock_tag}",
                fmt_clock(stop.at_ms),
                stop.reason
            );
            let line = Line::from(fit_str(&banner, usize::from(area.width)))
                .style(Style::default().fg(Color::Red).add_modifier(Modifier::BOLD))
                .alignment(Alignment::Left);
            f.render_widget(line, area);
            return;
        }
    }
    // Layout rule: state first (mode, mock tag, pause, cadence, the dead-key reason),
    // then only the essential keys with "? help" leading them — the full map lives in
    // the help overlay, so the line fits 80 columns and a narrow terminal drops key
    // hints — whole, never cut mid-word ("t/esc rep") — before the honesty labels.
    let (text, keys) = match app.mode {
        // The file viewer has no live mode behind the recording, so the "esc live" hint
        // would be a dead key dressed as a feature — the file's name and the read-only
        // promise take its place. Provenance is unstated, so no mock/live claim either.
        Mode::Replay => match app.view_file() {
            Some(file) => (
                format!(
                    " REPLAY {}  viewing {file} (read-only)",
                    fmt_clock(app.cursor_ms)
                ),
                " · ? help · q quit · ←→ scrub".to_string(),
            ),
            None => (
                format!(" REPLAY {}{mock_tag}", fmt_clock(app.cursor_ms)),
                "  ? help · esc live · ←→ scrub".to_string(),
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
            let span_note = app.timeline_window().map(span_note).unwrap_or_default();
            (
                format!(" TIMELINE {zoom}{span_note}{viewing}{mock_tag}"),
                format!("  ? help · t/esc {back} · +/- zoom · ←→ move · enter drill"),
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
                    " · no recording to replay (this session records nothing)"
                }
                Some(ReplayBlock::Unreadable) => " · replay unavailable (history db unreadable)",
                None => "",
            };
            // A lock loser records nothing: say who does, so the session never reads as
            // recording (and the tray handoff is visible where the user looks).
            let recorder = match shared.recorded_by.as_deref() {
                Some(r) if r == gpuviewer_history::store::TRAY_RECORDER => {
                    " · recorded by gpuviewer-tray".to_string()
                }
                Some(_) => " · not recording (another gpuviewer holds the history)".to_string(),
                None => String::new(),
            };
            (
                format!(" gpuviewer{mock_tag}{paused}{cadence}{hint}{recorder}"),
                "  ? help · q quit · p pause · r replay · t timeline".to_string(),
            )
        }
    };
    let width = usize::from(area.width);
    if let Some(c) = &app.signal_confirm {
        let line = Line::from(fit_prompt(c, width)).style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        );
        f.render_widget(line, area);
        return;
    }
    if let Some(n) = &app.notice {
        let line =
            Line::from(fit_str(&format!(" {n}"), width)).style(Style::default().fg(Color::Yellow));
        f.render_widget(line, area);
        return;
    }
    // State first (cut between words with "…" only if it alone overflows), then the
    // mode's keys and the selection's hints, each whole or not at all.
    let text = fit_str(&text, width);
    let text = match keys.split_once("? help") {
        Some((lead, rest)) => {
            // The lead separator ("  " or " · ") goes with the first key.
            let first = format!("{lead}? help");
            if text.chars().count() + first.chars().count() <= width {
                with_hints(&format!("{text}{first}"), rest, width)
            } else {
                text
            }
        }
        None => with_hints(&text, &keys, width),
    };
    let text = with_hints(&text, context_hint(app), width);
    let line = Line::from(text)
        .style(Style::default().fg(Color::DarkGray))
        .alignment(Alignment::Left);
    f.render_widget(line, area);
}

/// What the timeline window really holds. A recording younger than the zoom says its
/// span; any window whose buckets do not cover its span says "N recorded of M" — the
/// first-to-last span alone counted the hole between two sessions as recorded. "≤" when
/// part of N is minute-granular (pruned 10s rows: a minute with one frame counts whole).
/// A window with NO recorded bucket says so: buckets are 10 s or 1 min wide, so a
/// covered span under a second can only be zero — "<1s recorded" read as a sliver of
/// recording that does not exist.
pub(crate) fn span_note(w: &crate::app::TimelineWindow) -> String {
    let span = w.to_ms.saturating_sub(w.recorded_from_ms);
    let (covered, upper_bound) = w.recorded_ms;
    if covered == 0 {
        return if span > 0 {
            format!(" (nothing recorded in this {})", fmt_span(span))
        } else {
            " (nothing recorded)".into()
        };
    }
    let n = format!(
        "{}{}",
        if upper_bound { "≤" } else { "" },
        fmt_span(covered)
    );
    if covered < span {
        format!(" ({n} recorded of {})", fmt_span(span))
    } else if w.clamped {
        format!(" ({n} recorded)")
    } else {
        String::new()
    }
}

/// [`signal_prompt`] within `width`: the keys that act are never cut — the "any other
/// key cancels" tail goes first, then the process names shorten (cut between words,
/// "…").
fn fit_prompt(c: &crate::app::SignalConfirm, width: usize) -> String {
    let full = signal_prompt(c);
    if text_width(&full) <= width {
        return full;
    }
    let (who, keys) = prompt_parts(c);
    let short = format!(" {who}  {keys}");
    if text_width(&short) <= width {
        return short;
    }
    let room = width.saturating_sub(text_width(&keys) + 3);
    format!(" {}  {keys}", fit_str(&who, room))
}

/// The confirm line: who, then the keys that act — `K`'s ending signals only, or `!`'s
/// other signals only. The two sets never share a prompt.
pub(super) fn signal_prompt(c: &crate::app::SignalConfirm) -> String {
    let (who, keys) = prompt_parts(c);
    format!(" {who}  {keys} · any other key cancels")
}

/// The prompt's (who, keys) halves.
fn prompt_parts(c: &crate::app::SignalConfirm) -> (String, String) {
    use gpuviewer_core::proc_signal::{confirm_choices, more_choices};
    // `K`'s confirm offers only the signals that END a process, so it asks "end"; `!`'s
    // prompt offers the others (SIGSTOP/SIGCONT/SIGUSR1 end nothing), so it asks "signal".
    let verb = if c.more { "signal" } else { "end" };
    let who = match c.targets.as_slice() {
        [one] if !c.marked => format!("{verb} {} (pid {})?", one.name, one.key.pid),
        ts => {
            let names: Vec<String> = ts
                .iter()
                .take(3)
                .map(|t| format!("{} ({})", t.name, t.key.pid))
                .collect();
            let more = if ts.len() > 3 {
                format!(" +{} more", ts.len() - 3)
            } else {
                String::new()
            };
            format!(
                "{verb} {} marked process{}: {}{more}?",
                ts.len(),
                if ts.len() == 1 { "" } else { "es" },
                names.join(", ")
            )
        }
    };
    let keys = if c.more {
        more_choices()
    } else {
        confirm_choices().to_string()
    };
    (who, keys)
}

/// `text` plus as many WHOLE `" · "`-separated hint segments as fit in `width` columns:
/// a hint is either shown entire or not at all ("Tab → st" read as a broken key).
pub(super) fn with_hints(text: &str, hints: &str, width: usize) -> String {
    let mut out = text.to_string();
    let mut used = out.chars().count();
    for seg in hints.split(" · ").filter(|s| !s.is_empty()) {
        let add = format!(" · {}", seg.trim());
        let n = add.chars().count();
        if used + n > width {
            break;
        }
        used += n;
        out.push_str(&add);
    }
    out
}

/// What the keys do for the thing that is selected right now — appended last, so a
/// narrow terminal cuts these before any state label (whole segments only).
pub(super) fn context_hint(app: &App) -> &'static str {
    if app.mode == Mode::Timeline {
        return "";
    }
    // The arrows act on the focused pane (Tab cycles), so the hint names that pane.
    match app.focus {
        Focus::Info => " · ↑↓ scroll the info panel · i close · Tab → processes",
        Focus::Story if app.info_open => " · ↑↓ select an event · Tab → info panel",
        Focus::Story if app.story_selected.is_some() => {
            " · ↑↓ events · Enter jump · e detail · Tab → processes"
        }
        Focus::Story => " · ↑↓ select an event · Tab → processes",
        Focus::Procs if app.procs.selected.is_some() => {
            " · ↑↓ move · Enter detail · S/R sort · / filter · K end · Tab → story"
        }
        Focus::Procs => " · ↑↓ select a process · Tab → story",
    }
}

#[cfg(test)]
mod tests {
    use super::{signal_prompt, span_note, with_hints};
    use crate::app::SignalConfirm;
    use crate::proc_view::{Mark, ProcKey};
    use gpuviewer_core::proc_signal::Sig;

    /// Checklist 5.1 regression: a window holding no recorded bucket said "(<1s recorded
    /// of 6h)" — zero formatted as a sub-second recording. Every shape of an empty
    /// window says "nothing recorded"; a real figure is unchanged.
    #[test]
    fn an_empty_window_says_nothing_recorded_never_under_a_second() {
        const H: u64 = 3_600_000;
        let w = |from: u64, recorded_from: u64, to: u64, covered: u64, clamped: bool| {
            crate::app::TimelineWindow {
                from_ms: from,
                to_ms: to,
                tier: gpuviewer_history::Tier::OneMin,
                clamped,
                recorded_from_ms: recorded_from,
                recorded_ms: (covered, false),
                samples: Vec::new(),
                events: Vec::new(),
                recorded_since: None,
            }
        };
        let empty = span_note(&w(10 * H, 10 * H, 16 * H, 0, false));
        assert_eq!(empty, " (nothing recorded in this 6h)");
        let degenerate = span_note(&w(10 * H, 10 * H, 10 * H, 0, true));
        assert_eq!(degenerate, " (nothing recorded)");
        for note in [empty, degenerate] {
            assert!(!note.contains("<1s"), "{note}");
        }
        // Control: a real figure still reads "N recorded of M".
        assert_eq!(
            span_note(&w(10 * H, 10 * H, 16 * H, 30_000, false)),
            " (30s recorded of 6h)"
        );
    }

    /// Cycle-3 grading: SIGSTOP, SIGCONT and SIGUSR1 do not END a process, so the `!`
    /// prompt asks "signal …?", never "end …?" — and (checklist 1.3) `K`'s "end …?"
    /// prompt offers only the ending signals, the `!` one only the others.
    #[test]
    fn more_signals_prompt_says_signal_not_end() {
        let mut c = SignalConfirm {
            targets: vec![Mark {
                key: ProcKey {
                    dev: 0,
                    pid: 783_815,
                    gone_ms: None,
                },
                name: "glxgears".into(),
                start_ms: None,
            }],
            marked: false,
            more: false,
        };
        let end = signal_prompt(&c);
        assert!(end.contains("end glxgears (pid 783815)?"), "{end}");
        for s in Sig::MORE {
            assert!(!end.contains(s.name()), "{end}");
        }
        assert!(!end.contains("more"), "{end}");
        c.more = true;
        let p = signal_prompt(&c);
        assert!(p.contains("signal glxgears (pid 783815)?"), "{p}");
        assert!(!p.contains("end glxgears"), "{p}");
        for s in Sig::ALL {
            assert!(!p.contains(s.name()), "{p}");
        }
        c.marked = true;
        c.more = false;
        assert!(signal_prompt(&c).contains("end 1 marked process:"));
    }

    /// A hint that does not fit is dropped whole — never cut mid-word ("Tab → st").
    #[test]
    fn hints_are_whole_or_absent() {
        let hints = " · ↑↓ move · Enter detail · K end · Tab → story";
        assert_eq!(
            with_hints("STATE", hints, 200),
            "STATE · ↑↓ move · Enter detail · K end · Tab → story"
        );
        let cut = with_hints("STATE", hints, 32);
        assert_eq!(cut, "STATE · ↑↓ move · Enter detail");
        assert_eq!(with_hints("STATE", hints, 5), "STATE");
    }
}
