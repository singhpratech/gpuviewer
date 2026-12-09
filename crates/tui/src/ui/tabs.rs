//! The device tab strip (shared by the dashboard and the timeline overview).

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Tabs;
use ratatui::Frame;

use super::vendor_color;
use crate::app::App;
use crate::collector::Shared;

pub(super) fn render_tabs(f: &mut Frame, area: Rect, app: &App, shared: &Shared) {
    let titles: Vec<Line> = shared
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
        .collect();
    let tabs = Tabs::new(titles)
        .select(app.selected)
        .highlight_style(Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED));
    f.render_widget(tabs, area);
}
