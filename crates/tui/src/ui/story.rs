//! The story feed (live and replay) and the one-line event rendering shared with the
//! timeline's cursor readout.

use gpuviewer_core::{Confidence, Event};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem};
use ratatui::Frame;

use super::{fmt_clock, severity_marker};
use crate::app::{App, ReplayWindow};
use crate::collector::Shared;

pub(super) fn render_story(f: &mut Frame, area: Rect, app: &App, shared: &Shared) {
    let cap = area.height.saturating_sub(2) as usize;
    let sel = app.story_selected;
    // Newest first; skip just enough of the newest rows to keep the selection visible.
    let skip = sel.map_or(0, |s| s.saturating_sub(cap.saturating_sub(1)));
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

    let list = List::new(items).block(
        Block::default()
            .borders(Borders::ALL)
            .title(match app.story_filter.label() {
                Some(l) => format!(" story — what changed and why [{l}] "),
                None => " story — what changed and why ".to_string(),
            })
            .title_style(Style::default().add_modifier(Modifier::BOLD)),
    );
    f.render_widget(list, area);
}

/// Replay story feed: the window's events in chronological order, with a marker row
/// anchoring the cursor's own place in time among them.
pub(super) fn render_story_replay(f: &mut Frame, area: Rect, app: &App, w: &ReplayWindow) {
    let cap = area.height.saturating_sub(2) as usize;
    let marker_at = w
        .events
        .iter()
        .take_while(|e| e.ts_ms <= app.cursor_ms)
        .count();
    let mut rows: Vec<(Option<usize>, Line)> = Vec::with_capacity(w.events.len() + 1);
    let mut marker_row = None;
    for (i, e) in w.events.iter().enumerate() {
        if i == marker_at {
            marker_row = Some(rows.len());
            rows.push((None, cursor_line(app.cursor_ms)));
        }
        if app.story_filter.admits(e) {
            rows.push((Some(i), event_line(e)));
        }
    }
    if marker_at == w.events.len() {
        marker_row = Some(rows.len());
        rows.push((None, cursor_line(app.cursor_ms)));
    }

    // Keep the selected row (or, with nothing selected, the cursor marker) visible.
    let marker_row = marker_row.unwrap_or(0);
    let focus = app
        .story_selected
        .and_then(|s| rows.iter().position(|(idx, _)| *idx == Some(s)))
        .unwrap_or(marker_row);
    let skip = focus.saturating_sub(cap.saturating_sub(1));
    let items: Vec<ListItem> = rows
        .into_iter()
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
        Block::default()
            .borders(Borders::ALL)
            .title(format!(
                " story — events {}–{}{} ",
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
