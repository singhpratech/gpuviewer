//! The `?` help overlay: every key, grouped by mode, in a centered popup. The footer only
//! carries the essentials — this is where the full map lives, so nothing is lost by
//! keeping the footer short enough for an 80-column terminal.
//!
//! The overlay has the highest key precedence (help > process detail > filter input >
//! mode handlers); `?`, Esc or `q` close it, ↑↓/w/s/j/k scroll it. When the content does
//! not fit, the bottom border says how many lines are hidden below — a truncated list
//! must never pass for the whole list.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

use crate::app::App;

/// One titled group of `(keys, action)` rows.
pub(crate) struct Section {
    pub title: &'static str,
    pub rows: &'static [(&'static str, &'static str)],
}

/// The whole key map. Mirrors the SHARED KEYMAP of the 0.3 plan, including keys owned by
/// the overview/processes/charts work.
pub(crate) const SECTIONS: &[Section] = &[
    Section {
        title: "Live",
        rows: &[
            ("q / Esc", "quit"),
            ("Tab ←→ a/d", "switch GPU"),
            ("1-9", "jump to GPU N"),
            ("o", "multi-GPU overview"),
            ("i", "device info panel"),
            ("p", "pause / resume collection"),
            ("↑↓ w/s", "select a story event"),
            ("Enter", "replay at the selected event"),
            ("r", "replay at the newest recording"),
            ("t", "timeline overview"),
            ("c", "chart style (braille / solid)"),
            ("v", "cycle chart panels"),
            ("[ / ]", "chart window zoom out / in"),
            ("f", "story filter: all/warnings+/facts"),
        ],
    },
    Section {
        title: "Replay (10s rollups, 48h retention)",
        rows: &[
            ("Esc / r", "back to live (inert in `view`)"),
            ("←→ a/d", "scrub 10s"),
            ("PgUp/PgDn A/D", "scrub 5m"),
            ("Home/End g/G", "oldest / newest recorded"),
            ("Tab ⇧Tab", "switch GPU"),
            ("↑↓ w/s", "select event; Enter jumps to it"),
            ("t", "timeline overview"),
            ("c / f", "chart style / story filter"),
            ("q", "quit"),
        ],
    },
    Section {
        title: "Timeline",
        rows: &[
            ("t / Esc", "back (live; replay in `view`)"),
            ("+ / -", "zoom in / out (1h … 7d)"),
            ("←→ a/d", "cursor one column"),
            ("PgUp/PgDn A/D", "cursor ten columns"),
            ("Home/End g/G", "window edges"),
            ("Enter", "drill into replay at the cursor"),
            ("Tab ⇧Tab", "switch GPU"),
            ("q", "quit"),
        ],
    },
    Section {
        title: "Processes",
        rows: &[
            ("j / k", "select a process row"),
            ("S", "cycle sort key"),
            ("/", "filter processes (Esc clears)"),
            ("Space", "process detail (Esc closes)"),
            ("x", "show / hide recently exited"),
            ("u", "all-GPUs combined list"),
        ],
    },
    Section {
        title: "Overlays & mouse",
        rows: &[
            ("? / Esc", "close this help (↑↓ scroll)"),
            ("Ctrl-C", "quit from anywhere"),
            ("click a tab", "select that GPU"),
            ("wheel", "scroll story / process list"),
            ("click strips", "move the timeline cursor"),
        ],
    },
];

/// Width of the key column.
const KEY_W: usize = 15;

fn section_lines(s: &Section) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled(
        s.title,
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
    ))];
    for (k, what) in s.rows {
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {k:<KEY_W$}"),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw(*what),
        ]));
    }
    lines.push(Line::default());
    lines
}

/// The mouse line reflects the session: capture can be off by flag or config.
fn mouse_line(app: &App) -> Line<'static> {
    let text = if app.mouse {
        "  mouse on · off: --no-mouse or `mouse = false`"
    } else {
        "  mouse off (--no-mouse / config `mouse = false`)"
    };
    Line::styled(text, Style::default().fg(Color::DarkGray))
}

/// All lines in one column, in section order.
pub(crate) fn single_column(app: &App) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = SECTIONS.iter().flat_map(section_lines).collect();
    lines.push(mouse_line(app));
    lines
}

/// Total single-column line count — the key handler clamps the scroll offset to it.
pub(crate) fn line_count() -> usize {
    SECTIONS.iter().map(|s| s.rows.len() + 2).sum::<usize>() + 1
}

/// Popup width for one column of help.
const COL_W: u16 = 52;

pub(crate) fn render_help(f: &mut Frame, app: &App) {
    let area = f.area();
    // Two columns when there is room: Live + Replay left, the rest right.
    let two = area.width >= COL_W * 2 + 6;
    let (cols, content_h): (Vec<Vec<Line>>, usize) = if two {
        let split = 2;
        let left: Vec<Line> = SECTIONS[..split].iter().flat_map(section_lines).collect();
        let mut right: Vec<Line> = SECTIONS[split..].iter().flat_map(section_lines).collect();
        right.push(mouse_line(app));
        let h = left.len().max(right.len());
        (vec![left, right], h)
    } else {
        let lines = single_column(app);
        let h = lines.len();
        (vec![lines], h)
    };
    let width = if two { COL_W * 2 + 3 } else { COL_W + 2 }.min(area.width.saturating_sub(2));
    let height = (content_h as u16 + 2).min(area.height.saturating_sub(2));
    let popup = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    let inner_h = height.saturating_sub(2) as usize;
    let max_scroll = content_h.saturating_sub(inner_h);
    let scroll = (app.help_scroll as usize).min(max_scroll);
    let hidden_below = content_h.saturating_sub(scroll + inner_h);

    let bottom = if hidden_below > 0 {
        format!(" ↓ +{hidden_below} more lines · ↑↓ scroll · ?/esc close ")
    } else if scroll > 0 {
        " ↑ scroll up · ?/esc close ".to_string()
    } else {
        " ?/esc close ".to_string()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .title(" gpuviewer help — keys by mode ")
        .title_style(Style::default().add_modifier(Modifier::BOLD))
        .title_bottom(Line::from(bottom))
        .border_style(Style::default().fg(Color::Cyan));
    f.render_widget(Clear, popup);
    let inner = block.inner(popup);
    f.render_widget(block, popup);

    let col_areas: Vec<Rect> = if cols.len() == 2 {
        Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
            .spacing(1)
            .split(inner)
            .to_vec()
    } else {
        vec![inner]
    };
    for (lines, a) in cols.into_iter().zip(col_areas) {
        f.render_widget(Paragraph::new(lines).scroll((scroll as u16, 0)), a);
    }
}
