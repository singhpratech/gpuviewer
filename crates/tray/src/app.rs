//! The tray's actions and the snapshot the frontends render — everything both the
//! StatusNotifierItem (Linux) and the tray-icon (Windows/macOS) frontends share.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::opts::{self, Options};
use crate::status::{self, IconState, Status};
use crate::supervisor::Supervisor;
use crate::{autostart, terminal};

/// How often the frontends refresh tooltip and icon.
pub const REFRESH: std::time::Duration = std::time::Duration::from_secs(2);

/// What a frontend shows. Compared for equality so unchanged state is not re-sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub headline: String,
    pub body: Vec<String>,
    pub icon: IconState,
    pub paused: bool,
    pub autostart: bool,
}

pub struct Controller {
    pub opts: Options,
    pub status: Arc<Mutex<Status>>,
    supervisor: Mutex<Option<Supervisor>>,
    paused: AtomicBool,
    autostart: AtomicBool,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Controller {
    /// Start supervising the recorder child.
    pub fn start(opts: Options) -> Arc<Self> {
        let status = Arc::new(Mutex::new(Status::default()));
        let o = opts.clone();
        let supervisor = Supervisor::start(opts.clone(), Arc::clone(&status), move || {
            resolve_gpuviewer(&o)
        });
        Arc::new(Self {
            opts,
            status,
            supervisor: Mutex::new(Some(supervisor)),
            paused: AtomicBool::new(false),
            autostart: AtomicBool::new(autostart::is_enabled()),
        })
    }

    fn with_status<R>(&self, f: impl FnOnce(&mut Status) -> R) -> R {
        f(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn note(&self, result: Result<(), String>) {
        if let Err(e) = &result {
            log!("gpuviewer-tray: {e}");
        }
        self.with_status(|s| s.notice = result.err());
    }

    pub fn snapshot(&self, now_ms: u64) -> Snapshot {
        self.with_status(|s| Snapshot {
            headline: status::headline(s),
            body: status::body_lines(s, now_ms),
            icon: status::icon_state(s, now_ms),
            paused: self.paused.load(Ordering::SeqCst),
            autostart: self.autostart.load(Ordering::SeqCst),
        })
    }

    /// The tooltip as one string, capped for backends with a length limit (the SNI
    /// frontend sends title and body separately instead).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    pub fn tooltip(&self, now_ms: u64, max_chars: Option<usize>) -> String {
        self.with_status(|s| status::tooltip_text(s, now_ms, max_chars))
    }

    /// "Open gpuviewer": the desktop GUI (`gpuviewer-gui` next to this binary, then on
    /// PATH) when installed, else the TUI in a terminal. Either finds the history lock
    /// held by our child, runs live-only without competing for it, and replays the same
    /// file read-only. The viewer gets the same `--mock`/`--db` source flags as the TUI
    /// (none in the default setup), so it reads exactly what the tray records.
    pub fn open_viewer(&self) {
        let gui = opts::resolve_gui(
            std::env::current_exe().ok().as_deref(),
            std::env::var_os("PATH"),
            opts::is_executable,
        );
        let r = match viewer_choice(gui, resolve_gpuviewer(&self.opts)) {
            Viewer::Gui(gui) => {
                match terminal::spawn(&terminal::gui_plan(&gui, &self.opts.tui_args())) {
                    Ok(()) => Ok(()),
                    // A GUI that cannot even start must not leave the click doing nothing.
                    Err(e) => {
                        log!("gpuviewer-tray: {e} — opening the terminal TUI instead");
                        self.open_tui_in_terminal()
                    }
                }
            }
            Viewer::Tui(_) => self.open_tui_in_terminal(),
            Viewer::None => Err("neither gpuviewer-gui nor gpuviewer was found".to_string()),
        };
        self.note(r);
    }

    fn open_tui_in_terminal(&self) -> Result<(), String> {
        match resolve_gpuviewer(&self.opts) {
            None => Err("the gpuviewer binary was not found".to_string()),
            Some(bin) => terminal::plan_for_this_os(&bin, &self.opts.tui_args())
                .and_then(|plan| terminal::spawn(&plan)),
        }
    }

    pub fn toggle_pause(&self) {
        let paused = !self.paused.fetch_xor(true, Ordering::SeqCst);
        if let Some(s) = self
            .supervisor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            s.set_paused(paused);
        }
    }

    pub fn toggle_autostart(&self) {
        let want = !self.autostart.load(Ordering::SeqCst);
        let r = autostart::set_enabled(want, &self_exe(), &self.opts.self_args());
        // Re-read the truth rather than trusting the request: the check mark must show
        // what will actually happen at login.
        self.autostart
            .store(autostart::is_enabled(), Ordering::SeqCst);
        self.note(r);
    }

    /// Clean shutdown: the child gets its stop signal, writes the tail and the
    /// `recording_stopped` mark, and exits; blocks until then (bounded).
    pub fn quit(&self) {
        let sup = self
            .supervisor
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(s) = sup {
            s.shutdown();
        }
    }
}

/// What "Open gpuviewer" launches.
#[derive(Debug, PartialEq, Eq)]
pub enum Viewer {
    Gui(PathBuf),
    Tui(PathBuf),
    None,
}

/// The GUI when installed, else the terminal TUI — the GUI is the richer viewer and
/// needs no terminal emulator.
pub fn viewer_choice(gui: Option<PathBuf>, tui: Option<PathBuf>) -> Viewer {
    match (gui, tui) {
        (Some(g), _) => Viewer::Gui(g),
        (None, Some(t)) => Viewer::Tui(t),
        (None, None) => Viewer::None,
    }
}

fn resolve_gpuviewer(o: &Options) -> Option<PathBuf> {
    opts::resolve_gpuviewer(
        o.gpuviewer.as_deref(),
        std::env::var_os("GPUVIEWER_BIN"),
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("PATH"),
        opts::is_executable,
    )
}

/// The path autostart should launch. Inside an AppImage, `current_exe` is a path in the
/// transient mount; `$APPIMAGE` names the file that survives a reboot.
pub(crate) fn self_exe() -> PathBuf {
    std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("gpuviewer-tray"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// "Open gpuviewer" prefers the desktop GUI and falls back to the terminal TUI.
    #[test]
    fn open_prefers_the_gui_and_falls_back_to_the_tui() {
        let (g, t) = (
            PathBuf::from("/b/gpuviewer-gui"),
            PathBuf::from("/b/gpuviewer"),
        );
        assert_eq!(
            viewer_choice(Some(g.clone()), Some(t.clone())),
            Viewer::Gui(g.clone())
        );
        assert_eq!(viewer_choice(Some(g.clone()), None), Viewer::Gui(g));
        assert_eq!(viewer_choice(None, Some(t.clone())), Viewer::Tui(t));
        assert_eq!(viewer_choice(None, None), Viewer::None);
    }
}
