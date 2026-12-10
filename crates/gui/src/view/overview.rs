//! "All GPUs": one card per device with its why-badge and a 5-minute util sparkline.
//! Click a card to open that device's dashboard.

use iced::widget::{button, column, container, grid, row, scrollable, Space};
use iced::{Alignment, Length};

use super::dashboard;
use super::widgets::*;
use crate::app::App;
use crate::app::Message;
use crate::chart::{Fmt, Pt, Series, TimeChart};
use crate::fmt;
use crate::history;
use crate::theme::Pal;
use crate::why::Level;
use gpuviewer_history::{SampleRollup, Tier};

/// The overview sparklines' window.
pub const SPARK_MS: u64 = 5 * 60_000;

/// A card's sparkline points and unrecorded spans over `[t0, t1]`: the recorded 10 s
/// rows (`rows`, `None` = no readable recording) before this window's first live
/// sample, then the live samples. With a recording, time covered by neither is hatched
/// (not recorded); without one, only gaps inside the live session are — the window
/// cannot know what happened before it opened.
pub fn spark_series(
    live: &[Pt],
    rows: Option<&[SampleRollup]>,
    t0: u64,
    t1: u64,
) -> (Vec<Pt>, Vec<(u64, u64)>, u64) {
    let first_live = live.first().map_or(u64::MAX, |p| p.t);
    let mut pts: Vec<Pt> = rows
        .unwrap_or_default()
        .iter()
        .filter(|r| r.bucket_ms + 10_000 < first_live)
        .map(|r| Pt::new(history::mid(r, Tier::TenSec), r.util_avg.map(f64::from)))
        .collect();
    pts.extend(live.iter().copied());
    let gap = if rows.is_some_and(|r| !r.is_empty()) {
        history::bucket_gap(Tier::TenSec)
    } else {
        crate::chart::GAP_BRIDGE_MS
    };
    let times: Vec<u64> = pts.iter().map(|p| p.t).collect();
    let from = if rows.is_some() {
        t0
    } else {
        first_live.clamp(t0, t1)
    };
    let holes = crate::chart::holes(&times, from, t1, gap);
    (pts, holes, gap)
}

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let units = app.settings.units;
    let d = dashboard::live(app);
    let t1 = app.model.last_frame_ms.unwrap_or_else(|| app.now());
    let t0 = t1.saturating_sub(SPARK_MS);
    let cards = d.cards.iter().map(|c| {
        let dimc = |col| if c.lost { pal.dim(col) } else { col };
        let mut ch: TimeChart<Message> = TimeChart::new(t0, t1, pal, units);
        let rows = app.overview_rows.as_ref().map(|(_, all)| {
            app.model
                .devices
                .get(c.idx)
                .and_then(|dev| all.iter().find(|(id, _)| *id == dev.id))
                .map_or(&[][..], |(_, r)| r.as_slice())
        });
        let (pts, holes, gap) = spark_series(&c.spark, rows, t0, t1);
        ch.series.push(
            Series::line("util", dimc(pal.util), pts, 0.0, 100.0, Fmt::Pct)
                .filled()
                .gap(gap),
        );
        ch.holes = holes;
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
                pill(badge_text(b.clone(), 11.0, fg), bg, fg, None)
            }
            // Green "OK" only for an OBSERVED all-clear (the same rule as the rail's
            // dot): a source that cannot see throttling, or a device with no sample
            // yet, gets a neutral badge that says so.
            None if c.clear => pill(
                badge_text("OK", 11.0, pal.green),
                Pal::alpha(pal.green, 0.12),
                pal.green,
                None,
            ),
            None => pill(
                badge_text(no_verdict(c), 11.0, pal.muted),
                pal.raised,
                pal.muted,
                None,
            ),
        };
        let body = column![
            row![
                idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
                // The name takes what the badge leaves, on one line (clipped, never
                // pushing the badge onto two lines).
                container(
                    semi(fmt::ellipsize(&c.name, 34), 15.0, dimc(pal.text))
                        .wrapping(iced::widget::text::Wrapping::None)
                )
                .width(Length::Fill)
                .clip(true),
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
            ch.view(Length::Fill, 70),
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

/// The neutral badge of a card with no observed all-clear.
pub(crate) fn no_verdict(c: &dashboard::Card) -> &'static str {
    if c.util.is_none() && c.mem_used.is_none() && c.temp.is_none() && c.power.is_none() {
        "no readings"
    } else {
        "throttle n/a"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::tests::{frame, sample};
    use crate::snapshots::{has_text, simulator, SNAP_SIZE};

    /// Cycle-1 grading: a card whose source cannot observe throttling (or that has no
    /// reading at all) showed a green "OK". Only an observed all-clear earns it.
    #[test]
    fn ok_is_only_shown_for_an_observed_all_clear() {
        let mut app = crate::snapshots::app_on(crate::app::Screen::Overview, false);
        app.model = Default::default();
        // throttle: None = unobservable.
        let _ = app.update(Message::Feed(crate::procs::Feed::Line(
            crate::wire::Line::Frame(Box::new(frame(
                app.now(),
                Some(sample(app.now(), 40.0, None, 1500)),
                None,
            ))),
        )));
        {
            let mut sim = simulator(SNAP_SIZE, view(&app));
            assert!(has_text(&mut sim, "throttle n/a"));
            assert!(!has_text(&mut sim, "OK"), "unobservable is never OK");
        }
        let _ = app.update(Message::Feed(crate::procs::Feed::Line(
            crate::wire::Line::Frame(Box::new(frame(
                app.now() + 1000,
                Some(sample(app.now() + 1000, 40.0, Some(false), 1500)),
                None,
            ))),
        )));
        let mut sim = simulator(SNAP_SIZE, view(&app));
        assert!(has_text(&mut sim, "OK"), "observed clear bits: OK");
    }
}
