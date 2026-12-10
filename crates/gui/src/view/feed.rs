//! "What happened": the narrated event feed, FACT/LIKELY chips, the facts/warnings
//! filter, and each event's evidence one hover away.

use gpuviewer_core::{Confidence, Event, EventKind};
use iced::widget::{button, column, container, mouse_area, row, Space};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, EvKey, FeedFilter, Focus, Message, Screen};
use crate::fmt;

pub const MAX_EVENTS: usize = 14;

/// The events the feed shows, newest first, filtered. Live: this session's feed for the
/// selected device, merged with what the recording holds for the chart's window (the
/// drawer counts both, and the chart draws both as dots — a feed of only this session
/// said "nothing has happened" beside 28 recorded dots); Replay: the recorded window
/// around the cursor.
pub fn events(app: &App, replay_at: Option<u64>) -> Vec<Event> {
    let mut v: Vec<Event> = match replay_at {
        Some(at) => {
            let dev = app
                .replay
                .devices
                .get(app.replay.sel)
                .map(|d| d.device_id.clone());
            let mut v: Vec<Event> = app
                .replay
                .events
                .iter()
                .filter(|e| e.ts_ms <= at + 60_000)
                .filter(|e| dev.as_ref().is_none_or(|d| e.device == *d) || host_wide(e))
                .cloned()
                .collect();
            v.reverse();
            v
        }
        None => {
            let dev = app.model.devices.get(app.sel).map(|d| d.id.clone());
            let mut v: Vec<Event> = app.model.events_for(dev.as_ref()).cloned().collect();
            let cache = &app.range_cache;
            if dev.is_some() && cache.dev == dev {
                let (t0, t1) = app.live_window();
                let recorded: Vec<Event> = cache
                    .events
                    .iter()
                    .filter(|e| e.ts_ms >= t0 && e.ts_ms <= t1)
                    .filter(|e| dev.as_ref().is_some_and(|d| e.device == *d))
                    .filter(|e| !v.iter().any(|x| same_event(x, e)))
                    .cloned()
                    .collect();
                if !recorded.is_empty() {
                    v.extend(recorded);
                    // Newest first; a stable sort keeps the session's own order on ties.
                    v.sort_by_key(|e| std::cmp::Reverse(e.ts_ms));
                }
            }
            v
        }
    };
    v.retain(|e| app.feed_filter.keeps(e));
    v
}

/// The rows the feed shows, in order, as selection keys (keyboard navigation).
pub fn visible_keys(app: &App) -> Vec<EvKey> {
    let replay_at = (app.screen == Screen::Replay).then_some(app.replay.at);
    events(app, replay_at)
        .iter()
        .take(MAX_EVENTS)
        .map(EvKey::of)
        .collect()
}

/// The same narrated event (the recording's dedupe key, less the kind it implies).
fn same_event(a: &Event, b: &Event) -> bool {
    a.ts_ms == b.ts_ms && a.device == b.device && a.title == b.title
}

/// Live: this event came from the recording, not from this session's feed.
pub fn is_recorded(app: &App, e: &Event) -> bool {
    !app.model.events.iter().any(|x| same_event(x, e))
}

fn host_wide(e: &Event) -> bool {
    matches!(
        e.kind,
        EventKind::HostSuspended
            | EventKind::RecordingStarted
            | EventKind::RecordingStopped
            | EventKind::RecordingDegraded
            | EventKind::CollectorStall
    )
}

pub fn panel<'a>(app: &'a App, replay_at: Option<u64>) -> El<'a> {
    let pal = app.pal();
    let evs = events(app, replay_at);
    let seg = |label: &'static str, f: FeedFilter| -> El<'a> {
        button(t(
            label,
            12.0,
            if app.feed_filter == f {
                pal.text
            } else {
                pal.muted
            },
        ))
        .padding([4, 9])
        .style(pal.seg(app.feed_filter == f))
        .on_press(Message::FeedFilter(f))
        .into()
    };
    let head = row![
        semi("What happened", 14.0, pal.text),
        Space::new().width(Length::Fill),
        container(
            row![
                seg("All", FeedFilter::All),
                seg("Warnings", FeedFilter::Warnings),
                seg("Facts", FeedFilter::Facts)
            ]
            .spacing(2)
        )
        .padding(2)
        .style(pal.sunken()),
    ]
    .align_y(Alignment::Center);
    let mut list = column![].spacing(12);
    let focused = app.focus == Focus::Events;
    for e in evs.iter().take(MAX_EVENTS) {
        let fact = e.confidence == Confidence::Fact;
        let selected = app.sel_event.as_ref() == Some(&EvKey::of(e));
        let mut title = row![
            dot(sev_color(e.severity, pal), 8.0),
            mono(fmt::clock(e.ts_ms), 12.0, pal.muted),
            conf_chip(fact, if fact { "FACT" } else { "LIKELY" }, pal),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if replay_at.is_none() && is_recorded(app, e) {
            // Before this window opened: from the recording, not this session.
            title = title.push(tip(
                t("recorded", 11.0, pal.muted),
                "From the recording (before this window opened)".into(),
                pal,
            ));
        }
        let dev_name = app.device_label(&e.device);
        title = title.push(Space::new().width(Length::Fill));
        let body = column![
            title,
            t(e.title.clone(), 13.0, pal.text),
            t(fmt::ellipsize(&dev_name, 40), 11.0, pal.muted),
        ]
        .spacing(4);
        let ev = format!(
            "Evidence: {}{}",
            e.evidence,
            if fact {
                ""
            } else {
                "\nAn inference — \"likely\", not asserted."
            }
        );
        let item: El<'a> = if replay_at.is_none() && app.db.is_some() {
            button(body)
                .padding(0)
                .style(pal.link_btn())
                .on_press(Message::Rewind(Some(e.device.clone()), e.ts_ms))
                .into()
        } else if replay_at.is_some() {
            button(body)
                .padding(0)
                .style(pal.link_btn())
                .on_press(Message::ReplayAt(e.ts_ms))
                .into()
        } else {
            body.into()
        };
        let item: El<'a> = if selected {
            container(item)
                .padding([4, 6])
                .width(Length::Fill)
                .style(selected_style(pal, focused))
                .into()
        } else {
            item
        };
        list = list.push(tip(item, ev, pal));
    }
    if evs.len() > MAX_EVENTS {
        list = list.push(t(
            format!("+{} more", evs.len() - MAX_EVENTS),
            12.0,
            pal.muted,
        ));
    }
    if evs.is_empty() {
        let msg = match (replay_at, app.feed_filter) {
            (_, FeedFilter::All) if replay_at.is_some() => "No events recorded around this moment.",
            (_, FeedFilter::All) => {
                "Nothing has happened in this window — quiet is the normal case."
            }
            _ => "No events match this filter.",
        };
        list = list.push(t(msg, 13.0, pal.muted));
    }
    let foot = if replay_at.is_some() {
        "Click an event (or Tab, ↑/↓, Enter) to move the cursor there. Hover for the evidence."
    } else {
        "FACT = read from the driver. LIKELY = an inference, dashed. Click (or Tab, ↑/↓, Enter) to rewind; hover for evidence."
    };
    mouse_area(
        container(column![head, list, t(foot, 12.0, pal.muted)].spacing(12))
            .padding([14, 16])
            .width(Length::Fill)
            .style(pal.pane(focused)),
    )
    .on_press(Message::SetFocus(Focus::Events))
    .into()
}

fn selected_style(
    pal: crate::theme::Pal,
    focused: bool,
) -> impl Fn(&iced::Theme) -> container::Style {
    move |_| container::Style {
        background: Some(pal.selected.into()),
        border: iced::Border {
            color: crate::theme::Pal::alpha(pal.util, 0.6),
            width: if focused { 1.0 } else { 0.0 },
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}
