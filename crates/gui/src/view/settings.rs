//! Settings: theme, units, refresh interval, keep-recording-in-tray, start-at-login.

use iced::widget::{button, column, container, row, scrollable, Space};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, Message};
use crate::fmt::{MemUnits, TempUnits};
use crate::settings::INTERVALS;
use crate::theme::ThemePref;

/// File paths wrap anywhere: a Windows path (`C:\Users\…\config.toml`) has no space and
/// no break opportunity after `\`, so word wrapping ran it past a 320 px window's edge
/// (CI windows-latest, layout_tests). Words still break at spaces first.
pub(crate) const PATH_WRAP: iced::widget::text::Wrapping =
    iced::widget::text::Wrapping::WordOrGlyph;

fn scale_label(p: u16) -> &'static str {
    match p {
        80 => "80%",
        100 => "100%",
        125 => "125%",
        150 => "150%",
        200 => "200%",
        _ => "custom",
    }
}

/// What automatic scaling is doing on this display, in plain words.
pub fn auto_dpi_note(app: &App) -> String {
    let d = app.display;
    let auto = crate::settings::auto_factor(d.os_scale, d.monitor_px_w);
    match (d.os_scale, d.monitor_px_w) {
        _ if !app.settings.auto_dpi => {
            "Off: only the system's scaling and the Interface scale apply.".into()
        }
        (Some(os), _) if (os - 1.0).abs() > 0.01 => {
            format!("The system already scales this display ×{os:.2}; nothing is added.")
        }
        (Some(_), Some(w)) if auto > 1.0 => format!(
            "The system reports no scaling for this {w:.0} px-wide monitor: scaled ×{auto:.2}."
        ),
        (Some(_), Some(w)) => {
            format!("This {w:.0} px-wide monitor needs no extra scaling.")
        }
        _ => "Scales up a high-density monitor that the system reports at 100%.".into(),
    }
}

fn seg<'a, T: PartialEq + Copy>(
    app: &'a App,
    opts: &[(T, &'static str)],
    cur: T,
    msg: fn(T) -> Message,
) -> El<'a> {
    let pal = app.pal();
    container(
        row(opts.iter().map(|&(v, label)| {
            button(t(label, 13.0, if v == cur { pal.text } else { pal.muted }))
                .padding([6, 12])
                .style(pal.seg(v == cur))
                .on_press(msg(v))
                .into()
        }))
        .spacing(2)
        // Five scales do not fit a 320 px window on one line: the rest wrap below.
        .wrap()
        .vertical_spacing(2),
    )
    .padding(2)
    .style(pal.sunken())
    .into()
}

/// The least layout width (px) at which a setting keeps its title and its control side
/// by side. Narrower, the control goes under the title: beside a 300 px control at
/// 320 px the title column was 0–60 px wide, "preference." running past its edge.
pub const SETTINGS_LINE_WIDE_W: f32 = 560.0;

fn line<'a>(app: &'a App, title: &'static str, sub: String, control: El<'a>) -> El<'a> {
    let pal = app.pal();
    let words = column![semi(title, 14.0, pal.text), t(sub, 12.0, pal.muted)]
        .spacing(3)
        .width(Length::Fill);
    if app.layout_width() >= SETTINGS_LINE_WIDE_W {
        row![words, control]
            .spacing(16)
            .align_y(Alignment::Center)
            .into()
    } else {
        column![words, control].spacing(8).into()
    }
}

/// What "Keep recording in the tray" says, true to what is running — and whether to offer
/// quitting a tray that keeps recording although the setting is Off.
pub fn tray_note(app: &App) -> (String, bool) {
    use crate::trayctl::{TrayState, CAN_QUIT};
    let off_why = if app.opts.no_tray {
        "--no-tray is set for this run"
    } else {
        "Off"
    };
    if app.tray_owns_recording() {
        // The setting says who SHOULD record; once the tray's recording is known to have
        // ended (its stop mark, its lock found free), say so — never "records".
        if let crate::app::RecStatus::Off(why) = &app.rec {
            return (
                format!("On, but nothing is recording this database now ({why})."),
                false,
            );
        }
        return (
            "gpuviewer-tray records in the background; closing this window does not stop recording."
                .into(),
            false,
        );
    }
    match &app.tray_state {
        Some(TrayState::Running { .. }) => (
            format!(
                "{off_why} — but gpuviewer-tray is still running and keeps recording in the \
                 background; this window only shows live data while it holds the recording. {}",
                if CAN_QUIT {
                    "Quit it to record here instead."
                } else {
                    "Quit it from its tray icon menu to record here instead."
                }
            ),
            CAN_QUIT,
        ),
        // Another gpuviewer won this database's recording lock: our collector records
        // nothing, and closing the window does not stop that recording.
        _ if app.foreign_recorder().is_some() => (
            format!(
                "{off_why}: {} holds this database's recording lock and records it; this \
                 window's collector records nothing, and closing the window does not stop \
                 that recording.",
                app.foreign_recorder().unwrap_or_default()
            ),
            false,
        ),
        Some(TrayState::Unknown(e)) => (
            format!(
                "{off_why}: this window's collector records, and recording stops when the window \
                 closes — unless a gpuviewer-tray is running (could not check: {e})."
            ),
            false,
        ),
        _ => (
            format!(
                "{off_why}: this window's collector records instead, and recording stops when the \
                 window closes."
            ),
            false,
        ),
    }
}

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let s = &app.settings;
    let intervals: Vec<(u64, &'static str)> = INTERVALS
        .iter()
        .map(|&ms| {
            (
                ms,
                match ms {
                    500 => "0.5s",
                    1000 => "1s",
                    2000 => "2s",
                    _ => "5s",
                },
            )
        })
        .collect();
    let interval_note = match app.opts.interval_ms {
        Some(ms) => format!("--interval {ms} overrides this for this run."),
        None => "How often the live collector samples. Changing it restarts the collector.".into(),
    };
    let (tray_note, quit_offer) = tray_note(app);
    let mut tray_control = row![seg(
        app,
        &[(true, "On"), (false, "Off")],
        s.keep_tray,
        Message::SetKeepTray
    )]
    .spacing(10)
    .align_y(Alignment::Center);
    if quit_offer {
        tray_control = tray_control.push(
            button(t("Quit gpuviewer-tray", 13.0, pal.text))
                .padding([6, 12])
                .style(pal.ghost())
                .on_press(Message::QuitTray),
        );
    }
    let autostart: El<'_> = match &app.autostart {
        Some(Ok(on)) => seg(
            app,
            &[(true, "On"), (false, "Off")],
            *on,
            Message::SetAutostart,
        ),
        Some(Err(e)) => tip(t("unavailable", 13.0, pal.muted), e.clone(), pal),
        None => t("checking…", 13.0, pal.muted).into(),
    };
    let panel = container(
        column![
            line(
                app,
                "Theme",
                "Auto follows the system light/dark preference.".into(),
                seg(app, &[(ThemePref::Auto, "Auto"), (ThemePref::Dark, "Dark"), (ThemePref::Light, "Light")], s.theme, Message::SetTheme)
            ),
            line(
                app,
                "Memory units",
                "GiB = 1024³ bytes (what drivers count in); GB = 10⁹.".into(),
                seg(app, &[(MemUnits::Binary, "GiB"), (MemUnits::Decimal, "GB")], s.units.mem, Message::SetMemUnits)
            ),
            line(
                app,
                "Temperature",
                "Thresholds convert too.".into(),
                seg(app, &[(TempUnits::Celsius, "°C"), (TempUnits::Fahrenheit, "°F")], s.units.temp, Message::SetTempUnits)
            ),
            line(app, "Refresh interval", interval_note, seg(app, &intervals, s.interval_ms, Message::SetInterval)),
            line(
                app,
                "Interface scale",
                "Multiplies the system's own display scaling.".into(),
                seg(
                    app,
                    &crate::settings::UI_SCALES.map(|p| (p, scale_label(p))),
                    s.ui_scale_pct,
                    Message::SetUiScale
                )
            ),
            line(
                app,
                "Automatic scaling",
                auto_dpi_note(app),
                seg(app, &[(true, "On"), (false, "Off")], s.auto_dpi, Message::SetAutoDpi)
            ),
            line(
                app,
                "Keep recording in the tray",
                tray_note,
                tray_control.into()
            ),
            line(
                app,
                "Start recording at login",
                "Starts gpuviewer-tray when you log in (the same login entry gpuviewer-tray --autostart writes).".into(),
                autostart
            ),
        ]
        .spacing(22),
    )
    .padding([18, 20])
    .max_width(820)
    .style(pal.panel());
    let paths = column![
        t(
            format!(
                "Settings file: {}",
                crate::settings::default_path().map_or("— (no config directory)".into(), |p| p
                    .display()
                    .to_string())
            ),
            12.0,
            pal.muted
        )
        .wrapping(PATH_WRAP),
        t(
            format!(
                "History database (read-only here): {}{}",
                app.db_path
                    .as_ref()
                    .map_or("—".into(), |p| p.display().to_string()),
                match app.db.as_ref().and_then(|d| d.source) {
                    Some(gpuviewer_history::DataSource::Mock) => " · simulated recording",
                    Some(gpuviewer_history::DataSource::Real) => " · real-hardware recording",
                    None => "",
                }
            ),
            12.0,
            pal.muted
        )
        .wrapping(PATH_WRAP),
        t(
            format!(
                "gpuviewer: {} · gpuviewer-tray: {}",
                app.gpuviewer_bin
                    .as_ref()
                    .map_or("not found".into(), |p| p.display().to_string()),
                app.tray_bin
                    .as_ref()
                    .map_or("not found".into(), |p| p.display().to_string())
            ),
            12.0,
            pal.muted
        )
        .wrapping(PATH_WRAP),
    ]
    .spacing(4);
    scrollable(
        column![
            row![
                semi("Settings", 18.0, pal.text),
                Space::new().width(Length::Fill),
                button(t("About & credits", 13.0, pal.link))
                    .style(pal.link_btn())
                    .on_press(Message::About(true)),
                button(t("Done", 13.0, pal.link))
                    .style(pal.link_btn())
                    .on_press(Message::Key(iced::keyboard::Key::Named(
                        iced::keyboard::key::Named::Escape
                    )))
            ]
            .align_y(Alignment::Center)
            .width(Length::Fixed(820.0)),
            panel,
            paths
        ]
        .spacing(16)
        .padding([16, 20]),
    )
    .height(Length::Fill)
    .into()
}
