//! gpuviewer-tray — keeps gpuviewer (the GPU task manager that remembers what happened and
//! tells you why) recording in the background.
//!
//! Closing a gpuviewer window never stops recording: this process supervises a
//! `gpuviewer --json` child that holds the history database, shows per-GPU state in a
//! tray icon, opens the TUI in a terminal on click, and stops only through its menu's
//! Quit (or SIGTERM/SIGINT) — a clean stop that writes the recording's tail and its
//! `recording_stopped` mark. A TUI opened meanwhile runs as the live-only lock loser and
//! replays the same database read-only.

// Every unsafe block states why it is sound (`// SAFETY:`), enforced here.
#![deny(clippy::undocumented_unsafe_blocks)]
// Edition 2021 lets an `unsafe fn` body skip `unsafe {}` blocks; every unsafe operation
// must sit in its own block with a SAFETY comment (docs/architecture.md "Unsafe").
#![deny(unsafe_op_in_unsafe_fn)]
// Release builds on Windows are GUI-subsystem: no console window behind the tray icon.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

/// stderr logging that never panics. `eprintln!` panics when the write fails — which it
/// does once the terminal the tray was started from has closed — and the tray must
/// outlive that terminal.
macro_rules! log {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

mod app;
mod autostart;
mod broadcast;
mod endpoint;
mod icon;
mod instance;
#[cfg(test)]
mod manual;
#[cfg(any(windows, target_os = "macos"))]
mod native;
mod opts;
#[cfg(test)]
mod scale_frame;
#[cfg(target_os = "linux")]
mod sni;
mod supervisor;
mod terminal;

use std::process::ExitCode;

/// The child's NDJSON folded into the tray status (a library module so the cargo-fuzz
/// `ndjson_frame` target calls the same code).
use gpuviewer_ipc::status;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// SIGTERM/SIGINT request the clean quit (a second one exits at once, as in gpuviewer).
/// SIGHUP is deliberately swallowed: the tray must survive the terminal it was started
/// from closing — only Quit stops it.
#[cfg(unix)]
fn install_signals() -> Arc<AtomicBool> {
    use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
    let flag = Arc::new(AtomicBool::new(false));
    for sig in [SIGTERM, SIGINT] {
        let ok = signal_hook::flag::register_conditional_shutdown(sig, 1, Arc::clone(&flag))
            .and_then(|_| signal_hook::flag::register(sig, Arc::clone(&flag)));
        if let Err(e) = ok {
            log!("gpuviewer-tray: could not install handler for signal {sig}: {e}");
        }
    }
    let ignored = Arc::new(AtomicBool::new(false));
    if let Err(e) = signal_hook::flag::register(SIGHUP, ignored) {
        log!("gpuviewer-tray: could not ignore SIGHUP: {e}");
    }
    flag
}

#[cfg(not(unix))]
fn install_signals() -> Arc<AtomicBool> {
    Arc::new(AtomicBool::new(false))
}

/// Linux: the icon is a StatusNotifierItem registered on the session bus; the smoke
/// script proves that name exists (tools/smoke-launch.sh), so `_icon_required` changes
/// nothing here — a tray started before the panel must keep waiting for its host.
#[cfg(target_os = "linux")]
fn run_frontend(
    ctl: Arc<app::Controller>,
    term: Arc<AtomicBool>,
    _icon_required: bool,
) -> Result<(), String> {
    sni::run(ctl, term)
}

#[cfg(any(windows, target_os = "macos"))]
fn run_frontend(
    ctl: Arc<app::Controller>,
    term: Arc<AtomicBool>,
    icon_required: bool,
) -> Result<(), String> {
    native::run(ctl, term, icon_required)
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn run_frontend(
    _ctl: Arc<app::Controller>,
    _term: Arc<AtomicBool>,
    _icon_required: bool,
) -> Result<(), String> {
    Err("no tray backend for this OS — run `gpuviewer --json` as a service instead".into())
}

fn print_stdout(text: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stdout(), "{text}");
}

/// Relative paths are resolved HERE, once: the child, the opened viewer, and the
/// autostart entry must all name the same files.
fn absolutize(o: opts::Options) -> Result<opts::Options, ExitCode> {
    match std::env::current_dir() {
        Ok(cwd) => Ok(o.absolutized(&cwd)),
        Err(e) => {
            if o.db.as_ref().is_some_and(|p| p.is_relative()) {
                log!("gpuviewer-tray: cannot resolve a relative --db (no cwd: {e})");
                return Err(ExitCode::from(2));
            }
            Ok(o)
        }
    }
}

fn main() -> ExitCode {
    let o = match opts::parse(std::env::args().skip(1)) {
        Ok(opts::Parsed::Run(o)) => match absolutize(o) {
            Ok(o) => o,
            Err(code) => return code,
        },
        Ok(opts::Parsed::Autostart(want, o)) => {
            // The login entry must name the same absolute files a running tray would.
            let o = match absolutize(o) {
                Ok(o) => o,
                Err(code) => return code,
            };
            // Before the instance lock: this only edits (or reads) the login entry, so it
            // must work while a tray is already running.
            if let Some(on) = want {
                // Same entry the tray menu writes (an AppImage gets `$APPIMAGE --tray`).
                let (exe, args) = app::autostart_command(o.self_args());
                if let Err(e) = autostart::set_enabled(on, &exe, &args) {
                    log!("gpuviewer-tray: autostart: {e}");
                    return ExitCode::from(1);
                }
            }
            let on = autostart::is_enabled();
            print_stdout(gpuviewer_ipc::autostart_answer(on));
            return ExitCode::SUCCESS;
        }
        Ok(opts::Parsed::Help) => {
            print_stdout(&opts::help_text());
            return ExitCode::SUCCESS;
        }
        Ok(opts::Parsed::Version) => {
            print_stdout(concat!("gpuviewer-tray ", env!("CARGO_PKG_VERSION")));
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            log!("gpuviewer-tray: {e}");
            return ExitCode::from(2);
        }
    };
    let _instance = match instance::acquire(&instance::default_lock_path(o.mock)) {
        Ok(l) => l,
        Err(e) => {
            log!("gpuviewer-tray: {e}");
            // 3 = already running (gpuviewer-gui tells it apart from a failure).
            return ExitCode::from(e.exit_code());
        }
    };
    let term = install_signals();
    if let Some(secs) = o.smoke_exit_after_s {
        // The same flag a SIGTERM sets: the frontend loop then runs the menu's clean
        // Quit (child stopped, stop mark written). Works on every OS, signals or not.
        let flag = Arc::clone(&term);
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(secs));
            log!("gpuviewer-tray: --smoke-exit-after {secs}s elapsed — quitting");
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
        });
    }
    let icon_required = o.icon_required();
    let ctl = app::Controller::start(o);
    match run_frontend(Arc::clone(&ctl), term, icon_required) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // A tray that cannot show itself must not leave an unstoppable recorder
            // behind: stop the child cleanly and say why.
            ctl.quit();
            log!("gpuviewer-tray: {e}");
            ExitCode::from(1)
        }
    }
}
