//! The setup screen overlay (F2 / `C`): process columns and chart panels, each row
//! `[x] name — what it is`, the cursor row reversed. When the list is taller than the
//! popup it scrolls to keep the cursor visible and says how many rows are hidden.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::app::App;

/// The overlay's lines and the line index of each selectable row (cursor → line).
fn lines(app: &App, cursor: usize) -> (Vec<Line<'static>>, Vec<usize>) {
    let head = Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    let mut out = vec![Line::styled(
        "Process columns — left to right as listed",
        head,
    )];
    let mut rows = Vec::new();
    let mut row = |out: &mut Vec<Line<'static>>, i: usize, on: bool, name: String, what: &str| {
        let mark = if on { "[x]" } else { "[ ]" };
        let mut style = Style::default();
        if !on {
            style = style.fg(Color::DarkGray);
        }
        if i == cursor {
            style = style.add_modifier(Modifier::REVERSED);
        }
        rows.push(out.len());
        out.push(Line::from(vec![
            Span::styled(format!(" {mark} {name:<12}"), style),
            Span::styled(format!(" {what}"), Style::default().fg(Color::DarkGray)),
        ]));
    };
    for (i, (c, on)) in app.layout.cols.iter().enumerate() {
        row(&mut out, i, *on, c.key().to_string(), c.describe());
    }
    out.push(Line::default());
    out.push(Line::styled("Chart panels — the order v cycles them", head));
    let n = app.layout.cols.len();
    for (k, (p, on)) in app.layout.panels.iter().enumerate() {
        row(&mut out, n + k, *on, p.label().to_string(), "");
    }
    (out, rows)
}

pub(crate) fn render_setup(f: &mut Frame, app: &App) {
    let Some(st) = &app.setup else { return };
    let area = f.area();
    let (all, rows) = lines(app, st.cursor);
    let width = 64.min(area.width.saturating_sub(2));
    let height = (all.len() as u16 + 2).min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + area.width.saturating_sub(width) / 2,
        y: area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    };
    let inner_h = usize::from(height.saturating_sub(2));
    let cur_line = rows.get(st.cursor).copied().unwrap_or(0);
    let scroll = (cur_line + 1).saturating_sub(inner_h);
    let hidden = all.len().saturating_sub(scroll + inner_h) + scroll;
    let bottom = match &app.notice {
        Some(n) => format!(" {n} "),
        None if hidden > 0 => format!(" +{hidden} more rows · ↑↓ "),
        None => " Space toggle · [ ] move · Esc/F2 save & close ".into(),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" setup — columns & chart panels ")
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .title_bottom(Line::from(bottom))
        .border_style(Style::default().fg(Color::Cyan));
    f.render_widget(Clear, popup);
    let inner = block.inner(popup);
    f.render_widget(block, popup);
    f.render_widget(Paragraph::new(all).scroll((scroll as u16, 0)), inner);
}
