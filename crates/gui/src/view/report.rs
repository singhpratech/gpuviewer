//! Report: `gpuviewer report --json --since <span>` run as a child, rendered as cards.

use gpuviewer_core::{Confidence, Severity};
use iced::widget::{button, column, container, grid, row, scrollable, Space};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, Message, REPORT_SPANS};
use crate::fmt;

/// A report card whose GPU was recorded but reported neither utilization nor memory use.
pub const REPORTED_NOTHING: &str =
    "Recorded, but this GPU reported no utilization or memory use in the window.";

/// The least layout width (px) at which the Report header keeps its title and the span
/// picker on one line: the page padding (40 px) plus ~390 px of title, label and picker.
pub const REPORT_HEAD_WIDE_W: f32 = 520.0;

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let units = app.settings.units;
    let spans = row(REPORT_SPANS.iter().map(|&s| {
        button(t(
            s,
            12.0,
            if s == app.report.span {
                pal.text
            } else {
                pal.muted
            },
        ))
        .padding([5, 10])
        .style(pal.seg(s == app.report.span))
        .on_press(Message::ReportSpan(s))
        .into()
    }))
    .spacing(2);
    let title = row![
        semi("Report", 18.0, pal.text),
        t("from gpuviewer report", 12.0, pal.muted),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    let pick = row![
        t("last", 12.0, pal.muted),
        container(spans).padding(2).style(pal.sunken()),
    ]
    .spacing(10)
    .align_y(Alignment::Center);
    // One line on a wide window; below [`REPORT_HEAD_WIDE_W`] the span picker gets a line
    // of its own — squeezed beside the title at 320 px, "12h", "24h" and "7d" were 0 px
    // wide (unreadable, unclickable).
    let head: El<'_> = if app.layout_width() >= REPORT_HEAD_WIDE_W {
        row![title, Space::new().width(Length::Fill), pick]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
    } else {
        column![title.wrap().vertical_spacing(4), pick]
            .spacing(8)
            .into()
    };
    let mut body = column![head].spacing(14);
    match (&app.report.result, app.report.loading) {
        (_, true) => body = body.push(t("Building the report…", 14.0, pal.muted)),
        (None, false) => body = body.push(t("No report yet.", 14.0, pal.muted)),
        (Some(Err(e)), false) => {
            body = body.push(
                container(t(
                    format!("The report could not be built: {e}"),
                    14.0,
                    pal.red_text,
                ))
                .padding(16)
                .width(Length::Fill)
                .style(pal.panel()),
            )
        }
        (Some(Ok(rep)), false) => {
            body = body.push(mono(
                format!(
                    "{} → {}  ·  as of {} (rebuilt every minute)",
                    fmt::date_hm(rep.from_ms),
                    fmt::date_hm(rep.to_ms),
                    fmt::clock(app.report.loaded_ms.max(rep.to_ms)),
                ),
                12.0,
                pal.muted,
            ));
            let crit = rep
                .events
                .iter()
                .filter(|e| e.severity == Severity::Critical)
                .count();
            let warn = rep
                .events
                .iter()
                .filter(|e| e.severity == Severity::Warning)
                .count();
            let likely = rep
                .events
                .iter()
                .filter(|e| e.confidence == Confidence::Likely)
                .count();
            let summary = row![
                stat("events", rep.events.len().to_string(), pal.text, pal),
                stat(
                    "critical",
                    crit.to_string(),
                    if crit > 0 { pal.red_text } else { pal.text },
                    pal
                ),
                stat(
                    "warnings",
                    warn.to_string(),
                    if warn > 0 { pal.amber } else { pal.text },
                    pal
                ),
                stat("likely (inferred)", likely.to_string(), pal.text, pal),
            ]
            .spacing(12);
            body = body.push(summary);
            let cards = rep.devices.iter().map(|d| {
                let rows: El<'_> = if d.has_samples {
                    let mut c = column![].spacing(6);
                    if d.util_max_pct.is_none() && d.mem_max_bytes.is_none() {
                        // Recorded rows with no util/VRAM reading (an iGPU without
                        // fdinfo access): the "—" below are unreported, not unrecorded.
                        c = c.push(t(REPORTED_NOTHING, 12.0, pal.muted));
                    }
                    c.push(
                        column![
                            kv("mean util", fmt::pct_opt(d.util_avg_pct), pal),
                            kv("peak util", fmt::pct_opt(d.util_max_pct), pal),
                            kv("peak VRAM", units.bytes_opt(d.mem_max_bytes), pal),
                            kv("max temp", units.temp_opt(d.temp_max_c), pal),
                            kv(
                                match d.bucket_s {
                                    Some(60) => "throttled 1-min buckets",
                                    Some(10) => "throttled 10s buckets",
                                    _ => "throttled buckets",
                                },
                                match d.throttle_buckets {
                                    Some(n) => n.to_string(),
                                    None => "not observable on this source".to_string(),
                                },
                                pal,
                            ),
                        ]
                        .spacing(6),
                    )
                    .into()
                } else {
                    t(
                        "Nothing recorded for this GPU in the window.",
                        13.0,
                        pal.muted,
                    )
                    .into()
                };
                container(column![semi(d.name.clone(), 15.0, pal.text), rows].spacing(10))
                    .padding([14, 16])
                    .width(Length::Fill)
                    .style(pal.panel())
                    .into()
            });
            body = body.push(
                grid(cards)
                    .fluid(360)
                    .spacing(12)
                    .height(iced::widget::grid::Sizing::EvenlyDistribute(Length::Shrink)),
            );
            let mut evs = column![semi("Events", 14.0, pal.text)].spacing(8);
            for e in rep.events.iter().rev().take(40) {
                let fact = e.confidence == Confidence::Fact;
                // A row opens replay at its moment, on its GPU (as in the live feed).
                evs = evs.push(tip(
                    button(
                        row![
                            dot(sev_color(e.severity, pal), 8.0),
                            mono(fmt::date_hm(e.ts_ms), 12.0, pal.muted),
                            conf_chip(fact, if fact { "FACT" } else { "LIKELY" }, pal),
                            t(e.title.clone(), 13.0, pal.text),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .padding(0)
                    .style(pal.link_btn())
                    .on_press(Message::Rewind(Some(e.device.clone()), e.ts_ms)),
                    format!("Evidence: {}\nClick to replay this moment.", e.evidence),
                    pal,
                ));
            }
            if rep.events.len() > 40 {
                evs = evs.push(t(
                    format!("+{} more", rep.events.len() - 40),
                    12.0,
                    pal.muted,
                ));
            }
            if rep.events.is_empty() {
                evs = evs.push(t("No events in this window.", 13.0, pal.muted));
            }
            body = body.push(
                container(evs)
                    .padding([14, 16])
                    .width(Length::Fill)
                    .style(pal.panel()),
            );
        }
    }
    scrollable(body.padding([16, 20]))
        .height(Length::Fill)
        .into()
}

fn stat<'a>(label: &'static str, v: String, c: iced::Color, pal: crate::theme::Pal) -> El<'a> {
    container(column![t(label, 12.0, pal.muted), mono_b(v, 20.0, c)].spacing(2))
        .padding([10, 14])
        .width(Length::Fill)
        .style(pal.panel())
        .into()
}

fn kv<'a>(k: &'static str, v: String, pal: crate::theme::Pal) -> El<'a> {
    row![
        t(k, 13.0, pal.muted),
        Space::new().width(Length::Fill),
        mono_b(v, 13.0, pal.text)
    ]
    .into()
}
