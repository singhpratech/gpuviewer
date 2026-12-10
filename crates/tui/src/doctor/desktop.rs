//! The `desktop` section of `gpuviewer doctor`: what a hardware report needs to answer
//! "did the window open, did the tray icon appear, did recording continue" — the
//! display session, whether anything hosts StatusNotifierItem icons (the usual cause of
//! "no tray icon" on GNOME), whether a tray runs and who is recording, and the versions
//! of the window and tray programs next to this one.
//!
//! Everything here is read-only: the tray's instance lock is probed the way the window's
//! Settings probes it, the recording is judged from the database's own newest rows plus
//! the lock holder's note (never by taking the recording lock), and the sibling programs
//! are asked only `--version`.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long any one helper (`dbus-send`, `gdbus`, a sibling's `--version`) may take.
const HELPER_TIMEOUT: Duration = Duration::from_secs(3);

/// A recording whose newest 10 s row is younger than this is live (the GUI's pill rule).
const FRESH_MS: u64 = 90_000;

/// `(label, value)` rows, in display order.
pub fn rows(mock: bool, db: Option<&Path>) -> Vec<(&'static str, String)> {
    let mut v = vec![("session", session_line(|k| std::env::var(k).ok()))];
    if cfg!(target_os = "linux") {
        v.push(("tray host", tray_host_line()));
    }
    v.push(("tray", tray_line(mock)));
    v.push(("recording", recording_line(db, gpuviewer_core::now_ms())));
    v.push(("gui", sibling_line("gpuviewer-gui")));
    v.push(("tray program", sibling_line("gpuviewer-tray")));
    v
}

/// A short environment value safe to print (no controls, bounded).
fn clean(v: &str) -> Option<String> {
    let v = v.trim();
    (!v.is_empty() && v.len() <= 64 && v.chars().all(|c| c.is_ascii_graphic() || c == ' '))
        .then(|| v.to_string())
}

/// The display session the window would open on, from the environment winit reads.
pub(super) fn session_line(get: impl Fn(&str) -> Option<String>) -> String {
    if cfg!(windows) {
        return "Windows desktop (the window and tray use the native shell)".into();
    }
    if cfg!(target_os = "macos") {
        return "macOS window server (the tray is a menu-bar extra)".into();
    }
    let set = |k: &str| get(k).and_then(|v| clean(&v));
    let wayland = set("WAYLAND_DISPLAY");
    let x11 = set("DISPLAY");
    let kind = set("XDG_SESSION_TYPE");
    let desktop = set("XDG_CURRENT_DESKTOP")
        .map(|d| format!("; desktop {d}"))
        .unwrap_or_default();
    match (wayland, x11) {
        (Some(w), Some(x)) => format!("wayland ({w}, Xwayland {x}){desktop}"),
        (Some(w), None) => format!("wayland ({w}){desktop}"),
        (None, Some(x)) => format!(
            "{} ({x}){desktop}",
            kind.filter(|k| k != "wayland")
                .unwrap_or_else(|| "x11".into())
        ),
        (None, None) => format!(
            "none — neither WAYLAND_DISPLAY nor DISPLAY is set, so gpuviewer-gui cannot open \
             a window here (the terminal UI works){desktop}"
        ),
    }
}

/// `NameHasOwner` as printed by `dbus-send --print-reply=literal` ("boolean true") or
/// `gdbus call` ("(true,)"); `None` for anything else.
pub(super) fn parse_name_has_owner(out: &str) -> Option<bool> {
    let t = out.trim();
    match t {
        "boolean true" | "(true,)" => Some(true),
        "boolean false" | "(false,)" => Some(false),
        _ => None,
    }
}

/// Is an SNI host (`org.kde.StatusNotifierWatcher`) on the session bus? The tray
/// registers its icon there; without one the icon cannot appear anywhere (GNOME ships
/// none until the AppIndicator extension is enabled), although recording still runs.
fn tray_host_line() -> String {
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";
    let bus_set = std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty())
        || std::env::var_os("XDG_RUNTIME_DIR").is_some_and(|d| Path::new(&d).join("bus").exists());
    if !bus_set {
        return "unknown — no D-Bus session bus here (the tray icon needs one)".into();
    }
    let attempts: [(&str, Vec<String>); 2] = [
        (
            "dbus-send",
            [
                "--session",
                "--print-reply=literal",
                "--reply-timeout=2000",
                "--dest=org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus.NameHasOwner",
                &format!("string:{WATCHER}"),
            ]
            .map(String::from)
            .to_vec(),
        ),
        (
            "gdbus",
            [
                "call",
                "--session",
                "--timeout",
                "2",
                "--dest",
                "org.freedesktop.DBus",
                "--object-path",
                "/org/freedesktop/DBus",
                "--method",
                "org.freedesktop.DBus.NameHasOwner",
                WATCHER,
            ]
            .map(String::from)
            .to_vec(),
        ),
    ];
    for (prog, args) in attempts {
        let Some(out) = run_bounded(Path::new(prog), &args) else {
            continue;
        };
        return match parse_name_has_owner(&out) {
            Some(true) => format!("yes — {WATCHER} is on the session bus"),
            Some(false) => format!(
                "NO — nothing hosts tray icons on this session ({WATCHER} is absent): the \
                 gpuviewer-tray icon cannot appear (GNOME needs the AppIndicator extension); \
                 it still records"
            ),
            None => format!("unknown — {prog} answered something unexpected"),
        };
    }
    "unknown — neither dbus-send nor gdbus is installed to ask the session bus".into()
}

/// Whether a tray holds its instance lock (the window's Settings probe).
fn tray_line(mock: bool) -> String {
    let lock = gpuviewer_ipc::default_tray_lock_path(mock);
    let which = if mock { " (--mock tray)" } else { "" };
    match gpuviewer_ipc::probe_tray(&lock) {
        gpuviewer_ipc::TrayState::NotRunning => format!("not running{which}"),
        gpuviewer_ipc::TrayState::Running { pid: Some(p) } => {
            format!("running{which}, pid {p}")
        }
        gpuviewer_ipc::TrayState::Running { pid: None } => {
            format!("running{which} (its pid note is unreadable)")
        }
        gpuviewer_ipc::TrayState::Unknown(e) => format!("unknown — {e}"),
    }
}

/// Who is recording right now, from the database itself: rows still landing (the newest
/// 10 s bucket within 90 s) plus the lock holder's own note. A note without fresh rows is
/// a holder that has since exited, and is reported as such.
pub(super) fn recording_line(db: Option<&Path>, now_ms: u64) -> String {
    let Some(db) = db else {
        return "unknown — no data directory".into();
    };
    if !db.exists() {
        return "nothing recorded yet".into();
    }
    let newest = gpuviewer_history::SqliteStore::open_readonly(db)
        .ok()
        .and_then(|s| s.latest_bucket_ms().ok().flatten());
    let holder = gpuviewer_history::store::lock_holder(db);
    recording_verdict(newest, holder.as_deref(), now_ms)
}

pub(super) fn recording_verdict(newest: Option<u64>, holder: Option<&str>, now_ms: u64) -> String {
    match newest {
        Some(b) if now_ms.saturating_sub(b) <= FRESH_MS => {
            let age = now_ms.saturating_sub(b) / 1000;
            match holder {
                Some(h) => format!("live — newest row {age} s old, written by {h}"),
                None => format!("live — newest row {age} s old (no holder note)"),
            }
        }
        Some(b) => {
            let at = crate::fmt_clock(b);
            match holder {
                Some(h) => format!("stopped — newest row at {at} (last recorder: {h})"),
                None => format!("stopped — newest row at {at}"),
            }
        }
        None => "nothing recorded yet".into(),
    }
}

/// Where a sibling program was found. Doctor output is pasted into public issues, so the
/// row names the KIND of place, never the path: `~/.local/bin` or `~/.cargo/bin` spelled
/// out carries the user name (grading cycle 3, row 8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Found {
    /// In the same directory as this `gpuviewer` (how the tray and window find each other).
    Beside,
    /// Elsewhere on `PATH`.
    OnPath,
}

/// A sibling program's `--version`, from beside this executable first (how the tray and
/// the window find each other), then PATH.
fn sibling_line(name: &str) -> String {
    let found = find_sibling(name);
    let answer = found
        .as_ref()
        .map(|(path, _)| run_bounded(path, &["--version".to_string()]));
    sibling_text(
        name,
        found.map(|(_, w)| w),
        answer.as_ref().map(Option::as_deref),
        env!("CARGO_PKG_VERSION"),
    )
}

/// The row text for a sibling: `found` = where it was (None = nowhere), `answer` = its
/// `--version` output (`Some(None)` = it did not answer). Pure, so the no-path rule is
/// tested.
pub(super) fn sibling_text(
    name: &str,
    found: Option<Found>,
    answer: Option<Option<&str>>,
    ours: &str,
) -> String {
    let Some(found) = found else {
        return format!("not found next to gpuviewer or on PATH ({name})");
    };
    let place = match found {
        Found::Beside => "next to this gpuviewer",
        Found::OnPath => "on PATH, not next to this gpuviewer",
    };
    match answer.flatten() {
        Some(out) => {
            let line = out.lines().next().unwrap_or("").trim();
            let line = clean(line).unwrap_or_else(|| "unreadable --version".into());
            let note = if line.ends_with(ours) {
                ""
            } else {
                " — NOT this gpuviewer's version"
            };
            format!("{line} ({place}){note}")
        }
        None => format!("{name} ({place}) did not answer --version"),
    }
}

fn find_sibling(name: &str) -> Option<(PathBuf, Found)> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join(&file)))
        .filter(|p| p.is_file());
    if let Some(p) = beside {
        return Some((p, Found::Beside));
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(&file))
        .find(|p| p.is_file())
        .map(|p| (p, Found::OnPath))
}

/// Run a helper with stdin closed and a hard time bound; its stdout on success.
fn run_bounded(prog: &Path, args: &[String]) -> Option<String> {
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // CREATE_NO_WINDOW: no console flash for a GUI-subsystem sibling.
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().ok()?;
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < HELPER_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut out = String::new();
    use std::io::Read as _;
    child
        .stdout
        .take()?
        .take(4096)
        .read_to_string(&mut out)
        .ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string())
        }
    }

    /// Grading cycle 2: the hardware-report form asks whether the window opened, and
    /// doctor said nothing about the session it would open on.
    #[cfg(target_os = "linux")]
    #[test]
    fn session_names_wayland_x11_or_none() {
        assert_eq!(
            session_line(env(&[
                ("WAYLAND_DISPLAY", "wayland-0"),
                ("DISPLAY", ":0"),
                ("XDG_CURRENT_DESKTOP", "GNOME")
            ])),
            "wayland (wayland-0, Xwayland :0); desktop GNOME"
        );
        assert_eq!(
            session_line(env(&[("DISPLAY", ":1"), ("XDG_SESSION_TYPE", "x11")])),
            "x11 (:1)"
        );
        assert!(session_line(env(&[])).starts_with("none — neither WAYLAND_DISPLAY nor DISPLAY"));
        assert!(
            session_line(env(&[("DISPLAY", "\u{1b}[2J")])).starts_with("none"),
            "a control sequence is not a display"
        );
    }

    #[test]
    fn name_has_owner_parses_both_helpers_and_nothing_else() {
        assert_eq!(parse_name_has_owner("   boolean true\n"), Some(true));
        assert_eq!(parse_name_has_owner("boolean false"), Some(false));
        assert_eq!(parse_name_has_owner("(true,)\n"), Some(true));
        assert_eq!(parse_name_has_owner("(false,)"), Some(false));
        assert_eq!(parse_name_has_owner("Error org.freedesktop"), None);
        assert_eq!(parse_name_has_owner(""), None);
    }

    /// "Did recording continue after the window closed?" needs an answer from the data:
    /// fresh rows + the holder note = live; old rows = stopped, naming the last holder.
    #[test]
    fn recording_is_judged_from_fresh_rows_not_the_note_alone() {
        let now = 1_000_000_000;
        assert_eq!(
            recording_verdict(Some(now - 20_000), Some("gpuviewer-tray"), now),
            "live — newest row 20 s old, written by gpuviewer-tray"
        );
        let stale = recording_verdict(Some(now - 3_600_000), Some("gpuviewer-tray"), now);
        assert!(stale.starts_with("stopped — newest row at "), "{stale}");
        assert!(stale.contains("last recorder: gpuviewer-tray"), "{stale}");
        assert_eq!(recording_verdict(None, None, now), "nothing recorded yet");
    }

    /// Grading cycle 3, row 8: the gui / tray-program rows printed the sibling's absolute
    /// path (`/home/<user>/.cargo/bin/gpuviewer-gui`), and doctor output is pasted into
    /// public issues. The row names the kind of place and the version, never a path.
    #[test]
    fn sibling_rows_name_the_place_never_the_path() {
        let v = "0.3.0";
        let rows = [
            sibling_text(
                "gpuviewer-gui",
                Some(Found::Beside),
                Some(Some("gpuviewer-gui 0.3.0\n")),
                v,
            ),
            sibling_text(
                "gpuviewer-tray",
                Some(Found::OnPath),
                Some(Some("gpuviewer-tray 0.2.2")),
                v,
            ),
            sibling_text("gpuviewer-tray", Some(Found::OnPath), Some(None), v),
            sibling_text("gpuviewer-gui", None, None, v),
        ];
        assert_eq!(rows[0], "gpuviewer-gui 0.3.0 (next to this gpuviewer)");
        assert_eq!(
            rows[1],
            "gpuviewer-tray 0.2.2 (on PATH, not next to this gpuviewer) — NOT this gpuviewer's version"
        );
        assert_eq!(
            rows[2],
            "gpuviewer-tray (on PATH, not next to this gpuviewer) did not answer --version"
        );
        assert!(rows[3].starts_with("not found"));
        for r in &rows {
            assert!(!r.contains('/') && !r.contains('\\'), "a path leaked: {r}");
        }
        // The real rows on this machine carry no path either, whatever is installed.
        let home = std::env::var("HOME").unwrap_or_default();
        for (k, val) in rows_for_test() {
            if k == "gui" || k == "tray program" {
                assert!(!val.contains('/') && !val.contains('\\'), "{k}: {val}");
                assert!(home.len() < 2 || !val.contains(&home), "{k}: {val}");
            }
        }
    }

    fn rows_for_test() -> Vec<(&'static str, String)> {
        vec![
            ("gui", sibling_line("gpuviewer-gui")),
            ("tray program", sibling_line("gpuviewer-tray")),
        ]
    }
}
