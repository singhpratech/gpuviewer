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

/// The whole key map — exactly the keys the handlers in `app.rs` implement (a planned
/// key that never landed must not be advertised here; `help_lists_every_bound_key`
/// pins the list).
pub(crate) const SECTIONS: &[Section] = &[
    Section {
        title: "Live",
        rows: &[
            ("q / Esc", "quit (Esc closes panels first)"),
            ("←→ a/d [ ]", "switch GPU"),
            ("0-9", "jump to GPU N (the tab chip)"),
            ("Tab ⇧Tab", "focus processes ⇄ story ⇄ info (▸)"),
            ("↑↓", "move in the focused pane"),
            ("o", "multi-GPU overview"),
            ("i", "device info panel (↑↓ scrolls it)"),
            ("p", "pause / resume collection"),
            ("w / s", "select a story event (any focus)"),
            ("Enter", "story: replay there; procs: detail"),
            ("e", "event detail + raw evidence"),
            ("r", "replay at the newest recording"),
            ("t", "timeline overview"),
            ("c", "chart style (braille / solid)"),
            ("v", "cycle chart panels"),
            ("F2 / C", "setup: columns & chart panels"),
            ("+ / -", "chart window narrower / wider"),
            ("f", "story filter: all/warnings+/facts"),
        ],
    },
    Section {
        title: "Overview (o)",
        rows: &[
            ("↑↓ w/s j/k", "select a GPU"),
            ("Enter", "open it on the dashboard"),
            ("o / Esc", "close (never quits)"),
            ("0-9", "jump to GPU N"),
        ],
    },
    Section {
        title: "Replay (10s rollups, 48h retention)",
        rows: &[
            ("Esc / r", "back to live (inert in `view`)"),
            ("←→ a/d", "scrub 10s"),
            ("PgUp/PgDn A/D", "scrub 5m"),
            ("Home/End g/G", "oldest / newest recorded"),
            ("[ ] 0-9", "switch GPU"),
            ("Tab ⇧Tab", "focus processes ⇄ story (▸)"),
            ("↑↓ w/s", "focused pane / story; Enter acts"),
            ("e", "event detail + raw evidence"),
            ("t", "timeline overview"),
            ("i / v", "info panel / chart panels"),
            ("F2 / C", "setup: columns & chart panels"),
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
            ("Tab [ ] 0-9", "switch GPU (⇧Tab back; no panes)"),
            ("q", "quit"),
        ],
    },
    Section {
        title: "Processes (live & replay)",
        rows: &[
            ("↑↓ j/k", "select a process row (↑↓: focused)"),
            ("S", "cycle sort (11 columns, see title)"),
            ("R", "reverse sort (unknown stays last)"),
            ("T", "process tree by parent pid (live)"),
            ("K", "end YOUR selected/marked (confirm)"),
            ("K then m", "more: HUP USR1 USR2 STOP CONT"),
            ("m", "mark/unmark for one K (Esc clears)"),
            ("/", "filter; Enter keeps, Esc clears"),
            ("Space", "process detail (Esc closes)"),
            ("Enter (detail)", "replay from when it was first seen"),
            ("e (detail)", "its environment (yours; redacted)"),
            ("x", "processes that left the GPU (live)"),
            ("u", "all-GPUs combined list"),
        ],
    },
    Section {
        title: "Setup (F2 / C)",
        rows: &[
            ("↑↓ j/k", "move the cursor"),
            ("Space Enter", "show / hide (name always shows)"),
            ("[ ]", "move the row up / down"),
            ("Esc F2 C q", "close; saves to config.toml"),
        ],
    },
    Section {
        title: "Overlays & mouse",
        rows: &[
            ("? / Esc", "close this help (↑↓ scroll)"),
            ("Ctrl-C", "quit from anywhere"),
            ("click a tab", "select that GPU"),
            ("click a row", "select that event / process"),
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

/// The About block at the end of the overlay: version, tagline, author, license and
/// the repository, from the one table the window app and the tray share
/// (`gpuviewer_ipc::about`); the full credits are one command away.
pub(crate) fn about_lines() -> Vec<Line<'static>> {
    use gpuviewer_ipc::about;
    let dim = Style::default().fg(Color::DarkGray);
    let mut lines = vec![
        Line::default(),
        Line::from(Span::styled(
            "About",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )),
        Line::from(Span::styled(
            format!("  gpuviewer {}", env!("CARGO_PKG_VERSION")),
            Style::default().add_modifier(Modifier::BOLD),
        )),
    ];
    // The tagline, word-wrapped to the column.
    let mut cur = String::from(" ");
    for w in gpuviewer_ipc::TAGLINE.split(' ') {
        if cur.chars().count() + 1 + w.chars().count() > usize::from(COL_W) - 2 {
            lines.push(Line::raw(std::mem::replace(&mut cur, " ".into())));
        }
        cur.push(' ');
        cur.push_str(w);
    }
    lines.push(Line::raw(cur));
    lines.push(Line::raw(format!(
        "  by {} · {}",
        about::AUTHOR,
        about::LICENSE
    )));
    lines.push(Line::raw(format!("  {}", about::REPO_URL)));
    lines.push(Line::styled(
        "  credits: gpuviewer about (all we build on)",
        dim,
    ));
    lines
}

/// All lines in one column, in section order.
pub(crate) fn single_column(app: &App) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = SECTIONS.iter().flat_map(section_lines).collect();
    lines.push(mouse_line(app));
    lines.extend(about_lines());
    lines
}

/// Total single-column line count — the key handler clamps the scroll offset to it.
pub(crate) fn line_count() -> usize {
    SECTIONS.iter().map(|s| s.rows.len() + 2).sum::<usize>() + 1 + about_lines().len()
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
        right.extend(about_lines());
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

#[cfg(test)]
mod tests {
    use super::SECTIONS;

    /// The overlay advertises exactly the 0.3 keys that landed: every bound key is
    /// listed, and the planned-but-replaced "1-9" (GPU chips count from 0) is not.
    #[test]
    fn help_lists_every_bound_key() {
        let keys: Vec<&str> = SECTIONS
            .iter()
            .flat_map(|s| s.rows.iter().map(|(k, _)| *k))
            .collect();
        let has = |want: &str| keys.iter().any(|k| k.split([' ', '/']).any(|p| p == want));
        for want in [
            "0-9", "o", "i", "v", "[", "]", "j", "k", "S", "Space", "x", "u", "?", "c", "f", "t",
            "r", "p", "+", "-", "e", "R", "T", "K", "Tab", "↑↓", "F2", "C", "m",
        ] {
            assert!(has(want), "help is missing {want:?}: {keys:?}");
        }
        assert!(keys.iter().any(|k| k.starts_with('/')), "the filter key");
        assert!(
            !keys.iter().any(|k| k.contains("1-9")),
            "digits are 0-9, not 1-9"
        );
    }

    /// The owner's request: `?` carries an About block — version, tagline, author,
    /// license, the repository, and where the full credits are — from the shared table.
    #[test]
    fn help_ends_with_the_about_block() {
        let text: String = super::about_lines()
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect();
        for want in [
            concat!("gpuviewer ", env!("CARGO_PKG_VERSION")),
            "the GPU task manager",
            gpuviewer_ipc::about::AUTHOR,
            gpuviewer_ipc::about::LICENSE,
            gpuviewer_ipc::about::REPO_URL,
            "credits: gpuviewer about",
        ] {
            assert!(text.contains(want), "{want:?} missing:\n{text}");
        }
        for l in super::about_lines() {
            assert!(
                l.width() <= usize::from(super::COL_W),
                "about line wider than the column: {l}"
            );
        }
    }

    /// Every row fits its column whole: a key shorter than the key column (a 16-char key
    /// ran into its description: "0-9switch GPU") and a description that is not cut at
    /// the column edge ("unknown stays las").
    #[test]
    fn every_help_row_fits_its_column() {
        for s in SECTIONS {
            for (k, what) in s.rows {
                assert!(k.chars().count() < super::KEY_W, "key too wide: {k:?}");
                let w = 2 + super::KEY_W + what.chars().count();
                assert!(w <= usize::from(super::COL_W), "{k:?} {what:?} is {w} wide");
            }
        }
    }
}
