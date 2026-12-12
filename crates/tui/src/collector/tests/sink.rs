//! The --on-event sink: environment, cmd quoting, injection, rate and live caps.

use super::*;

// ---- --on-event sink ----

/// The hook receives the event through the GPV_EVENT_* environment. We echo
/// GPV_EVENT_KIND to a tmpfile through this OS's real shell dispatch (`sh -c` /
/// `cmd /C`) for a synthetic event and read the file back, after waiting for the
/// (detached) child — proving the env wiring, not just spawn.
#[test]
fn event_sink_passes_event_through_environment() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let out = std::env::temp_dir().join(format!(
        "gpuviewer-onevent-test-{}-{n}.txt",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&out);

    // Per-OS hook command: each side must only ever run under its own dispatch (`cmd`
    // expands %VAR%, `sh` expands via printenv). No space before cmd's `>` — cmd's
    // echo would copy a trailing space into the file.
    #[cfg(windows)]
    let cmd = format!("echo %GPV_EVENT_KIND%> \"{}\"", out.display());
    #[cfg(not(windows))]
    let cmd = format!("printenv GPV_EVENT_KIND > \"{}\"", out.display());
    let mut sink = EventSink::new(cmd);
    sink.fire(&Event {
        ts_ms: 42,
        device: DeviceId("0000:01:00.0".into()),
        kind: EventKind::ThrottleStart,
        severity: Severity::Warning,
        confidence: Confidence::Fact,
        title: "t".into(),
        evidence: "e".into(),
    });

    // Wait (bounded) for the detached child to write the file. The budget is ~10s of
    // 10ms polls: Windows CI runners spawn cmd.exe slowly enough that a 2s budget is
    // flake territory, and a real wiring regression must fail THIS assertion (with
    // the diff below), never decay into a timeout that reads as infrastructure noise.
    // The fast path is unchanged — the loop exits on the first poll that sees output.
    let mut got = String::new();
    for _ in 0..1000 {
        if let Ok(s) = std::fs::read_to_string(&out) {
            if !s.trim().is_empty() {
                got = s;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let _ = std::fs::remove_file(&out);
    assert_eq!(
        got.trim(),
        "throttle_start",
        "the hook must see the event kind as the wire token in GPV_EVENT_KIND"
    );
}

/// Break-it: `--interval 18446744073709551615` (or a config.toml `interval_ms` that
/// large) panicked the collector at startup — the first narration formatted the
/// interval and `ms + 500` overflowed. Durations at every edge must format.
#[test]
fn fmt_dur_survives_the_u64_edge() {
    assert_eq!(fmt_dur(Duration::from_millis(1_234)), "1.2s");
    assert_eq!(fmt_dur(Duration::from_millis(200_000)), "3m 20s");
    let huge = fmt_dur(Duration::from_millis(u64::MAX));
    assert!(huge.ends_with('s') && huge.contains('m'), "{huge}");
    let _ = fmt_dur(Duration::MAX);
    let _ = fmt_dur(stall_threshold(Duration::from_millis(u64::MAX)));
}

/// A local user can name a process `x & calc`; its name lands in event titles. On
/// Windows the hook sees a value with every cmd metacharacter removed.
#[test]
fn cmd_safe_neutralizes_cmd_metacharacters() {
    let hostile = "evil&calc|x>out<in^%PATH%!v!(a)\"q\"\r\nnext";
    let safe = cmd_safe(hostile);
    for c in ['&', '|', '<', '>', '^', '%', '!', '(', ')', '"', '\r', '\n'] {
        assert!(!safe.contains(c), "{c:?} survived in {safe:?}");
    }
    assert!(safe.starts_with("evilcalc") && safe.contains("PATH") && safe.contains("'q'"));
    assert_eq!(
        cmd_safe("python (pid 4521) attached to GPU0"),
        "python pid 4521 attached to GPU0"
    );
}

/// End to end on the real shell: a title carrying a command-chaining payload is
/// handed to the hook, which echoes it. The payload must never run (no marker file)
/// and the hook must still receive the exact event as JSON on stdin.
#[test]
fn on_event_hook_cannot_be_injected_through_a_process_name() {
    let dir = std::env::temp_dir().join(format!("gpv-inject-{}-{}", std::process::id(), now_ms()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out.txt");
    let stdin_copy = dir.join("stdin.json");
    let pwned = dir.join("pwned");
    #[cfg(windows)]
    let (cmd, payload) = (
        format!(
            "echo %GPV_EVENT_TITLE%> \"{}\" & more > \"{}\"",
            out.display(),
            stdin_copy.display()
        ),
        format!("evil & echo x > \"{}\" & rem", pwned.display()),
    );
    #[cfg(not(windows))]
    let (cmd, payload) = (
        format!(
            "echo \"$GPV_EVENT_TITLE\" > \"{}\"; cat > \"{}\"",
            out.display(),
            stdin_copy.display()
        ),
        format!(
            "evil; touch \"{}\"; $(touch \"{}\")",
            pwned.display(),
            pwned.display()
        ),
    );
    let mut sink = EventSink::new(cmd);
    let ev = Event {
        ts_ms: 7,
        device: DeviceId("0000:01:00.0".into()),
        kind: EventKind::ProcessAttached,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: payload.clone(),
        evidence: "e".into(),
    };
    sink.fire(&ev);
    sink.wait_all();
    let mut got = String::new();
    for _ in 0..500 {
        got = std::fs::read_to_string(&stdin_copy).unwrap_or_default();
        if !got.trim().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!pwned.exists(), "the payload in a process name executed");
    assert!(std::fs::read_to_string(&out).unwrap().contains("evil"));
    let parsed: Event = serde_json::from_str(got.trim()).expect("event JSON on stdin");
    assert_eq!(
        parsed.title, payload,
        "stdin carries the exact, unsanitized event"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn event_sink_rate_caps_spawns_per_minute() {
    let mut sink = EventSink::new("true".into());
    let ev = Event {
        ts_ms: 1,
        device: DeviceId("d".into()),
        kind: EventKind::ProcessExited,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: "t".into(),
        evidence: "e".into(),
    };
    // Fire well past the cap; the window must never exceed SINK_MAX_PER_MIN. Each hook
    // is waited out before the next fire so the separate live-children cap never
    // engages here — this test is about the per-minute spawn cap alone.
    for _ in 0..(SINK_MAX_PER_MIN + 25) {
        sink.fire(&ev);
        sink.wait_all();
    }
    assert_eq!(
        sink.window.len(),
        SINK_MAX_PER_MIN,
        "spawns within the minute must be capped"
    );
    assert!(
        sink.warned,
        "exceeding the cap must set the one-time warning"
    );
}

/// A hook that never exits must not accumulate: the live-children cap holds new
/// spawns at [`SINK_MAX_LIVE`] and warns, instead of growing one zombie per event.
#[cfg(unix)]
#[test]
fn event_sink_caps_live_hooks_that_never_exit() {
    let mut sink = EventSink::new("sleep 30".into());
    let ev = Event {
        ts_ms: 1,
        device: DeviceId("d".into()),
        kind: EventKind::ProcessExited,
        severity: Severity::Info,
        confidence: Confidence::Fact,
        title: "t".into(),
        evidence: "e".into(),
    };
    for _ in 0..(SINK_MAX_LIVE + 10) {
        sink.fire(&ev);
    }
    assert_eq!(sink.live(), SINK_MAX_LIVE, "survivors are capped");
    assert!(sink.warned, "hitting the live cap warns");
    sink.kill_all();
}
