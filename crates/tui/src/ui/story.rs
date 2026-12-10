//! The story feed (live and replay) and the one-line event rendering shared with the
//! timeline's cursor readout.

use gpuviewer_core::{Confidence, Event};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Wrap};
use ratatui::Frame;

use super::{fmt_clock, severity_marker};
use crate::app::{App, Focus, ReplayWindow};
use crate::collector::Shared;

/// What an empty live feed says. The replay hint only where there is a recording to
/// replay: with no db path at all (`--no-persist`), `r` only prints "replay needs
/// persistence", so promising a replay here contradicted the footer.
pub(crate) fn empty_story_text(app: &App, shared: &Shared) -> &'static str {
    if app.story_filter.label().is_some() {
        "no events match this filter — f cycles it"
    } else if shared.db_path.is_none() {
        "no events yet — throttling, VRAM pressure, process starts/exits and stalls are \
         narrated here as they happen (this session records nothing to replay)"
    } else {
        "no events yet — throttling, VRAM pressure, process starts/exits and stalls are \
         narrated here as they happen (r replays the recording)"
    }
}

pub(super) fn render_story(f: &mut Frame, area: Rect, app: &App, shared: &Shared) {
    let cap = area.height.saturating_sub(2) as usize;
    let sel = app.story_selected;
    // Newest first; skip just enough of the newest rows to keep the selection visible.
    let skip = live_story_skip(app, cap);
    let items: Vec<ListItem> = shared
        .history
        .events()
        .iter()
        .rev()
        .filter(|e| app.story_filter.admits(e))
        .enumerate()
        .skip(skip)
        .take(cap)
        .map(|(i, e)| {
            let mut line = event_line(e);
            if Some(i) == sel {
                line = line.style(Style::default().add_modifier(Modifier::REVERSED));
            }
            ListItem::new(line)
        })
        .collect();
    // Cold start: an empty feed says what will appear here and why it is empty, rather
    // than a blank box that reads as "broken".
    let items = if items.is_empty() {
        let text = empty_story_text(app, shared);
        vec![ListItem::new(Line::styled(
            text,
            Style::default().fg(Color::DarkGray).italic(),
        ))]
    } else {
        items
    };

    let mark = super::focus_mark(app, Focus::Story);
    let list = List::new(items).block(
        super::pane_block(app, Focus::Story)
            .title(match app.story_filter.label() {
                Some(l) => format!(" {mark}story — what changed and why [{l}] "),
                None => format!(" {mark}story — what changed and why "),
            })
            .title_style(Style::default().add_modifier(Modifier::BOLD)),
    );
    f.render_widget(list, area);
}

/// Replay story feed: the window's events in chronological order, with a marker row
/// anchoring the cursor's own place in time among them.
/// The replay feed's rows (`Some(event index)` or `None` for the cursor marker) and how
/// many leading rows scroll off — ONE computation shared by the renderer and the mouse
/// hit-test, so a click always lands on the row drawn under it.
pub(super) fn replay_story_rows(
    app: &App,
    w: &ReplayWindow,
    cap: usize,
) -> (Vec<Option<usize>>, usize) {
    let marker_at = w
        .events
        .iter()
        .take_while(|e| e.ts_ms <= app.cursor_ms)
        .count();
    let mut rows: Vec<Option<usize>> = Vec::with_capacity(w.events.len() + 1);
    let mut marker_row = None;
    for (i, e) in w.events.iter().enumerate() {
        if i == marker_at {
            marker_row = Some(rows.len());
            rows.push(None);
        }
        if app.story_filter.admits(e) {
            rows.push(Some(i));
        }
    }
    if marker_at == w.events.len() {
        marker_row = Some(rows.len());
        rows.push(None);
    }
    // Keep the selected row (or, with nothing selected, the cursor marker) visible.
    let marker_row = marker_row.unwrap_or(0);
    let focus = app
        .story_selected
        .and_then(|s| rows.iter().position(|idx| *idx == Some(s)))
        .unwrap_or(marker_row);
    let skip = focus.saturating_sub(cap.saturating_sub(1));
    (rows, skip)
}

/// Leading rows the LIVE feed scrolls off to keep the selection visible.
pub(super) fn live_story_skip(app: &App, cap: usize) -> usize {
    app.story_selected
        .map_or(0, |s| s.saturating_sub(cap.saturating_sub(1)))
}

pub(super) fn render_story_replay(f: &mut Frame, area: Rect, app: &App, w: &ReplayWindow) {
    let cap = area.height.saturating_sub(2) as usize;
    let (rows, skip) = replay_story_rows(app, w, cap);
    let items: Vec<ListItem> = rows
        .into_iter()
        .map(|idx| {
            let line = match idx {
                Some(i) => event_line(&w.events[i]),
                None => cursor_line(app.cursor_ms),
            };
            (idx, line)
        })
        .skip(skip)
        .take(cap)
        .map(|(idx, line)| {
            let line = if idx.is_some() && idx == app.story_selected {
                line.style(Style::default().add_modifier(Modifier::REVERSED))
            } else {
                line
            };
            ListItem::new(line)
        })
        .collect();

    let list = List::new(items).block(
        super::pane_block(app, Focus::Story)
            .title(format!(
                " {}story — events {}–{}{} ",
                super::focus_mark(app, Focus::Story),
                fmt_clock(w.from_ms),
                fmt_clock(w.to_ms),
                app.story_filter
                    .label()
                    .map(|l| format!(" [{l}]"))
                    .unwrap_or_default()
            ))
            .title_style(Style::default().add_modifier(Modifier::BOLD)),
    );
    f.render_widget(list, area);
}

/// The cursor's own row in the replay story feed — "you are here" among the events.
fn cursor_line(cursor_ms: u64) -> Line<'static> {
    Line::styled(
        format!("── cursor {} ──", fmt_clock(cursor_ms)),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
}

pub(super) fn event_line(e: &Event) -> Line<'static> {
    let ts = fmt_clock(e.ts_ms);
    let (icon, color) = severity_marker(e.severity);

    let mut spans = vec![
        Span::styled(format!("{ts} "), Style::default().fg(Color::DarkGray)),
        Span::styled(format!("{icon} "), Style::default().fg(color)),
    ];
    if e.confidence == Confidence::Likely {
        spans.push(Span::styled(
            "likely ".to_string(),
            Style::default().fg(Color::DarkGray).italic(),
        ));
    }
    spans.push(Span::styled(e.title.clone(), Style::default().fg(color)));
    Line::from(spans)
}

/// The event detail popup (`e` over a selected story row): the narration, when, which
/// device, the kind, whether it is a FACT or a "likely" INFERENCE, and the raw evidence
/// behind it — the auditable half the one-line feed cannot show.
pub(super) fn render_event_popup(f: &mut Frame, app: &App) {
    let Some(e) = &app.event_popup else { return };
    let full = f.area();
    let width = super::procs::popup_width(full);
    let kind = serde_json::to_value(e.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| "?".into());
    let (icon, color) = severity_marker(e.severity);
    let confidence = match e.confidence {
        Confidence::Fact => "fact — observed directly",
        Confidence::Likely => "likely — an inference from the evidence below, not a certainty",
    };
    let dim = Style::default().fg(Color::DarkGray);
    let jump = if app.mode == crate::app::Mode::Replay {
        "Enter seek here"
    } else {
        "Enter replay from here"
    };
    let lines = vec![
        Line::from(Span::styled(
            format!("{icon} {}", e.title),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        )),
        Line::default(),
        Line::from(vec![
            Span::styled("when        ", dim),
            Span::raw(super::fmt_datetime(e.ts_ms)),
        ]),
        Line::from(vec![
            Span::styled("device      ", dim),
            Span::raw(e.device.0.clone()),
        ]),
        Line::from(vec![Span::styled("kind        ", dim), Span::raw(kind)]),
        Line::from(vec![
            Span::styled("severity    ", dim),
            Span::raw(format!("{:?}", e.severity).to_lowercase()),
        ]),
        Line::from(vec![
            Span::styled("confidence  ", dim),
            Span::raw(confidence),
        ]),
        Line::default(),
        Line::styled("evidence", dim.add_modifier(Modifier::UNDERLINED)),
        Line::from(if e.evidence.is_empty() {
            "— none recorded".to_string()
        } else {
            e.evidence.clone()
        }),
    ];
    let area = super::procs::popup_area(full, width, &lines);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(" event ")
        .title_bottom(Line::styled(format!(" {jump} · Esc close "), dim));
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}
