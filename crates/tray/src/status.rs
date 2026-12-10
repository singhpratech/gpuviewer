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

use crate::broadcast::Kind;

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

    /// Fold one stdout line ([`parse_line`] + [`Self::apply_parsed`]; tests).
    #[cfg(test)]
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

mod loose {
    use serde::de::{Deserialize, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
    use serde_json::{Map, Value};
    use std::fmt;
    use std::marker::PhantomData;

    /// Which keys of an object are kept, and what a non-object reads as.
    pub trait Shape {
        /// `Some(true)`: keep as a full `Value`; `Some(false)`: the nested device list;
        /// `None`: skip without materializing.
        fn keep(key: &str) -> Option<bool>;
        /// A non-object reads as `null` (a device) instead of a parse error (the top
        /// level: a JSON line that is not an object is not NDJSON v1).
        const NON_OBJECT_IS_NULL: bool;
    }

    /// A line's top level: the frame/event keys the fold reads.
    pub struct Top;
    impl Shape for Top {
        fn keep(key: &str) -> Option<bool> {
            match key {
                "devices" => Some(false),
                "v" | "type" | "ts_ms" | "kind" | "device" | "severity" | "title" => Some(true),
                _ => None,
            }
        }
        const NON_OBJECT_IS_NULL: bool = false;
    }

    /// One `devices[]` element: identity, total memory, and the (small) sample — never
    /// `processes` (large), `info`, or anything else.
    pub struct Device;
    impl Shape for Device {
        fn keep(key: &str) -> Option<bool> {
            matches!(key, "id" | "name" | "mem_total_bytes" | "sample").then_some(true)
        }
        const NON_OBJECT_IS_NULL: bool = true;
    }

    pub struct Loose<S>(pub Value, PhantomData<S>);

    impl<'de, S: Shape> Deserialize<'de> for Loose<S> {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(ObjectVisitor::<S>(PhantomData))
                .map(|v| Loose(v, PhantomData))
        }
    }

    struct ObjectVisitor<S>(PhantomData<S>);

    impl<S: Shape> ObjectVisitor<S> {
        fn non_object<E: serde::de::Error>() -> Result<Value, E> {
            if S::NON_OBJECT_IS_NULL {
                Ok(Value::Null)
            } else {
                Err(E::custom("not an object"))
            }
        }
    }

    impl<'de, S: Shape> Visitor<'de> for ObjectVisitor<S> {
        type Value = Value;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a JSON object")
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Value, E> {
            Self::non_object()
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Value, E> {
            Self::non_object()
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Value, E> {
            Self::non_object()
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Value, E> {
            Self::non_object()
        }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Value, E> {
            Self::non_object()
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
            Self::non_object()
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Self::non_object()
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            let mut out = Map::new();
            while let Some(key) = map.next_key::<String>()? {
                match S::keep(&key) {
                    Some(true) => {
                        let v = map.next_value::<Value>()?;
                        out.insert(key, v);
                    }
                    Some(false) => {
                        let v = map.next_value::<Devices>()?;
                        out.insert(key, v.0);
                    }
                    None => {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
            }
            Ok(Value::Object(out))
        }
    }

    /// The `devices` value: an array of [`Device`]s, anything else `null`.
    struct Devices(Value);

    impl<'de> Deserialize<'de> for Devices {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(DevicesVisitor).map(Devices)
        }
    }

    struct DevicesVisitor;

    impl<'de> Visitor<'de> for DevicesVisitor {
        type Value = Value;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a device list")
        }
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_unit<E: serde::de::Error>(self) -> Result<Value, E> {
            Ok(Value::Null)
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(Value::Null)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
            let mut out = Vec::new();
            while let Some(d) = seq.next_element::<Loose<Device>>()? {
                out.push(d.0);
            }
            Ok(Value::Array(out))
        }
    }
}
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
#[cfg_attr(target_os = "linux", allow(dead_code))]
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
pub(crate) mod tests {
    use super::*;

    /// Seeded-fuzz iterations: the full run natively, a slice under Miri (an
    /// interpreter ~1000x slower), where the point is UB in the parse, not volume.
    const MIRI_SCALED_ITERS: u32 = if cfg!(miri) { 200 } else { 20_000 };

    const GIB: u64 = 1 << 30;

    fn frame(devices: &str) -> String {
        format!(r#"{{"v":1,"type":"frame","ts_ms":1000000,"devices":[{devices}],"host":null}}"#)
    }

    fn running() -> Status {
        let mut s = Status::default();
        s.child_spawned(false);
        s
    }

    const FULL: &str = r#"{"id":"0000:01:00.0","name":"RTX 4090","mem_total_bytes":25769803776,
        "sample":{"ts_ms":1000000,"util_pct":97.2,"mem_used_bytes":21474836480,"temp_c":74.1,
        "throttle":{"thermal":true,"power_cap":false,"hw_slowdown":false,"sync_boost":false,"other":false}},
        "processes":[]}"#;

    #[test]
    fn a_full_sample_renders_every_number() {
        let mut s = running();
        s.apply_line(&frame(FULL).replace('\n', ""));
        assert_eq!(s.gpus.len(), 1);
        assert_eq!(
            gpu_line(0, &s.gpus[0]),
            "GPU0 RTX 4090: util 97% · VRAM 20.0/24.0 GiB · 74°C · throttling (thermal)"
        );
    }

    /// The honesty rule: an unobserved metric is "—", never 0, and an unobservable
    /// throttle state is never narrated as quiet.
    #[test]
    fn null_metrics_render_dashes_never_zero() {
        let mut s = running();
        s.apply_line(&frame(
            r#"{"id":"0000:02:00.0","name":"Arc A770","mem_total_bytes":null,
               "sample":{"ts_ms":1,"util_pct":null,"mem_used_bytes":null,"temp_c":null,
               "throttle":null},"processes":null}"#,
        ));
        let line = gpu_line(0, &s.gpus[0]);
        assert_eq!(line, "GPU0 Arc A770: util — · VRAM — · —");
        assert_eq!(s.gpus[0].throttle, Throttle::Unknown);
        assert!(!line.contains("throttl"), "a blind spot claims nothing");
    }

    #[test]
    fn partial_memory_says_which_half_is_missing() {
        assert_eq!(fmt_mem(Some(2 * GIB), None), "2.0 GiB/—");
        assert_eq!(fmt_mem(None, Some(8 * GIB)), "—/8.0 GiB");
        assert_eq!(fmt_mem(None, None), "—");
        assert_eq!(fmt_pct(Some(0.0)), "0%", "a real zero stays a zero");
        assert_eq!(fmt_temp(None), "—");
    }

    #[test]
    fn a_device_without_a_sample_is_flagged_not_zeroed() {
        let mut s = running();
        s.apply_line(&frame(
            r#"{"id":"0000:01:00.0","name":"RTX","mem_total_bytes":1073741824,"sample":null,"processes":null}"#,
        ));
        assert_eq!(
            gpu_line(0, &s.gpus[0]),
            "GPU0 RTX: util — · VRAM —/1.0 GiB · — · no answer this tick"
        );
    }

    #[test]
    fn device_lost_persists_across_frames_until_returned() {
        let mut s = running();
        let dev = r#"{"id":"0000:01:00.0","name":"RTX","mem_total_bytes":null,"sample":null,"processes":null}"#;
        s.apply_line(&frame(dev));
        s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"0000:01:00.0","kind":"device_lost","severity":"critical","confidence":"fact","title":"t","evidence":"e"}"#);
        s.apply_line(&frame(dev));
        assert!(s.gpus[0].lost);
        assert!(gpu_line(0, &s.gpus[0]).ends_with("LOST (not answering)"));
        assert_eq!(icon_state(&s, 1_000_000), IconState::Lost);
        s.apply_line(r#"{"v":1,"type":"event","ts_ms":2,"device":"0000:01:00.0","kind":"device_returned","severity":"info","confidence":"fact","title":"t","evidence":"e"}"#);
        assert!(!s.gpus[0].lost);
    }

    #[test]
    fn recording_state_follows_the_session_marks() {
        let mut s = running();
        s.apply_line(&frame(FULL).replace('\n', ""));
        s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"x","kind":"recording_started","severity":"info","confidence":"fact","title":"t","evidence":"e"}"#);
        s.apply_line(&frame(FULL).replace('\n', ""));
        assert_eq!(s.recording, Recording::On);
        assert_eq!(headline(&s), "gpuviewer — recording");
        s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"x","kind":"recording_degraded","severity":"critical","confidence":"fact","title":"recording degraded — history writes are failing","evidence":"e"}"#);
        assert_eq!(
            headline(&s),
            "gpuviewer — recording degraded — history writes are failing"
        );
        s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"x","kind":"recording_degraded","severity":"warning","confidence":"fact","title":"recording resumed — 3 write(s) were lost","evidence":"e"}"#);
        assert_eq!(s.recording, Recording::On);
    }

    /// The lock loser: two frames and no `recording_started` — the tooltip must say it is
    /// NOT recording, and why, rather than implying history is being kept.
    #[test]
    fn a_second_frame_without_a_start_mark_means_not_recording() {
        let mut s = running();
        s.push_stderr(
            "gpuviewer: history persistence disabled (store open failed): another gpuviewer \
             instance is already recording to /x/history.db (instance lock /x/history.db.lock \
             is held) — close it, or use --db elsewhere / --no-persist",
        );
        s.apply_line(&frame(FULL).replace('\n', ""));
        assert_eq!(s.recording, Recording::Starting);
        s.apply_line(&frame(FULL).replace('\n', ""));
        assert_eq!(
            headline(&s),
            "gpuviewer — not recording — another gpuviewer is recording (it holds the history \
             file) — taking over when it exits"
        );
        assert_eq!(
            s.locked_out,
            Some(LockedOut::At(PathBuf::from("/x/history.db.lock")))
        );
        assert_eq!(
            not_recording_reason(&[
                "gpuviewer: history persistence disabled (store open failed): disk full".into()
            ]),
            "history unavailable: disk full"
        );
        assert_eq!(
            not_recording_reason(&[]),
            "the collector did not open a recording"
        );
    }

    /// Round-1 regression: a lock that cannot be taken for permission/IO reasons
    /// (`StoreError::LockIo`, e.g. a root-owned `<db>.lock`) also contains "instance
    /// lock", and was reported as a nonexistent competing recorder — and retried every
    /// 60s. It is its own reason, and it is NOT contention.
    #[test]
    fn a_lock_io_failure_is_not_another_recorder() {
        let line = "gpuviewer: history persistence disabled (store open failed): cannot \
                    acquire the instance lock /x/history.db.lock: Permission denied (os error 13)";
        assert_eq!(locked_out_by(line), None);
        let mut s = running();
        s.push_stderr(line);
        s.apply_line(&frame(FULL).replace('\n', ""));
        s.apply_line(&frame(FULL).replace('\n', ""));
        assert_eq!(s.locked_out, None, "never takes the lock-retry path");
        let h = headline(&s);
        assert!(!h.contains("another gpuviewer"), "{h}");
        assert_eq!(
            h,
            "gpuviewer — not recording — cannot use the history lock file (permission/IO): \
             Permission denied (os error 13)"
        );
        // A lock path with spaces still parses for the real contention message.
        assert_eq!(
            locked_out_by(
                "… is already recording to /a b/h.db (instance lock /a b/h.db.lock is held) — x"
            ),
            Some(LockedOut::At(PathBuf::from("/a b/h.db.lock")))
        );
        assert_eq!(
            locked_out_by("another gpuviewer instance is already recording"),
            Some(LockedOut::Unknown)
        );
        // The reason line may arrive after the second frame (separate reader threads):
        // the stated reason is refined, never stuck on the generic one.
        let mut s = running();
        s.apply_line(&frame(FULL).replace('\n', ""));
        s.apply_line(&frame(FULL).replace('\n', ""));
        assert_eq!(
            s.recording,
            Recording::Off("the collector did not open a recording".into())
        );
        s.push_stderr("x is already recording to /h.db (instance lock /h.db.lock is held) — y");
        assert!(matches!(&s.recording, Recording::Off(w) if w.starts_with("another gpuviewer")));
    }

    /// Break-it regression: a db path that itself contains the message's own markers
    /// ("(instance lock ", " is held)") was split at the wrong place, so the tray probed
    /// a lock file that does not exist — "absent = free" — and restarted its child every
    /// LOCK_PROBE (a full collector start per second) while the real lock stayed held.
    /// The lock path is the db path + ".lock", and the parser must use that.
    #[test]
    fn a_hostile_db_path_still_names_the_real_lock() {
        for db in [
            "/x/a (instance lock b/h.db",
            "/x/odd is held) dir/h.db",
            "/x/(instance lock /y.lock is held) — z/h.db",
            "/home/ü 'q' \"dq\" %s/h.db",
        ] {
            let line = format!(
                "gpuviewer: history persistence disabled (store open failed): another \
                 gpuviewer instance is already recording to {db} (instance lock {db}.lock is \
                 held) — close it, or use --db elsewhere / --no-persist"
            );
            assert_eq!(
                locked_out_by(&line),
                Some(LockedOut::At(PathBuf::from(format!("{db}.lock")))),
                "{line}"
            );
        }
    }

    /// Round-1 regression: staleness was a fixed 30s, so a healthy child at a 60s cadence
    /// read "not current" half the time. It now scales with the observed cadence.
    #[test]
    fn staleness_scales_with_the_childs_cadence() {
        let at =
            |ts: u64| format!(r#"{{"v":1,"type":"frame","ts_ms":{ts},"devices":[],"host":null}}"#);
        let mut s = running();
        s.apply_line(&at(1_000_000));
        s.apply_line(&at(1_060_000)); // a 60s cadence
        assert_eq!(s.cadence_ms, Some(60_000));
        assert_eq!(s.stale_after_ms(), 180_000);
        assert!(
            !s.stale(1_060_000 + 45_000),
            "45s into a 60s cadence is current"
        );
        assert!(!s.stale(1_060_000 + 90_000));
        assert!(s.stale(1_060_000 + 180_000));
        // Fast cadences keep the 30s floor (the child may silently back off to 10s).
        assert_eq!(stale_after_ms(1_000), 30_000);
        assert_eq!(stale_after_ms(100), 30_000);
        // Before two frames, the configured --interval is the prior.
        let mut s = running();
        s.interval_hint_ms = Some(60_000);
        s.apply_line(&at(1_000_000));
        assert!(!s.stale(1_000_000 + 45_000));
        // A wall clock stepped backwards teaches nothing.
        s.apply_line(&at(999_000));
        assert_eq!(s.cadence_ms, None);
    }

    #[test]
    fn paused_children_are_labeled_paused_not_off() {
        let mut s = Status::default();
        s.child_spawned(true);
        s.apply_line(&frame(FULL).replace('\n', ""));
        s.apply_line(&frame(FULL).replace('\n', ""));
        assert_eq!(
            headline(&s),
            "gpuviewer — recording paused (live view only)"
        );
    }

    #[test]
    fn unknown_versions_types_and_garbage_are_ignored() {
        let mut s = running();
        s.apply_line("not json");
        s.apply_line(r#"{"v":2,"type":"frame","ts_ms":1,"devices":[]}"#);
        s.apply_line(r#"{"v":1,"type":"heartbeat"}"#);
        s.apply_line(r#"{"v":1,"type":"event","kind":"some_future_kind"}"#);
        assert_eq!(s.frames, 0);
        assert_eq!(s.recording, Recording::Starting);
    }

    #[test]
    fn mock_sessions_say_so() {
        let mut s = running();
        s.apply_line(&frame(
            r#"{"id":"mock:0000:01:00.0","name":"Sim","mem_total_bytes":null,"sample":null,"processes":null}"#,
        ));
        assert!(headline(&s).ends_with(" · mock data"));
    }

    #[test]
    fn stale_frames_are_called_out_and_turn_the_icon_red() {
        let mut s = running();
        s.apply_line(&frame(FULL).replace('\n', ""));
        let now = 1_000_000 + s.stale_after_ms() + 5_000;
        assert!(body_lines(&s, now)
            .iter()
            .any(|l| l == "no reading for 35s — the numbers above are not current"));
        assert_eq!(icon_state(&s, now), IconState::Lost);
        assert!(!body_lines(&s, 1_000_500)
            .iter()
            .any(|l| l.contains("no reading")));
    }

    #[test]
    fn icon_state_ranks_lost_over_throttling_over_busy() {
        let mut s = running();
        let gpu = |util: Option<f64>, throttle: Throttle| GpuStatus {
            id: "0000:01:00.0".into(),
            name: "G".into(),
            answered: true,
            lost: false,
            util_pct: util,
            mem_used_bytes: None,
            mem_total_bytes: None,
            temp_c: None,
            throttle,
        };
        s.last_frame_ms = Some(0);
        s.gpus = vec![gpu(Some(1.0), Throttle::Quiet)];
        assert_eq!(icon_state(&s, 0), IconState::Idle);
        s.gpus = vec![gpu(Some(60.0), Throttle::Unknown)];
        assert_eq!(icon_state(&s, 0), IconState::Busy);
        s.gpus
            .push(gpu(Some(0.0), Throttle::Active(vec!["power cap".into()])));
        assert_eq!(icon_state(&s, 0), IconState::Throttling);
        s.gpus[0].lost = true;
        assert_eq!(icon_state(&s, 0), IconState::Lost);
        s.gpus = vec![gpu(None, Throttle::Unknown)];
        assert_eq!(
            icon_state(&s, 0),
            IconState::Unknown,
            "no utilization reading is not idle"
        );
        s.collector = Collector::Failed("x".into());
        assert_eq!(icon_state(&s, 0), IconState::Lost);
    }

    #[test]
    fn long_gpu_lists_are_capped_with_plus_n_more() {
        let mut s = running();
        let dev = |i: usize| {
            format!(
                r#"{{"id":"0000:{i:02}:00.0","name":"G{i}","mem_total_bytes":null,"sample":null,"processes":null}}"#
            )
        };
        let devs: Vec<String> = (0..MAX_GPU_LINES + 3).map(dev).collect();
        s.apply_line(&frame(&devs.join(",")));
        let body = body_lines(&s, 1_000_000);
        assert_eq!(
            body.iter().filter(|l| l.starts_with("GPU")).count(),
            MAX_GPU_LINES
        );
        assert_eq!(body.last().unwrap(), "+3 more");
    }

    /// Windows' 127-char tooltip: whole GPU lines drop, and the drop is counted.
    #[test]
    fn a_capped_tooltip_drops_whole_lines_and_counts_them() {
        let mut s = running();
        let devs: Vec<String> = (0..4)
            .map(|i| format!(r#"{{"id":"0000:0{i}:00.0","name":"NVIDIA GeForce RTX 4090","mem_total_bytes":25769803776,"sample":{{"ts_ms":1,"util_pct":50.0,"mem_used_bytes":1073741824,"temp_c":60.0,"throttle":null}},"processes":[]}}"#))
            .collect();
        s.apply_line(&frame(&devs.join(",")));
        let full = tooltip_text(&s, 1_000_000, None);
        assert_eq!(full.lines().count(), 5);
        let capped = tooltip_text(&s, 1_000_000, Some(127));
        assert!(capped.chars().count() <= 127, "{capped}");
        let shown = capped.lines().filter(|l| l.starts_with("GPU")).count();
        assert!(shown < 4);
        assert!(
            capped.ends_with(&format!("+{} more", 4 - shown)),
            "{capped}"
        );
    }

    #[test]
    fn truncate_is_char_safe() {
        assert_eq!(truncate("héllo wörld", 6), "héllo…");
        assert_eq!(truncate("short", 10), "short");
    }

    /// Break-it: the child's stdout is folded line by line. Mutated/garbage/hostile lines
    /// (wrong types, NaN-ish numbers, stamps at the u64 edges, multibyte names) must never
    /// panic the tray, and the tooltip stays within its cap. Frames stamped 0 then
    /// u64::MAX taught a ~u64::MAX cadence and `3 × cadence` overflowed.
    #[test]
    fn hostile_ndjson_never_panics_the_tray() {
        let mut s = running();
        s.apply_line(&frame(FULL).replace('\n', "").replace("1000000", "0"));
        s.apply_line(
            &frame(FULL)
                .replace('\n', "")
                .replace("1000000", &u64::MAX.to_string()),
        );
        let _ = s.stale_after_ms();
        let _ = s.stale(0);
        let _ = s.stale(u64::MAX);
        assert_eq!(stale_after_ms(u64::MAX), u64::MAX);

        let base = frame(FULL).replace('\n', "");
        let event = r#"{"v":1,"type":"event","ts_ms":5,"device":"0000:01:00.0","kind":"recording_degraded","severity":"critical","confidence":"fact","title":"t","evidence":"e"}"#;
        let tokens = [
            "null",
            "-1",
            "1e400",
            "\"日本🙂\"",
            "{}",
            "[]",
            "true",
            "18446744073709551616",
            "\"",
            ",",
            ":",
            "}",
            "{",
            "\\u0000",
        ];
        let mut reference = s.clone();
        let mut x: u64 = 0x7A5;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..MIRI_SCALED_ITERS {
            let src = if next() % 2 == 0 { &base } else { event };
            let mut line: Vec<char> = src.chars().collect();
            for _ in 0..=(next() % 4) {
                if line.is_empty() {
                    break;
                }
                let i = (next() as usize) % line.len();
                match next() % 3 {
                    0 => {
                        line.remove(i);
                    }
                    1 => line.truncate(i),
                    _ => {
                        let t = tokens[(next() as usize) % tokens.len()];
                        for (k, c) in t.chars().enumerate() {
                            line.insert(i + k, c);
                        }
                    }
                }
            }
            let line: String = line.into_iter().collect();
            let kind = s.apply_line(&line);
            // Differential: the process-skipping parse folds exactly like a full
            // `serde_json::Value` parse of the same line (the pre-cycle-3 path).
            // One deliberate difference: a number out of f64/u64 range inside a key the
            // tray never reads (`"x":1e400`) fails a `Value` parse but not the skip —
            // the same leniency the GUI's typed decoder has, so the line is forwarded.
            match serde_json::from_str::<Value>(&line) {
                Ok(full) => {
                    assert_eq!(reference.apply_parsed(Some(&full)), kind, "{line:?}");
                    assert_eq!(s, reference, "fold diverged on {line:?}");
                }
                Err(_) => reference = s.clone(),
            }
            let now = next();
            let _ = icon_state(&s, now);
            let tip = tooltip_text(&s, now, Some(127));
            assert!(tip.chars().count() <= 127, "{tip}");
        }
    }

    /// A frame at the documented scale (16 GPUs × 5,000 processes, every process with a
    /// full 240-char command line, a container and a user): what the tray must fold and
    /// forward. Shared with the supervisor and broadcast tests.
    pub(crate) fn documented_scale_frame(gpus: usize, procs: usize, ts_ms: u64) -> String {
        let cmd: String = "python train.py --config configs/llama-70b.yaml --data /mnt/datasets/x "
            .chars()
            .cycle()
            .take(240)
            .collect();
        let mut out = format!(r#"{{"v":1,"type":"frame","ts_ms":{ts_ms},"devices":["#);
        for g in 0..gpus {
            if g > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                r#"{{"id":"0000:{g:02x}:00.0","name":"NVIDIA H100 80GB HBM3","mem_total_bytes":85899345920,"sample":{{"ts_ms":{ts_ms},"util_pct":97.5,"mem_used_bytes":81604378624,"temp_c":71.0,"throttle":{{"thermal":false,"power_cap":true,"hw_slowdown":false,"sync_boost":false,"other":false}}}},"info":{{"vendor":"nvidia"}},"processes":["#
            ));
            for p in 0..procs {
                if p > 0 {
                    out.push(',');
                }
                let pid = 100_000 + g * procs + p;
                out.push_str(&format!(
                    r#"{{"pid":{pid},"name":"python3","kind":"compute","mem_bytes":16777216,"util_pct":1.0,"cpu_pct":12.5,"container":"docker:1a2b3c4d5e6f","cmdline":"{cmd}","user":"researcher","start_ms":1796873502657,"ppid":4400,"host_mem_bytes":1524210073,"enc_pct":0.0,"dec_pct":0.0,"gpu_sysmem_bytes":null}}"#
                ));
            }
            out.push_str("]}");
        }
        out.push_str(r#"],"host":null}"#);
        out
    }

    /// Cycle 3: the tray folds a documented-scale frame — and does it without
    /// materializing the process lists (`parse_line` keeps only the keys it reads).
    #[test]
    fn a_documented_scale_frame_folds_without_its_processes() {
        let line = documented_scale_frame(16, 5_000, 7);
        assert!(
            line.len() < crate::supervisor::MAX_LINE_BYTES,
            "a {}-byte documented-scale frame must fit the line cap",
            line.len()
        );
        let t = std::time::Instant::now();
        let parsed = parse_line(&line).expect("an object");
        let took = t.elapsed();
        let devices = parsed["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 16);
        assert!(devices.iter().all(|d| d.get("processes").is_none()
            && d.get("info").is_none()
            && d["sample"]["util_pct"] == 97.5));
        let mut s = Status::default();
        assert_eq!(s.apply_parsed(Some(&parsed)), Kind::Frame);
        assert_eq!(s.frames, 1);
        assert_eq!(s.gpus.len(), 16);
        assert_eq!(s.gpus[3].util_pct, Some(97.5));
        assert_eq!(
            s.gpus[3].throttle,
            Throttle::Active(vec!["power cap".into()])
        );
        eprintln!(
            "documented-scale frame: {} bytes, tray parse {took:?}",
            line.len()
        );
    }

    /// The loose parse keeps a plain `Value` parse's looseness: wrong-typed `devices`
    /// and non-object devices are no rows, not a lost frame; a non-object line is NotV1.
    #[test]
    fn the_loose_parse_tolerates_wrong_shapes_like_a_value_parse() {
        for (line, gpus, kind) in [
            (
                r#"{"v":1,"type":"frame","ts_ms":1,"devices":7}"#,
                0,
                Kind::Frame,
            ),
            (
                r#"{"v":1,"type":"frame","ts_ms":1,"devices":{"a":[1]}}"#,
                0,
                Kind::Frame,
            ),
            (
                r#"{"v":1,"type":"frame","ts_ms":1,"devices":[3,"x",null,[1],{"id":"a","processes":{"deep":[[[]]]}}]}"#,
                1,
                Kind::Frame,
            ),
            (
                r#"{"v":1,"v":2,"type":"frame","devices":[]}"#,
                0,
                Kind::NotV1,
            ),
            (r#"[1,2]"#, 0, Kind::NotV1),
            (r#""frame""#, 0, Kind::NotV1),
            (
                r#"{"v":1,"type":"frame","devices":[{"id":"a","processes":[}]}"#,
                0,
                Kind::NotV1,
            ),
        ] {
            let mut s = Status::default();
            assert_eq!(s.apply_line(line), kind, "{line}");
            assert_eq!(s.gpus.len(), gpus, "{line}");
            let mut r = Status::default();
            let full = serde_json::from_str::<Value>(line).ok();
            assert_eq!(r.apply_parsed(full.as_ref()), kind, "{line}");
            assert_eq!(s, r, "{line}");
        }
    }
}
