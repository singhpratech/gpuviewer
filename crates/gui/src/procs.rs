//! The processes the GUI runs: the live `gpuviewer --json` child (as an iced
//! subscription stream), the detached recording tray, and short-lived subcommands
//! (`report --json`, `export`, `gpuviewer-tray --autostart`).

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use iced::futures::channel::{mpsc, oneshot};
use iced::futures::Stream;

use crate::wire::{self, Line};

/// What the live child should be. Changing it (interval, recording owner) restarts the
/// subscription, i.e. the child.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct ChildSpec {
    pub bin: Option<PathBuf>,
    pub args: Vec<String>,
    /// Bumped to restart a child that died: the subscription is keyed by this whole
    /// spec, so a new generation is a new child.
    pub generation: u32,
}

#[derive(Clone, Debug)]
pub enum Feed {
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
}

/// The live feed. Dropping the stream (window closed, spec changed) closes the child's
/// stdout — its tested clean-shutdown path (EPIPE → tail persisted, stop mark written) —
/// and only kills it if it has not exited 5 seconds later.
pub fn child_stream(spec: &ChildSpec) -> impl Stream<Item = Feed> + use<> {
    let (tx, rx) = mpsc::unbounded();
    let spec = spec.clone();
    std::thread::Builder::new()
        .name("gpuviewer-child".into())
        .spawn(move || run_child(spec, tx))
        .ok();
    rx
}

fn run_child(spec: ChildSpec, tx: mpsc::UnboundedSender<Feed>) {
    let Some(bin) = spec.bin else {
        let _ = tx.unbounded_send(Feed::Failed(
            "the gpuviewer binary was not found next to gpuviewer-gui or on PATH — \
             install it, or pass --gpuviewer <path>"
                .into(),
        ));
        return;
    };
    let mut child = match command(&bin)
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.unbounded_send(Feed::Failed(format!("{}: {e}", bin.display())));
            return;
        }
    };
    let _ = tx.unbounded_send(Feed::Started { pid: child.id() });
    let tail = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    if let Some(err) = child.stderr.take() {
        let tx = tx.clone();
        let tail = tail.clone();
        std::thread::spawn(move || {
            // Bytes, decoded lossily: `lines()` ends on the first non-UTF-8 line, closing
            // the pipe under the child.
            for line in BufReader::new(err).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line)
                    .trim_end_matches('\r')
                    .to_string();
                if let Ok(mut t) = tail.lock() {
                    t.push(line.clone());
                    if t.len() > 6 {
                        t.remove(0);
                    }
                }
                if tx.unbounded_send(Feed::Note(line)).is_err() {
                    break;
                }
            }
        });
    }
    let mut consumer_gone = false;
    if let Some(out) = child.stdout.take() {
        // Bytes, decoded lossily: `lines()` yields an error for a non-UTF-8 line, which
        // ended this loop and got the child killed — one junk line killed the live view.
        for line in BufReader::new(out).split(b'\n') {
            let Ok(line) = line else { break };
            let parsed = wire::parse_line(&String::from_utf8_lossy(&line));
            if matches!(parsed, Line::Ignored) {
                continue;
            }
            if tx.unbounded_send(Feed::Line(parsed)).is_err() {
                consumer_gone = true;
                break;
            }
        }
        // The reader (and with it our end of the pipe) is dropped here: the child's next
        // write fails with EPIPE and it shuts down cleanly.
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                break child.wait().ok();
            }
        }
    };
    if !consumer_gone {
        let last = tail.lock().map(|t| t.join(" | ")).unwrap_or_default();
        let how = status.map_or_else(|| "was killed".to_string(), |s| format!("exited ({s})"));
        let _ = tx.unbounded_send(Feed::Exited(if last.is_empty() {
            format!("gpuviewer {how}")
        } else {
            format!("gpuviewer {how}: {last}")
        }));
    }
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
fn command(bin: &Path) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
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
    let stderr = log
        .as_deref()
        .and_then(|p| std::fs::File::create(p).ok())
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
                    .and_then(|p| std::fs::read(p).ok())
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

    #[test]
    fn a_missing_binary_is_a_stated_failure() {
        let spec = ChildSpec {
            bin: None,
            args: vec![],
            generation: 0,
        };
        let first = iced::futures::executor::block_on(child_stream(&spec).next());
        assert!(matches!(first, Some(Feed::Failed(m)) if m.contains("not found")));
        assert_eq!(launch_tray(None, vec![], None), TrayLaunch::NotFound);
        let bad = ChildSpec {
            bin: Some(PathBuf::from("/definitely/not/here/gpuviewer")),
            args: vec![],
            generation: 0,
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
        };
        let all: Vec<Feed> = iced::futures::executor::block_on(child_stream(&spec).collect());
        assert!(matches!(all[0], Feed::Started { .. }));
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
