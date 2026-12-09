//! "All GPUs": one card per device with its why-badge and a 5-minute util sparkline.
//! Click a card to open that device's dashboard.

use iced::widget::{button, canvas, column, grid, row, scrollable, Space};
use iced::{Alignment, Length};

use super::dashboard;
use super::widgets::*;
use crate::app::App;
use crate::app::Message;
use crate::chart::{Fmt, Series, TimeChart};
use crate::fmt;
use crate::theme::Pal;
use crate::why::Level;

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let units = app.settings.units;
    let d = dashboard::live(app);
    let t1 = app.model.last_frame_ms.unwrap_or_else(|| app.now());
    let t0 = t1.saturating_sub(5 * 60_000);
    let cards = d.cards.iter().map(|c| {
        let dimc = |col| if c.lost { pal.dim(col) } else { col };
        let mut ch: TimeChart<Message> = TimeChart::new(t0, t1, pal, units);
        ch.series.push(
            Series::line(
                "util",
                dimc(pal.util),
                c.spark.clone(),
                0.0,
                100.0,
                Fmt::Pct,
            )
            .filled(),
        );
        ch.empty_note = Some("utilization not reported".into());
        let frac = c
            .mem_used
            .zip(c.mem_total)
            .map(|(u, t)| u as f64 / t.max(1) as f64);
        let badge: El<'_> = match &c.badge {
            Some((b, lvl)) => {
                let (bg, fg) = match lvl {
                    Level::Critical => (Pal::alpha(pal.red, 0.14), pal.red_text),
                    Level::Warning => (Pal::alpha(pal.amber, 0.14), pal.amber),
                    _ => (pal.raised, pal.muted),
                };
                pill(mono_b(b.clone(), 11.0, fg), bg, fg, None)
            }
            None => pill(
                mono_b("OK", 11.0, pal.green),
                Pal::alpha(pal.green, 0.12),
                pal.green,
                None,
            ),
        };
        let body = column![
            row![
                idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
                semi(fmt::ellipsize(&c.name, 34), 15.0, dimc(pal.text)),
                Space::new().width(Length::Fill),
                badge,
            ]
            .spacing(10)
            .align_y(Alignment::Center),
            row![
                big("util", fmt::pct_opt(c.util), pal.util, pal),
                big(
                    "VRAM",
                    units.used_of(c.mem_used, c.mem_total),
                    pal.vram,
                    pal
                ),
                big("temp", units.temp_opt(c.temp), pal.text, pal),
                big("power", fmt::watts_opt(c.power), pal.text, pal),
            ]
            .spacing(18),
            bar(frac, dimc(pal.vram), pal),
            canvas(ch).width(Length::Fill).height(70),
            t("utilization, last 5 min", 11.0, pal.muted),
        ]
        .spacing(10);
        button(body)
            .padding(14)
            .width(Length::Fill)
            .style(pal.card(false, c.lost))
            .on_press(Message::SelectDevice(c.idx))
            .into()
    });
    scrollable(
        column![
            row![
                semi(format!("All GPUs · {}", d.cards.len()), 18.0, pal.text),
                Space::new().width(Length::Fill),
                t("Click a GPU for its dashboard", 12.0, pal.muted),
            ]
            .align_y(Alignment::Center),
            grid(cards)
                .fluid(460)
                .spacing(14)
                .height(grid::Sizing::EvenlyDistribute(Length::Shrink)),
        ]
        .spacing(16)
        .padding([16, 20]),
    )
    .height(Length::Fill)
    .into()
}

fn big<'a>(label: &'static str, v: String, c: iced::Color, pal: Pal) -> El<'a> {
    column![t(label, 11.0, pal.muted), mono_b(v, 16.0, c)]
        .spacing(2)
        .into()
}
