//! Supervises the `gpuviewer --json` child that holds the recording.
//!
//! The child is the whole collector: backends, event engine, Recorder, the history db's
//! instance lock. The tray only reads its NDJSON stdout (status) and stderr (reasons),
//! restarts it with a backoff when it dies, and stops it the way a service manager
//! does — a clean stop, so the recording's tail and `recording_stopped` mark land:
//!
//! - unix: SIGTERM, the child's tested cooperative-shutdown path (`signals.rs`);
//! - Windows (no SIGTERM between processes): close our end of its stdout. Its next write
//!   fails, which `--json` treats as the consumer hanging up — the same clean shutdown.
//!
//! Either way, if the child has not exited within [`STOP_GRACE`] it is killed; the next
//! session then narrates the missing stop mark, as it would after any crash.

use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::broadcast::Hub;
use crate::opts::Options;
use crate::status::{truncate, Collector, LockedOut, Recording, Status};

const POLL: Duration = Duration::from_millis(250);
const RESTART_MIN: Duration = Duration::from_secs(1);
const RESTART_MAX: Duration = Duration::from_secs(60);
/// A child that ran this long before dying resets the restart backoff.
const HEALTHY_RUN: Duration = Duration::from_secs(60);
/// While another instance (typically a TUI started before the tray) holds the history
/// lock, the child runs live-only. The tray takes the recording over the moment that
/// instance quits: it probes the held lock file this often — a non-blocking try-lock,
/// released at once — and restarts the child only when the lock is free, so it never
/// fights the holder and never leaves more than about a probe interval unrecorded.
pub const LOCK_PROBE: Duration = Duration::from_secs(1);
/// When the refusal named no lock file to probe (an older gpuviewer), restart the
/// live-only child on this backoff instead: first retry after `LOCK_RETRY_MIN`, doubling
/// to `LOCK_RETRY_MAX` (a few seconds, not the minute it used to be).
pub const LOCK_RETRY_MIN: Duration = Duration::from_secs(2);
pub const LOCK_RETRY_MAX: Duration = Duration::from_secs(30);
/// The environment variable that labels the child as the tray's recorder in the history
/// lock's holder note — a TUI that then loses the lock says "recording is handled by
/// gpuviewer-tray" instead of reporting a conflict (mirrors
/// `gpuviewer_history::store::{RECORDER_ENV, TRAY_RECORDER}`; no path dependency).
pub const RECORDER_ENV: &str = "GPUVIEWER_RECORDER";
pub const TRAY_RECORDER: &str = "gpuviewer-tray";

/// Is the lock on `path` free right now? A non-blocking exclusive try-lock, released
/// immediately (dropping the handle). `None` = cannot tell (unopenable for a reason
/// other than absence) — the caller falls back to the timed retry. A missing file means
/// nobody holds it.
pub fn lock_is_free(path: &Path) -> Option<bool> {
    use std::fs::{OpenOptions, TryLockError};
    let file = match OpenOptions::new().read(true).open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(true),
        Err(_) => return None,
    };
    match file.try_lock() {
        Ok(()) => Some(true),
        Err(TryLockError::WouldBlock) => Some(false),
        Err(TryLockError::Error(_)) => None,
    }
}
/// SIGTERM is honoured within ~100ms; the closed-pipe path needs the child's next write,
/// which a backed-off idle cadence can delay by up to 10s (twice, worst case).
#[cfg(unix)]
pub const STOP_GRACE: Duration = Duration::from_secs(5);
#[cfg(not(unix))]
pub const STOP_GRACE: Duration = Duration::from_secs(25);

pub enum Cmd {
    SetPaused(bool),
    Quit,
}

pub struct Supervisor {
    tx: Sender<Cmd>,
    handle: Option<JoinHandle<()>>,
}

impl Supervisor {
    /// `resolve` finds the gpuviewer binary (re-run before every spawn, so installing it
    /// while the tray waits is picked up). Every NDJSON v1 line the child prints is also
    /// handed to `hub` (when given), which re-broadcasts it to local viewers.
    pub fn start(
        opts: Options,
        status: Arc<Mutex<Status>>,
        hub: Option<Arc<Hub>>,
        resolve: impl Fn() -> Option<PathBuf> + Send + 'static,
    ) -> Self {
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::Builder::new()
            .name("supervisor".into())
            .spawn(move || run(&opts, &status, hub.as_ref(), &rx, &resolve))
            .expect("spawn supervisor thread");
        Self {
            tx,
            handle: Some(handle),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.tx.send(Cmd::SetPaused(paused));
    }

    /// Stop the child cleanly and wait for it (bounded by [`STOP_GRACE`]).
    pub fn shutdown(mut self) {
        let _ = self.tx.send(Cmd::Quit);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

enum Outcome {
    Quit,
    Restart,
    Exited(String),
}

fn set(status: &Mutex<Status>, f: impl FnOnce(&mut Status)) {
    f(&mut status.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Wait up to `d` for a command. `true` = quit. A pause change returns early so the
/// caller respawns in the new mode at once.
fn wait_cmd(rx: &Receiver<Cmd>, d: Duration, paused: &mut bool) -> bool {
    let deadline = Instant::now() + d;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => return true,
            Ok(Cmd::SetPaused(p)) => {
                let changed = p != *paused;
                *paused = p;
                if changed {
                    return false;
                }
            }
            Err(RecvTimeoutError::Timeout) => return false,
        }
    }
}

fn run(
    opts: &Options,
    status: &Arc<Mutex<Status>>,
    hub: Option<&Arc<Hub>>,
    rx: &Receiver<Cmd>,
    resolve: &dyn Fn() -> Option<PathBuf>,
) {
    let mut paused = false;
    let mut backoff = RESTART_MIN;
    let mut lock_retry = LOCK_RETRY_MIN;
    set(status, |s| s.interval_hint_ms = opts.interval_ms);
    loop {
        let Some(bin) = resolve() else {
            set(status, |s| {
                s.collector = Collector::Failed(
                    "the gpuviewer binary was not found (next to gpuviewer-tray, on PATH, \
                     or via --gpuviewer / $GPUVIEWER_BIN)"
                        .into(),
                )
            });
            if wait_cmd(rx, RESTART_MAX, &mut paused) {
                return;
            }
            continue;
        };
        // Reset BEFORE the spawn: the reader threads start folding lines immediately.
        set(status, |s| s.child_spawned(paused));
        let mut running = match spawn_child(&bin, &opts.child_args(paused), status, hub) {
            Ok(r) => r,
            Err(e) => {
                set(status, |s| {
                    s.collector = Collector::Failed(format!("cannot start {}: {e}", bin.display()))
                });
                if wait_cmd(rx, RESTART_MAX, &mut paused) {
                    return;
                }
                continue;
            }
        };
        let started = Instant::now();
        let mut last_probe = Instant::now();

        let outcome = loop {
            match rx.recv_timeout(POLL) {
                Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => break Outcome::Quit,
                Ok(Cmd::SetPaused(p)) if p != paused => {
                    paused = p;
                    break Outcome::Restart;
                }
                Ok(Cmd::SetPaused(_)) | Err(RecvTimeoutError::Timeout) => {}
            }
            match running.child.try_wait() {
                Ok(Some(st)) => break Outcome::Exited(st.to_string()),
                Ok(None) => {}
                Err(e) => break Outcome::Exited(e.to_string()),
            }
            let locked_out = {
                let s = status.lock().unwrap_or_else(|e| e.into_inner());
                if s.recording == Recording::On {
                    lock_retry = LOCK_RETRY_MIN;
                }
                s.locked_out.clone()
            };
            match locked_out {
                None => {}
                Some(LockedOut::At(lock)) => {
                    if last_probe.elapsed() >= LOCK_PROBE {
                        last_probe = Instant::now();
                        match lock_is_free(&lock) {
                            Some(true) => break Outcome::Restart,
                            Some(false) => {}
                            // Cannot probe: the timed retry, as for an unnamed lock.
                            None if started.elapsed() >= lock_retry => {
                                lock_retry = (lock_retry * 2).min(LOCK_RETRY_MAX);
                                break Outcome::Restart;
                            }
                            None => {}
                        }
                    }
                }
                Some(LockedOut::Unknown) if started.elapsed() >= lock_retry => {
                    lock_retry = (lock_retry * 2).min(LOCK_RETRY_MAX);
                    break Outcome::Restart;
                }
                Some(LockedOut::Unknown) => {}
            }
        };

        match outcome {
            Outcome::Quit => {
                set(status, |s| s.collector = Collector::Stopping);
                running.stop();
                return;
            }
            Outcome::Restart => {
                running.stop();
                backoff = RESTART_MIN;
            }
            Outcome::Exited(exit) => {
                running.join_readers();
                if started.elapsed() >= HEALTHY_RUN {
                    backoff = RESTART_MIN;
                }
                set(status, |s| {
                    let why = match s.stderr.last() {
                        Some(last) => format!("{exit}: {}", truncate(last, 80)),
                        None => exit,
                    };
                    s.collector = Collector::Restarting(why);
                });
                if wait_cmd(rx, backoff, &mut paused) {
                    return;
                }
                backoff = (backoff * 2).min(RESTART_MAX);
            }
        }
    }
}

struct Running {
    child: Child,
    /// Windows' stop path: tells the stdout reader to drop the pipe after its next line.
    stop: Arc<AtomicBool>,
    readers: Vec<JoinHandle<()>>,
}

impl Running {
    fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            #[cfg(unix)]
            {
                // SAFETY: plain FFI call. The pid belongs to our own not-yet-reaped child,
                // so it cannot have been recycled for an unrelated process.
                unsafe {
                    libc::kill(self.child.id() as libc::pid_t, libc::SIGTERM);
                }
            }
            let deadline = Instant::now() + STOP_GRACE;
            loop {
                if matches!(self.child.try_wait(), Ok(Some(_))) {
                    break;
                }
                if Instant::now() >= deadline {
                    log!(
                        "gpuviewer-tray: collector did not stop within {}s — killing it \
                         (its next session will report the missing stop mark)",
                        STOP_GRACE.as_secs()
                    );
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        self.join_readers();
    }

    fn join_readers(&mut self) {
        for h in self.readers.drain(..) {
            let _ = h.join();
        }
    }
}

fn spawn_child(
    bin: &Path,
    args: &[OsString],
    status: &Arc<Mutex<Status>>,
    hub: Option<&Arc<Hub>>,
) -> std::io::Result<Running> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        // The child is THE recorder while the tray runs: its lock holder note says so.
        .env(RECORDER_ENV, TRAY_RECORDER)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        // Its own process group: a Ctrl-C in the terminal that started the tray reaches
        // only the tray, which then stops the child through the one clean path above.
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;
    let stop = Arc::new(AtomicBool::new(false));
    let mut readers = Vec::new();

    if let Some(out) = child.stdout.take() {
        let (status, stop) = (Arc::clone(status), Arc::clone(&stop));
        let hub = hub.cloned();
        readers.push(std::thread::spawn(move || {
            let mut r = BufReader::new(out);
            let mut line = Vec::new();
            let cap = line_cap();
            loop {
                // Bytes, not `read_line`: a non-UTF-8 line made `read_line` fail, which
                // ended this reader, closed the pipe and killed the child on its next
                // write. Junk is just another line that does not parse. Bounded, not
                // `read_until`: a child (or anything posing as one) that never writes a
                // newline would otherwise grow this buffer without limit.
                match read_line_bounded(&mut r, &mut line, cap) {
                    Ok(LineRead::Eof) | Err(_) => break,
                    Ok(LineRead::Line) => {
                        let mut kind = crate::broadcast::Kind::NotV1;
                        // Parsed OUTSIDE the status lock: a frame at the documented
                        // scale is tens of MB, and the tray's UI reads the status.
                        let parsed = crate::status::parse_line(&String::from_utf8_lossy(&line));
                        set(&status, |s| kind = s.apply_parsed(parsed.as_ref()));
                        // Outside the status lock; never blocks (bounded per-viewer
                        // queues), so a slow viewer can never back-pressure the child.
                        // An over-long line is never forwarded: it was dropped whole.
                        if let Some(hub) = &hub {
                            hub.publish(&line, kind);
                        }
                    }
                    Ok(LineRead::TooLong(n)) => {
                        let note = too_long_note("stdout", n, cap);
                        log!("{note}");
                        set(&status, |s| s.notice = Some(note));
                    }
                }
                if cfg!(not(unix)) && stop.load(Ordering::SeqCst) {
                    break; // dropping `r` closes the pipe: the child's next write ends it
                }
            }
        }));
    }
    if let Some(err) = child.stderr.take() {
        let status = Arc::clone(status);
        readers.push(std::thread::spawn(move || {
            // Bytes for the same reason as stdout (a non-UTF-8 stderr line must not close
            // the pipe under the child), and bounded for the same reason too.
            let mut r = BufReader::new(err);
            let mut line = Vec::new();
            let cap = line_cap();
            loop {
                match read_line_bounded(&mut r, &mut line, cap) {
                    Ok(LineRead::Eof) | Err(_) => break,
                    Ok(LineRead::Line) => {
                        let line = String::from_utf8_lossy(&line);
                        let line = line.trim_end_matches(['\n', '\r']);
                        log!("{line}");
                        set(&status, |s| s.push_stderr(line));
                    }
                    Ok(LineRead::TooLong(n)) => {
                        let note = too_long_note("stderr", n, cap);
                        log!("{note}");
                        set(&status, |s| s.push_stderr(&note));
                    }
                }
            }
        }));
    }
    Ok(Running {
        child,
        stop,
        readers,
    })
}

/// The longest line the tray holds from its child (stdout or stderr): the shared
/// [`gpuviewer_ipc::NDJSON_MAX_LINE_BYTES`], sized from the LARGEST frame the format
/// allows at the documented scale (16 GPUs × 5,000 processes, every per-process string
/// at its byte cap — ~199 MB measured by the gpuviewer-tui test
/// `the_largest_documented_scale_frame_fits_the_line_cap`), not from a typical one: an
/// ASCII frame is ~44 MB, a CJK/U+FFFD one ~82 MB
/// (`a_multibyte_documented_scale_frame_fits_the_line_cap_and_folds`). The old 1 MiB cap
/// dropped every frame past ~4,000 processes, and the 64 MiB one every frame with
/// non-ASCII command lines — the tray went stale and a tray-fed GUI never painted. The
/// cap still keeps a child that never writes a newline (a bug, a hostile `--gpuviewer`
/// binary) from growing the reader's buffer without bound.
pub const MAX_LINE_BYTES: usize = gpuviewer_ipc::NDJSON_MAX_LINE_BYTES;

/// What [`read_line_bounded`] read.
#[derive(Debug, PartialEq, Eq)]
enum LineRead {
    /// End of stream, nothing pending.
    Eof,
    /// One line (newline included when present) is in the buffer.
    Line,
    /// A line longer than the cap went by; it was DISCARDED (the buffer is empty) and
    /// this many bytes were skipped, newline included.
    TooLong(u64),
}

/// Read one `\n`-terminated line into `buf` (cleared first), keeping at most `max` bytes.
/// An over-long line is consumed through its newline and dropped whole — never truncated
/// into a prefix that might still parse — so the next read starts on a fresh line. A
/// final line without a newline at EOF still counts as a line.
fn read_line_bounded(
    r: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<LineRead> {
    buf.clear();
    let mut seen: u64 = 0;
    let mut too_long = false;
    loop {
        let available = match r.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            return Ok(match (seen, too_long) {
                (0, _) => LineRead::Eof,
                (_, true) => LineRead::TooLong(seen),
                (_, false) => LineRead::Line,
            });
        }
        let (n, done) = match available.iter().position(|&b| b == b'\n') {
            Some(i) => (i + 1, true),
            None => (available.len(), false),
        };
        if !too_long {
            if buf.len() + n > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&available[..n]);
            }
        }
        seen += n as u64;
        r.consume(n);
        if done {
            return Ok(if too_long {
                LineRead::TooLong(seen)
            } else {
                LineRead::Line
            });
        }
    }
}

/// Test override of the readers' line cap (0 = [`MAX_LINE_BYTES`]). Outside the
/// unix-only test module so every OS's test build compiles [`line_cap`]; only the
/// serialized supervisor tests set it, and they reset it before releasing the lock.
#[cfg(test)]
static LINE_CAP: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The cap the child readers apply: [`MAX_LINE_BYTES`]. Tests may lower it
/// ([`LINE_CAP`]) so the drop path runs without piping 256 MiB through a shell —
/// on a macOS CI runner that alone outran the test's 10 s wait.
fn line_cap() -> usize {
    #[cfg(test)]
    {
        let cap = LINE_CAP.load(Ordering::SeqCst);
        if cap != 0 {
            return cap;
        }
    }
    MAX_LINE_BYTES
}

/// "256 MiB", or "65536 bytes" for a cap that is not a whole MiB (a test's).
fn cap_text(cap: usize) -> String {
    if cap.is_multiple_of(1 << 20) {
        format!("{} MiB", cap >> 20)
    } else {
        format!("{cap} bytes")
    }
}

/// The status/stderr note for a discarded over-long line, naming the cap the reader
/// applied (passed in, never re-read: a test lowering the override must not change the
/// note another test checks).
fn too_long_note(stream: &str, bytes: u64, cap: usize) -> String {
    format!(
        "gpuviewer-tray: discarded a {bytes}-byte line from gpuviewer's {stream} (over the \
         {} line limit)",
        cap_text(cap)
    )
}

#[cfg(test)]
mod line_tests {
    use super::*;
    use std::io::{BufReader, Cursor};

    fn read_all(input: &[u8], max: usize, cap: usize) -> Vec<(LineRead, Vec<u8>)> {
        // A tiny BufReader capacity forces lines to span many fill_buf chunks.
        let mut r = BufReader::with_capacity(cap, Cursor::new(input.to_vec()));
        let mut buf = Vec::new();
        let mut out = Vec::new();
        loop {
            let got = read_line_bounded(&mut r, &mut buf, max).unwrap();
            if got == LineRead::Eof {
                return out;
            }
            out.push((got, buf.clone()));
        }
    }

    #[test]
    fn lines_within_the_cap_pass_through_byte_exact() {
        let got = read_all(b"a\n\xff\xfe junk\nlast", 64, 3);
        assert_eq!(
            got,
            vec![
                (LineRead::Line, b"a\n".to_vec()),
                (LineRead::Line, b"\xff\xfe junk\n".to_vec()),
                (LineRead::Line, b"last".to_vec()),
            ]
        );
    }

    /// The defect: `read_until` grew without bound on a line with no newline. Now an
    /// over-long line is skipped whole (never kept as a prefix), reported with its
    /// size, the buffer never holds more than the cap, and the NEXT line reads clean.
    #[test]
    fn an_over_long_line_is_discarded_whole_and_the_stream_recovers() {
        let mut input = vec![b'x'; 5_000];
        input.push(b'\n');
        input.extend_from_slice(b"{\"v\":1}\n");
        let mut r = BufReader::with_capacity(7, Cursor::new(input));
        let mut buf = Vec::new();
        assert_eq!(
            read_line_bounded(&mut r, &mut buf, 100).unwrap(),
            LineRead::TooLong(5_001)
        );
        assert!(buf.is_empty(), "no prefix of the junk line survives");
        assert!(
            buf.capacity() <= 200,
            "the buffer stayed bounded: {}",
            buf.capacity()
        );
        assert_eq!(
            read_line_bounded(&mut r, &mut buf, 100).unwrap(),
            LineRead::Line
        );
        assert_eq!(buf, b"{\"v\":1}\n");
        assert_eq!(
            read_line_bounded(&mut r, &mut buf, 100).unwrap(),
            LineRead::Eof
        );
    }

    #[test]
    fn a_newline_free_stream_past_the_cap_ends_as_too_long_at_eof() {
        let got = read_all(&vec![b'y'; 3_000], 1_000, 64);
        assert_eq!(got, vec![(LineRead::TooLong(3_000), Vec::new())]);
    }

    #[test]
    fn the_cap_counts_the_newline_and_the_note_names_the_stream() {
        assert_eq!(
            read_all(b"abc\n", 4, 2),
            vec![(LineRead::Line, b"abc\n".to_vec())]
        );
        assert_eq!(
            read_all(b"abcd\n", 4, 2),
            vec![(LineRead::TooLong(5), Vec::new())]
        );
        let note = too_long_note("stdout", 2_000_000, MAX_LINE_BYTES);
        assert!(
            note.contains("2000000-byte") && note.contains("stdout") && note.contains("256 MiB")
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A fake `gpuviewer` — a shell script that speaks two NDJSON frames plus a start
    /// mark, then idles until SIGTERM, on which it prints a stop mark and exits 0. Tests
    /// the supervisor loop end to end without the real binary.
    fn fake_gpuviewer(dir: &Path, script_body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let p = dir.join("gpuviewer");
        std::fs::write(&p, format!("#!/bin/sh\n{script_body}")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn scratch(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("gpuviewer-tray-test-{}-{name}", std::process::id()))
    }

    /// Serializes this module's tests. Each writes a fake `gpuviewer` script and then
    /// execs it; a fork in a parallel test (every supervisor spawns children) inherits the
    /// momentarily-open write fd until its own exec, and our exec then fails with ETXTBSY
    /// ("Text file busy"). Seen as a ~1-in-15 flake once the handoff tests landed.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: Mutex<()> = Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_for(status: &Mutex<Status>, what: &str, f: impl Fn(&Status) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if f(&status.lock().unwrap()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out waiting for {what}: {:?}", status.lock().unwrap());
    }

    const FRAME: &str = r#"{"v":1,"type":"frame","ts_ms":1,"devices":[{"id":"mock:0","name":"Sim","mem_total_bytes":null,"sample":null,"processes":null}],"host":null}"#;

    #[test]
    fn quit_stops_the_child_through_sigterm_and_reads_its_stop_mark() {
        let _serial = serial();
        let dir = scratch("sup-quit");
        let marker = dir.join("args");
        let script = r#"echo "$@" > 'MARKER'
STOP='{"v":1,"type":"event","kind":"recording_stopped","severity":"info"}'
trap 'echo "$STOP"; exit 0' TERM
echo 'FRAME'
echo '{"v":1,"type":"event","kind":"recording_started","severity":"info"}'
echo 'FRAME'
while :; do sleep 0.05; done
"#
        .replace("MARKER", &marker.display().to_string())
        .replace("FRAME", FRAME);
        let bin = fake_gpuviewer(&dir, &script);
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(
            Options {
                mock: true,
                ..Default::default()
            },
            Arc::clone(&status),
            None,
            move || Some(b.clone()),
        );
        wait_for(&status, "recording", |s| s.recording == Recording::On);
        assert_eq!(status.lock().unwrap().collector, Collector::Running);
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap().trim(),
            "--json --mock"
        );
        let t = Instant::now();
        sup.shutdown();
        assert!(
            t.elapsed() < STOP_GRACE,
            "SIGTERM path, not the kill fallback"
        );
        let s = status.lock().unwrap();
        assert_eq!(s.recording, Recording::Stopped, "the stop mark was read");
        assert_eq!(s.collector, Collector::Stopping);
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pausing_respawns_with_no_persist() {
        let _serial = serial();
        let dir = scratch("sup-pause");
        let marker = dir.join("args");
        let bin = fake_gpuviewer(
            &dir,
            &format!(
                "echo \"$@\" > '{m}'\ntrap 'exit 0' TERM\necho '{FRAME}'\n\
                 while :; do sleep 0.05; done\n",
                m = marker.display()
            ),
        );
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(Options::default(), Arc::clone(&status), None, move || {
            Some(b.clone())
        });
        wait_for(&status, "first frame", |s| s.frames == 1);
        sup.set_paused(true);
        wait_for(&status, "paused respawn", |s| {
            s.recording == Recording::Paused && s.frames == 1
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&marker)
            .unwrap_or_default()
            .contains("--no-persist")
        {
            assert!(
                Instant::now() < deadline,
                "child never respawned with --no-persist"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        sup.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_dying_child_is_reported_and_restarted() {
        let _serial = serial();
        let dir = scratch("sup-die");
        let count = dir.join("count");
        let bin = fake_gpuviewer(
            &dir,
            &format!(
                "echo x >> '{c}'\necho 'gpuviewer: boom' >&2\nexit 3\n",
                c = count.display()
            ),
        );
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(Options::default(), Arc::clone(&status), None, move || {
            Some(b.clone())
        });
        wait_for(
            &status,
            "restarting",
            |s| matches!(&s.collector, Collector::Restarting(why) if why.contains("gpuviewer: boom")),
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while std::fs::read_to_string(&count)
            .unwrap_or_default()
            .lines()
            .count()
            < 2
        {
            assert!(Instant::now() < deadline, "never restarted");
            std::thread::sleep(Duration::from_millis(20));
        }
        sup.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Break-it regression: one line of non-UTF-8 bytes on the child's stdout ended the
    /// stdout reader (`read_line` fails on invalid UTF-8), which closed the pipe, which
    /// killed the child on its next write — a junk line became a crash/restart loop. A
    /// line that does not parse is skipped like any other unparseable line.
    #[test]
    fn a_non_utf8_line_is_skipped_not_fatal() {
        let _serial = serial();
        let dir = scratch("sup-junk");
        let count = dir.join("count");
        let bin = fake_gpuviewer(
            &dir,
            &format!(
                "echo x >> '{c}'\ntrap 'exit 0' TERM\necho '{FRAME}'\n\
                 printf '\\377\\376 not utf-8\\n'\necho '{FRAME}'\necho '{FRAME}'\n\
                 while :; do sleep 0.05; done\n",
                c = count.display()
            ),
        );
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(Options::default(), Arc::clone(&status), None, move || {
            Some(b.clone())
        });
        wait_for(&status, "the frames after the junk line", |s| s.frames >= 3);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(status.lock().unwrap().collector, Collector::Running);
        assert_eq!(
            std::fs::read_to_string(&count).unwrap().lines().count(),
            1,
            "the child was never restarted"
        );
        sup.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// End to end: a child line past [`MAX_LINE_BYTES`] is dropped with a status note,
    /// the frames around it still fold, and the child keeps running.
    #[test]
    fn an_over_long_child_line_is_dropped_with_a_note() {
        let _serial = serial();
        // The drop path at a small cap: piping the real 256 MiB cap through `tr` outran
        // the 10 s wait on a macOS CI runner. The real cap's size is pinned by the scale
        // test below (a ~82 MB frame must fit under it).
        const CAP: usize = 64 * 1024;
        LINE_CAP.store(CAP, Ordering::SeqCst);
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                LINE_CAP.store(0, Ordering::SeqCst);
            }
        }
        let _reset = Reset;
        let dir = scratch("sup-longline");
        let bin = fake_gpuviewer(
            &dir,
            &format!(
                "trap 'exit 0' TERM\necho '{FRAME}'\n\
                 head -c {n} /dev/zero | tr '\\0' 'x'\necho\necho '{FRAME}'\n\
                 while :; do sleep 0.05; done\n",
                n = CAP + 4096
            ),
        );
        // A live viewer must see the two frames and nothing of the discarded line.
        use crate::broadcast::Sink;
        struct Chan(mpsc::Sender<Vec<u8>>);
        impl Sink for Chan {
            fn write_bounded(&mut self, b: &[u8]) -> std::io::Result<()> {
                self.0
                    .send(b.to_vec())
                    .map_err(|_| std::io::ErrorKind::BrokenPipe.into())
            }
        }
        let hub = Hub::new(b"{\"v\":1,\"type\":\"hello\"}\n".to_vec());
        let (tx, rx) = mpsc::channel();
        assert!(hub.subscribe(Chan(tx)));
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(
            Options::default(),
            Arc::clone(&status),
            Some(Arc::clone(&hub)),
            move || Some(b.clone()),
        );
        wait_for(&status, "both frames around the long line", |s| {
            s.frames >= 2
        });
        let seen: Vec<Vec<u8>> = (0..3)
            .map(|_| rx.recv_timeout(Duration::from_secs(10)).unwrap())
            .collect();
        assert!(seen[0].starts_with(b"{\"v\":1,\"type\":\"hello\""));
        assert_eq!(seen[1], format!("{FRAME}\n").into_bytes());
        assert_eq!(
            seen[2],
            format!("{FRAME}\n").into_bytes(),
            "the over-long line never reaches a viewer"
        );
        {
            let s = status.lock().unwrap();
            let note = s.notice.as_deref().unwrap_or_default();
            assert!(
                note.contains("discarded") && note.contains("stdout"),
                "the drop is stated: {note:?}"
            );
            assert_eq!(s.collector, Collector::Running);
        }
        sup.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Cycle 3 (row 4/6): the documented scale — 16 GPUs × 5,000 processes, full command
    /// lines — is one ~45 MB frame line. The old 1 MiB cap dropped every frame past
    /// ~4,000 processes whole: the tray went stale and a tray-fed GUI never painted. The
    /// frame must be folded (16 GPU rows) and reach a viewer byte for byte. Checklist
    /// cycle 3 (4.2): the frame here carries U+FFFD command lines (a non-UTF-8 path as
    /// captured, 3 bytes a char) — ~82 MB, which the old 64 MiB cap discarded.
    #[test]
    fn a_documented_scale_frame_is_folded_and_forwarded() {
        let _serial = serial();
        let dir = scratch("sup-scale");
        std::fs::create_dir_all(&dir).unwrap();
        let big = crate::scale_frame::documented_scale_frame_multibyte(16, 5_000, 2, '\u{FFFD}');
        assert!(big.len() > 64 << 20, "past the old cap: {}", big.len());
        let path = dir.join("frame.ndjson");
        std::fs::write(&path, format!("{big}\n")).unwrap();
        let bin = fake_gpuviewer(
            &dir,
            &format!(
                "trap 'exit 0' TERM\necho '{FRAME}'\ncat '{f}'\n\
                 while :; do sleep 0.05; done\n",
                f = path.display()
            ),
        );
        use crate::broadcast::Sink;
        struct Chan(mpsc::Sender<Vec<u8>>);
        impl Sink for Chan {
            fn write_bounded(&mut self, b: &[u8]) -> std::io::Result<()> {
                self.0
                    .send(b.to_vec())
                    .map_err(|_| std::io::ErrorKind::BrokenPipe.into())
            }
        }
        let hub = Hub::new(b"{\"v\":1,\"type\":\"hello\"}\n".to_vec());
        let (tx, rx) = mpsc::channel();
        assert!(hub.subscribe(Chan(tx)));
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(
            Options::default(),
            Arc::clone(&status),
            Some(Arc::clone(&hub)),
            move || Some(b.clone()),
        );
        wait_for(&status, "the documented-scale frame folded", |s| {
            s.frames >= 2
        });
        {
            let s = status.lock().unwrap();
            assert_eq!(s.gpus.len(), 16, "every GPU row from the big frame");
            assert_eq!(s.last_frame_ms, Some(2));
            assert!(s.notice.is_none(), "nothing was discarded: {:?}", s.notice);
        }
        let seen: Vec<Vec<u8>> = (0..3)
            .map(|_| rx.recv_timeout(Duration::from_secs(30)).unwrap())
            .collect();
        assert_eq!(seen[1], format!("{FRAME}\n").into_bytes());
        assert_eq!(seen[2].len(), big.len() + 1, "forwarded whole");
        assert!(seen[2] == format!("{big}\n").into_bytes(), "byte for byte");
        sup.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The handoff: a child that lost the history lock to a TUI is NOT restarted while
    /// the lock is held (no fighting), and is restarted within a couple of seconds of the
    /// holder releasing it (it used to wait out a fixed 60s). The child carries the
    /// tray-recorder label in its environment.
    #[test]
    fn a_locked_out_child_takes_over_promptly_once_the_lock_frees() {
        let _serial = serial();
        let dir = scratch("sup-handoff");
        std::fs::create_dir_all(&dir).unwrap();
        let lock = dir.join("history.db.lock");
        let holder = std::fs::File::create(&lock).unwrap();
        holder.lock().unwrap();
        let count = dir.join("count");
        let env_seen = dir.join("env");
        let script = format!(
            "echo x >> '{c}'\necho \"$GPUVIEWER_RECORDER\" > '{e}'\n\
             echo 'gpuviewer: history persistence disabled (store open failed): another \
             gpuviewer instance is already recording to {db} (instance lock {l} is held) \
             — close it, or use --db elsewhere / --no-persist' >&2\n\
             trap 'exit 0' TERM\necho '{FRAME}'\necho '{FRAME}'\n\
             while :; do sleep 0.05; done\n",
            c = count.display(),
            e = env_seen.display(),
            db = dir.join("history.db").display(),
            l = lock.display(),
        );
        let bin = fake_gpuviewer(&dir, &script);
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(Options::default(), Arc::clone(&status), None, move || {
            Some(b.clone())
        });
        wait_for(&status, "locked out", |s| {
            s.locked_out == Some(LockedOut::At(lock.clone())) && s.frames == 2
        });
        assert!(
            matches!(&status.lock().unwrap().recording, Recording::Off(why)
            if why.starts_with("another gpuviewer"))
        );
        let spawns = || {
            std::fs::read_to_string(&count)
                .unwrap_or_default()
                .lines()
                .count()
        };
        // Held: several probe intervals pass without a restart.
        std::thread::sleep(LOCK_PROBE * 2 + Duration::from_millis(500));
        assert_eq!(spawns(), 1, "never fights a held lock");
        assert_eq!(
            std::fs::read_to_string(&env_seen).unwrap().trim(),
            TRAY_RECORDER
        );
        // The holder exits: the tray's child is restarted promptly.
        let freed = Instant::now();
        drop(holder);
        while spawns() < 2 {
            assert!(
                freed.elapsed() < LOCK_PROBE * 3,
                "no takeover within {:?} of the lock freeing",
                LOCK_PROBE * 3
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        sup.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// One collector, many viewers: the child's NDJSON v1 lines reach a subscribed
    /// viewer byte for byte (junk does not), a viewer connecting later paints from the
    /// latest frame at once, and the stop mark is the last line a viewer gets on quit.
    #[test]
    fn child_lines_are_rebroadcast_to_viewers_unchanged() {
        use crate::broadcast::{Hub, Sink};
        struct Chan(mpsc::Sender<Vec<u8>>);
        impl Sink for Chan {
            fn write_bounded(&mut self, b: &[u8]) -> std::io::Result<()> {
                self.0
                    .send(b.to_vec())
                    .map_err(|_| std::io::ErrorKind::BrokenPipe.into())
            }
        }
        let _serial = serial();
        let dir = scratch("sup-fanout");
        let ev = r#"{"v":1,"type":"event","kind":"idle_gap","title":"café"}"#;
        let stop = r#"{"v":1,"type":"event","kind":"recording_stopped","severity":"info"}"#;
        let script = format!(
            "STOP='{stop}'\ntrap 'echo \"$STOP\"; exit 0' TERM\necho '{FRAME}'\necho 'junk'\n\
             echo '{ev}'\nwhile :; do sleep 0.05; done\n"
        );
        let bin = fake_gpuviewer(&dir, &script);
        let hello = b"{\"v\":1,\"type\":\"hello\"}\n";
        let hub = Hub::new(hello.to_vec());
        let (tx, rx) = mpsc::channel();
        assert!(hub.subscribe(Chan(tx)));
        let status = Arc::new(Mutex::new(Status::default()));
        let b = bin.clone();
        let sup = Supervisor::start(
            Options::default(),
            Arc::clone(&status),
            Some(Arc::clone(&hub)),
            move || Some(b.clone()),
        );
        let next = |rx: &Receiver<Vec<u8>>| {
            String::from_utf8(rx.recv_timeout(Duration::from_secs(10)).unwrap()).unwrap()
        };
        assert_eq!(next(&rx).as_bytes(), hello);
        assert_eq!(next(&rx), format!("{FRAME}\n"));
        assert_eq!(
            next(&rx),
            format!("{ev}\n"),
            "the junk line is not forwarded"
        );
        let (tx2, rx2) = mpsc::channel();
        assert!(hub.subscribe(Chan(tx2)));
        assert_eq!(next(&rx2).as_bytes(), hello);
        assert_eq!(next(&rx2), format!("{FRAME}\n"), "latest frame first");
        sup.shutdown();
        assert_eq!(
            next(&rx),
            format!("{stop}\n"),
            "the stop mark reaches the viewer"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Fix round (fix1): flaky under `--shuffle` (seed 2: "left: Some(false)" after the
    /// drop). A flock belongs to the open file DESCRIPTION, and a test forking a child at
    /// that moment duplicates the descriptor until the child's exec closes it (CLOEXEC),
    /// so the lock outlived `drop(f)` for that window. Serialized with the forking tests,
    /// and the "free again" read waits out a fork from any other module — boundedly.
    #[test]
    fn lock_probe_sees_held_and_free_locks() {
        let _serial = serial();
        let dir = scratch("probe");
        std::fs::create_dir_all(&dir).unwrap();
        let lock = dir.join("x.lock");
        assert_eq!(lock_is_free(&lock), Some(true), "absent = nobody holds it");
        let f = std::fs::File::create(&lock).unwrap();
        f.lock().unwrap();
        assert_eq!(lock_is_free(&lock), Some(false));
        drop(f);
        let deadline = Instant::now() + Duration::from_secs(5);
        while lock_is_free(&lock) != Some(true) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(lock_is_free(&lock), Some(true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_binary_is_a_stated_failure() {
        let _serial = serial();
        let status = Arc::new(Mutex::new(Status::default()));
        let sup = Supervisor::start(Options::default(), Arc::clone(&status), None, || None);
        wait_for(
            &status,
            "failed",
            |s| matches!(&s.collector, Collector::Failed(why) if why.contains("not found")),
        );
        sup.shutdown();
    }
}
