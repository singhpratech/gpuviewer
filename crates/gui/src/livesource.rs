//! Where the live dashboard's frames come from: one collector, many viewers.
//!
//! While `gpuviewer-tray` runs, its `gpuviewer --json` child is already polling every
//! GPU (and recording). A second `gpuviewer --json --no-persist` child here would poll
//! the same hardware again, so the window subscribes to the tray's re-broadcast of that
//! child's NDJSON v1 stream instead (`crates/tray/src/broadcast.rs`) — when, and only
//! when, the tray proves (its `hello` handshake) that it serves the same data source:
//!
//! - the same flavor (simulated vs real GPUs — mixing them would mislabel data),
//! - the same history database (the dashboard's older ranges read it),
//! - a sampling interval at least as fast as this window asks for.
//!
//! Anything else — no tray, a tray of another flavor/db, an endpoint not owned by this
//! user — and the window runs its own child, today's behavior. The header says which
//! ([`LiveSource`]). While on its own child (and the tray is wanted) the window probes
//! the endpoint every [`PROBE_EVERY`] and switches over when a matching tray appears —
//! the GUI starts the tray at boot, so its first seconds always run on its own child.
//! When the tray's stream ends (tray quit, or it dropped this window as too slow), the
//! window reconnects at once, else falls back to its own child.
//!
//! Endpoint naming mirrors `crates/tray/src/endpoint.rs` (pinned by mirrored tests);
//! ownership is verified again from this end — directory and socket owned by us and
//! private, peer uid = ours (Unix); pipe owner SID = ours (Windows).

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc as std_mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use iced::futures::channel::mpsc;
use serde::Deserialize;

use crate::procs::{ChildSpec, Feed};
use crate::wire::{self, Line};

/// gpuviewer's own default tick (`--interval`), what a tray started without one runs at
/// (mirrors `DEFAULT_INTERVAL_MS` in crates/tui/src/main.rs).
pub const GPUVIEWER_DEFAULT_INTERVAL_MS: u64 = 1000;
/// While on its own child, how often the window looks for a tray to switch to.
pub const PROBE_EVERY: Duration = Duration::from_secs(5);
/// After a tray answered but could not be used (other flavor/db/interval, not ours),
/// look again this rarely: the answer rarely changes, and each look costs the tray a
/// subscriber thread.
pub const PROBE_AFTER_MISMATCH: Duration = Duration::from_secs(30);
/// The handshake must arrive this fast (the tray sends it on accept).
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
const HELLO_MAX_BYTES: u64 = 64 * 1024;

/// What the window wants from a tray stream (part of the live subscription's key).
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub struct TrayWant {
    pub mock: bool,
    /// The history database this window reads.
    pub db: Option<PathBuf>,
    /// gpuviewer's default database for this flavor — what a tray started without
    /// `--db` records into.
    pub default_db: Option<PathBuf>,
    pub interval_ms: u64,
}

/// Where the live frames come from, for the header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveSource {
    /// gpuviewer-tray's collector; no second collector runs for this window.
    Tray {
        pid: Option<u32>,
        interval_ms: Option<u64>,
    },
    /// This window's own `gpuviewer --json` child; `why` says why not the tray's.
    Own { why: String },
}

impl LiveSource {
    pub fn label(&self) -> &'static str {
        match self {
            LiveSource::Tray { .. } => "live via tray",
            LiveSource::Own { .. } => "live, own collector",
        }
    }

    pub fn tooltip(&self) -> String {
        match self {
            LiveSource::Tray { pid, interval_ms } => {
                let every = fmt_ms(interval_ms.unwrap_or(GPUVIEWER_DEFAULT_INTERVAL_MS));
                let who = pid.map_or_else(
                    || "gpuviewer-tray".to_string(),
                    |p| format!("gpuviewer-tray (pid {p})"),
                );
                format!(
                    "Live numbers come from the collector {who} already runs, sampling every \
                     {every} — this window starts no second collector."
                )
            }
            LiveSource::Own { why } => {
                format!("This window runs its own gpuviewer collector: {why}.")
            }
        }
    }
}

fn fmt_ms(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else {
        format!("{ms} ms")
    }
}

/// The tray's handshake line (see `hello_line` in crates/tray/src/broadcast.rs).
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Hello {
    pub v: u64,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub mock: bool,
    #[serde(default)]
    pub db: Option<PathBuf>,
    #[serde(default)]
    pub interval_ms: Option<u64>,
}

pub fn parse_hello(line: &[u8]) -> Option<Hello> {
    let h: Hello = serde_json::from_slice(line).ok()?;
    (h.v == 1 && h.kind == "hello").then_some(h)
}

/// May this window show the tray's stream? `Err` = why not, in words for the header.
pub fn decide(h: &Hello, want: &TrayWant) -> Result<(), String> {
    if h.source != "gpuviewer-tray" {
        return Err("the live endpoint did not identify as gpuviewer-tray".into());
    }
    if h.mock != want.mock {
        return Err(if h.mock {
            "gpuviewer-tray is streaming simulated GPUs (--mock); this window shows real ones"
        } else {
            "gpuviewer-tray is streaming real GPUs; this window was opened with --mock"
        }
        .into());
    }
    let tray_db = h.db.clone().or_else(|| want.default_db.clone());
    if tray_db != want.db {
        let name = |p: &Option<PathBuf>| {
            p.as_ref()
                .map_or_else(|| "no database".to_string(), |p| p.display().to_string())
        };
        return Err(format!(
            "gpuviewer-tray records {}; this window reads {}",
            name(&tray_db),
            name(&want.db)
        ));
    }
    let every = h.interval_ms.unwrap_or(GPUVIEWER_DEFAULT_INTERVAL_MS);
    if every > want.interval_ms {
        return Err(format!(
            "gpuviewer-tray samples every {}; this window asks for every {}",
            fmt_ms(every),
            fmt_ms(want.interval_ms)
        ));
    }
    Ok(())
}

/// Why no tray stream is used.
#[derive(Debug, PartialEq, Eq)]
pub enum NoTray {
    /// No endpoint, or a leftover nobody serves.
    Absent,
    /// An endpoint answered but must not (or cannot) be used.
    Refused(String),
}

impl NoTray {
    fn why(&self) -> String {
        match self {
            NoTray::Absent => "gpuviewer-tray is not running (or not serving a live stream)".into(),
            NoTray::Refused(why) => why.clone(),
        }
    }
}

/// A verified, matching tray stream: the handshake has been read; the reader is
/// positioned at the first broadcast line (the tray's latest frame).
pub struct TrayConn {
    pub hello: Hello,
    pub reader: BufReader<Box<dyn Read + Send>>,
}

/// Read the handshake from a freshly connected, ownership-verified endpoint and check it.
pub fn handshake(stream: Box<dyn Read + Send>, want: &TrayWant) -> Result<TrayConn, NoTray> {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    match (&mut reader)
        .take(HELLO_MAX_BYTES)
        .read_until(b'\n', &mut line)
    {
        Ok(n) if n > 0 => {}
        _ => return Err(NoTray::Absent),
    }
    let Some(hello) = parse_hello(&line) else {
        return Err(NoTray::Refused(
            "the live endpoint sent no gpuviewer-tray handshake".into(),
        ));
    };
    decide(&hello, want).map_err(NoTray::Refused)?;
    Ok(TrayConn { hello, reader })
}

/// Find and verify the tray endpoint for `want`'s flavor.
pub fn connect(want: &TrayWant) -> Result<TrayConn, NoTray> {
    imp::connect(want)
}

// ---- endpoint naming: mirrors crates/tray/src/endpoint.rs ----

pub fn socket_name(mock: bool) -> &'static str {
    if mock {
        "live-mock.sock"
    } else {
        "live.sock"
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
pub fn socket_dir(runtime_dir: Option<std::ffi::OsString>, temp_dir: &Path, uid: u32) -> PathBuf {
    match runtime_dir.filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d).join("gpuviewer"),
        None => temp_dir.join(format!("gpuviewer-{uid}")),
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn pipe_name(sid: &str, mock: bool) -> String {
    let mode = if mock { "-mock" } else { "" };
    format!(r"\\.\pipe\gpuviewer-live-{sid}{mode}")
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use std::os::unix::net::UnixStream;

    pub fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    pub fn peer_uid(s: &UnixStream) -> std::io::Result<u32> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            // SAFETY: getsockopt writes at most `len` bytes into `cred`, a plain C struct.
            let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let r = unsafe {
                libc::getsockopt(
                    s.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut cred as *mut libc::ucred).cast(),
                    &mut len,
                )
            };
            if r != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(cred.uid)
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let (mut uid, mut gid) = (0, 0);
            // SAFETY: plain FFI; both out-pointers are valid for the call.
            if unsafe { libc::getpeereid(s.as_raw_fd(), &mut uid, &mut gid) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(uid)
        }
    }

    /// Where a tray may be serving: the runtime-dir location first (Linux), then the
    /// temp-dir one — a tray started from another environment (autostart vs a terminal)
    /// may have resolved either.
    pub fn candidates(mock: bool) -> Vec<PathBuf> {
        let uid = euid();
        let temp = std::env::temp_dir();
        let fallback = socket_dir(None, &temp, uid).join(socket_name(mock));
        #[cfg(target_os = "linux")]
        if let Some(rt) = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()) {
            return vec![
                socket_dir(Some(rt), &temp, uid).join(socket_name(mock)),
                fallback,
            ];
        }
        vec![fallback]
    }

    /// Open `path` only if it is provably this user's private endpoint.
    pub fn open_verified(path: &Path, uid: u32) -> Result<UnixStream, NoTray> {
        let refused = |what: String| NoTray::Refused(what);
        let dir = path.parent().unwrap_or(Path::new("/"));
        let d = match std::fs::symlink_metadata(dir) {
            Ok(d) => d,
            Err(_) => return Err(NoTray::Absent),
        };
        if !d.is_dir() || d.uid() != uid || d.mode() & 0o077 != 0 {
            return Err(refused(format!(
                "the live endpoint directory {} is not private to this user — ignored",
                dir.display()
            )));
        }
        let s = match std::fs::symlink_metadata(path) {
            Ok(s) => s,
            Err(_) => return Err(NoTray::Absent),
        };
        if !s.file_type().is_socket() || s.uid() != uid {
            return Err(refused(format!(
                "{} is not a socket owned by this user — ignored",
                path.display()
            )));
        }
        let stream = match UnixStream::connect(path) {
            Ok(c) => c,
            // A leftover file from a tray that crashed: nobody is serving.
            Err(_) => return Err(NoTray::Absent),
        };
        match peer_uid(&stream) {
            Ok(p) if p == uid => Ok(stream),
            Ok(p) => Err(refused(format!(
                "the live endpoint is served by uid {p}, not this user — ignored"
            ))),
            Err(_) => Err(NoTray::Absent),
        }
    }

    pub fn connect_at(path: &Path, want: &TrayWant, uid: u32) -> Result<TrayConn, NoTray> {
        let stream = open_verified(path, uid)?;
        stream
            .set_read_timeout(Some(HELLO_TIMEOUT))
            .map_err(|_| NoTray::Absent)?;
        let read_half = stream.try_clone().map_err(|_| NoTray::Absent)?;
        let conn = handshake(Box::new(read_half), want)?;
        // The stream itself never times out: an idle collector backs off to 10 s ticks.
        stream.set_read_timeout(None).map_err(|_| NoTray::Absent)?;
        Ok(conn)
    }

    pub fn connect(want: &TrayWant) -> Result<TrayConn, NoTray> {
        let uid = euid();
        let mut why = NoTray::Absent;
        for path in candidates(want.mock) {
            match connect_at(&path, want, uid) {
                Ok(c) => return Ok(c),
                Err(NoTray::Absent) => {}
                Err(e) => why = e,
            }
        }
        Err(why)
    }
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{
        CloseHandle, LocalFree, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, HANDLE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// Run `f` with the current user's SID.
    fn with_user_sid<R>(f: impl FnOnce(PSID) -> R) -> Option<R> {
        // SAFETY: out-pointers are valid for each call; the token handle is closed before
        // returning; the u64-aligned buffer outlives every use of the SID inside it.
        unsafe {
            let mut token: HANDLE = std::ptr::null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let mut len = 0u32;
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut len);
            let mut buf = vec![0u64; (len as usize).div_ceil(8).max(1)];
            let ok = len != 0
                && GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len)
                    != 0;
            CloseHandle(token);
            if !ok {
                return None;
            }
            let user = &*(buf.as_ptr() as *const TOKEN_USER);
            Some(f(user.User.Sid))
        }
    }

    fn sid_string(sid: PSID) -> Option<String> {
        // SAFETY: `sid` is valid (from the token); the returned string is LocalFree'd.
        unsafe {
            let mut s: *mut u16 = std::ptr::null_mut();
            if ConvertSidToStringSidW(sid, &mut s) == 0 {
                return None;
            }
            let mut n = 0;
            while *s.add(n) != 0 {
                n += 1;
            }
            let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
            LocalFree(s.cast());
            Some(out)
        }
    }

    /// Is the pipe behind `file` owned by `sid`? (A squatter — another user who
    /// created the name first — owns its own pipe and cannot make us its owner.)
    fn owned_by(file: &std::fs::File, sid: PSID) -> bool {
        // SAFETY: the handle is open for the call; `owner` points into `sd`, which is
        // LocalFree'd after the comparison.
        unsafe {
            let mut owner: PSID = std::ptr::null_mut();
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            let r = GetSecurityInfo(
                file.as_raw_handle() as HANDLE,
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            );
            let same = r == 0 && !owner.is_null() && EqualSid(owner, sid) != 0;
            if !sd.is_null() {
                LocalFree(sd);
            }
            same
        }
    }

    pub fn connect(want: &TrayWant) -> Result<TrayConn, NoTray> {
        let opened = with_user_sid(|sid| {
            let name = pipe_name(&sid_string(sid)?, want.mock);
            let mut tries = 0;
            let file = loop {
                // Identification-level QoS: whoever serves the pipe (a squatter, before
                // the owner check below runs) may learn who we are, never act as us.
                match std::fs::OpenOptions::new()
                    .read(true)
                    .security_qos_flags(SECURITY_IDENTIFICATION)
                    .open(&name)
                {
                    Ok(f) => break f,
                    Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && tries < 3 => {
                        tries += 1;
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
                        return Some(Err(NoTray::Refused(
                            "the live endpoint is not accessible to this user — ignored".into(),
                        )));
                    }
                    Err(_) => return Some(Err(NoTray::Absent)),
                }
            };
            Some(if owned_by(&file, sid) {
                Ok(file)
            } else {
                Err(NoTray::Refused(
                    "the live endpoint is owned by another user — ignored".into(),
                ))
            })
        });
        let file = opened.flatten().unwrap_or(Err(NoTray::Absent))?;
        handshake(Box::new(file), want)
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    use super::*;
    pub fn connect(_: &TrayWant) -> Result<TrayConn, NoTray> {
        Err(NoTray::Absent)
    }
}

// ---- the live stream ----

/// The newest frame stamp handed to the app, shared by whichever source is feeding.
type LastTs = Arc<Mutex<Option<u64>>>;

fn note_ts(last: &LastTs, ts: u64) {
    if let Ok(mut l) = last.lock() {
        *l = Some(ts);
    }
}

/// Run the live feed for `spec` until the consumer goes away or the own child exits
/// (reported as [`Feed::Exited`]/[`Feed::Failed`], on which the app restarts the
/// subscription after its backoff).
pub fn run(spec: ChildSpec, tx: mpsc::UnboundedSender<Feed>) {
    run_with(spec, tx, &connect, PROBE_EVERY);
}

type Connector = dyn Fn(&TrayWant) -> Result<TrayConn, NoTray>;

fn run_with(
    spec: ChildSpec,
    tx: mpsc::UnboundedSender<Feed>,
    connect: &Connector,
    probe: Duration,
) {
    let last_ts: LastTs = Arc::new(Mutex::new(None));
    let mut pending: Option<TrayConn> = None;
    let mut why_own =
        "this window records itself (--no-tray, or Keep recording in tray is off)".to_string();
    let mut probe_every = probe;
    loop {
        if let Some(want) = &spec.tray {
            let conn = match pending.take() {
                Some(c) => Ok(c),
                None => connect(want),
            };
            match conn {
                Ok(c) => {
                    let started = Instant::now();
                    if pump_tray(c, &tx, &last_ts) == Pump::ConsumerGone {
                        return;
                    }
                    // The tray quit, or dropped us as a slow reader: reconnect at once
                    // (a session that keeps ending immediately backs off a little).
                    if started.elapsed() < Duration::from_secs(2) {
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    continue;
                }
                Err(e) => {
                    probe_every = probe_interval(probe, &e);
                    why_own = e.why();
                }
            }
        }
        match run_own(
            &spec,
            &tx,
            &why_own,
            &last_ts,
            connect,
            (probe, probe_every),
        ) {
            Own::Done => return,
            Own::SwitchTo(c) => pending = Some(c),
        }
    }
}

/// How long until the next look for a tray: `base` while there is none, longer once one
/// answered but could not be used (the answer rarely changes).
fn probe_interval(base: Duration, e: &NoTray) -> Duration {
    match e {
        NoTray::Absent => base,
        NoTray::Refused(_) => base.max(PROBE_AFTER_MISMATCH.min(base * 6)),
    }
}

#[derive(PartialEq, Eq)]
enum Pump {
    Ended,
    ConsumerGone,
}

fn pump_tray(c: TrayConn, tx: &mpsc::UnboundedSender<Feed>, last_ts: &LastTs) -> Pump {
    let TrayConn { hello, reader } = c;
    let src = LiveSource::Tray {
        pid: hello.pid,
        interval_ms: hello.interval_ms,
    };
    if tx.unbounded_send(Feed::Source(src)).is_err()
        || tx
            .unbounded_send(Feed::Started {
                pid: hello.pid.unwrap_or(0),
            })
            .is_err()
    {
        return Pump::ConsumerGone;
    }
    let mut first_frame = true;
    for line in reader.split(b'\n') {
        let Ok(line) = line else { break };
        let parsed = wire::parse_line(&String::from_utf8_lossy(&line));
        if let Line::Frame(f) = &parsed {
            // The tray's cached latest frame may be one this window already showed
            // (a reconnect, or a switch from its own child): never fold it twice or
            // out of order.
            let seen = last_ts.lock().ok().and_then(|l| *l);
            if std::mem::take(&mut first_frame) && seen.is_some_and(|s| f.ts_ms <= s) {
                continue;
            }
            note_ts(last_ts, f.ts_ms);
        }
        if matches!(parsed, Line::Ignored) {
            continue;
        }
        if tx.unbounded_send(Feed::Line(parsed)).is_err() {
            return Pump::ConsumerGone;
        }
    }
    Pump::Ended
}

enum Own {
    /// The child ended (reported) or the consumer went away.
    Done,
    /// A matching tray appeared: the child was stopped; continue on this stream.
    SwitchTo(TrayConn),
}

/// The window's own `gpuviewer --json` child (today's behavior), probing for a tray
/// every `probe_every` while one is wanted.
fn run_own(
    spec: &ChildSpec,
    tx: &mpsc::UnboundedSender<Feed>,
    why: &str,
    last_ts: &LastTs,
    connect: &Connector,
    (probe_base, mut probe_every): (Duration, Duration),
) -> Own {
    let Some(bin) = spec.bin.clone() else {
        let _ = tx.unbounded_send(Feed::Failed(
            "the gpuviewer binary was not found next to gpuviewer-gui or on PATH — \
             install it, or pass --gpuviewer <path>"
                .into(),
        ));
        return Own::Done;
    };
    let mut child = match crate::procs::command(&bin)
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            let _ = tx.unbounded_send(Feed::Failed(format!("{}: {e}", bin.display())));
            return Own::Done;
        }
    };
    let mut why = why.to_string();
    let _ = tx.unbounded_send(Feed::Source(LiveSource::Own { why: why.clone() }));
    let _ = tx.unbounded_send(Feed::Started { pid: child.id() });
    let tail = Arc::new(Mutex::new(Vec::<String>::new()));
    let active = Arc::new(AtomicBool::new(true));
    if let Some(err) = child.stderr.take() {
        let (tx, tail, active) = (tx.clone(), Arc::clone(&tail), Arc::clone(&active));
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
                if !active.load(Ordering::SeqCst) || tx.unbounded_send(Feed::Note(line)).is_err() {
                    break;
                }
            }
        });
    }
    // stdout on its own thread, so this one can probe for the tray meanwhile. It
    // reports `true` when the consumer went away.
    let (done_tx, done_rx) = std_mpsc::channel::<bool>();
    if let Some(out) = child.stdout.take() {
        let (tx, active, last_ts) = (tx.clone(), Arc::clone(&active), Arc::clone(last_ts));
        std::thread::spawn(move || {
            let mut gone = false;
            // Bytes, decoded lossily: `lines()` yields an error for a non-UTF-8 line,
            // which ended this loop and got the child killed — one junk line killed
            // the live view. Junk is skipped.
            for line in BufReader::new(out).split(b'\n') {
                let Ok(line) = line else { break };
                if !active.load(Ordering::SeqCst) {
                    break;
                }
                let parsed = wire::parse_line(&String::from_utf8_lossy(&line));
                match &parsed {
                    Line::Ignored => continue,
                    Line::Frame(f) => note_ts(&last_ts, f.ts_ms),
                    Line::Event(_) => {}
                }
                if tx.unbounded_send(Feed::Line(parsed)).is_err() {
                    gone = true;
                    break;
                }
            }
            // Dropping the reader closes our end of the pipe: the child's next write
            // fails with EPIPE and it shuts down cleanly.
            let _ = done_tx.send(gone);
        });
    } else {
        let _ = done_tx.send(false);
    }
    let consumer_gone = loop {
        let got = if spec.tray.is_some() {
            done_rx.recv_timeout(probe_every)
        } else {
            done_rx
                .recv()
                .map_err(|_| std_mpsc::RecvTimeoutError::Disconnected)
        };
        match got {
            Ok(gone) => break gone,
            Err(std_mpsc::RecvTimeoutError::Disconnected) => break false,
            Err(std_mpsc::RecvTimeoutError::Timeout) => {
                let Some(want) = &spec.tray else { continue };
                match connect(want) {
                    Ok(conn) => {
                        // Hand over: this child is `--no-persist` (the tray records), so
                        // stopping it loses nothing.
                        active.store(false, Ordering::SeqCst);
                        let _ = child.kill();
                        let _ = done_rx.recv_timeout(Duration::from_secs(5));
                        let _ = child.wait();
                        return Own::SwitchTo(conn);
                    }
                    Err(e) => {
                        probe_every = probe_interval(probe_base, &e);
                        // The header's reason must stay true: a tray of another flavor
                        // that appeared meanwhile is not "not running".
                        if e.why() != why {
                            why = e.why();
                            let _ = tx
                                .unbounded_send(Feed::Source(LiveSource::Own { why: why.clone() }));
                        }
                    }
                }
            }
        }
    };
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
    Own::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want() -> TrayWant {
        TrayWant {
            mock: false,
            db: Some(PathBuf::from("/d/history.db")),
            default_db: Some(PathBuf::from("/d/history.db")),
            interval_ms: 1000,
        }
    }

    fn hello(mock: bool, db: Option<&str>, interval: Option<u64>) -> Hello {
        Hello {
            v: 1,
            kind: "hello".into(),
            source: "gpuviewer-tray".into(),
            pid: Some(9),
            mock,
            db: db.map(PathBuf::from),
            interval_ms: interval,
        }
    }

    /// Mirrors `endpoint_naming_is_pinned` in crates/tray/src/endpoint.rs verbatim.
    #[test]
    fn endpoint_naming_is_pinned() {
        assert_eq!(socket_name(false), "live.sock");
        assert_eq!(socket_name(true), "live-mock.sock");
        assert_eq!(
            socket_dir(Some("/run/user/1000".into()), Path::new("/tmp"), 1000),
            PathBuf::from("/run/user/1000/gpuviewer")
        );
        assert_eq!(
            socket_dir(Some("".into()), Path::new("/tmp"), 1000),
            PathBuf::from("/tmp/gpuviewer-1000"),
            "an empty runtime dir counts as unset"
        );
        assert_eq!(
            socket_dir(None, Path::new("/var/folders/x/T"), 501),
            PathBuf::from("/var/folders/x/T/gpuviewer-501")
        );
        assert_eq!(
            pipe_name("S-1-5-21-1-2-3-1001", false),
            r"\\.\pipe\gpuviewer-live-S-1-5-21-1-2-3-1001"
        );
        assert_eq!(
            pipe_name("S-1-5-21-1-2-3-1001", true),
            r"\\.\pipe\gpuviewer-live-S-1-5-21-1-2-3-1001-mock"
        );
    }

    /// The exact line the tray sends (crates/tray/src/broadcast.rs `hello_line`).
    #[test]
    fn the_trays_hello_parses() {
        let line = br#"{"db":null,"interval_ms":null,"mock":true,"pid":42,"source":"gpuviewer-tray","type":"hello","v":1,"version":"0.3.0"}"#;
        let h = parse_hello(line).unwrap();
        assert_eq!(h, hello(true, None, None).clone_with_pid(42));
        assert!(parse_hello(br#"{"v":1,"type":"frame","ts_ms":1}"#).is_none());
        assert!(parse_hello(br#"{"v":2,"type":"hello"}"#).is_none());
        assert!(parse_hello(b"\xff junk").is_none());
    }

    impl Hello {
        fn clone_with_pid(mut self, pid: u32) -> Self {
            self.pid = Some(pid);
            self
        }
    }

    #[test]
    fn the_tray_is_used_only_for_the_same_flavor_db_and_a_fast_enough_interval() {
        let w = want();
        assert_eq!(
            decide(&hello(false, None, None), &w),
            Ok(()),
            "default db = ours"
        );
        assert_eq!(
            decide(&hello(false, Some("/d/history.db"), Some(500)), &w),
            Ok(())
        );
        // Flavor: simulated data must never be shown as real (or the reverse).
        let e = decide(&hello(true, None, None), &w).unwrap_err();
        assert!(e.contains("simulated"), "{e}");
        let mut m = want();
        m.mock = true;
        assert!(decide(&hello(false, None, None), &m)
            .unwrap_err()
            .contains("real GPUs"));
        // Another database.
        let e = decide(&hello(false, Some("/elsewhere.db"), None), &w).unwrap_err();
        assert!(
            e.contains("/elsewhere.db") && e.contains("/d/history.db"),
            "{e}"
        );
        // Slower than asked: this window's own collector honours its setting.
        let e = decide(&hello(false, None, Some(2000)), &w).unwrap_err();
        assert!(e.contains("2 s") && e.contains("1 s"), "{e}");
        let mut fast = want();
        fast.interval_ms = 500;
        assert!(decide(&hello(false, None, None), &fast).is_err());
        // Something else on the endpoint.
        let mut h = hello(false, None, None);
        h.source = "netcat".into();
        assert!(decide(&h, &w).is_err());
    }

    #[test]
    fn the_header_says_which_source_and_why() {
        let t = LiveSource::Tray {
            pid: Some(7),
            interval_ms: None,
        };
        assert_eq!(t.label(), "live via tray");
        assert!(t.tooltip().contains("pid 7") && t.tooltip().contains("every 1 s"));
        let o = LiveSource::Own {
            why: "gpuviewer-tray is not running".into(),
        };
        assert_eq!(o.label(), "live, own collector");
        assert!(o.tooltip().contains("not running"));
    }

    #[cfg(unix)]
    mod unix {
        use super::super::*;
        use super::{hello, want};
        use crate::procs::ChildSpec;
        use iced::futures::StreamExt;
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::{UnixListener, UnixStream};

        fn scratch(name: &str) -> PathBuf {
            let d = std::env::temp_dir().join(format!("gvg-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
            d
        }

        fn hello_json(h: &Hello) -> String {
            format!(
                "{{\"v\":1,\"type\":\"hello\",\"source\":\"{}\",\"pid\":{},\"mock\":{},\"db\":{},\"interval_ms\":{}}}\n",
                h.source,
                h.pid.unwrap_or(0),
                h.mock,
                h.db.as_ref()
                    .map_or("null".to_string(), |d| format!("\"{}\"", d.display())),
                h.interval_ms.map_or("null".to_string(), |i| i.to_string()),
            )
        }

        /// A stand-in tray: serves `lines` (after the hello) to every connection.
        fn fake_tray(path: &Path, h: Hello, lines: Vec<String>) {
            let l = UnixListener::bind(path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::thread::spawn(move || {
                for c in l.incoming() {
                    let Ok(mut c) = c else { break };
                    let _ = c.write_all(hello_json(&h).as_bytes());
                    for line in &lines {
                        let _ = c.write_all(line.as_bytes());
                    }
                    // Hold the connection open briefly, then close (the tray quit).
                    std::thread::sleep(Duration::from_millis(200));
                }
            });
        }

        const FRAME: &str =
            "{\"v\":1,\"type\":\"frame\",\"ts_ms\":5,\"devices\":[],\"host\":null}\n";

        #[test]
        fn a_matching_tray_is_used_and_its_frames_arrive() {
            let dir = scratch("match");
            let path = dir.join("live.sock");
            fake_tray(&path, hello(false, None, None), vec![FRAME.into()]);
            let c = imp::connect_at(&path, &want(), imp::euid()).unwrap();
            assert_eq!(c.hello.pid, Some(9));
            let mut r = c.reader;
            let mut first = String::new();
            r.read_line(&mut first).unwrap();
            assert_eq!(first, FRAME, "positioned at the first broadcast line");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A tray of the other flavor answers, but the window must not show its data.
        #[test]
        fn a_flavor_mismatch_is_refused_with_the_reason() {
            let dir = scratch("flavor");
            let path = dir.join("live.sock");
            fake_tray(&path, hello(true, None, None), vec![FRAME.into()]);
            match imp::connect_at(&path, &want(), imp::euid()) {
                Err(NoTray::Refused(why)) => assert!(why.contains("simulated"), "{why}"),
                other => panic!("{:?}", other.map(|c| c.hello)),
            }
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn endpoints_not_private_to_this_user_are_refused() {
            let dir = scratch("owner");
            let path = dir.join("live.sock");
            fake_tray(&path, hello(false, None, None), vec![]);
            // Owned by "someone else": the uid we expect is not the file's.
            let other = imp::euid().wrapping_add(1);
            assert!(matches!(
                imp::connect_at(&path, &want(), other),
                Err(NoTray::Refused(_))
            ));
            // A group/world-accessible directory is not a private endpoint.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(matches!(
                imp::connect_at(&path, &want(), imp::euid()),
                Err(NoTray::Refused(_))
            ));
            // A plain file where the socket should be.
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            let plain = dir.join("live-mock.sock");
            std::fs::write(&plain, b"x").unwrap();
            assert!(matches!(
                imp::connect_at(&plain, &want(), imp::euid()),
                Err(NoTray::Refused(_))
            ));
            // A leftover socket nobody serves is simply absent.
            let stale = dir.join("stale.sock");
            drop(UnixListener::bind(&stale).unwrap());
            assert!(matches!(
                imp::connect_at(&stale, &want(), imp::euid()),
                Err(NoTray::Absent)
            ));
            assert!(matches!(
                imp::connect_at(&dir.join("none.sock"), &want(), imp::euid()),
                Err(NoTray::Absent)
            ));
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn peer_uid_of_our_own_socket_is_ours() {
            let (a, _b) = UnixStream::pair().unwrap();
            assert_eq!(imp::peer_uid(&a).unwrap(), imp::euid());
        }

        /// No tray wanted (or none found): the window's own child, as before, and the
        /// header learns why.
        #[test]
        fn without_a_tray_the_own_child_runs_and_says_why() {
            let dir = scratch("own");
            let script = dir.join("gpuviewer");
            let body = format!("#!/bin/sh\nprintf '%s' '{}'\nexit 0\n", FRAME.trim_end());
            // Written via `sh`, never an fd of this process (ETXTBSY; see procs.rs tests).
            let mut w = std::process::Command::new("sh")
                .args(["-c", "cat > \"$1\"; chmod 755 \"$1\"", "sh"])
                .arg(&script)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            w.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
            assert!(w.wait().unwrap().success());
            let spec = ChildSpec {
                bin: Some(script),
                args: vec![],
                generation: 0,
                tray: None,
            };
            let all: Vec<Feed> =
                iced::futures::executor::block_on(crate::procs::child_stream(&spec).collect());
            assert!(
                matches!(&all[0], Feed::Source(LiveSource::Own { why }) if why.contains("no-tray")),
                "{all:?}"
            );
            assert!(matches!(all[1], Feed::Started { .. }));
            assert!(all.iter().any(|f| matches!(f, Feed::Line(Line::Frame(_)))));
            assert!(matches!(all.last(), Some(Feed::Exited(_))));
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// A fake gpuviewer: a frame per 50 ms, `first` of them on its first run and
        /// `later` on every run after.
        fn own_child(dir: &Path, first: usize, later: usize) -> PathBuf {
            let script = dir.join("gpuviewer");
            let body = format!(
                "#!/bin/sh\nn={later}\n[ -e \"$0.ran\" ] || {{ n={first}; : > \"$0.ran\"; }}\n\
                 i=0\nwhile [ $i -lt $n ]; do i=$((i+1)); \
                 echo '{{\"v\":1,\"type\":\"frame\",\"ts_ms\":'$i',\"devices\":[],\"host\":null}}'; \
                 sleep 0.05; done\n"
            );
            let mut w = std::process::Command::new("sh")
                .args(["-c", "cat > \"$1\"; chmod 755 \"$1\"", "sh"])
                .arg(&script)
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            w.stdin.take().unwrap().write_all(body.as_bytes()).unwrap();
            assert!(w.wait().unwrap().success());
            script
        }

        type SendConnector = dyn Fn(&TrayWant) -> Result<TrayConn, NoTray> + Send;

        fn collect(spec: ChildSpec, connect: Box<SendConnector>, probe: Duration) -> Vec<Feed> {
            let (tx, rx) = mpsc::unbounded();
            std::thread::spawn(move || run_with(spec, tx, &*connect, probe));
            iced::futures::executor::block_on(rx.collect())
        }

        /// A tray serving the other flavor: the window falls back to its own child and
        /// the header says why — simulated data is never shown as the real thing.
        #[test]
        fn a_flavor_mismatch_falls_back_to_the_own_child() {
            let dir = scratch("fallback");
            let path = dir.join("live.sock");
            fake_tray(&path, hello(true, None, None), vec![FRAME.into()]);
            let spec = ChildSpec {
                bin: Some(own_child(&dir, 3, 3)),
                args: vec![],
                generation: 0,
                tray: Some(want()),
            };
            let p = path.clone();
            let all = collect(
                spec,
                Box::new(move |w| imp::connect_at(&p, w, imp::euid())),
                Duration::from_secs(30),
            );
            assert!(
                matches!(&all[0], Feed::Source(LiveSource::Own { why }) if why.contains("simulated")),
                "{all:?}"
            );
            let frames = all
                .iter()
                .filter(|f| matches!(f, Feed::Line(Line::Frame(_))))
                .count();
            assert_eq!(
                frames, 3,
                "the own child's frames, none of the tray's: {all:?}"
            );
            assert!(matches!(all.last(), Some(Feed::Exited(_))));
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// No tray at first (the GUI starts it at boot): the own child runs; once a
        /// matching tray answers a probe, the child is stopped — no Exited, so no
        /// restart — and the tray's frames follow; when the tray goes away the window
        /// falls back to its own child again.
        #[test]
        fn the_window_switches_to_a_tray_that_appears_and_back_when_it_goes() {
            let dir = scratch("switch");
            let path = dir.join("live.sock");
            let tray_frame = FRAME.replace("\"ts_ms\":5", "\"ts_ms\":1000");
            let spec = ChildSpec {
                bin: Some(own_child(&dir, 400, 2)),
                args: vec![],
                generation: 0,
                tray: Some(want()),
            };
            let (p, d) = (path.clone(), dir.clone());
            let calls = Arc::new(Mutex::new(0u32));
            let c2 = Arc::clone(&calls);
            let tf = tray_frame.clone();
            let connect = move |w: &TrayWant| {
                let n = {
                    let mut c = c2.lock().unwrap();
                    *c += 1;
                    *c
                };
                // Calls: 1 = boot (absent), 2 = first probe (the tray is up now),
                // 3 = reconnect after the tray closed (gone again).
                if n == 2 {
                    let _ = std::fs::remove_file(&p);
                    fake_tray(&p, hello(false, None, None), vec![tf.clone()]);
                }
                if n >= 3 {
                    let _ = std::fs::remove_file(&p);
                }
                let _ = &d;
                imp::connect_at(&p, w, imp::euid())
            };
            let all = collect(spec, Box::new(connect), Duration::from_millis(300));
            let sources: Vec<&LiveSource> = all
                .iter()
                .filter_map(|f| match f {
                    Feed::Source(s) => Some(s),
                    _ => None,
                })
                .collect();
            assert!(matches!(sources[0], LiveSource::Own { .. }), "{sources:?}");
            assert!(
                matches!(sources[1], LiveSource::Tray { pid: Some(9), .. }),
                "{sources:?}"
            );
            assert!(matches!(sources[2], LiveSource::Own { .. }), "{sources:?}");
            let exits = all.iter().filter(|f| matches!(f, Feed::Exited(_))).count();
            assert_eq!(exits, 1, "only the final own child's end is reported");
            assert!(
                all.iter()
                    .any(|f| matches!(f, Feed::Line(Line::Frame(fr)) if fr.ts_ms == 1000)),
                "the tray's frame arrived"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// The header's reason follows what the probes find: a tray of the other flavor
        /// that appears while the window runs its own child is reported as such, not
        /// left reading "not running".
        #[test]
        fn the_own_collector_reason_follows_the_probes() {
            let dir = scratch("reason");
            let spec = ChildSpec {
                bin: Some(own_child(&dir, 30, 30)),
                args: vec![],
                generation: 0,
                tray: Some(want()),
            };
            let calls = Arc::new(Mutex::new(0u32));
            let connect = move |_: &TrayWant| {
                let mut c = calls.lock().unwrap();
                *c += 1;
                if *c == 1 {
                    Err(NoTray::Absent)
                } else {
                    Err(NoTray::Refused(
                        "gpuviewer-tray is streaming simulated GPUs".into(),
                    ))
                }
            };
            let all = collect(spec, Box::new(connect), Duration::from_millis(100));
            let whys: Vec<&str> = all
                .iter()
                .filter_map(|f| match f {
                    Feed::Source(LiveSource::Own { why }) => Some(why.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(whys.len(), 2, "one update, not one per probe: {whys:?}");
            assert!(whys[0].contains("not running"), "{whys:?}");
            assert!(whys[1].contains("simulated"), "{whys:?}");
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// The stale cached frame a reconnect starts with is not folded twice.
        #[test]
        fn a_reconnect_does_not_refold_a_frame_already_shown() {
            let dir = scratch("refold");
            let path = dir.join("live.sock");
            let newer = FRAME.replace("\"ts_ms\":5", "\"ts_ms\":6");
            fake_tray(&path, hello(false, None, None), vec![FRAME.into(), newer]);
            let (tx, mut rx) = mpsc::unbounded();
            let last: LastTs = Arc::new(Mutex::new(Some(5)));
            let c = imp::connect_at(&path, &want(), imp::euid()).unwrap();
            assert!(pump_tray(c, &tx, &last) == Pump::Ended);
            drop(tx);
            let got: Vec<Feed> = iced::futures::executor::block_on(async {
                let mut v = Vec::new();
                while let Some(f) = rx.next().await {
                    v.push(f);
                }
                v
            });
            assert!(matches!(
                &got[0],
                Feed::Source(LiveSource::Tray { pid: Some(9), .. })
            ));
            let stamps: Vec<u64> = got
                .iter()
                .filter_map(|f| match f {
                    Feed::Line(Line::Frame(f)) => Some(f.ts_ms),
                    _ => None,
                })
                .collect();
            assert_eq!(stamps, [6], "ts 5 was already shown");
            assert_eq!(*last.lock().unwrap(), Some(6));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
