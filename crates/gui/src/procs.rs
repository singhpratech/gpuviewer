//! The processes the GUI runs: the live feed (as an iced subscription stream — the
//! tray's re-broadcast when it serves the same source, else a `gpuviewer --json` child;
//! see `livesource.rs`), the detached recording tray, and short-lived subcommands
//! (`report --json`, `export`, `gpuviewer-tray --autostart`).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use iced::futures::channel::{mpsc, oneshot};
use iced::futures::Stream;

use crate::livesource::{LiveSource, TrayWant};
use crate::wire::Line;

/// What the live child should be. Changing it (interval, recording owner) restarts the
/// subscription, i.e. the child.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct ChildSpec {
    pub bin: Option<PathBuf>,
    pub args: Vec<String>,
    /// Bumped to restart a child that died: the subscription is keyed by this whole
    /// spec, so a new generation is a new child.
    pub generation: u32,
    /// Use gpuviewer-tray's stream instead of a child when it serves this source
    /// (`None` = always run the child: `--no-tray`, this window records).
    pub tray: Option<TrayWant>,
}

#[derive(Clone, Debug)]
pub enum Feed {
    /// Where the frames that follow come from (sent before each `Started`).
    Source(LiveSource),
    Started {
        pid: u32,
    },
    Line(Line),
    /// A stderr line from the child (lock notes, backend skips) — shown, never parsed.
    Note(String),
    /// The child ended; the string says how (and quotes its last stderr lines).
    Exited(String),
    /// It could not be started at all.
    Failed(String),
    /// Several items held by the pacer (`pace.rs`), delivered in order as one wake-up.
    Batch(Vec<Feed>),
    /// The pacer's heartbeat: nothing arrived for a while, refresh staleness and status.
    Tick,
}

/// The live feed. Dropping the stream (window closed, spec changed) closes the child's
/// stdout — its tested clean-shutdown path (EPIPE → tail persisted, stop mark written) —
/// and only kills it if it has not exited 5 seconds later; a tray subscription is just
/// closed.
pub fn child_stream(spec: &ChildSpec) -> impl Stream<Item = Feed> + use<> {
    let (tx, rx) = mpsc::unbounded();
    let spec = spec.clone();
    std::thread::Builder::new()
        .name("gpuviewer-live".into())
        .spawn(move || crate::livesource::run(spec, tx))
        .ok();
    rx
}

/// A slow, periodic nudge so staleness ("STALE · last frame 12 s ago") and the
/// recording status refresh even when no frame arrives. Every 5 s: each tick costs a
/// view rebuild and a redraw, so it stays slow (the stall threshold is >= 5 s anyway).
pub fn heartbeat_stream() -> impl Stream<Item = ()> {
    let (tx, rx) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("gpuviewer-heartbeat".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(5));
            if tx.unbounded_send(()).is_err() {
                break;
            }
        })
        .ok();
    rx
}

/// How often the window looks for another launch's raise request (one `open` of a file
/// in the private state dir: no measurable idle cost).
pub const RAISE_POLL: Duration = Duration::from_millis(500);

/// Raise requests left beside the window's instance lock, one item per request (`true` =
/// the launch asked for the About box).
// `Subscription::run_with` hands its data by reference to the stored type.
#[allow(clippy::ptr_arg)]
pub fn raise_requests(lock: &std::path::PathBuf) -> impl Stream<Item = bool> {
    let (tx, rx) = mpsc::unbounded();
    let lock = lock.clone();
    std::thread::Builder::new()
        .name("gpuviewer-raise".into())
        .spawn(move || loop {
            std::thread::sleep(RAISE_POLL);
            if let Some(r) = gpuviewer_ipc::gui_instance::take_raise(&lock) {
                if tx.unbounded_send(r.about).is_err() {
                    break;
                }
            }
            if tx.is_closed() {
                break;
            }
        })
        .ok();
    rx
}

/// Run `f` on a worker thread; the future resolves with its result.
pub fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> impl std::future::Future<Output = Result<T, String>> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    async move {
        rx.await
            .unwrap_or_else(|_| Err("worker thread failed".into()))
    }
}

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
#[cfg(windows)]
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

/// A `Command` for one of our binaries. On Windows the release GUI is a windows-subsystem
/// app, and spawning the console-subsystem `gpuviewer.exe` from it would flash a console
/// window per child (every report, export and collector restart): CREATE_NO_WINDOW.
pub(crate) fn command(bin: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Open an `https://` link (the About box's) in the system browser: `xdg-open` on
/// Linux/BSD, `open` on macOS, `explorer` on Windows. Only fixed `https://` URLs are
/// accepted, so nothing user-supplied ever reaches the opener; the opener is spawned
/// and left to run (reaped by a thread), the app makes no network call itself.
pub fn open_url(url: &str) -> Result<(), String> {
    if !url.starts_with("https://") || url.chars().any(|c| c.is_whitespace() || c == '"') {
        return Err("not an https link".into());
    }
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut cmd = command(Path::new(opener));
    cmd.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let mut child = cmd.spawn().map_err(|e| format!("{opener}: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Run a subcommand to completion: stdout on success, a readable error otherwise.
pub fn run_capture(bin: &Path, args: &[String]) -> Result<String, String> {
    let out = command(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", bin.display()))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.lines().last().unwrap_or("").trim();
        Err(if err.is_empty() {
            format!("{} exited with {}", bin.display(), out.status)
        } else {
            err.trim_start_matches("Error: ").to_string()
        })
    }
}

/// What starting the tray did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayLaunch {
    /// Our launch is running (it now holds the recording).
    Started,
    /// It exited at once with the single-instance refusal: a tray was already running.
    AlreadyRunning,
    NotFound,
    Failed(String),
}

/// Start `gpuviewer-tray` detached (own process group, no inherited stdio) so it outlives
/// this window. Its single-instance lock turns a duplicate launch into a quick exit with
/// [`TRAY_ALREADY_RUNNING_EXIT`](crate::trayctl::TRAY_ALREADY_RUNNING_EXIT) — only that
/// status means "already running"; any other early exit is a failure, quoted from the
/// tray's stderr. Its stderr goes to `log` (a file: a pipe would break under the tray
/// once this window closed). Blocks ≤ ~1.5 s.
pub fn launch_tray(bin: Option<PathBuf>, args: Vec<String>, log: Option<PathBuf>) -> TrayLaunch {
    let Some(bin) = bin else {
        return TrayLaunch::NotFound;
    };
    // In the private state dir, O_NOFOLLOW, 0600, owner-checked (`gpuviewer_ipc`): the
    // log carries the tray's stderr, and a planted symlink must not redirect the write.
    let stderr = log
        .as_deref()
        .and_then(|p| gpuviewer_ipc::open_private_file(p, gpuviewer_ipc::Access::Replace).ok())
        .map_or_else(Stdio::null, Stdio::from);
    let mut cmd = command(&bin);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Its own process group, so a Ctrl-C/close aimed at this window never reaches it.
        cmd.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return TrayLaunch::Failed(format!("{}: {e}", bin.display())),
    };
    let deadline = Instant::now() + Duration::from_millis(1500);
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.code() == Some(crate::trayctl::TRAY_ALREADY_RUNNING_EXIT) => {
                return TrayLaunch::AlreadyRunning
            }
            Ok(Some(s)) => {
                let why = log
                    .as_deref()
                    .and_then(|p| {
                        use std::io::Read;
                        let mut b = Vec::new();
                        gpuviewer_ipc::open_private_file(p, gpuviewer_ipc::Access::Read)
                            .ok()?
                            .take(64 * 1024)
                            .read_to_end(&mut b)
                            .ok()?;
                        Some(b)
                    })
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .and_then(|t| {
                        t.lines()
                            .rev()
                            .map(str::trim)
                            .find(|l| !l.is_empty())
                            .map(|l| l.trim_start_matches("gpuviewer-tray: ").to_string())
                    });
                return TrayLaunch::Failed(match why {
                    Some(w) => format!("gpuviewer-tray exited ({s}): {w}"),
                    None => format!("gpuviewer-tray exited ({s})"),
                });
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            Ok(None) => break,
            Err(e) => return TrayLaunch::Failed(e.to_string()),
        }
    }
    // Reap it whenever it eventually quits (no zombie while this window lives).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    TrayLaunch::Started
}

/// `gpuviewer-tray --autostart on|off|status` → whether start-at-login is on.
pub fn tray_autostart(
    bin: &Path,
    source_args: &[String],
    want: Option<bool>,
) -> Result<bool, String> {
    let mut args = source_args.to_vec();
    args.push("--autostart".into());
    args.push(
        match want {
            Some(true) => "on",
            Some(false) => "off",
            None => "status",
        }
        .into(),
    );
    let out = run_capture(bin, &args)?;
    parse_autostart(&out)
}

pub fn parse_autostart(out: &str) -> Result<bool, String> {
    match out.trim() {
        "autostart: on" => Ok(true),
        "autostart: off" => Ok(false),
        other => Err(format!("unexpected answer from gpuviewer-tray: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::futures::StreamExt;

    #[test]
    fn autostart_answers_parse() {
        assert_eq!(parse_autostart("autostart: on\n"), Ok(true));
        assert_eq!(parse_autostart("autostart: off"), Ok(false));
        assert!(parse_autostart("unknown flag").is_err());
    }

    /// The open window hears another launch's raise request (and only once per request).
    #[test]
    fn the_window_hears_a_raise_request() {
        use gpuviewer_ipc::gui_instance::{claim, lock_path, raise_path, request_raise, Claim};
        let dir = std::env::temp_dir().join(format!("gpv-gui-raise-{}", std::process::id()));
        gpuviewer_ipc::prepare_private_dir(&dir).unwrap();
        let lock = lock_path(&dir, true);
        let Claim::First(_held) = claim(&lock).unwrap() else {
            panic!("free lock");
        };
        let mut rx = raise_requests(&lock);
        request_raise(&lock, false).unwrap();
        let got = iced::futures::executor::block_on(rx.next());
        assert_eq!(got, Some(false));
        assert!(!raise_path(&lock).exists(), "consumed");
        // The tray's "About gpuviewer" with a window already open.
        request_raise(&lock, true).unwrap();
        assert_eq!(iced::futures::executor::block_on(rx.next()), Some(true));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_binary_is_a_stated_failure() {
        let spec = ChildSpec {
            bin: None,
            args: vec![],
            generation: 0,
            tray: None,
        };
        let first = iced::futures::executor::block_on(child_stream(&spec).next());
        assert!(matches!(first, Some(Feed::Failed(m)) if m.contains("not found")));
        assert_eq!(launch_tray(None, vec![], None), TrayLaunch::NotFound);
        let bad = ChildSpec {
            bin: Some(PathBuf::from("/definitely/not/here/gpuviewer")),
            args: vec![],
            generation: 0,
            tray: None,
        };
        let first = iced::futures::executor::block_on(child_stream(&bad).next());
        assert!(matches!(first, Some(Feed::Failed(_))));
    }

    /// The child protocol end to end against a fake gpuviewer: frames and events are
    /// routed, junk is skipped, and the exit is reported with its stderr tail.
    #[cfg(unix)]
    #[test]
    fn fake_child_streams_lines_then_reports_its_exit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gpuviewer-gui-fake-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("gpuviewer");
        // Written by a `sh` child, never through an fd of THIS process: a fork in a
        // parallel test thread would inherit our open write fd until its own exec, and
        // exec'ing the script meanwhile fails with ETXTBSY ("Text file busy").
        let body = "#!/bin/sh\n\
             echo '{\"v\":1,\"type\":\"frame\",\"ts_ms\":5,\"devices\":[],\"host\":null}'\n\
             echo 'garbage'\n\
             echo '{\"v\":1,\"type\":\"event\",\"ts_ms\":5,\"device\":\"d\",\"kind\":\"recording_stopped\",\"severity\":\"info\",\"confidence\":\"fact\",\"title\":\"t\",\"evidence\":\"e\"}'\n\
             echo 'bye' >&2\n\
             exit 3\n";
        let mut w = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\"", "sh"])
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write as _;
            w.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        }
        assert!(w.wait().unwrap().success());
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let spec = ChildSpec {
            bin: Some(script),
            args: vec![],
            generation: 0,
            tray: None,
        };
        let all: Vec<Feed> = iced::futures::executor::block_on(child_stream(&spec).collect());
        assert!(matches!(
            all[0],
            Feed::Source(crate::livesource::LiveSource::Own { .. })
        ));
        assert!(matches!(all[1], Feed::Started { .. }));
        let lines: Vec<_> = all
            .iter()
            .filter_map(|f| match f {
                Feed::Line(l) => Some(l),
                _ => None,
            })
            .collect();
        assert_eq!(lines.len(), 2, "junk skipped: {all:?}");
        assert!(matches!(lines[0], Line::Frame(_)));
        assert!(matches!(lines[1], Line::Event(_)));
        let exit = all.iter().find_map(|f| match f {
            Feed::Exited(m) => Some(m.clone()),
            _ => None,
        });
        let exit = exit.expect("exit reported");
        assert!(exit.contains("exited"), "{exit}");
    }

    /// Write an executable script through `sh` (never an fd of this process — see
    /// `fake_child_streams_lines_then_reports_its_exit`).
    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join(name);
        let mut w = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\"", "sh"])
            .arg(&p)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write as _;
            w.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        }
        assert!(w.wait().unwrap().success());
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// Review regression: every exit 1 read as "a tray is already running" — a tray that
    /// crashed at start (no tray host, bad flag) left the GUI claiming the tray records.
    /// Only the tray's dedicated already-running status means that; anything else is a
    /// failure quoting the tray's own stderr.
    #[cfg(unix)]
    #[test]
    fn launch_tray_tells_already_running_from_a_failure() {
        let dir = std::env::temp_dir().join(format!("gpuviewer-gui-tray-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = dir.join("tray.log");
        let busy = script(
            &dir,
            "busy-tray",
            "#!/bin/sh\necho 'gpuviewer-tray: another gpuviewer-tray is already running' >&2\nexit 3\n",
        );
        assert_eq!(
            launch_tray(Some(busy), vec![], Some(log.clone())),
            TrayLaunch::AlreadyRunning
        );
        let broken = script(
            &dir,
            "broken-tray",
            "#!/bin/sh\necho 'gpuviewer-tray: no StatusNotifier host on the session bus' >&2\nexit 1\n",
        );
        match launch_tray(Some(broken), vec![], Some(log.clone())) {
            TrayLaunch::Failed(m) => {
                assert!(m.contains("no StatusNotifier host"), "{m}");
                assert!(!m.contains("gpuviewer-tray: no"), "prefix trimmed: {m}");
            }
            other => panic!("exit 1 is a failure, not {other:?}"),
        }
        let silent = script(&dir, "silent-tray", "#!/bin/sh\nexit 2\n");
        assert!(matches!(
            launch_tray(Some(silent), vec![], None),
            TrayLaunch::Failed(m) if m.contains("exited")
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Break-it regression: one non-UTF-8 line on the child's stdout ended the reader
    /// (`lines()` yields an error for it), which killed the child 5 s later — the live
    /// view died on a single junk line. Junk is skipped; the frames after it arrive.
    #[cfg(unix)]
    #[test]
    fn a_non_utf8_line_is_skipped_not_fatal() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gpuviewer-gui-junk-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("gpuviewer");
        let frame = "{\"v\":1,\"type\":\"frame\",\"ts_ms\":5,\"devices\":[],\"host\":null}";
        let body = format!(
            "#!/bin/sh\necho '{frame}'\nprintf '\\377\\376 junk\\n'\nprintf '\\377 err\\n' >&2\n\
             echo '{frame}'\necho '{frame}'\nexit 0\n"
        );
        // Written through `sh`, never an fd of this process (see the test above).
        let mut w = std::process::Command::new("sh")
            .args(["-c", "cat > \"$1\"", "sh"])
            .arg(&script)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        {
            use std::io::Write as _;
            w.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
        }
        assert!(w.wait().unwrap().success());
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let spec = ChildSpec {
            bin: Some(script),
            args: vec![],
            generation: 0,
            tray: None,
        };
        let t = Instant::now();
        let all: Vec<Feed> = iced::futures::executor::block_on(child_stream(&spec).collect());
        let frames = all
            .iter()
            .filter(|f| matches!(f, Feed::Line(Line::Frame(_))))
            .count();
        assert_eq!(
            frames, 3,
            "every frame around the junk line arrives: {all:?}"
        );
        assert!(
            t.elapsed() < Duration::from_secs(4),
            "the child exited on its own, it was not killed"
        );
        let exit = all.iter().find_map(|f| match f {
            Feed::Exited(m) => Some(m.clone()),
            _ => None,
        });
        assert!(exit.expect("exit reported").contains("exited"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
