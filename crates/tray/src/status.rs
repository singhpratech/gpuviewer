//! The child's NDJSON stream folded into a tray status, and the tooltip text and icon
//! state derived from it.
//!
//! Parsing is deliberately loose (`serde_json::Value`, not the core model types): the
//! NDJSON v1 compatibility promise says consumers must ignore unknown fields, `"type"`s,
//! and `"kind"`s, and every metric is nullable. The honesty rules carry over verbatim:
//! a `null` metric renders "—", never 0; `throttle: null` is a blind spot and is never
//! narrated as "not throttling"; a device that stopped answering shows dashes, never its
//! last good numbers passed off as current.

use serde_json::Value;

/// No frame for this long and the tooltip stops presenting the numbers as current. Three
/// times the collector's 10s backoff cap — the same reasoning as the TUI's stall threshold.
pub const STALE_AFTER_MS: u64 = 30_000;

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

#[derive(Clone, Debug, PartialEq)]
pub struct Status {
    pub gpus: Vec<GpuStatus>,
    /// Frames read from the current child.
    pub frames: u64,
    /// The latest frame's `ts_ms` (wall clock, epoch ms).
    pub last_frame_ms: Option<u64>,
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
        if self.stderr.len() == STDERR_KEEP {
            self.stderr.remove(0);
        }
        self.stderr.push(line.to_string());
    }

    /// Fold one stdout line. Unparseable lines, other contract versions, and unknown
    /// `"type"`s are ignored (NDJSON v1 rule (c)).
    pub fn apply_line(&mut self, line: &str) {
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            return;
        };
        if msg.get("v").and_then(Value::as_u64) != Some(1) {
            return;
        }
        match msg.get("type").and_then(Value::as_str) {
            Some("frame") => self.apply_frame(&msg),
            Some("event") => self.apply_event(&msg),
            _ => {}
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
        self.last_frame_ms = msg.get("ts_ms").and_then(Value::as_u64);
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

    /// Frames are flowing but the newest is older than [`STALE_AFTER_MS`].
    pub fn stale(&self, now_ms: u64) -> bool {
        self.last_frame_ms
            .is_some_and(|ts| now_ms.saturating_sub(ts) >= STALE_AFTER_MS)
    }

    /// True when every device id is a simulated one.
    pub fn mock(&self) -> bool {
        !self.gpus.is_empty() && self.gpus.iter().all(|g| g.id.starts_with("mock:"))
    }
}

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

/// Why a child that reached its second frame never started recording, from its stderr.
pub fn not_recording_reason(stderr: &[String]) -> String {
    if stderr
        .iter()
        .any(|l| l.contains("already recording") || l.contains("instance lock"))
    {
        return "another gpuviewer is recording (it holds the history file)".into();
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
mod tests {
    use super::*;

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
            "gpuviewer — not recording — another gpuviewer is recording (it holds the history file)"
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
        let now = 1_000_000 + STALE_AFTER_MS + 5_000;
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
}
