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
    let inner_w = area.width.saturating_sub(2) as usize;
    let sel = app.story_selected;
    // Newest first; skip just enough of the newest rows to keep the selection visible.
    let skip = live_story_skip(app, cap);
    let admitted = shared
        .history
        .events()
        .iter()
        .filter(|e| app.story_filter.admits(e))
        .count();
    let shown = admitted.saturating_sub(skip).min(cap);
    // What scrolling hid: newer rows above (the selection scrolled down), older below.
    let more = hidden_label(
        (skip.min(admitted), "newer"),
        (admitted.saturating_sub(skip).saturating_sub(shown), "older"),
        None,
    );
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
            let mut line = fitted_event_line(e, inner_w);
            if Some(i) == sel {
                line = line.style(Style::default().add_modifier(Modifier::REVERSED));
            }
            ListItem::new(line)
        })
        .collect();
    // Cold start: an empty feed says what will appear here and why it is empty, rather
    // than a blank box that reads as "broken".
    // Wrapped, not clipped: it is a sentence to read whole ("…stalls are" was all an
    // 80-column feed showed of it).
    let items = if items.is_empty() {
        let text = empty_story_text(app, shared);
        let lines: Vec<Line> = super::clip::wrap_words(text, inner_w)
            .into_iter()
            .map(|l| Line::styled(l, Style::default().fg(Color::DarkGray).italic()))
            .collect();
        vec![ListItem::new(lines)]
    } else {
        items
    };

    let mark = super::focus_mark(app, Focus::Story);
    let filter = app
        .story_filter
        .label()
        .map(|l| format!(" [{l}]"))
        .unwrap_or_default();
    let block = super::pane_block(app, Focus::Story)
        .title(super::clip::pick(
            &[
                format!(" {mark}story — what changed and why{filter} "),
                format!(" {mark}story{filter} "),
            ],
            inner_w,
        ))
        .title_style(Style::default().add_modifier(Modifier::BOLD));
    f.render_widget(List::new(items).block(with_more(block, more)), area);
}

/// "↑ +N newer · ↓ +M older" — the rows a feed's scroll position hides, above and below,
/// plus an optional note (where the replay cursor marker went). `None` when nothing is
/// hidden. A feed that cut rows silently read as "this is everything" (checklist 5.3).
pub(crate) fn hidden_label(
    above: (usize, &str),
    below: (usize, &str),
    note: Option<&str>,
) -> Option<String> {
    let mut parts = Vec::new();
    if above.0 > 0 {
        parts.push(format!("↑ +{} {}", above.0, above.1));
    }
    if below.0 > 0 {
        parts.push(format!("↓ +{} {}", below.0, below.1));
    }
    parts.extend(note.map(str::to_string));
    (!parts.is_empty()).then(|| format!(" {} ", parts.join(" · ")))
}

/// The feed's block with its hidden-rows label on the bottom border (the same place and
/// color as the process pane's "+N more").
fn with_more(block: Block<'static>, more: Option<String>) -> Block<'static> {
    match more {
        Some(label) => block
            .title_bottom(Line::styled(label, Style::default().fg(Color::Yellow)).right_aligned()),
        None => block,
    }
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
    let inner_w = area.width.saturating_sub(2) as usize;
    let (rows, skip) = replay_story_rows(app, w, cap);
    // Chronological: earlier rows scroll off the top, later ones are cut at the bottom.
    // Only events are counted; the cursor marker, when cut, is named on its own.
    let skip_n = skip.min(rows.len());
    let end = (skip_n + cap).min(rows.len());
    let events = |r: &[Option<usize>]| r.iter().filter(|i| i.is_some()).count();
    let marker = if rows[..skip_n].contains(&None) {
        Some("cursor ↑")
    } else if rows[end..].contains(&None) {
        Some("cursor ↓")
    } else {
        None
    };
    let more = hidden_label(
        (events(&rows[..skip_n]), "earlier"),
        (events(&rows[end..]), "later"),
        marker,
    );
    let items: Vec<ListItem> = rows
        .into_iter()
        .map(|idx| {
            let line = match idx {
                Some(i) => fitted_event_line(&w.events[i], inner_w),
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

    let mark = super::focus_mark(app, Focus::Story);
    let filter = app
        .story_filter
        .label()
        .map(|l| format!(" [{l}]"))
        .unwrap_or_default();
    let (from, to) = (fmt_clock(w.from_ms), fmt_clock(w.to_ms));
    let block = super::pane_block(app, Focus::Story)
        .title(super::clip::pick(
            &[
                format!(" {mark}story — events {from}–{to}{filter} "),
                format!(" {mark}story{filter} "),
            ],
            inner_w,
        ))
        .title_style(Style::default().add_modifier(Modifier::BOLD));
    f.render_widget(List::new(items).block(with_more(block, more)), area);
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

/// [`event_line`] fitted to a feed row of `cols` columns: cut between whole words and
/// marked "…" — a hard clip ended a row on "likely full in ~6" (the text went on "min"),
/// a number that is not the one narrated.
pub(super) fn fitted_event_line(e: &Event, cols: usize) -> Line<'static> {
    super::clip::fit_spans(event_line(e).spans, cols, Style::default())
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
