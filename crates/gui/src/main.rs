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
mod procs;
mod record;
mod settings;
mod theme;
mod view;
mod why;
mod wire;

#[cfg(test)]
mod snapshots;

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
        .window_size((1440.0, 940.0))
        .antialiasing(true)
        .run();
    if let Err(e) = result {
        eprintln!("gpuviewer-gui: {e}");
        std::process::exit(1);
    }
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
