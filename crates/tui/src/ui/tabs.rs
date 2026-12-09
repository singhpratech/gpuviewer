//! The device tab strip (shared by the dashboard and the timeline overview).

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Tabs;
use ratatui::Frame;

use super::vendor_color;
use crate::app::App;
use crate::collector::Shared;

/// One title per device: the index badge, the name, and the LOST flag. Shared by the
/// renderer and [`tab_at`] so a click maps onto exactly what was drawn.
fn tab_titles(shared: &Shared) -> Vec<Line<'static>> {
    shared
        .infos
        .iter()
        .enumerate()
        .map(|(i, info)| {
            let mut spans = vec![
                Span::styled(
                    format!(" {} ", i),
                    Style::default()
                        .fg(Color::Black)
                        .bg(vendor_color(info.vendor)),
                ),
                Span::raw(format!(" {} ", info.name)),
            ];
            // A lost device is flagged in the strip itself so the dead tab is visible
            // while ANOTHER device is selected — per-device loss must never hide behind
            // tab selection (the footer stays quiet: the other devices are still live).
            if shared.lost.get(i).copied().flatten().is_some() {
                spans.push(Span::styled(
                    "LOST ",
                    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                ));
            }
            Line::from(spans)
        })
        .collect()
}

pub(super) fn render_tabs(f: &mut Frame, area: Rect, app: &App, shared: &Shared) {
    let tabs = Tabs::new(tab_titles(shared))
        .select(app.selected)
        .highlight_style(Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED));
    f.render_widget(tabs, area);
}

/// The device tab under column `x` of a tab strip drawn in `area`, mirroring the `Tabs`
/// widget's default geometry: one cell of padding either side of each title and a
/// one-cell divider between titles (a click on the divider selects nothing).
pub(super) fn tab_at(shared: &Shared, area: Rect, x: u16) -> Option<usize> {
    let mut start = area.x;
    for (i, title) in tab_titles(shared).iter().enumerate() {
        let end = start.saturating_add(title.width() as u16 + 2);
        if x >= start && x < end.min(area.right()) {
            return Some(i);
        }
        start = end.saturating_add(1);
        if start >= area.right() {
            break;
        }
    }
    None
}
