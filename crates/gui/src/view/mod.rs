//! Rendering. `view(app)` = header + the current screen + the toast. Views never query
//! the database: everything they draw was loaded into `App` by `update`.

pub mod dashboard;
pub mod feed;
pub mod overview;
pub mod procs;
pub mod record;
pub mod report;
pub mod settings;
pub mod timeline;
pub mod widgets;

use iced::widget::{button, column, container, row, stack, Space};
use iced::{Alignment, Length};

use crate::app::{App, Message, RecStatus, Screen};
use crate::fmt;
use crate::theme::Pal;
use widgets::*;

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let body: El<'_> = match app.screen {
        Screen::Live => dashboard::view(app, dashboard::live(app)),
        Screen::Replay => dashboard::view(app, dashboard::replay(app)),
        Screen::Overview => overview::view(app),
        Screen::Timeline => timeline::view(app),
        Screen::Record => record::view(app),
        Screen::Report => report::view(app),
        Screen::Settings => settings::view(app),
    };
    let page = column![header(app), body];
    let mut layers = stack![container(page)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(pal.ground())];
    if let Some((msg, err, _)) = &app.toast {
        layers = layers.push(
            container(
                container(
                    row![
                        t(
                            msg.clone(),
                            13.0,
                            if *err { pal.red_text } else { pal.text }
                        ),
                        button(t("Dismiss", 12.0, pal.link))
                            .style(pal.link_btn())
                            .on_press(Message::DismissToast),
                    ]
                    .spacing(14)
                    .align_y(Alignment::Center),
                )
                .padding([10, 14])
                .style(pal.tooltip()),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(20)
            .align_x(iced::alignment::Horizontal::Right)
            .align_y(iced::alignment::Vertical::Bottom),
        );
    }
    layers.into()
}

fn nav_btn<'a>(app: &'a App, label: &'static str, s: Screen) -> El<'a> {
    let pal = app.pal();
    let on = app.screen == s
        || (s == Screen::Live && app.screen == Screen::Overview)
        || (s == Screen::Live && app.screen == Screen::Record && app.prev_screen == Screen::Live);
    button(text_of(label, on, pal))
        .padding([6, 12])
        .style(pal.seg(on))
        .on_press(Message::Nav(s))
        .into()
}

fn text_of<'a>(label: &'static str, on: bool, pal: Pal) -> El<'a> {
    if on {
        semi(label, 13.0, pal.text).into()
    } else {
        t(label, 13.0, pal.muted).into()
    }
}

/// The top bar: brand, screens, host CPU/RAM, honesty pills, recording status.
pub fn header(app: &App) -> El<'_> {
    let pal = app.pal();
    let units = app.settings.units;
    let mut left = row![
        icon(Icon::Logo, 22.0, pal),
        semi("gpuviewer", 16.0, pal.text),
        container(
            row![
                nav_btn(app, "Live", Screen::Live),
                nav_btn(app, "Timeline", Screen::Timeline),
                nav_btn(app, "Replay", Screen::Replay),
                nav_btn(app, "Report", Screen::Report),
            ]
            .spacing(2)
        )
        .padding(2)
        .style(pal.sunken()),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if app.model.is_simulated() {
        left = left.push(tip(
            pill(mono_b("Simulated data", 11.0, pal.purple), Pal::alpha(pal.purple, 0.14), pal.purple, None),
            "Running against the mock backend (--mock or no GPU found). Recorded to the separate mock database."
                .into(),
            pal,
        ));
    }
    // Where the live numbers come from: the tray's collector, or this window's own.
    if let Some(src) = app
        .live_source
        .as_ref()
        .filter(|_| app.screen != Screen::Replay)
    {
        left = left.push(tip(
            pill(
                mono_b(src.label(), 11.0, pal.muted),
                pal.raised,
                pal.muted,
                Some(pal.border),
            ),
            src.tooltip(),
            pal,
        ));
    }
    if app.screen == Screen::Replay {
        left = left.push(pill(
            mono_b("REPLAY", 11.0, pal.amber),
            Pal::alpha(pal.amber, 0.14),
            pal.amber,
            None,
        ));
    }
    let now = app.now();
    if app.screen != Screen::Replay {
        if let Some(stale) = app.model.stale_for(now, app.interval_ms()) {
            left = left.push(tip(
                pill(mono_b(format!("STALE {}", fmt::dur(stale)), 11.0, pal.red_text), Pal::alpha(pal.red, 0.14), pal.red_text, None),
                "No frame from the collector for longer than its stall threshold (max(3×cadence, 5s)). \
                 Numbers on screen are the last ones received."
                    .into(),
                pal,
            ));
        }
    }

    let host = app.model.host.as_ref();
    let cpu = host.and_then(|h| h.cpu_pct).map(fmt::pct);
    let ram = host.and_then(|h| h.mem_used_bytes.zip(h.mem_total_bytes));
    let host_el = row![
        t("CPU", 12.0, pal.muted),
        value_or_na(
            cpu,
            "Host CPU is not readable here yet (needs two readings).",
            12.0,
            pal.text,
            pal
        ),
        t("RAM", 12.0, pal.muted),
        value_or_na(
            ram.map(|(u, tot)| format!("{} / {}", units.bytes(u), units.bytes(tot))),
            "Host memory is not readable here.",
            12.0,
            pal.text,
            pal
        ),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let (rec_dot, rec_text, rec_tip) = match &app.rec {
        RecStatus::Recording { kept_ms, holder } => (
            pal.red,
            format!("Recording · {} kept", fmt::dur(*kept_ms)),
            rec_tooltip(app.tray_owns_recording(), holder.as_deref()),
        ),
        RecStatus::Paused(why) => (pal.amber, "Recording starting".to_string(), why.clone()),
        RecStatus::Off(why) => (pal.muted, "Not recording".to_string(), why.clone()),
        RecStatus::Unknown => (
            pal.muted,
            "Recording status unknown".to_string(),
            app.db_error
                .clone()
                .unwrap_or_else(|| "No recording database is readable yet.".into()),
        ),
    };
    let rec = tip(
        container(
            row![dot(rec_dot, 8.0), t(rec_text, 12.0, pal.text)]
                .spacing(6)
                .align_y(Alignment::Center),
        )
        .padding([4, 10])
        .style(Pal::pill(pal.raised, pal.text, Some(pal.border))),
        rec_tip,
        pal,
    );
    let gear = button(icon(Icon::Gear, 18.0, pal))
        .padding(6)
        .style(pal.ghost())
        .on_press(Message::Nav(Screen::Settings));
    container(
        row![left, Space::new().width(Length::Fill), host_el, rec, gear]
            .spacing(16)
            .align_y(Alignment::Center),
    )
    .padding([10, 20])
    .width(Length::Fill)
    .style(pal.header())
    .into()
}

/// The replay strip: REPLAY + timestamp, step/seek, back to live.
/// Who is writing the history, for the recording pill's tooltip. `holder` is the lock
/// holder's own note; without one we say only what we launched, never more.
pub fn rec_tooltip(tray_owns: bool, holder: Option<&str>) -> String {
    use gpuviewer_history::store::TRAY_RECORDER;
    match (tray_owns, holder) {
        (true, None) | (true, Some(TRAY_RECORDER)) => {
            "The tray (gpuviewer-tray) is writing the history. Closing this window keeps it recording."
                .to_string()
        }
        (true, Some(h)) => format!(
            "Another recorder ({h}) holds the history lock and is writing it; gpuviewer-tray \
             takes over when it exits."
        ),
        (false, None) => {
            "This window's collector is recording (--no-tray). Closing the window stops it."
                .to_string()
        }
        (false, Some(h)) => format!(
            "{h} holds the history lock and is writing it; this window shows live data \
             and replays that recording."
        ),
    }
}

pub fn replay_bar(app: &App, at: u64) -> El<'_> {
    let pal = app.pal();
    let step = |label: &'static str, m: Message| -> El<'_> {
        button(t(label, 12.0, pal.text))
            .padding([5, 10])
            .style(pal.ghost())
            .on_press(m)
            .into()
    };
    let span = app
        .replay
        .span
        .map(|(a, b)| format!("recording {} → {}", fmt::date_hm(a), fmt::date_hm(b)))
        .unwrap_or_else(|| "no recording".into());
    container(
        row![
            pill(
                mono_b("REPLAY", 12.0, pal.amber),
                Pal::alpha(pal.amber, 0.14),
                pal.amber,
                None
            ),
            mono_b(fmt::day_clock(at), 15.0, pal.text),
            t(span, 12.0, pal.muted),
            Space::new().width(Length::Fill),
            step("◀ event", Message::ReplayEvent(false)),
            step("−1m", Message::ReplayStep(-60_000)),
            step("−10s", Message::ReplayStep(-10_000)),
            step("+10s", Message::ReplayStep(10_000)),
            step("+1m", Message::ReplayStep(60_000)),
            step("event ▶", Message::ReplayEvent(true)),
            button(semi("Back to live", 13.0, pal.bg))
                .padding([6, 12])
                .style(pal.primary_btn())
                .on_press(Message::Nav(Screen::Live)),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .padding([10, 14])
    .width(Length::Fill)
    .style(pal.banner(pal.amber, true))
    .into()
}

#[cfg(test)]
mod rec_tooltip_tests {
    use super::rec_tooltip;

    /// The pill must never credit the tray with a recording another gpuviewer writes
    /// (the tray's child waits on the held lock until that session exits).
    #[test]
    fn the_recording_pill_names_the_real_lock_holder() {
        assert!(rec_tooltip(true, None).contains("gpuviewer-tray"));
        assert!(rec_tooltip(true, Some("gpuviewer-tray")).contains("keeps it recording"));
        let other = rec_tooltip(true, Some("gpuviewer"));
        assert!(other.contains("Another recorder (gpuviewer)"), "{other}");
        assert!(!other.contains("keeps it recording"), "{other}");
        assert!(rec_tooltip(false, None).contains("--no-tray"));
        assert!(rec_tooltip(false, Some("gpuviewer-tray")).starts_with("gpuviewer-tray holds"));
    }
}
