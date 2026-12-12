//! The collector's self-honesty events: panics, device lost/returned, recording
//! started/degraded, host suspended, pause and Xid — composed here, emitted by the Engine.

use super::*;

/// Best-effort one-liner from a panic payload: `panic!`, `assert!`, and the built-in
/// index/overflow panics all carry `&str` or `String`; anything else is named rather
/// than displayed — the message must never be swallowed entirely.
pub(super) fn panic_summary(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".into()
    }
}

/// The `device_lost` fact. Severity is CRITICAL — the per-device analog of the
/// collector's own Critical stop fact: this device's recording ends here (until a
/// return), and a device vanishing under load almost always took its workload with it,
/// which is exactly the incident a flight recorder exists to capture. Confidence is
/// FACT: the claim is precisely "N consecutive probes produced nothing", which was
/// observed; the CAUSE is deliberately not asserted — driver reset, device removal, and
/// library death are indistinguishable from this side of the probe, and a guessed cause
/// would break the two-tier honesty contract.
pub(super) fn device_lost_event(di: usize, id: &DeviceId, h: &ProbeHealth, at_ms: u64) -> Event {
    let wall = Duration::from_millis(at_ms.saturating_sub(h.first_fail_ms));
    let last_good = match h.last_good_ms {
        Some(ts) => format!("last good data {}", fmt_clock(ts)),
        None => "it never answered this session".to_string(),
    };
    let last_good_ev = match h.last_good_ms {
        Some(ts) => format!("last good sample at {ts} ms ({})", fmt_clock(ts)),
        None => "no good sample this session".to_string(),
    };
    let errors = if h.first_error == h.last_error {
        format!("error: {}", h.last_error)
    } else {
        format!(
            "first error: {}; last error: {}",
            h.first_error, h.last_error
        )
    };
    Event {
        ts_ms: at_ms,
        device: id.clone(),
        kind: EventKind::DeviceLost,
        severity: Severity::Critical,
        confidence: Confidence::Fact,
        title: format!(
            "GPU{di} stopped answering — device lost after {} consecutive failed probes; \
             {last_good}",
            h.consecutive_failures
        ),
        evidence: format!(
            "refresh_dynamic for {id} failed {} consecutive ticks over {} of wall time \
             (the threshold counts ticks; a failing probe pins full cadence, so only the \
             gap into the first failure can be backoff-stretched); {last_good_ev}; \
             {errors}; cause not asserted — driver reset, device removal, and library \
             death look identical from here",
            h.consecutive_failures,
            fmt_dur(wall),
        ),
    }
}

/// The `device_returned` fact — the recovery edge, so the story has both ends. Severity
/// is INFO: good news plainly stated (the Critical loss already alerted; alarming again
/// on recovery would teach users to tune the feed out). Still a FACT: "the probe
/// succeeded again" is observed.
pub(super) fn device_returned_event(
    di: usize,
    id: &DeviceId,
    h: &ProbeHealth,
    lost_at_ms: u64,
    ts_ms: u64,
) -> Event {
    // The hole as the user experienced it runs from the last GOOD data, not from the
    // (later) loss declaration — the data went quiet before the verdict did.
    let gap_start = h.last_good_ms.unwrap_or(h.first_fail_ms);
    let gap = Duration::from_millis(ts_ms.saturating_sub(gap_start));
    Event {
        ts_ms,
        device: id.clone(),
        kind: EventKind::DeviceReturned,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: format!(
            "GPU{di} answering again — device returned; {} of data are missing",
            fmt_dur(gap)
        ),
        evidence: format!(
            "refresh_dynamic for {id} succeeded after {} consecutive failures; declared \
             lost at {}; nothing was collected between {} and {} — the gap stays blank \
             in history, never zero-filled",
            h.consecutive_failures,
            fmt_clock(lost_at_ms),
            fmt_clock(gap_start),
            fmt_clock(ts_ms),
        ),
    }
}

/// The `recording_started` fact — the session-boundary mark on the recording's left edge.
/// WHY: the timeline renders unrecorded time blank, and without boundary marks a blank
/// stretch is ambiguous — "the GPU sat idle from 02:00–08:00" and "gpuviewer wasn't
/// running" look identical, an honesty hole for a product whose thesis is the trustworthy
/// recording. Info severity (routine lifecycle, not an alarm), FACT (the session opening
/// is observed). `dangling_start_ms` is the previous session's start mark when it has no
/// matching stop: that session died without flushing (crash, kill, power loss), and the
/// asymmetry is itself flight-recorder information — narrated here because the dead
/// session, by definition, could not narrate it.
/// Narrate a persistence edge as a fact. The recorder deliberately never propagates a
/// write error (a full disk must not take the live view down), but the silence that used
/// to accompany that was a promise the product could not keep: "scroll back to 02:14"
/// fails badly if the last hour was never written and nothing said so.
pub(super) fn recording_degraded_event(ts_ms: u64, anchor: DeviceId, t: &WriteTransition) -> Event {
    let (severity, title, evidence) = match t {
        WriteTransition::Degraded { error } => (
            Severity::Critical,
            "recording degraded — history writes are failing".to_string(),
            format!(
                "the live view keeps running, but nothing is reaching the history \
                 database, so this period will NOT be replayable; first error: {error}"
            ),
        ),
        WriteTransition::Recovered { lost } => (
            Severity::Warning,
            format!("recording resumed — {lost} write(s) were lost"),
            format!(
                "history writes are succeeding again; the {lost} write(s) that failed are \
                 gone and that span stays blank in replay rather than being backfilled"
            ),
        ),
        WriteTransition::Behind {
            dropped_process_rows,
            dropped_writes,
        } => (
            Severity::Warning,
            "recording degraded — the history writer fell behind; oldest per-process \
             detail dropped"
                .to_string(),
            format!(
                "the disk could not keep up with the recording, and collection never waits \
                 for it: the writer's bounded queue shed its oldest pending writes \
                 ({dropped_process_rows} per-process 10s rows{}); device rollups and \
                 events are kept first, so only the affected 10s buckets lack their \
                 per-process rows in the recording",
                if *dropped_writes > 0 {
                    format!(" and {dropped_writes} other writes")
                } else {
                    String::new()
                }
            ),
        ),
        WriteTransition::CaughtUp {
            dropped_process_rows,
            dropped_writes,
        } => (
            Severity::Warning,
            format!(
                "recording caught up — {dropped_process_rows} per-process row(s) were \
                 dropped while the writer was behind"
            ),
            format!(
                "the history writer drained its queue; in total {dropped_process_rows} \
                 per-process 10s rows and {dropped_writes} other writes were shed during \
                 the backlog and stay blank in replay rather than being backfilled"
            ),
        ),
    };
    Event {
        ts_ms,
        device: anchor,
        kind: EventKind::RecordingDegraded,
        severity,
        confidence: Confidence::Fact,
        title,
        evidence,
    }
}

pub(super) fn recording_started_event(
    ts_ms: u64,
    anchor: DeviceId,
    interval: Duration,
    backend_list: &str,
    n_devices: usize,
    db_name: &str,
    dangling_start_ms: Option<u64>,
) -> Event {
    let title = match dangling_start_ms {
        Some(_) => "recording started — previous session ended without a stop mark \
                    (crash, kill, or power loss)"
            .to_string(),
        None => format!(
            "recording started — gpuviewer {}",
            env!("CARGO_PKG_VERSION")
        ),
    };
    let devices_word = if n_devices == 1 { "device" } else { "devices" };
    let mut evidence = format!(
        "gpuviewer {}; interval {}; backends: {backend_list} ({n_devices} {devices_word}); \
         db {db_name}",
        env!("CARGO_PKG_VERSION"),
        fmt_dur(interval),
    );
    if let Some(prev) = dangling_start_ms {
        evidence.push_str(&format!(
            "; the previous session's start mark at {} has no matching stop — it died \
             without flushing (crash, kill, or power loss), so where its recording \
             actually ends is unknown and the gap size is unknowable",
            fmt_stamp(prev)
        ));
    }
    Event {
        ts_ms,
        device: anchor,
        kind: EventKind::RecordingStarted,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title,
        evidence,
    }
}

/// Wall-clock time the OS did not run us across one inter-tick gap (wall advance minus
/// monotonic advance) before it is narrated as a suspend. NTP slews, never steps, under
/// normal operation, and a scheduling hiccup shows up in BOTH clocks — so a divergence
/// this large is the host sleeping, or a manual/forward wall-clock step. The narration is
/// `Likely` for exactly that second possibility.
pub const SUSPEND_MIN_MS: u64 = 30_000;

/// The `host_suspended` inference: the machine slept between two ticks. Info — a laptop
/// lid closing is normal life, not a fault — but it must be narrated, because the hole it
/// leaves on the timeline is otherwise indistinguishable from the GPU sitting idle, or
/// from gpuviewer not running.
pub(super) fn host_suspended_event(
    prev_wall_ms: u64,
    now_wall_ms: u64,
    mono_gap: Duration,
    unseen_ms: u64,
    anchor: DeviceId,
) -> Event {
    let unseen = Duration::from_millis(unseen_ms);
    Event {
        ts_ms: now_wall_ms,
        device: anchor,
        kind: EventKind::HostSuspended,
        severity: Severity::Info,
        confidence: Confidence::Likely,
        title: format!(
            "host likely asleep for {} ({}–{}) — nothing was recorded; the gap is the \
             machine suspended, not the GPU idle",
            fmt_dur(unseen),
            fmt_clock(prev_wall_ms),
            fmt_clock(now_wall_ms),
        ),
        evidence: format!(
            "wall clock advanced {} between ticks while the monotonic clock advanced {}; the \
             {} difference is time the OS did not run gpuviewer — a system suspend, or a \
             forward wall-clock step (manual or NTP), which this check cannot tell apart",
            fmt_dur(Duration::from_millis(
                now_wall_ms.saturating_sub(prev_wall_ms)
            )),
            fmt_dur(mono_gap),
            fmt_dur(unseen),
        ),
    }
}

/// The user paused collection with `p`: a deliberate hole, narrated so the timeline's
/// blank stretch carries its cause. Reuses `collector_stall` (it asserts exactly "the
/// recording has a hole") at Info severity — no new wire kind.
pub(super) fn paused_event(paused_at_ms: u64, now_ms: u64, anchor: DeviceId) -> Event {
    let dur = Duration::from_millis(now_ms.saturating_sub(paused_at_ms));
    Event {
        ts_ms: now_ms,
        device: anchor,
        kind: EventKind::CollectorStall,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: format!(
            "collection was paused for {} (since {}) — the recording has a hole there",
            fmt_dur(dur),
            fmt_clock(paused_at_ms)
        ),
        evidence: format!(
            "the user paused collection at {} and resumed at {}; no samples were taken \
             in between",
            fmt_stamp(paused_at_ms),
            fmt_stamp(now_ms)
        ),
    }
}

/// Repeats of the same Xid code on the same device inside this window are folded into a
/// count carried by the next narration.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) const XID_REPEAT_WINDOW_MS: u64 = 60_000;

/// Xid codes NVIDIA documents as fatal to the running context or the device (fallen off
/// the bus, double-bit ECC, uncontained ECC, NVLink failure, GSP timeouts, row-remap
/// failure). Severity is presentation only; the narration quotes the driver either way.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) const XID_CRITICAL: &[u32] = &[48, 64, 74, 79, 95, 119, 120, 154];

/// The `xid_error` fact: the driver's own words, attributed, never reinterpreted.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(super) fn xid_event(
    di: usize,
    id: &DeviceId,
    x: &gpuviewer_core::kmsg::XidRecord,
    folded: u32,
    at_ms: u64,
) -> Event {
    // Lift the optional `pid=…, name=…` prefix out of the description for the title.
    let mut pid = None;
    let mut pname = None;
    let mut rest = x.detail.as_str();
    loop {
        let r = rest.trim_start();
        if let Some(v) = r.strip_prefix("pid=") {
            let (val, tail) = v.split_once(',').unwrap_or((v, ""));
            pid = Some(val.trim().to_string());
            rest = tail;
        } else if let Some(v) = r.strip_prefix("name=") {
            let (val, tail) = v.split_once(',').unwrap_or((v, ""));
            pname = Some(val.trim().to_string());
            rest = tail;
        } else {
            rest = r;
            break;
        }
    }
    let who = match (pname, pid) {
        (Some(n), Some(p)) => format!(" ({n} pid {p})"),
        (None, Some(p)) => format!(" (pid {p})"),
        _ => String::new(),
    };
    let desc = if rest.is_empty() {
        String::new()
    } else {
        format!(": {rest}")
    };
    Event {
        ts_ms: at_ms,
        device: id.clone(),
        kind: EventKind::XidError,
        severity: if XID_CRITICAL.contains(&x.code) {
            Severity::Critical
        } else {
            Severity::Warning
        },
        confidence: Confidence::Fact,
        title: format!("GPU{di} driver reported Xid {}{desc}{who}", x.code),
        evidence: format!(
            "kernel log: {}{}",
            x.raw,
            if folded > 0 {
                format!(
                    " — {folded} earlier repeat{} of this Xid in the previous minute folded",
                    if folded == 1 { "" } else { "s" }
                )
            } else {
                String::new()
            }
        ),
    }
}
