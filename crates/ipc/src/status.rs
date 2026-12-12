//! The child's NDJSON stream folded into a tray status, and the tooltip text and icon
//! state derived from it.
//!
//! Parsing is deliberately loose (`serde_json::Value`, not the core model types): the
//! NDJSON v1 compatibility promise says consumers must ignore unknown fields, `"type"`s,
//! and `"kind"`s, and every metric is nullable. The honesty rules carry over verbatim:
//! a `null` metric renders "—", never 0; `throttle: null` is a blind spot and is never
//! narrated as "not throttling"; a device that stopped answering shows dashes, never its
//! last good numbers passed off as current.

use std::path::PathBuf;

use serde_json::Value;

/// What a line from the collector child is, as far as forwarding cares (the tray's
/// broadcast hub forwards `Frame`/`Other` byte for byte and never a `NotV1`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Frame,
    /// Any other NDJSON v1 line (events, future types — forwarded unchanged).
    Other,
    /// Not an NDJSON v1 line (junk, a partial write): never forwarded.
    NotV1,
}

/// The collector's adaptive-backoff cap: an idle child may stretch its cadence to this
/// without saying so on the stream, so the staleness rule never assumes a faster one.
pub const BACKOFF_CAP_MS: u64 = 10_000;
/// The TUI's stall-threshold floor (`max(3×cadence, 5s)`).
pub const STALL_FLOOR_MS: u64 = 5_000;

/// No frame for this long and the tooltip stops presenting the numbers as current: the
/// TUI's stall rule `max(3×cadence, 5s)`, with the cadence taken as at least the 10s
/// backoff cap (the child can back off silently). 30s for any cadence up to 10s; a child
/// running a 60s `--interval` (or `interval_ms` in its config) gets 180s, not a false
/// "not current" half the time.
pub fn stale_after_ms(cadence_ms: u64) -> u64 {
    // Saturating: the cadence is learned from frame stamps, and a frame pair straddling
    // a wall clock set near the u64 edge overflowed this (a debug panic in the tray).
    cadence_ms
        .max(BACKOFF_CAP_MS)
        .saturating_mul(3)
        .max(STALL_FLOOR_MS)
}

/// At most this many GPU lines in a tooltip; the rest are summarized as "+N more".
pub const MAX_GPU_LINES: usize = 8;

/// A GPU counts as busy at or above this utilization — the same 5% line the collector's
/// adaptive backoff uses to call a device idle.
pub const BUSY_UTIL_PCT: f64 = 5.0;

/// How many of the child's last stderr lines are kept to explain a failure.
const STDERR_KEEP: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub enum Throttle {
    /// `throttle: null` — the source cannot observe throttling. Not "quiet".
    Unknown,
    /// An observed all-false throttle object.
    Quiet,
    /// Active reasons (the five NDJSON bits, `_` → space), alphabetical.
    Active(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct GpuStatus {
    pub id: String,
    pub name: String,
    /// `sample` was non-null in the latest frame.
    pub answered: bool,
    /// A `device_lost` was narrated and no `device_returned` since.
    pub lost: bool,
    pub util_pct: Option<f64>,
    pub mem_used_bytes: Option<u64>,
    pub mem_total_bytes: Option<u64>,
    pub temp_c: Option<f64>,
    pub throttle: Throttle,
}

/// What the child says about the history database.
#[derive(Clone, Debug, PartialEq)]
pub enum Recording {
    /// Child just started; its first frame (which carries `recording_started` when
    /// persistence opened) has not been fully read yet.
    Starting,
    /// `recording_started` seen.
    On,
    /// The user paused recording: the child runs with `--no-persist`.
    Paused,
    /// The child runs live-only; the reason comes from its stderr.
    Off(String),
    /// A `recording_degraded` (Critical) narration — writes are failing.
    Degraded(String),
    /// `recording_stopped` seen (the child is shutting down cleanly).
    Stopped,
}

/// The supervisor's view of the child process.
#[derive(Clone, Debug, PartialEq)]
pub enum Collector {
    Starting,
    Running,
    /// The child exited on its own; the supervisor restarts it after a backoff.
    Restarting(String),
    /// The child cannot be started at all (binary missing, spawn refused).
    Failed(String),
    Stopping,
}

/// The child lost the history lock to another recorder (the TUI, another gpuviewer).
#[derive(Clone, Debug, PartialEq)]
pub enum LockedOut {
    /// The held lock file, parsed from the child's refusal: the supervisor probes it and
    /// restarts the child the moment it is free (the prompt takeover after a TUI exits).
    At(PathBuf),
    /// The refusal named no parseable path (an older gpuviewer): restart on a backoff.
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub gpus: Vec<GpuStatus>,
    /// Frames read from the current child.
    pub frames: u64,
    /// The latest frame's `ts_ms` (wall clock, epoch ms).
    pub last_frame_ms: Option<u64>,
    /// The child's actual cadence: the gap between its two latest frames.
    pub cadence_ms: Option<u64>,
    /// The `--interval` the tray passes the child, if any: the cadence prior until two
    /// frames have been seen (the child's own config file may set another — the
    /// observed gap wins as soon as there is one).
    pub interval_hint_ms: Option<u64>,
    /// Set from the child's stderr when ANOTHER recorder holds the history lock — and
    /// only then: a lock that cannot be taken for permission/IO reasons is not
    /// contention, and retrying it would never succeed.
    pub locked_out: Option<LockedOut>,
    pub recording: Recording,
    pub collector: Collector,
    /// The child's last stderr lines, oldest first.
    pub stderr: Vec<String>,
    /// A one-line note from a tray action that failed (no terminal emulator found, an
    /// autostart file that could not be written). Cleared by the next success.
    pub notice: Option<String>,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            gpus: Vec::new(),
            frames: 0,
            last_frame_ms: None,
            cadence_ms: None,
            interval_hint_ms: None,
            locked_out: None,
            recording: Recording::Starting,
            collector: Collector::Starting,
            stderr: Vec::new(),
            notice: None,
        }
    }
}

impl Status {
    /// Reset the per-child state for a freshly spawned child. GPU rows are cleared: the
    /// previous child's numbers must not linger as if the new one had read them.
    pub fn child_spawned(&mut self, paused: bool) {
        self.gpus.clear();
        self.frames = 0;
        self.last_frame_ms = None;
        self.cadence_ms = None;
        self.locked_out = None;
        self.stderr.clear();
        self.collector = Collector::Running;
        self.recording = if paused {
            Recording::Paused
        } else {
            Recording::Starting
        };
    }

    pub fn push_stderr(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        if let Some(l) = locked_out_by(line) {
            self.locked_out = Some(l);
        }
        if self.stderr.len() == STDERR_KEEP {
            self.stderr.remove(0);
        }
        self.stderr.push(line.to_string());
        // stdout and stderr are read by separate threads: the reason line can land after
        // the second frame already settled on "not recording". Refine the stated reason.
        if matches!(self.recording, Recording::Off(_)) {
            self.recording = Recording::Off(not_recording_reason(&self.stderr));
        }
    }

    /// Fold one stdout line ([`parse_line`] + [`Self::apply_parsed`]).
    pub fn apply_line(&mut self, line: &str) -> Kind {
        self.apply_parsed(parse_line(line).as_ref())
    }

    /// Fold one stdout line already parsed by [`parse_line`]. Unparseable lines, other
    /// contract versions, and unknown `"type"`s are ignored (NDJSON v1 rule (c)); the
    /// returned kind tells the broadcast hub whether (and how) to forward the line.
    /// (The supervisor parses OUTSIDE the
    /// status lock: a 16-GPU × 5,000-process frame is tens of MB of JSON, and the tray's
    /// UI thread reads the status meanwhile).
    pub fn apply_parsed(&mut self, msg: Option<&Value>) -> Kind {
        let Some(msg) = msg else {
            return Kind::NotV1;
        };
        if msg.get("v").and_then(Value::as_u64) != Some(1) {
            return Kind::NotV1;
        }
        match msg.get("type").and_then(Value::as_str) {
            Some("frame") => {
                self.apply_frame(msg);
                Kind::Frame
            }
            Some("event") => {
                self.apply_event(msg);
                Kind::Other
            }
            _ => Kind::Other,
        }
    }

    fn apply_frame(&mut self, msg: &Value) {
        let Some(devices) = msg.get("devices").and_then(Value::as_array) else {
            return;
        };
        let previous = std::mem::take(&mut self.gpus);
        self.gpus = devices
            .iter()
            .filter_map(|d| {
                let id = d.get("id")?.as_str()?.to_string();
                let lost = previous.iter().any(|g| g.id == id && g.lost);
                Some(gpu_from_device(d, id, lost))
            })
            .collect();
        self.frames += 1;
        let ts = msg.get("ts_ms").and_then(Value::as_u64);
        // Learn the cadence from consecutive frames; a wall clock stepped backwards (or
        // a duplicate stamp) teaches nothing and keeps the previous value.
        if let (Some(prev), Some(cur)) = (self.last_frame_ms, ts) {
            if cur > prev {
                self.cadence_ms = Some(cur - prev);
            }
        }
        self.last_frame_ms = ts;
        // `recording_started` rides the first frame's event lines; reaching the SECOND
        // frame without it means persistence never opened.
        if self.frames == 2 && self.recording == Recording::Starting {
            self.recording = Recording::Off(not_recording_reason(&self.stderr));
        }
    }

    fn apply_event(&mut self, msg: &Value) {
        let kind = msg.get("kind").and_then(Value::as_str).unwrap_or("");
        let device = msg.get("device").and_then(Value::as_str).unwrap_or("");
        match kind {
            "recording_started" => self.recording = Recording::On,
            "recording_stopped" => self.recording = Recording::Stopped,
            "recording_degraded" => {
                let critical = msg.get("severity").and_then(Value::as_str) == Some("critical");
                self.recording = if critical {
                    let title = msg.get("title").and_then(Value::as_str).unwrap_or("");
                    Recording::Degraded(title.to_string())
                } else {
                    // The recovery edge ("recording resumed — N write(s) were lost").
                    Recording::On
                };
            }
            "device_lost" | "device_returned" => {
                let lost = kind == "device_lost";
                if let Some(g) = self.gpus.iter_mut().find(|g| g.id == device) {
                    g.lost = lost;
                }
            }
            _ => {}
        }
    }

    /// How old the newest frame may get before it stops counting as current
    /// ([`stale_after_ms`] of the observed cadence, else the configured interval).
    pub fn stale_after_ms(&self) -> u64 {
        stale_after_ms(self.cadence_ms.or(self.interval_hint_ms).unwrap_or(1_000))
    }

    /// Frames are flowing but the newest is older than [`Self::stale_after_ms`].
    pub fn stale(&self, now_ms: u64) -> bool {
        let limit = self.stale_after_ms();
        self.last_frame_ms
            .is_some_and(|ts| now_ms.saturating_sub(ts) >= limit)
    }

    /// True when every device id is a simulated one.
    pub fn mock(&self) -> bool {
        !self.gpus.is_empty() && self.gpus.iter().all(|g| g.id.starts_with("mock:"))
    }
}

/// Parse one NDJSON line into the loose `Value` the fold reads — keeping only the keys
/// the tray uses. Everything else, above all every device's `processes` array, is
/// skipped by the tokenizer without building a `Value`: at the documented scale (16 GPUs
/// × 5,000 processes) a frame is tens of MB, and materializing it as a
/// `serde_json::Value` tree every tick cost the tray far more than the status it needs.
/// Same looseness as a plain `Value` parse: unknown keys/types are ignored, a non-object
/// device or a non-array `devices` becomes `null` (no row), a duplicated key keeps its
/// last value. `None` = not a JSON object at all.
pub fn parse_line(line: &str) -> Option<Value> {
    serde_json::from_str::<Loose<Top>>(line).ok().map(|l| l.0)
}

// Its own file (and `#[path]`, so the fuzz crate, which compiles this file by path,
// resolves it the same way).
#[path = "status/loose.rs"]
mod loose;
use loose::{Loose, Top};

fn gpu_from_device(d: &Value, id: String, lost: bool) -> GpuStatus {
    let name = d
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let sample = d.get("sample").filter(|s| s.is_object());
    let field = |k: &str| sample.and_then(|s| s.get(k));
    let throttle = match field("throttle") {
        Some(Value::Object(bits)) => {
            let active: Vec<String> = bits
                .iter()
                .filter(|(_, v)| v.as_bool() == Some(true))
                .map(|(k, _)| k.replace('_', " "))
                .collect();
            if active.is_empty() {
                Throttle::Quiet
            } else {
                Throttle::Active(active)
            }
        }
        _ => Throttle::Unknown,
    };
    GpuStatus {
        id,
        name,
        answered: sample.is_some(),
        lost,
        util_pct: field("util_pct").and_then(Value::as_f64),
        mem_used_bytes: field("mem_used_bytes").and_then(Value::as_u64),
        mem_total_bytes: d.get("mem_total_bytes").and_then(Value::as_u64),
        temp_c: field("temp_c").and_then(Value::as_f64),
        throttle,
    }
}

/// The child's lock-contention refusal (`StoreError::Locked`: "another gpuviewer instance
/// is already recording to <db> (instance lock <db>.lock is held) — …"), with the lock
/// path when it parses. `StoreError::LockIo` ("cannot acquire the instance lock …") is
/// deliberately NOT contention: no other recorder exists, and waiting for one to exit
/// would wait forever.
pub fn locked_out_by(line: &str) -> Option<LockedOut> {
    if !line.contains("already recording") {
        return None;
    }
    // The message is "… already recording to <db> (instance lock <db>.lock is held) …":
    // the db path appears twice, which pins the split even when the path itself contains
    // " (instance lock " or " is held)" — a wrong split probes a nonexistent file, reads
    // it as "free", and restarts the child every probe while the real lock stays held.
    const OPEN: &str = " (instance lock ";
    let exact = line
        .split_once("already recording to ")
        .and_then(|(_, rest)| {
            rest.match_indices(OPEN).find_map(|(i, _)| {
                let db = &rest[..i];
                let lock = format!("{db}.lock");
                rest[i + OPEN.len()..]
                    .starts_with(&format!("{lock} is held)"))
                    .then_some(lock)
            })
        });
    // Older wordings without the leading db path: the outermost markers.
    let path = exact
        .or_else(|| {
            line.split_once("(instance lock ")
                .and_then(|(_, rest)| rest.rsplit_once(" is held)"))
                .map(|(p, _)| p.trim().to_string())
        })
        .filter(|p| !p.is_empty());
    Some(match path {
        Some(p) => LockedOut::At(PathBuf::from(p)),
        None => LockedOut::Unknown,
    })
}

/// Why a child that reached its second frame never started recording, from its stderr.
pub fn not_recording_reason(stderr: &[String]) -> String {
    if stderr.iter().any(|l| locked_out_by(l).is_some()) {
        return "another gpuviewer is recording (it holds the history file) — taking over \
                when it exits"
            .into();
    }
    // The lock could not be taken at all (permissions, a filesystem without locks):
    // its own reason, never blamed on a competing recorder that does not exist.
    if let Some(l) = stderr
        .iter()
        .rev()
        .find(|l| l.contains("cannot acquire the instance lock"))
    {
        let detail = l.rsplit_once(": ").map_or(l.as_str(), |(_, d)| d);
        return format!(
            "cannot use the history lock file (permission/IO): {}",
            truncate(detail, 60)
        );
    }
    if let Some(l) = stderr
        .iter()
        .rev()
        .find(|l| l.contains("persistence disabled"))
    {
        let detail = l.split_once("): ").map_or(l.as_str(), |(_, d)| d);
        return format!("history unavailable: {}", truncate(detail, 80));
    }
    "the collector did not open a recording".into()
}

/// What the icon should say at a glance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconState {
    Idle,
    Busy,
    Throttling,
    /// A device stopped answering, the collector is down, or its data went stale.
    Lost,
    /// Nothing to judge yet (starting, no devices, no device reports utilization).
    Unknown,
}

pub fn icon_state(s: &Status, now_ms: u64) -> IconState {
    match s.collector {
        Collector::Running => {}
        Collector::Restarting(_) | Collector::Failed(_) => return IconState::Lost,
        Collector::Starting | Collector::Stopping => return IconState::Unknown,
    }
    if s.stale(now_ms) || s.gpus.iter().any(|g| g.lost) {
        return IconState::Lost;
    }
    if s.gpus
        .iter()
        .any(|g| matches!(g.throttle, Throttle::Active(_)))
    {
        return IconState::Throttling;
    }
    let utils: Vec<f64> = s.gpus.iter().filter_map(|g| g.util_pct).collect();
    if utils.iter().any(|u| *u >= BUSY_UTIL_PCT) {
        IconState::Busy
    } else if utils.is_empty() {
        IconState::Unknown
    } else {
        IconState::Idle
    }
}

/// The headline: what the tray process is doing right now.
pub fn headline(s: &Status) -> String {
    let state = match &s.collector {
        Collector::Starting => "starting…".to_string(),
        Collector::Stopping => "stopping…".to_string(),
        Collector::Failed(why) => format!("not running — {why}"),
        Collector::Restarting(why) => format!("collector exited ({why}) — restarting"),
        Collector::Running => match &s.recording {
            Recording::Starting => "starting…".to_string(),
            Recording::On => "recording".to_string(),
            Recording::Paused => "recording paused (live view only)".to_string(),
            Recording::Off(why) => format!("not recording — {why}"),
            Recording::Degraded(title) => title.clone(),
            Recording::Stopped => "recording stopped".to_string(),
        },
    };
    let mock = if s.mock() { " · mock data" } else { "" };
    format!("gpuviewer — {state}{mock}")
}

/// The body lines under the headline: one per GPU (capped, "+N more"), then staleness
/// and any action notice.
pub fn body_lines(s: &Status, now_ms: u64) -> Vec<String> {
    let mut lines = Vec::new();
    if s.collector == Collector::Running {
        if s.frames == 0 {
            lines.push("waiting for the first reading…".to_string());
        } else if s.gpus.is_empty() {
            lines.push("no GPU answered".to_string());
        }
    }
    let shown = s.gpus.len().min(MAX_GPU_LINES);
    for (i, g) in s.gpus.iter().take(shown).enumerate() {
        lines.push(gpu_line(i, g));
    }
    if s.gpus.len() > shown {
        lines.push(format!("+{} more", s.gpus.len() - shown));
    }
    if let Some(ts) = s.last_frame_ms {
        if s.stale(now_ms) {
            let age = now_ms.saturating_sub(ts) / 1000;
            lines.push(format!(
                "no reading for {age}s — the numbers above are not current"
            ));
        }
    }
    if let Some(n) = &s.notice {
        lines.push(format!("! {n}"));
    }
    lines
}

/// One GPU's line. `None` is "—" everywhere; nothing is inferred.
pub fn gpu_line(index: usize, g: &GpuStatus) -> String {
    let name = if g.name.is_empty() {
        g.id.as_str()
    } else {
        g.name.as_str()
    };
    // Unified-memory devices report a working-set budget, not VRAM (CLAUDE.md, macOS).
    let mem_label = if g.id.starts_with("apple:") {
        "mem"
    } else {
        "VRAM"
    };
    let mut line = format!(
        "GPU{index} {}: util {} · {mem_label} {} · {}",
        truncate(name, 32),
        fmt_pct(g.util_pct),
        fmt_mem(g.mem_used_bytes, g.mem_total_bytes),
        fmt_temp(g.temp_c),
    );
    if let Throttle::Active(reasons) = &g.throttle {
        line.push_str(&format!(" · throttling ({})", reasons.join(", ")));
    }
    if g.lost {
        line.push_str(" · LOST (not answering)");
    } else if !g.answered {
        line.push_str(" · no answer this tick");
    }
    line
}

pub fn fmt_pct(v: Option<f64>) -> String {
    v.map_or_else(|| "—".to_string(), |p| format!("{p:.0}%"))
}

pub fn fmt_temp(v: Option<f64>) -> String {
    v.map_or_else(|| "—".to_string(), |t| format!("{t:.0}°C"))
}

pub fn fmt_mem(used: Option<u64>, total: Option<u64>) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let g = |b: u64| format!("{:.1}", b as f64 / GIB);
    match (used, total) {
        (Some(u), Some(t)) => format!("{}/{} GiB", g(u), g(t)),
        (Some(u), None) => format!("{} GiB/—", g(u)),
        (None, Some(t)) => format!("—/{} GiB", g(t)),
        (None, None) => "—".to_string(),
    }
}

/// Char-boundary-safe truncation with an ellipsis.
pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let kept: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{kept}…")
}

/// The full tooltip as one string, fitted to `max_chars` (Windows caps a notification-area
/// tooltip at 127 UTF-16 units; `None` = no cap). Whole GPU lines are dropped from the end
/// and replaced by "+N more" — never cut mid-number, never dropped silently.
pub fn tooltip_text(s: &Status, now_ms: u64, max_chars: Option<usize>) -> String {
    let head = headline(s);
    let body = body_lines(s, now_ms);
    let join = |lines: &[String], more: usize| {
        let mut out = head.clone();
        for l in lines {
            out.push('\n');
            out.push_str(l);
        }
        if more > 0 {
            out.push_str(&format!("\n+{more} more"));
        }
        out
    };
    let full = join(&body, 0);
    let Some(max) = max_chars else {
        return full;
    };
    if full.chars().count() <= max {
        return full;
    }
    // Keep the trailing non-GPU lines (staleness, notice) only if they fit; drop GPU
    // lines from the end first, counting each dropped line into "+N more".
    let gpu_lines: Vec<String> = body
        .iter()
        .filter(|l| l.starts_with("GPU"))
        .cloned()
        .collect();
    let hidden_already = s.gpus.len().saturating_sub(gpu_lines.len());
    for keep in (0..gpu_lines.len()).rev() {
        let more = gpu_lines.len() - keep + hidden_already;
        let candidate = join(&gpu_lines[..keep], more);
        if candidate.chars().count() <= max {
            return candidate;
        }
    }
    truncate(&head, max)
}

#[cfg(test)]
mod tests;
