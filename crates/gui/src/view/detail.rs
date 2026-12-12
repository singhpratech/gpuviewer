//! The keyboard detail dialogs the TUI has too: `i` — the selected GPU's static facts,
//! each absent one with its reason — `e` — the selected event in full: kind, FACT or
//! LIKELY, and the raw evidence the narration was built from — and, on a process
//! record, `e` — that process's environment (the TUI detail popup's `e`).

use gpuviewer_core::{Confidence, Event};
use iced::widget::{column, container, row, scrollable};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, Screen};
use crate::fmt;

/// `(title, rows)` for the `i` dialog: the selected GPU's facts as `(label, value)`,
/// "—" plus the reason where a fact is not known. Pure, so tests read it directly.
pub fn info_rows(app: &App) -> (String, Vec<(&'static str, String)>) {
    let na = |why: &str| format!("— ({why})");
    if app.screen == Screen::Replay {
        let Some(d) = app.replay.devices.get(app.replay.sel) else {
            return ("No GPU recorded here".into(), Vec::new());
        };
        return (
            format!("{} · recorded", d.name),
            vec![
                (
                    "device",
                    gpuviewer_core::printable(&d.device_id.0).into_owned(),
                ),
                ("vendor", format!("{:?}", d.vendor)),
                (
                    "memory",
                    d.mem_total_bytes
                        .map_or_else(|| na("not recorded"), |b| app.settings.units.bytes(b)),
                ),
                (
                    "driver · limits",
                    na("a recording keeps samples and events, not the driver's static facts"),
                ),
            ],
        );
    }
    let Some(d) = app.model.devices.get(app.sel) else {
        return ("No GPU yet".into(), Vec::new());
    };
    let i = &d.info;
    let backend = i.backend.clone().unwrap_or_else(|| "this backend".into());
    let unread = na(&format!("not reported by {backend}"));
    let or = |v: Option<String>| v.unwrap_or_else(|| unread.clone());
    let pcie = match (i.pcie_max_gen, i.pcie_max_width) {
        (None, None) => None,
        (g, w) => Some(format!(
            "gen {} · x{}",
            g.map_or("—".into(), |g| g.to_string()),
            w.map_or("—".into(), |w| w.to_string())
        )),
    };
    (
        d.name.clone(),
        vec![
            ("device", gpuviewer_core::printable(&d.id.0).into_owned()),
            (
                "vendor · backend",
                format!(
                    "{} · {}",
                    i.vendor.as_deref().unwrap_or("—"),
                    i.backend.as_deref().unwrap_or("—")
                ),
            ),
            ("driver", or(i.driver_version.clone())),
            (
                "memory",
                or(d.mem_total.map(|b| app.settings.units.bytes(b))),
            ),
            ("power limit", or(i.power_limit_mw.map(fmt::watts))),
            (
                "max SM clock",
                or(i.max_sm_clock_mhz.map(|m| format!("{m} MHz"))),
            ),
            (
                "slowdown temp",
                or(i.temp_slowdown_c.map(|c| app.settings.units.temp(c))),
            ),
            ("PCIe max", or(pcie)),
            (
                "processes",
                i.process_hint
                    .clone()
                    .unwrap_or_else(|| "this backend lists per-process use".into()),
            ),
            (
                "caveat",
                i.source_caveat
                    .clone()
                    .unwrap_or_else(|| "none stated".into()),
            ),
            (
                "live readings",
                "the chips under the chart — hover any “—” for why it is absent".into(),
            ),
        ],
    )
}

/// `(title, rows)` for the `e` dialog.
pub fn event_rows(app: &App, e: &Event) -> (String, Vec<(&'static str, String)>) {
    let gpu = app
        .model
        .devices
        .iter()
        .find(|d| d.id == e.device)
        .map(|d| d.name.clone())
        .or_else(|| {
            app.replay
                .devices
                .iter()
                .find(|d| d.device_id == e.device)
                .map(|d| d.name.clone())
        })
        .unwrap_or_else(|| gpuviewer_core::printable(&e.device.0).into_owned());
    let kind = serde_json::to_value(e.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{:?}", e.kind));
    let conf = match e.confidence {
        Confidence::Fact => "FACT — read from the driver or the collector".to_string(),
        Confidence::Likely => {
            "LIKELY — an inference from the readings below, not a reading".to_string()
        }
    };
    (
        e.title.clone(),
        vec![
            ("when", fmt::day_clock(e.ts_ms)),
            ("GPU", gpu),
            ("kind", kind),
            ("severity", format!("{:?}", e.severity).to_lowercase()),
            ("confidence", conf),
            ("evidence", e.evidence.clone()),
        ],
    )
}

fn dialog<'a>(
    app: &'a App,
    title: String,
    rows: Vec<(&'static str, String)>,
    close: &'static str,
) -> El<'a> {
    let pal = app.pal();
    let mut body = column![semi(title, 16.0, pal.text)].spacing(8);
    for (label, value) in rows {
        body = body.push(
            row![
                container(t(label, 12.0, pal.muted)).width(Length::Fixed(130.0)),
                t(value, 13.0, pal.text).width(Length::Fill),
            ]
            .spacing(12)
            .align_y(Alignment::Start),
        );
    }
    body = body.push(t(close, 12.0, pal.muted));
    container(scrollable(body).height(Length::Shrink))
        .max_width(640.0)
        .into()
}

/// The `i` dialog.
pub fn info_box(app: &App) -> El<'_> {
    let (title, rows) = info_rows(app);
    dialog(app, title, rows, "Esc or i closes this")
}

/// The `e` dialog.
pub fn event_box<'a>(app: &'a App, e: &Event) -> El<'a> {
    let (title, rows) = event_rows(app, e);
    dialog(app, title, rows, "Esc or e closes this")
}

/// The process record's `e` dialog: the environment it STARTED with (a later `setenv`
/// inside it is invisible), secrets redacted — or why it cannot be shown.
pub fn env_box<'a>(app: &'a App, title: &'a str, lines: &'a Result<Vec<String>, String>) -> El<'a> {
    let pal = app.pal();
    let mut body = column![semi(title, 16.0, pal.text)].spacing(6);
    match lines {
        Ok(v) => {
            body = body.push(t(
                "As the process started (later changes inside it are not visible) · \
                 secret-looking values shown as ***",
                12.0,
                pal.muted,
            ));
            for l in v {
                body = body.push(mono(l.clone(), 12.0, pal.text));
            }
        }
        Err(why) => body = body.push(t(why.clone(), 13.0, pal.text)),
    }
    body = body.push(t("Esc or e closes this", 12.0, pal.muted));
    container(scrollable(body).height(Length::Shrink))
        .max_width(760.0)
        .into()
}
