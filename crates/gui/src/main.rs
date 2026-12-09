//! gpuviewer-gui — the desktop face of the GPU flight recorder (iced).
//!
//! Live data: a `gpuviewer --json` child, parsed as NDJSON v1. Recording: gpuviewer-tray
//! (started detached if it is not running), so closing the window never stops the
//! recorder. History screens read the recording database READ-ONLY.

// A release build on Windows is a GUI app (no console window).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod chart;
mod cli;
mod fmt;
mod history;
mod ledger;
mod live;
mod livesource;
mod procs;
mod record;
mod settings;
mod theme;
mod view;
mod why;
mod wire;

#[cfg(test)]
mod snapshots;
#[cfg(test)]
mod torture;

use app::App;

fn main() {
    let opts = match cli::parse(std::env::args().skip(1)) {
        Ok(cli::Parsed::Run(o)) => o,
        Ok(cli::Parsed::Help) => {
            println!("{}", cli::help_text());
            return;
        }
        Ok(cli::Parsed::Version) => {
            println!("gpuviewer-gui {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Err(e) => {
            eprintln!("gpuviewer-gui: {e}");
            std::process::exit(2);
        }
    };
    if let Some(ms) = opts.interval_ms {
        if ms < 100 {
            eprintln!(
                "gpuviewer-gui: --interval {ms} is below 100 ms; the collector will clamp it"
            );
        }
    }
    let mut fonts: Vec<std::borrow::Cow<'static, [u8]>> = Vec::new();
    for f in view::widgets::FONT_BYTES {
        fonts.push(std::borrow::Cow::Borrowed(f));
    }
    let result = iced::application(move || App::boot(opts.clone()), App::update, view::view)
        .title(title)
        .subscription(App::subscription)
        .theme(|a: &App| Some(a.pal().iced_theme()))
        .default_font(view::widgets::SANS)
        .settings(iced::Settings {
            fonts,
            default_font: view::widgets::SANS,
            antialiasing: true,
            ..Default::default()
        })
        .window(window_settings())
        .antialiasing(true)
        .run();
    if let Err(e) = result {
        eprintln!("gpuviewer-gui: {e}");
        std::process::exit(1);
    }
}

/// The X11 WM_CLASS / Wayland app_id. iced sets it from `application_id` verbatim, and an
/// empty default would leave the window unmatched by the launcher entry
/// (docs/packaging/gpuviewer.desktop: `StartupWMClass=gpuviewer-gui`) — the taskbar
/// would show a generic icon and a second, unpinned entry.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const APP_ID: &str = "gpuviewer-gui";

fn window_settings() -> iced::window::Settings {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut w = iced::window::Settings {
        size: iced::Size::new(1440.0, 940.0),
        ..Default::default()
    };
    #[cfg(target_os = "linux")]
    {
        w.platform_specific.application_id = APP_ID.to_string();
    }
    w
}

fn title(app: &App) -> String {
    let mut s = String::from("gpuviewer");
    if app.screen == app::Screen::Replay {
        s.push_str(" — replay");
    }
    if app.model.is_simulated() {
        s.push_str(" (simulated)");
    }
    s
}

#[cfg(test)]
mod main_tests {
    /// The launcher entry matches the open window by this id; they must agree.
    #[test]
    fn app_id_matches_the_desktop_entry() {
        let entry = include_str!("../../../docs/packaging/gpuviewer.desktop");
        assert!(
            entry
                .lines()
                .any(|l| l.trim() == format!("StartupWMClass={}", super::APP_ID)),
            "gpuviewer.desktop must carry StartupWMClass={}",
            super::APP_ID
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            super::window_settings().platform_specific.application_id,
            super::APP_ID
        );
    }
}
