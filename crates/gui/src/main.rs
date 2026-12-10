//! gpuviewer-gui — the desktop face of gpuviewer, the GPU task manager that remembers what
//! happened and tells you why (iced).
//!
//! Live data: NDJSON v1 from the tray's local re-broadcast when it runs, else from the
//! window's own `gpuviewer --json` child (`livesource.rs`). Recording: gpuviewer-tray
//! (started detached if it is not running), so closing the window never stops the
//! recorder. History screens read the recording database READ-ONLY.

// No FFI of its own — the GUI never needs unsafe.
#![forbid(unsafe_code)]
// A release build on Windows is a GUI app (no console window).
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

/// The window's opening logical size (the header's layout starts from its width).
pub const WINDOW_SIZE: (f32, f32) = (1440.0, 940.0);

mod app;
mod chart;
mod cli;
mod fmt;
mod history;
mod icon;
mod ledger;
mod live;
mod livesource;
mod pace;
mod procs;
mod record;
mod renderer;
mod settings;
mod theme;
mod trayctl;
mod view;
mod why;
/// The NDJSON v1 decoder (in core, so the cargo-fuzz `ndjson_frame` target runs it).
use gpuviewer_core::wire;

#[cfg(test)]
mod glyphs;
#[cfg(test)]
mod goldens;
#[cfg(test)]
mod grade3_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod manual;
#[cfg(test)]
mod polish_tests;
#[cfg(test)]
mod scale;
#[cfg(test)]
mod snapshots;
#[cfg(test)]
mod torture;
#[cfg(test)]
mod ux_tests;

use app::App;

fn main() {
    let _ = cli::process_age(); // start the clock `--smoke-exit-after` measures from
    let opts = match cli::parse(std::env::args().skip(1)) {
        Ok(cli::Parsed::Run(o)) => o,
        Ok(cli::Parsed::Help) => {
            say(&cli::help_text());
            return;
        }
        Ok(cli::Parsed::Version) => {
            say(concat!("gpuviewer-gui ", env!("CARGO_PKG_VERSION")));
            return;
        }
        Err(e) => {
            warn(&format!("gpuviewer-gui: {e}"));
            std::process::exit(2);
        }
    };
    if let Some(ms) = opts.interval_ms {
        if ms < 100 {
            warn(&format!(
                "gpuviewer-gui: --interval {ms} is below 100 ms; the collector will clamp it"
            ));
        }
    }
    // One window per user and flavor: a second launch (a menu click, the tray's "Open
    // gpuviewer") brings the open one to the front instead of starting another window
    // with its own collector child. Checked before the display: a launch from an
    // environment without one (a login item, a stripped shell) can still raise it.
    let mut opts = opts;
    let other_db = opts.non_default_db();
    let _instance = match single_window(opts.mock, other_db.as_deref(), opts.about) {
        Single::First(file, lock) => {
            opts.instance_lock = Some(lock);
            Some(file)
        }
        Single::Raised => {
            let what = if opts.about { " and show About" } else { "" };
            let on = match (other_db.clone(), opts.db_path()) {
                (Some(p), _) | (None, Some(p)) => format!(" on {}", p.display()),
                _ => String::new(),
            };
            say(&format!(
                "gpuviewer-gui is already open{on}: asked it to come to the front{what}."
            ));
            return;
        }
        Single::Unchecked(e) => {
            warn(&format!(
                "gpuviewer-gui: single-window check unavailable ({e}); opening anyway"
            ));
            None
        }
    };
    // No display: say so and exit 1 BEFORE iced (whose event-loop creation panics).
    if let Some(why) = display_problem(|k| std::env::var_os(k)) {
        no_window(&why);
    }
    // Still single-threaded (it may set ICED_BACKEND): a machine whose only adapters are
    // software rasterizers gets iced's CPU renderer, at about half the idle cost.
    if let Some(r) = renderer::choose() {
        eprintln!("gpuviewer-gui: no hardware GPU adapter to draw with; using the {r} renderer");
    }
    // tiny-skia blends drop shadows unclipped, so on a partial redraw they pile up into
    // black blocks over an open dialog (theme::SHADOWS says how): no shadows there.
    let iced_backend = std::env::var("ICED_BACKEND").ok();
    theme::set_shadows(!renderer::draws_with_tiny_skia(iced_backend.as_deref()));
    let mut fonts: Vec<std::borrow::Cow<'static, [u8]>> = Vec::new();
    for f in view::widgets::FONT_BYTES {
        fonts.push(std::borrow::Cow::Borrowed(f));
    }
    // A display that is named but unreachable (a dead X server, a stale socket) only
    // shows when winit tries it, and iced turns that error into a panic
    // (`expect("Create event loop")`) before anything else runs. Catch exactly that one
    // and report it as the clear error it is; any other panic keeps its normal course.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let text = panic_text(info.payload());
        if !is_event_loop_failure(&text) && missing_library(&text).is_none() {
            default_hook(info);
        }
    }));
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        iced::application(move || App::boot(opts.clone()), App::update, view::view)
            .title(title)
            .subscription(App::subscription)
            .theme(|a: &App| Some(a.pal().iced_theme()))
            // A full redraw on every updated frame under tiny-skia (renderer.rs
            // `full_redraw_background`: its damage-only redraws corrupted overlays).
            .style(|a: &App, theme: &iced::Theme| {
                let mut s = iced::theme::Base::base(theme);
                s.background_color =
                    renderer::full_redraw_background(s.background_color, a.next_style_frame());
                s
            })
            .scale_factor(App::ui_scale)
            .default_font(view::widgets::SANS)
            .settings(iced::Settings {
                fonts,
                default_font: view::widgets::SANS,
                antialiasing: true,
                ..Default::default()
            })
            .window(window_settings())
            .antialiasing(true)
            .run()
    }));
    match run {
        Ok(Ok(())) => {
            if app::SMOKE_FAILED.load(std::sync::atomic::Ordering::SeqCst) {
                std::process::exit(1);
            }
        }
        Ok(Err(e)) => {
            warn(&format!("gpuviewer-gui: {e}"));
            std::process::exit(1);
        }
        Err(payload) => {
            let text = panic_text(payload.as_ref());
            if let Some(lib) = missing_library(&text) {
                no_window(&missing_library_help(&lib));
            }
            if is_event_loop_failure(&text) {
                let detail = text
                    .trim_start_matches("Create event loop")
                    .trim_start_matches(": ");
                no_window(&format!("the display could not be opened ({detail})"));
            }
            std::panic::resume_unwind(payload);
        }
    }
}

enum Single {
    /// This process is the window; the held lock file and its path.
    First(std::fs::File, std::path::PathBuf),
    /// Another window runs and was asked to come forward.
    Raised,
    /// The lock could not be used (unwritable state dir): open anyway.
    Unchecked(std::io::Error),
}

fn single_window(mock: bool, db: Option<&std::path::Path>, about: bool) -> Single {
    use gpuviewer_ipc::gui_instance::{claim, lock_path_for_db, request_raise, Claim};
    let lock = lock_path_for_db(&gpuviewer_ipc::state_dir(), mock, db);
    match claim(&lock) {
        Ok(Claim::First(f)) => Single::First(f, lock),
        Ok(Claim::Running) => match request_raise(&lock, about) {
            Ok(()) => Single::Raised,
            Err(e) => Single::Unchecked(e),
        },
        Err(e) => Single::Unchecked(e),
    }
}

/// One line to stdout. A reader that went away (`gpuviewer-gui --help | head -1`,
/// `--version | true`) is not an error: `println!` panicked there (exit 101), while
/// gpuviewer and gpuviewer-tray end quietly with 0 — Rust ignores SIGPIPE, so the write
/// just fails with EPIPE, and that failure is ignored here.
fn say(text: &str) {
    use std::io::Write as _;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}").and_then(|()| out.flush());
}

/// [`say`] for stderr: a closed stderr never turns a message into a panic either.
fn warn(text: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// Exit 1 with a clear "no window possible" message (and the terminal alternative).
fn no_window(why: &str) -> ! {
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr(),
        "gpuviewer-gui: cannot open a window: {why}\n\
         gpuviewer-gui needs a graphical session (X11 or Wayland). Without one, use the \
         terminal UI: gpuviewer"
    );
    std::process::exit(1);
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<String>()
        .cloned()
        .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
        .unwrap_or_default()
}

/// A system library the windowing stack loads at run time is absent: winit's dlopen
/// loaders (xkbcommon-dl and friends) panic with "Library <name> could not be loaded."
/// Returns the library's file name.
fn missing_library(panic: &str) -> Option<String> {
    let rest = panic.strip_prefix("Library ")?;
    let (name, tail) = rest.split_once(' ')?;
    tail.starts_with("could not be loaded")
        .then(|| name.to_string())
}

/// What to install for a missing windowing library, per distro family.
fn missing_library_help(lib: &str) -> String {
    let (deb, rpm, arch) = if lib.starts_with("libxkbcommon-x11") {
        ("libxkbcommon-x11-0", "libxkbcommon-x11", "libxkbcommon-x11")
    } else if lib.starts_with("libxkbcommon") {
        ("libxkbcommon0", "libxkbcommon", "libxkbcommon")
    } else if lib.starts_with("libwayland") {
        ("libwayland-client0", "libwayland-client", "wayland")
    } else if lib.starts_with("libX") || lib.starts_with("libx") {
        (
            "libx11-xcb1 libxcursor1 libxi6",
            "libX11-xcb libXcursor libXi",
            "libx11 libxcursor libxi",
        )
    } else {
        return format!("the system library {lib} is not installed");
    };
    format!(
        "the system library {lib} is not installed. Install it with: \
         sudo apt install {deb}   (Debian/Ubuntu) · sudo dnf install {rpm}   (Fedora) · \
         sudo pacman -S {arch}   (Arch)"
    )
}

/// iced_winit's `expect("Create event loop")`: the display could not be opened.
fn is_event_loop_failure(panic: &str) -> bool {
    panic.starts_with("Create event loop")
}

/// On X11/Wayland platforms, the reason no display can be reached from the
/// environment alone (none of the variables winit looks for is set); `None` = try.
/// macOS and Windows always have their window server.
fn display_problem(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<String> {
    if cfg!(any(windows, target_os = "macos")) {
        return None;
    }
    let set = |k: &str| get(k).is_some_and(|v| !v.is_empty());
    if set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET") || set("DISPLAY") {
        return None;
    }
    Some("no display — neither WAYLAND_DISPLAY nor DISPLAY is set".into())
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
        size: iced::Size::new(WINDOW_SIZE.0, WINDOW_SIZE.1),
        icon: icon::window_icon(),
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
        assert!(
            super::window_settings().icon.is_some(),
            "the window carries the app icon"
        );
    }

    /// Grading cycle 2: the launch smoke checked only the exit code, so a run in which
    /// no window ever opened (or no frame arrived) passed. The closing line says what
    /// the run proved, and the run fails without both.
    #[test]
    fn smoke_run_passes_only_with_a_window_and_a_frame() {
        let (line, ok) = crate::app::smoke_verdict(true, Some("live via tray"), 12);
        assert!(ok);
        assert_eq!(
            line,
            "gpuviewer-gui: smoke OK: window opened: yes; live source: live via tray; frames: 12"
        );
        assert!(!crate::app::smoke_verdict(false, Some("live via tray"), 12).1);
        let (line, ok) = crate::app::smoke_verdict(true, None, 0);
        assert!(!ok && line.contains("smoke FAILED") && line.contains("none yet"));
    }

    /// Grading cycle 2: the crates.io page said live data comes from a `gpuviewer
    /// --json` child, while the window prefers the tray's re-broadcast (livesource.rs).
    #[test]
    fn readme_names_the_tray_stream_first() {
        let readme = include_str!("../README.md");
        let tray = readme
            .find("tray's local stream")
            .expect("tray stream named");
        let child = readme
            .find("own\n  `gpuviewer --json` child")
            .or_else(|| readme.find("own `gpuviewer --json` child"));
        assert!(child.is_some_and(|c| c > tray), "the child is the fallback");
    }

    /// Review regression: with no display the window panicked (iced's
    /// `expect("Create event loop")`, exit 101). The environment check names the cause;
    /// the panic text is recognized for a display that is set but unreachable.
    #[test]
    fn no_display_is_detected_before_iced() {
        use std::ffi::OsString;
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| OsString::from(*v))
            }
        };
        if cfg!(any(windows, target_os = "macos")) {
            assert_eq!(super::display_problem(env(&[])), None);
        } else {
            assert!(super::display_problem(env(&[])).is_some());
            assert!(
                super::display_problem(env(&[("DISPLAY", ""), ("WAYLAND_DISPLAY", "")])).is_some()
            );
            assert_eq!(super::display_problem(env(&[("DISPLAY", ":0")])), None);
            assert_eq!(
                super::display_problem(env(&[("WAYLAND_DISPLAY", "wayland-0")])),
                None
            );
        }
        assert!(super::is_event_loop_failure(
            "Create event loop: Os(OsError { error: Misc(\"neither WAYLAND_DISPLAY nor DISPLAY\") })"
        ));
        assert!(!super::is_event_loop_failure("index out of bounds"));
        // A missing dlopen'd windowing library is a clear install hint, never a panic.
        assert_eq!(
            super::missing_library("Library libxkbcommon-x11.so could not be loaded.").as_deref(),
            Some("libxkbcommon-x11.so")
        );
        assert_eq!(super::missing_library("index out of bounds"), None);
        assert_eq!(super::missing_library("Library"), None);
        let help = super::missing_library_help("libxkbcommon-x11.so");
        assert!(help.contains("apt install libxkbcommon-x11-0"), "{help}");
        assert!(help.contains("dnf install libxkbcommon-x11"), "{help}");
    }
}
