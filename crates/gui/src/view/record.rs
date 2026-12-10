//! The process record (Process.dc.html): header, stat tiles, the whole-run chart with
//! hatched gaps, events during the run, "Rewind to …", and Export .gpvr.

use gpuviewer_core::Confidence;
use iced::widget::{button, column, container, grid, row, scrollable, Space};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, Message};
use crate::chart::{auto_range, Fmt, Marker, Series, TimeChart};
use crate::fmt::{self, NA};
use crate::theme::Pal;

/// The whole-run chart's window: the run with a little air on each side — but never
/// past now (an 8 h run's 12 min of padding ran the axis 13 min into the future).
pub fn run_window(r: &crate::record::RecordData, now: u64) -> (u64, u64) {
    let t1 = r.last_ms.max(r.first_ms + 60_000);
    let pad = (t1 - r.first_ms) / 40;
    (
        r.first_ms.saturating_sub(pad),
        (t1 + pad).min(now.max(r.last_ms)).max(r.first_ms + 1),
    )
}

/// The energy tile's line: who the energy is shared with, or — when the device's power
/// went unread for part of the run — how long. Short enough for one line in a 200 px tile
/// (it wrapped to three while its neighbours used two).
pub fn energy_sub(r: &crate::record::RecordData) -> String {
    if r.energy_unobserved_ms > 0 {
        return format!("whole GPU · {} unread", fmt::dur(r.energy_unobserved_ms));
    }
    match r.shared_with {
        Some(0) => "whole GPU, alone on it".into(),
        Some(n) => format!("whole GPU, +{n} other{}", if n == 1 { "" } else { "s" }),
        None => "whole GPU while it ran".into(),
    }
}

/// The energy tile's tooltip: everything [`energy_sub`] leaves out.
pub fn energy_story(r: &crate::record::RecordData) -> String {
    let who = match r.shared_with {
        Some(0) => {
            "The whole GPU's energy while this process ran — it was alone on it.".to_string()
        }
        Some(n) => format!(
            "The whole GPU's energy while this process ran, shared with {n} other process{}.",
            if n == 1 { "" } else { "es" }
        ),
        None => "The whole GPU's energy while this process ran.".to_string(),
    };
    if r.energy_note.is_empty() {
        who
    } else {
        format!("{who} Source: {}.", r.energy_note)
    }
}

/// The least layout width (px) at which the record header keeps "← Back", "Export .gpvr"
/// and the rewind button on one line: the page and panel padding (76 px) plus the three
/// buttons at their full label width (~370 px with the longest "Rewind to HH:MM onset →").
pub const RECORD_HEAD_WIDE_W: f32 = 520.0;

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let units = app.settings.units;
    let Some(r) = &app.record else {
        return container(t("No process selected.", 14.0, pal.muted))
            .padding(20)
            .into();
    };
    let back = button(t("← Back", 13.0, pal.link))
        .style(pal.link_btn())
        .on_press(Message::Key(iced::keyboard::Key::Named(
            iced::keyboard::key::Named::Escape,
        )));
    let state = if r.running {
        pill(
            mono_b("RUNNING", 11.0, pal.green),
            Pal::alpha(pal.green, 0.12),
            pal.green,
            None,
        )
    } else {
        pill(
            mono_b("EXITED", 11.0, pal.muted),
            pal.raised,
            pal.muted,
            None,
        )
    };
    let mut who = vec![format!("PID {}", r.pid), r.kind.prose().to_string()];
    who.push(match &r.user {
        Some(u) => format!("user {u}"),
        None => format!("user {NA}"),
    });
    if let Some(c) = &r.container {
        who.push(format!("container {c}"));
    }
    who.push(r.dev_label.clone());
    let span = format!(
        "{}{} → {}{}",
        if r.before_session { "before " } else { "" },
        fmt::date_hm(r.first_ms),
        if r.running {
            "now".to_string()
        } else {
            fmt::date_hm(r.last_ms)
        },
        r.gone_ms
            .map(|g| format!(" (left the GPU by {})", fmt::clock(g)))
            .unwrap_or_default()
    );
    // Button labels stay on ONE line: squeezed beside "← Back" on a 320 px window the
    // rewind label wrapped one word per line and "Rewind" ran past its button's edge.
    let one = iced::widget::text::Wrapping::None;
    let export = button(semi("Export .gpvr", 13.0, pal.text).wrapping(one))
        .padding([7, 14])
        .style(pal.ghost())
        .on_press(Message::Export);
    let rewind_dev = r.dev_id.clone();
    let rewind: El<'_> = if app.db.is_some() && !r.session_only {
        button(semi(format!("{} →", r.rewind_label), 13.0, pal.bg).wrapping(one))
            .padding([7, 14])
            .style(pal.primary_btn())
            .on_press(Message::Rewind(rewind_dev, r.rewind_ms))
            .into()
    } else {
        tip(
            button(semi(format!("{} →", r.rewind_label), 13.0, pal.muted).wrapping(one))
                .padding([7, 14])
                .style(pal.ghost()),
            "No recording covers this run, so there is nothing to rewind to (is the tray recording?).".into(),
            pal,
        )
    };
    // One line on a wide window; below [`RECORD_HEAD_WIDE_W`] the actions get a line of
    // their own under "← Back" and wrap (rewind under export on a phone-sized window).
    let actions: El<'_> = if app.layout_width() >= RECORD_HEAD_WIDE_W {
        row![back, Space::new().width(Length::Fill), export, rewind]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
    } else {
        column![
            back,
            row![export, rewind]
                .spacing(10)
                .align_y(Alignment::Center)
                .wrap()
                .vertical_spacing(8),
        ]
        .spacing(8)
        .into()
    };
    let head = container(
        column![
            actions,
            row![semi(r.name.clone(), 22.0, pal.text), state]
                .spacing(12)
                .align_y(Alignment::Center),
            container(mono(
                r.cmdline
                    .clone()
                    .unwrap_or_else(|| format!("{NA} (command line not readable)")),
                13.0,
                pal.text2
            ))
            .padding([8, 10])
            .width(Length::Fill)
            .style(pal.sunken()),
            t(who.join(" · "), 13.0, pal.muted),
            mono(span, 12.0, pal.muted),
        ]
        .spacing(10),
    )
    .padding([16, 18])
    .width(Length::Fill)
    .style(pal.panel());

    // ---- stat tiles ----
    let seen = r.last_ms.saturating_sub(r.first_ms);
    let tiles = vec![
        tile(
            "Seen for",
            Some(fmt::dur(seen)),
            if r.before_session {
                "already attached when first observed".into()
            } else {
                "first → last observation".into()
            },
            pal.text,
            "",
            pal,
        ),
        tile(
            "Peak VRAM",
            r.peak_mem.map(|(b, _)| units.bytes(b)),
            r.peak_mem
                .map(|(_, at)| format!("at {}", fmt::clock(at)))
                .unwrap_or_else(|| "not attributed".into()),
            pal.vram,
            r.why_of("vram")
                .unwrap_or("The driver does not attribute memory to this process here."),
            pal,
        ),
        tile(
            "Mean GPU util",
            r.mean_util.map(|u| fmt::pct(u as f32)),
            if r.mean_util.is_some() {
                "this process only".into()
            } else {
                "not attributed to it".into()
            },
            pal.util,
            r.why_of("util").unwrap_or(
                "The driver did not attribute GPU utilization to this process here \
                 (the chart's grey line is the whole device's).",
            ),
            pal,
        ),
        tile(
            "Throttled",
            r.throttled_ms.map(fmt::dur),
            if r.throttle_reasons.is_empty() {
                "observed throttle bits".into()
            } else {
                r.throttle_reasons.join(", ")
            },
            if r.throttled_ms.is_some_and(|m| m > 0) {
                pal.red_text
            } else {
                pal.text
            },
            "Throttling was not observable on this source during the run — not zero, unknown.",
            pal,
        ),
        tile(
            "Device energy",
            r.energy_wh.map(|wh| {
                format!(
                    "{}{}",
                    if r.session_only { "" } else { "~" },
                    fmt::energy_wh(wh)
                )
            }),
            energy_sub(r),
            pal.amber,
            "Board power was not reported, so no energy can be computed.",
            pal,
        ),
        tile(
            "Not recorded",
            Some(fmt::dur(r.not_recorded_ms)),
            r.not_recorded_note.clone(),
            if r.not_recorded_ms > 0 {
                pal.muted
            } else {
                pal.text
            },
            "",
            pal,
        ),
    ];
    let mut tiles = tiles;
    if let Some(b) = r.sysmem {
        // An integrated GPU's buffers: system RAM, never counted as VRAM.
        tiles.push(tile(
            "GPU mem (system RAM)",
            Some(units.bytes(b)),
            "last observed · not VRAM".into(),
            pal.vram,
            "",
            pal,
        ));
    }
    // The energy tile's whole story (who shared the GPU, where the numbers come from,
    // how long power went unread) on hover; its line under the value stays short.
    let energy = tiles.remove(4);
    tiles.insert(4, tip(energy, energy_story(r), pal));
    let tiles = grid(tiles)
        .fluid(200)
        .spacing(10)
        .height(iced::widget::grid::Sizing::EvenlyDistribute(Length::Shrink));

    // ---- whole-run chart ----
    let (c0, c1) = run_window(r, app.now());
    let vhi = r
        .mem_total
        .map(|v| v as f64)
        .unwrap_or_else(|| auto_range(r.vram.iter().filter_map(|p| p.v), 0.0, 1.0, 1.15).1);
    let gap = if r.session_only {
        crate::chart::GAP_BRIDGE_MS
    } else {
        25_000
    };
    let mut ch: TimeChart<Message> = TimeChart::new(c0, c1, pal, units);
    // util first: the y labels read in its scale.
    ch.series.push(
        Series::line(
            "GPU util (this process)",
            pal.util,
            r.util.clone(),
            0.0,
            100.0,
            Fmt::Pct,
        )
        .gap(gap),
    );
    if r.device_util.iter().any(|p| p.v.is_some()) {
        // Context, never passed off as the process's: the WHOLE device's util.
        ch.series.push(
            Series::line(
                "Device util (whole GPU)",
                pal.muted,
                r.device_util.clone(),
                0.0,
                100.0,
                Fmt::Pct,
            )
            .dashed(crate::chart::Dash::Dashed)
            .gap(gap),
        );
    }
    ch.series.push(
        Series::line(
            "VRAM (this process)",
            pal.vram,
            r.vram.clone(),
            0.0,
            vhi,
            Fmt::Bytes,
        )
        .filled()
        .gap(gap),
    );
    ch.throttle = r.throttle.clone();
    ch.holes = r.holes.clone();
    ch.markers = r
        .events
        .iter()
        .map(|e| Marker {
            t: e.ts_ms,
            color: sev_color(e.severity, pal),
            label: e.title.clone(),
        })
        .collect();
    ch.axis = true;
    ch.y_labels = true;
    ch.empty_note = Some("No per-process samples were recorded for this run".into());
    if app.db.is_some() && !r.session_only {
        let dev = r.dev_id.clone();
        ch.on_click = Some(Box::new(move |t| Message::Rewind(dev.clone(), t)));
    }
    let chart = container(
        column![
            row![
                semi("The whole run", 14.0, pal.text),
                Space::new().width(Length::Fill),
                t(
                    if r.session_only {
                        "this session only — no recording covers it"
                    } else {
                        "10s rollups from the recording · click to replay that moment"
                    },
                    12.0,
                    pal.muted
                ),
            ],
            ch.view(Length::Fill, 240),
            t(
                "Blue = this process's own GPU util (where the driver attributes it), dashed grey = the \
                 whole device's util, orange = its VRAM, red bands = the DEVICE was throttling \
                 (observed), hatching = not recorded. With more samples than pixels a line is the \
                 average and its pale band the min–max; a numbered dot counts the events there.",
                12.0,
                pal.muted
            ),
        ]
        .spacing(8),
    )
    .padding([14, 16])
    .style(pal.panel());

    // ---- events ----
    let mut evs = column![semi(
        format!("Events during the run · {}", r.events.len()),
        14.0,
        pal.text
    )]
    .spacing(10);
    for e in r.events.iter().take(30) {
        let fact = e.confidence == Confidence::Fact;
        let line = row![
            dot(sev_color(e.severity, pal), 8.0),
            mono(fmt::clock(e.ts_ms), 12.0, pal.muted),
            conf_chip(fact, if fact { "FACT" } else { "LIKELY" }, pal),
            t(e.title.clone(), 13.0, pal.text),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        evs = evs.push(tip(line, format!("Evidence: {}", e.evidence), pal));
    }
    if r.events.len() > 30 {
        evs = evs.push(t(format!("+{} more", r.events.len() - 30), 12.0, pal.muted));
    }
    if r.events.is_empty() {
        evs = evs.push(t("Nothing was narrated while it ran.", 13.0, pal.muted));
    }
    let events = container(evs)
        .padding([14, 16])
        .width(Length::Fill)
        .style(pal.panel());
    let foot = t(
        "Energy is the whole GPU's while this process was attached — never this process's own share. \
         Export writes this run's window as a .gpvr (command lines removed) to your Downloads folder.",
        12.0,
        pal.muted,
    );
    scrollable(
        column![head, tiles, chart, events, foot]
            .spacing(14)
            .padding([16, 20]),
    )
    .height(Length::Fill)
    .into()
}
