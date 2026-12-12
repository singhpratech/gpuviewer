//! Timeline overview: one strip per recorded device, the event lane, the 1h–7d zoom
//! ladder; a click drills into replay at that moment.

use gpuviewer_core::DeviceId;
use gpuviewer_core::EventKind;
use gpuviewer_history::SampleRollup;
use gpuviewer_history::Tier;
use iced::widget::{button, column, container, row, scrollable, Space};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, Message, ZOOMS};
use crate::chart::{auto_range, Fmt, Marker, Series, TimeChart};
use crate::fmt;
use crate::history;

/// The Timeline header fits on one line from this layout width.
pub const TL_HEAD_WIDE_W: f32 = 940.0;
/// The least layout width (px) at which a device strip's header keeps its name and its
/// "10s rollups · N throttled buckets" note on one line: the page and panel padding
/// (68 px), the badge, a long GPU name (~250 px) and the note (~220 px).
pub const TL_STRIP_HEAD_WIDE_W: f32 = 640.0;

/// The first-run note ([`App::young_history_note`]) as a highlighted strip.
pub fn young_note(app: &App, note: String) -> El<'_> {
    let pal = app.pal();
    container(t(note, 13.0, pal.text))
        .padding([10, 14])
        .width(Length::Fill)
        .style(pal.tooltip())
        .into()
}

/// What an empty strip says. "Nothing recorded" only when the window holds no row for
/// the GPU; rows whose utilization and memory use are all unreported (a real i915 iGPU
/// without fdinfo access) were recorded — the strip is unhatched — so it says that, with
/// the cause the live backend observes when the GPU is present now (the legend's text).
pub(crate) fn strip_note(app: &App, dev: &DeviceId, rows: &[SampleRollup]) -> String {
    if rows.is_empty() {
        return "Nothing recorded for this GPU in this window".into();
    }
    let mut lines =
        vec!["Recorded, but this GPU reported no utilization or memory use here".to_string()];
    // The per-reading causes only when this GPU is connected now to give one — the SAME
    // text the replay hero shows for these rows (`recorded_why`).
    if app.model.devices.iter().any(|d| d.id == *dev) {
        use crate::view::dashboard::recorded_why;
        lines.push(recorded_why(app, dev, "utilization", "util"));
        lines.push(recorded_why(app, dev, "memory use", "vram used"));
    }
    lines.join("\n")
}

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let units = app.settings.units;
    let tl = &app.timeline;
    let (t0, t1) = tl.window;
    let zooms = row(ZOOMS.iter().enumerate().map(|(i, (_, label))| {
        button(t(
            *label,
            12.0,
            if i == tl.zoom { pal.text } else { pal.muted },
        ))
        .padding([5, 10])
        .style(pal.seg(i == tl.zoom))
        .on_press(Message::TlZoom(i))
        .into()
    }))
    .spacing(2);
    let nav = |label: &'static str, m: Message| -> El<'_> {
        button(t(label, 12.0, pal.text))
            .padding([5, 10])
            .style(pal.ghost())
            .on_press(m)
            .into()
    };
    let title = semi("Timeline", 18.0, pal.text);
    let span = mono(
        if t1 > t0 {
            format!("{} → {}", fmt::date_hm(t0), fmt::date_hm(t1))
        } else {
            String::new()
        },
        12.0,
        pal.muted,
    );
    let controls = row![
        nav("← earlier", Message::TlPan(-1)),
        nav("later →", Message::TlPan(1)),
        nav("now", Message::TlNow),
        container(zooms).padding(2).style(pal.sunken()),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    // One line on a wide window; below [`TL_HEAD_WIDE_W`] the controls get a line of
    // their own and wrap (the zoom ladder below the pan buttons on a phone-sized window)
    // — one squeezed row pushed "later", "now" and every rung off a 320 px window.
    let head: El<'_> = if app.layout_width() >= TL_HEAD_WIDE_W {
        row![title, span, Space::new().width(Length::Fill), controls]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
    } else {
        column![
            row![title, span]
                .spacing(10)
                .align_y(Alignment::Center)
                .wrap(),
            controls.wrap().vertical_spacing(8),
        ]
        .spacing(8)
        .into()
    };

    let mut body = column![head].spacing(14);
    if app.db.is_none() {
        body = body.push(
            container(t(
                format!(
                    "No recording to show: {}",
                    app.db_error
                        .clone()
                        .unwrap_or_else(|| "the history database is not readable yet".into())
                ),
                14.0,
                pal.text,
            ))
            .padding(16)
            .width(Length::Fill)
            .style(pal.panel()),
        );
        return scrollable(body.padding([16, 20]))
            .height(Length::Fill)
            .into();
    }

    if let Some(note) = app.young_history_note(tl.span) {
        body = body.push(young_note(app, note));
    }
    // The keyboard cursor (←/→ moved it): where Enter will replay.
    if let Some(c) = tl.cursor {
        body = body.push(mono(
            format!("cursor {} · Enter replays here", fmt::date_hm(c)),
            12.0,
            pal.text2,
        ));
    }

    // Event lane across all devices.
    let mut lane: TimeChart<Message> = TimeChart::new(t0, t1, pal, units);
    lane.markers = tl
        .events
        .iter()
        .filter(|e| {
            !matches!(
                e.kind,
                EventKind::ProcessAttached | EventKind::ProcessExited
            )
        })
        .map(|e| Marker {
            t: e.ts_ms,
            color: sev_color(e.severity, pal),
            label: format!("{} · {}", app.device_label(&e.device), e.title),
        })
        .collect();
    lane.axis = true;
    lane.cursor = tl.cursor;
    lane.on_click = Some(Box::new(|t| Message::Rewind(None, t)));
    lane.on_gesture = Some(Box::new(Message::TlGesture));
    let shown = lane.markers.len();
    body = body.push(
        container(
            column![
                row![
                    semi("Events", 14.0, pal.text),
                    Space::new().width(Length::Fill),
                    t(
                        format!("{shown} in view (process attach/exit hidden)"),
                        12.0,
                        pal.muted
                    )
                ],
                lane.view(Length::Fill, 54),
            ]
            .spacing(6),
        )
        .padding([12, 14])
        .style(pal.panel()),
    );

    if tl.strips.is_empty() {
        body = body.push(t("Nothing recorded in this window.", 13.0, pal.muted));
    }
    for (dev, tier, rows) in &tl.strips {
        let util = history::pts(rows, *tier, |r| r.util_avg.map(f64::from));
        let vram = history::pts(rows, *tier, |r| r.mem_avg.map(|v| v as f64));
        let vhi = dev
            .mem_total_bytes
            .map(|v| v as f64)
            .unwrap_or_else(|| auto_range(vram.iter().filter_map(|p| p.v), 0.0, 1.0, 1.1).1);
        let gap = history::bucket_gap(*tier);
        let mut ch: TimeChart<Message> = TimeChart::new(t0, t1, pal, units);
        ch.series.push(
            Series::line("VRAM", pal.vram, vram, 0.0, vhi, Fmt::Bytes)
                .filled()
                .gap(gap),
        );
        ch.series
            .push(Series::line("util", pal.util, util, 0.0, 100.0, Fmt::Pct).gap(gap));
        ch.throttle = history::throttle_spans(rows, *tier);
        ch.holes = history::holes(rows, *tier, t0, t1);
        ch.axis = true;
        ch.cursor = tl.cursor;
        ch.empty_note = Some(strip_note(app, &dev.device_id, rows));
        let id = dev.device_id.clone();
        ch.on_click = Some(Box::new(move |t| Message::Rewind(Some(id.clone()), t)));
        ch.on_gesture = Some(Box::new(Message::TlGesture));
        let thr = rows.iter().filter(|r| r.throttle_n > 0).count();
        let observable = history::throttle_observable(rows);
        let note = format!(
            "{} rollups · {}",
            if *tier == Tier::TenSec { "10s" } else { "1m" },
            if !observable && !rows.is_empty() {
                "throttling not observable".to_string()
            } else if thr > 0 {
                format!("{thr} throttled buckets")
            } else {
                "no throttling observed".to_string()
            }
        );
        let name = row![
            idx_badge(
                tl.strips
                    .iter()
                    .position(|s| s.0.device_id == dev.device_id)
                    .unwrap_or(0),
                vendor_color(dev.vendor, pal),
                pal
            ),
            semi(dev.name.clone(), 14.0, pal.text),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        // Name and note on one line on a wide window; below [`TL_STRIP_HEAD_WIDE_W`] the
        // note goes under the name — squeezed beside it at 320 px it was a 30 px column
        // with "throttled" running past its edge.
        let strip_head: El<'_> = if app.layout_width() >= TL_STRIP_HEAD_WIDE_W {
            row![
                name,
                Space::new().width(Length::Fill),
                t(note, 12.0, pal.muted)
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
        } else {
            column![name, t(note, 12.0, pal.muted)].spacing(4).into()
        };
        body = body.push(
            container(column![strip_head, ch.view(Length::Fill, 120),].spacing(8))
                .padding([12, 14])
                .style(pal.panel()),
        );
    }
    body = body.push(t(
        "Blue = utilization, orange = VRAM, red bands = observed throttling, hatching = not recorded \
         (gpuviewer off or the host asleep — not an idle GPU). Click anywhere to replay that moment; \
         Ctrl+wheel zooms (the plain wheel scrolls the page), a drag selects, shift- or middle-drag pans, a double-click returns to now.",
        12.0,
        pal.muted,
    ));
    scrollable(body.padding([16, 20]))
        .height(Length::Fill)
        .into()
}
