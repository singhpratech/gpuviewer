//! The tray's actions and the snapshot the frontends render — everything both the
//! StatusNotifierItem (Linux) and the tray-icon (Windows/macOS) frontends share.

use std::ffi::OsString;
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

    /// "Open gpuviewer": the TUI in a terminal. It finds the history lock held by our
    /// child, runs as the live-only lock loser, and replays the same file read-only.
    pub fn open_tui(&self) {
        let r = match resolve_gpuviewer(&self.opts) {
            None => Err("the gpuviewer binary was not found".to_string()),
            Some(bin) => terminal::plan_for_this_os(&bin, &self.opts.tui_args())
                .and_then(|plan| terminal::spawn(&plan)),
        };
        self.note(r);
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
fn autostart_command(self_args: Vec<OsString>) -> (PathBuf, Vec<OsString>) {
    autostart_command_from(
        std::env::var_os("APPIMAGE"),
        std::env::current_exe().ok(),
        self_args,
    )
}

/// Inside an AppImage, `current_exe` is a path in the transient mount; `$APPIMAGE` names
/// the file that survives a reboot. Run bare, that file opens the GUI (its AppRun is
/// tools/appimage/AppRun), so the entry must lead with `--tray` to come back as this tray.
fn autostart_command_from(
    appimage: Option<OsString>,
    current_exe: Option<PathBuf>,
    self_args: Vec<OsString>,
) -> (PathBuf, Vec<OsString>) {
    if let Some(image) = appimage.filter(|v| !v.is_empty()) {
        let mut args = vec![OsString::from("--tray")];
        args.extend(self_args);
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
}
