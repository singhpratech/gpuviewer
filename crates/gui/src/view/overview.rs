//! "All GPUs": one card per device with its why-badge and a 5-minute util sparkline.
//! Click a card to open that device's dashboard.

use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, grid, row, scrollable, Space};
use iced::{Alignment, Length};

use super::dashboard;
use super::dashboard::na_why;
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
    let inner_w = card_inner_width(app.layout_width());
    let cards = d.cards.iter().map(|c| {
        let why = |metric: &str, key: &str| card_why(app, c.idx, metric, key);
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
        let in_window = |p: &&Pt| p.t >= t0 && p.t <= t1;
        // Samples in the window but no util among them: the device does not report it,
        // and the caption under the chart names the observed cause. No samples at all is
        // a different statement: nothing was recorded.
        let sampled = pts.iter().any(|p| in_window(&p));
        let unreported = sampled && !pts.iter().filter(in_window).any(|p| p.v.is_some());
        ch.series.push(
            Series::line("util", dimc(pal.util), pts, 0.0, 100.0, Fmt::Pct)
                .filled()
                .gap(gap),
        );
        ch.holes = holes;
        ch.empty_note = Some(if sampled {
            "utilization not reported".into()
        } else {
            "Nothing recorded in the last 5 min".into()
        });
        let util_why = why("utilization", "util");
        let caption = if unreported {
            util_why.clone()
        } else {
            "utilization, last 5 min".to_string()
        };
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
        // The name takes what the badge leaves, on one line, ellipsized to the room it
        // has. When the badge would leave it fewer than `NAME_MIN_CHARS`, the badge
        // drops to its own line instead ("NVID" beside "IDLE · low-power cadence" at
        // 320 px told nobody which GPU it was).
        let label = badge_label(c);
        let inline = badge_inline(inner_w, &label);
        let name = container(
            semi(
                fmt::ellipsize(&c.name, name_chars(inner_w, inline.then_some(&*label))),
                15.0,
                dimc(pal.text),
            )
            .wrapping(iced::widget::text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true);
        let head = row![
            idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
            name
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        let head: El<'_> = if inline {
            head.push(badge).into()
        } else {
            column![head, badge].spacing(6).into()
        };
        let body = column![
            head,
            // A reading never breaks inside itself ("320 / W"): each is one line, and
            // on a narrow card the row reflows whole readings onto the next line.
            row![
                big(
                    "util",
                    fmt::pct_opt(c.util),
                    pal.util,
                    c.util.is_none().then_some(util_why),
                    pal
                ),
                big(
                    "VRAM",
                    units.used_of(c.mem_used, c.mem_total),
                    pal.vram,
                    c.mem_used.is_none().then(|| why("memory use", "vram used")),
                    pal
                ),
                big(
                    "temp",
                    units.temp_opt(c.temp),
                    pal.text,
                    c.temp.is_none().then(|| why("temperature", "temp")),
                    pal
                ),
                big(
                    "power",
                    fmt::watts_opt(c.power),
                    pal.text,
                    c.power.is_none().then(|| why("board power", "power")),
                    pal
                ),
            ]
            .spacing(18)
            .wrap()
            .vertical_spacing(8),
            bar(frac, dimc(pal.vram), pal),
            ch.view(Length::Fill, 70),
            t(caption, 11.0, pal.muted),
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
                semi(
                    match app.model.unmonitored.len() {
                        0 => format!("All GPUs · {}", d.cards.len()),
                        n => format!("All GPUs · {} (+{n} not monitored)", d.cards.len()),
                    },
                    18.0,
                    pal.text
                ),
                Space::new().width(Length::Fill),
                t("Click a GPU for its dashboard", 12.0, pal.muted),
            ]
            .align_y(Alignment::Center),
            grid(cards)
                .fluid(CARD_MAX_W)
                .spacing(CARD_GAP)
                .height(grid::Sizing::EvenlyDistribute(Length::Shrink)),
        ]
        .push(
            crate::view::dashboard::unmonitored_cards(app, false)
                .unwrap_or_else(|| Space::new().height(0).into()),
        )
        .spacing(16)
        .padding([16, 20]),
    )
    .height(Length::Fill)
    .into()
}

/// One card reading: its label over its value, the value on ONE line; a "—" carries its
/// reason on hover.
fn big<'a>(
    label: &'static str,
    v: String,
    c: iced::Color,
    why: Option<String>,
    pal: Pal,
) -> El<'a> {
    let el: El<'a> = column![
        t(label, 11.0, pal.muted).wrapping(Wrapping::None),
        mono_b(v, 16.0, c).wrapping(Wrapping::None)
    ]
    .spacing(2)
    .into();
    match why {
        Some(w) => tip(el, w, pal),
        None => el,
    }
}

/// Why device `idx`'s `metric` is "—" on its card: the cause the backend OBSERVED on
/// the newest sample, else the source's structural reason — the same text as the
/// dashboard's legend chips (`na_why`). `key` is the absence table's name.
pub fn card_why(app: &App, idx: usize, metric: &str, key: &str) -> String {
    let dev = app.model.devices.get(idx);
    na_why(
        dev.and_then(|d| d.info.backend.as_deref()),
        metric,
        key,
        dev.and_then(|d| d.info.source_caveat.as_deref()),
        dev.and_then(|d| d.latest()),
    )
}

/// The text of a card's badge (as drawn), for the room it leaves the name.
pub(crate) fn badge_label(c: &dashboard::Card) -> String {
    match &c.badge {
        Some((b, _)) => b.clone(),
        None if c.clear => "OK".into(),
        None => no_verdict(c).into(),
    }
}

/// The inside width of one overview card on a window `layout_w` layout px wide: the
/// grid's own arithmetic (`fluid(CARD_MAX_W)`, spacing [`CARD_GAP`], the page's 20 px
/// side padding) minus the card's 14 px padding.
pub fn card_inner_width(layout_w: f32) -> f32 {
    let avail = (layout_w - 40.0).max(1.0);
    let cols = ((avail + CARD_GAP) / (CARD_MAX_W + CARD_GAP))
        .ceil()
        .max(1.0);
    let cell = (avail - CARD_GAP * (cols - 1.0)) / cols;
    (cell - 28.0).max(1.0)
}

/// The grid's widest card.
pub const CARD_MAX_W: f32 = 460.0;
/// The grid's spacing.
pub const CARD_GAP: f32 = 14.0;

/// The fewest characters of a GPU name a card keeps beside its badge ("NVIDIA G…");
/// with less room the badge goes on its own line under the name.
pub const NAME_MIN_CHARS: usize = 9;

/// How many characters of a GPU name fit beside the index chip — and `badge`, when it
/// shares the line — in a card `inner_w` px wide (15 px semibold measures ~7.5 px a
/// character on "GeForce RTX 4090 (mock)"; 8 leaves room for wider capitals; the badge's
/// 11 px mono is 6.6 px plus its padding and the row's spacing): cut by the room it has,
/// with an ellipsis — never mid-glyph. Never more than fits: a floor above the room
/// (it was 6) asked for more than the box held and the clip cut the name mid-word.
pub fn name_chars(inner_w: f32, badge: Option<&str>) -> usize {
    let badge_w = badge.map_or(0.0, |b| b.chars().count() as f32 * 6.6 + 22.0 + 10.0);
    ((inner_w - 24.0 - 10.0 - badge_w) / 8.0)
        .floor()
        .clamp(1.0, 60.0) as usize
}

/// Whether `badge` shares the name's line in a card `inner_w` px wide: only while the
/// name keeps [`NAME_MIN_CHARS`] beside it.
pub fn badge_inline(inner_w: f32, badge: &str) -> bool {
    name_chars(inner_w, Some(badge)) >= NAME_MIN_CHARS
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
