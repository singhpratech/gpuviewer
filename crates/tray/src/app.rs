//! The tray's actions and the snapshot the frontends render — everything both the
//! StatusNotifierItem (Linux) and the tray-icon (Windows/macOS) frontends share.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::broadcast::{self, Hub};
use crate::opts::{self, Options};
use crate::status::{self, IconState, Status};
use crate::supervisor::Supervisor;
use crate::{autostart, endpoint, terminal};

/// The menu's words, shared by both frontends (and the training manual's tray frames):
/// the disabled headline row comes first, then these.
pub const MENU_OPEN: &str = "Open gpuviewer";
pub const MENU_AUTOSTART: &str = "Start at login";
pub const MENU_ABOUT: &str = "About gpuviewer";
pub const MENU_QUIT: &str = "Quit (stop recording)";

/// The pause item's label for the current state.
pub fn pause_label(paused: bool) -> &'static str {
    if paused {
        "Resume recording"
    } else {
        "Pause recording"
    }
}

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
    /// The local live-stream endpoint viewers subscribe to (`None` when it could not be
    /// opened — the tray still records; viewers then run their own collector).
    endpoint: Mutex<Option<endpoint::Server>>,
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
    /// Start supervising the recorder child, and serve its stream to local viewers.
    pub fn start(opts: Options) -> Arc<Self> {
        let status = Arc::new(Mutex::new(Status::default()));
        let hub = Hub::new(broadcast::hello_line(
            std::process::id(),
            opts.mock,
            opts.db.as_deref(),
            opts.interval_ms,
        ));
        let server = match endpoint::serve_default(&hub, opts.mock) {
            Ok(s) => Some(s),
            Err(e) => {
                log!(
                    "gpuviewer-tray: not serving the live stream to viewers ({e}); \
                     they will run their own collector"
                );
                None
            }
        };
        let o = opts.clone();
        let supervisor = Supervisor::start(
            opts.clone(),
            Arc::clone(&status),
            server.is_some().then_some(hub),
            move || resolve_gpuviewer(&o),
        );
        Arc::new(Self {
            opts,
            status,
            supervisor: Mutex::new(Some(supervisor)),
            endpoint: Mutex::new(server),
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
            // Always launched, never second-guessed here: gpuviewer-gui is the one arbiter
            // of its single window (gpuviewer_ipc::gui_instance). With a window already
            // open the launch leaves a raise request, exits 0, and that window comes
            // forward — a probe from here could race a window that is just starting.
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

    /// "About gpuviewer": the window app's About box (`gpuviewer-gui --about`, same
    /// source flags as "Open gpuviewer"); without the GUI, the full credits go to the
    /// tray's log and the tooltip names the version, author, license and where the
    /// credits are — the one shared table, `gpuviewer_ipc::about`.
    pub fn show_about(&self) {
        let gui = opts::resolve_gui(
            std::env::current_exe().ok().as_deref(),
            std::env::var_os("PATH"),
            opts::is_executable,
        );
        if let Some(gui) = gui {
            match terminal::spawn(&terminal::gui_plan(&gui, &about_args(self.opts.tui_args()))) {
                Ok(()) => return self.note(Ok(())),
                Err(e) => log!("gpuviewer-tray: {e} — printing the credits instead"),
            }
        }
        log!(
            "{}",
            gpuviewer_ipc::about::about_text(env!("CARGO_PKG_VERSION"))
        );
        self.with_status(|s| s.notice = Some(about_notice()));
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
        let (exe, args) = autostart_command(self.opts.self_args());
        let r = autostart::set_enabled(want, &exe, &args);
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
        // After the child: its stop mark is the last line viewers receive.
        let ep = self
            .endpoint
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(ep) = ep {
            ep.stop();
        }
    }
}

/// The GUI's arguments for "About gpuviewer": `--about` plus the source flags, so the
/// window it opens reads what this tray records.
pub fn about_args(source: Vec<OsString>) -> Vec<OsString> {
    let mut v = vec![OsString::from("--about")];
    v.extend(source);
    v
}

/// The one-line About the tooltip carries when no GUI is installed.
pub fn about_notice() -> String {
    use gpuviewer_ipc::about::{AUTHOR, LICENSE, REPO_URL};
    format!(
        "gpuviewer {} by {AUTHOR} · {LICENSE} · {REPO_URL} — full credits: `gpuviewer about`",
        env!("CARGO_PKG_VERSION")
    )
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

/// What autostart should launch: program and arguments.
pub(crate) fn autostart_command(self_args: Vec<OsString>) -> (PathBuf, Vec<OsString>) {
    autostart_command_from(
        std::env::var_os("APPIMAGE"),
        std::env::current_exe().ok(),
        self_args,
    )
}

/// Inside an AppImage, `current_exe` is a path in the transient mount; `$APPIMAGE` names
/// the file that survives a reboot. Run bare, that file opens the GUI (its AppRun is
/// tools/appimage/AppRun), so the entry must lead with `--tray` to come back as this tray.
/// A `--gpuviewer` naming this image's own bundled binary (the GUI passes its sibling
/// path when it starts the tray) is a transient-mount path too: it is dropped, and the
/// login tray finds its sibling again inside the next mount.
fn autostart_command_from(
    appimage: Option<OsString>,
    current_exe: Option<PathBuf>,
    self_args: Vec<OsString>,
) -> (PathBuf, Vec<OsString>) {
    if let Some(image) = appimage.filter(|v| !v.is_empty()) {
        let mount_bin = current_exe.as_deref().and_then(std::path::Path::parent);
        let mut args = vec![OsString::from("--tray")];
        let mut it = self_args.into_iter();
        while let Some(a) = it.next() {
            if a == "--gpuviewer" {
                let Some(v) = it.next() else { break };
                if mount_bin.is_some() && std::path::Path::new(&v).parent() == mount_bin {
                    continue;
                }
                args.push(a);
                args.push(v);
                continue;
            }
            args.push(a);
        }
        return (PathBuf::from(image), args);
    }
    let exe = current_exe.unwrap_or_else(|| PathBuf::from("gpuviewer-tray"));
    (exe, self_args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(v: &[OsString]) -> Vec<String> {
        v.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn autostart_outside_an_appimage_relaunches_this_exe_with_its_flags() {
        let (exe, args) = autostart_command_from(
            None,
            Some(PathBuf::from("/usr/bin/gpuviewer-tray")),
            vec!["--mock".into()],
        );
        assert_eq!(exe, PathBuf::from("/usr/bin/gpuviewer-tray"));
        assert_eq!(strs(&args), ["--mock"]);
    }

    #[test]
    fn autostart_inside_an_appimage_names_the_image_and_routes_to_the_tray() {
        // The AppImage's AppRun opens the GUI when run bare: without `--tray` first, a
        // login would open a window instead of restarting the recorder.
        let (exe, args) = autostart_command_from(
            Some("/home/u/Apps/gpuviewer-0.3.0-x86_64.AppImage".into()),
            Some(PathBuf::from("/tmp/.mount_gpuvXYZ/usr/bin/gpuviewer-tray")),
            vec!["--interval".into(), "500".into()],
        );
        assert_eq!(
            exe,
            PathBuf::from("/home/u/Apps/gpuviewer-0.3.0-x86_64.AppImage")
        );
        assert_eq!(strs(&args), ["--tray", "--interval", "500"]);
    }

    /// The GUI starts the tray with `--gpuviewer <its sibling>`; inside an AppImage that
    /// sibling lives in the transient mount, gone after a reboot. The login entry must
    /// not carry it (a user's own `--gpuviewer` elsewhere is kept).
    #[test]
    fn autostart_inside_an_appimage_drops_a_transient_mount_gpuviewer() {
        let (_, args) = autostart_command_from(
            Some("/home/u/gv.AppImage".into()),
            Some(PathBuf::from("/tmp/.mount_gpuvXYZ/usr/bin/gpuviewer-tray")),
            vec![
                "--mock".into(),
                "--gpuviewer".into(),
                "/tmp/.mount_gpuvXYZ/usr/bin/gpuviewer".into(),
            ],
        );
        assert_eq!(strs(&args), ["--tray", "--mock"]);
        let (_, args) = autostart_command_from(
            Some("/home/u/gv.AppImage".into()),
            Some(PathBuf::from("/tmp/.mount_gpuvXYZ/usr/bin/gpuviewer-tray")),
            vec!["--gpuviewer".into(), "/opt/gv/gpuviewer".into()],
        );
        assert_eq!(strs(&args), ["--tray", "--gpuviewer", "/opt/gv/gpuviewer"]);
    }

    #[test]
    fn an_empty_appimage_var_counts_as_unset() {
        let (exe, args) = autostart_command_from(
            Some(OsString::new()),
            Some(PathBuf::from("/opt/gv/gpuviewer-tray")),
            Vec::new(),
        );
        assert_eq!(exe, PathBuf::from("/opt/gv/gpuviewer-tray"));
        assert!(args.is_empty());
    }

    /// "About gpuviewer" opens the GUI on its About box with the tray's source flags;
    /// without a GUI the tooltip line names version, author, license, repo and where the
    /// full credits are (the shared `gpuviewer_ipc::about` table).
    #[test]
    fn about_opens_the_gui_about_box_or_names_the_credits() {
        let o = Options {
            mock: true,
            ..Default::default()
        };
        let args = about_args(o.tui_args());
        assert_eq!(args, [OsString::from("--about"), OsString::from("--mock")]);
        let plan = terminal::gui_plan(std::path::Path::new("/b/gpuviewer-gui"), &args);
        assert_eq!(plan.program, OsString::from("/b/gpuviewer-gui"));
        assert_eq!(plan.args, args);
        let n = about_notice();
        for want in [
            env!("CARGO_PKG_VERSION"),
            gpuviewer_ipc::about::AUTHOR,
            gpuviewer_ipc::about::LICENSE,
            gpuviewer_ipc::about::REPO_URL,
            "gpuviewer about",
        ] {
            assert!(n.contains(want), "{want:?} missing from {n:?}");
        }
    }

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
