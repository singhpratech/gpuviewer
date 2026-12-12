//! `--on-event`: one shell hook per event with `GPV_EVENT_*` env vars, rate-capped.

use super::*;

/// Fire-and-forget runner for the `--on-event` shell command. Each emitted event spawns the
/// platform shell (`sh -c CMD`; `cmd /C CMD` on Windows) with the event surfaced through
/// `GPV_EVENT_*` environment variables; the child is reaped lazily (a `try_wait` sweep on
/// the next fire) so a slow hook never blocks a tick.
///
/// Rate-capped at [`SINK_MAX_PER_MIN`] spawns per rolling minute: a throttle-flapping GPU can
/// produce a burst of events, and an unbounded fan-out of curl/notify-send processes would be
/// its own denial of service. Beyond the cap, events are dropped with a one-time warning per
/// minute.
pub struct EventSink {
    pub(super) cmd: String,
    /// Live children awaiting reap, with their spawn instant; swept (non-blocking) on each
    /// fire, and killed once they outlive [`SINK_HOOK_TIMEOUT`].
    pub(super) children: Vec<(Child, Instant)>,
    /// Spawn timestamps inside the current rolling 60s window.
    pub(super) window: Vec<Instant>,
    /// Whether the "rate cap hit" warning was already printed in the current over-cap burst.
    pub(super) warned: bool,
}

/// An event string made inert for `cmd.exe`: every character cmd treats specially when a
/// `%VAR%` expansion lands on its command line (`& | < > ^ % ! ( ) "` and line breaks) is
/// removed, a double quote becomes a single one. What remains reads the same ("python
/// pid 4521 attached") but cannot chain, redirect, or re-expand. Pure, so it is tested on
/// every OS even though only the Windows hook path applies it.
pub fn cmd_safe(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '&' | '|' | '<' | '>' | '^' | '%' | '!' | '(' | ')' => None,
            '"' => Some('\''),
            c if c.is_control() => Some(' '),
            c => Some(c),
        })
        .collect()
}

/// At most this many `--on-event` spawns per rolling minute.
pub(super) const SINK_MAX_PER_MIN: usize = 60;

/// At most this many hooks alive at once. The per-minute cap bounds spawns, not
/// survivors: a hook that never exits (a `curl` against a dead host with no timeout, a
/// `read` waiting on a tty) used to accumulate one live child per event — up to ~86k a
/// day. Beyond this many, new events are dropped (with a warning) until some exit.
pub(super) const SINK_MAX_LIVE: usize = 16;

/// A hook still running after this long is killed and reaped. Hooks are notifications;
/// one that runs for a minute is wedged, and leaving it would pin the live-children cap.
pub(super) const SINK_HOOK_TIMEOUT: Duration = Duration::from_secs(60);

impl EventSink {
    pub fn new(cmd: String) -> Self {
        Self {
            cmd,
            children: Vec::new(),
            window: Vec::new(),
            warned: false,
        }
    }

    /// Spawn the hook for one event, unless the per-minute cap is exceeded.
    pub fn fire(&mut self, event: &Event) {
        self.reap();

        let now = Instant::now();
        self.window
            .retain(|t| now.duration_since(*t) < Duration::from_secs(60));
        if self.children.len() >= SINK_MAX_LIVE {
            if !self.warned {
                self.warned = true;
                eprintln!(
                    "gpuviewer: --on-event has {SINK_MAX_LIVE} hooks still running — dropping \
                     event hooks until some exit (hooks are killed after {}s)",
                    SINK_HOOK_TIMEOUT.as_secs()
                );
            }
            return;
        }
        if self.window.len() >= SINK_MAX_PER_MIN {
            if !self.warned {
                self.warned = true;
                eprintln!(
                    "gpuviewer: --on-event rate cap ({SINK_MAX_PER_MIN}/min) hit — dropping \
                     further event hooks this minute"
                );
            }
            return;
        }
        self.warned = false;

        let json = serde_json::to_string(event).unwrap_or_default();
        // The hook runs through the OS's native shell. WHY a dedicated Windows branch
        // instead of `sh` everywhere: Git-for-Windows drops an sh.exe onto the PATH of CI
        // runners and many dev boxes, so a Unix-only dispatch would pass CI green and then
        // fail on exactly the user machines that have no sh at all.
        //
        // WHY raw_arg instead of args(["/C", ..]): std's argument quoting targets
        // CommandLineToArgvW, but cmd.exe parses its line with its own rules. A hook
        // command containing spaces gets wrapped in quotes with its inner quotes
        // backslash-escaped — cmd understands neither, so e.g. a quoted redirect target
        // decays into a broken path (the first Windows CI run failed exactly there).
        // raw_arg hands the user's command to cmd verbatim, as if typed after `cmd /C `.
        #[cfg(windows)]
        let mut command = {
            use std::os::windows::process::CommandExt;
            let mut c = Command::new("cmd");
            c.arg("/C");
            c.raw_arg(&self.cmd);
            c
        };
        #[cfg(not(windows))]
        let mut command = {
            let mut c = Command::new("sh");
            c.args(["-c", &self.cmd]);
            c
        };
        // Event text is attacker-influenced: titles carry PROCESS NAMES, and any local
        // user can name a process `x & calc`. Under `cmd /C`, `%GPV_EVENT_TITLE%` is
        // expanded into the command line BEFORE cmd parses it, so a raw title would be
        // executed. On Windows every text value is therefore stripped of cmd's
        // metacharacters ([`cmd_safe`]), and the exact event is offered only where no
        // shell parses it: as JSON on the hook's stdin. (`sh -c "$VAR"` never re-parses
        // a variable's value, so Unix keeps the exact strings and GPV_EVENT_JSON.)
        let text = |s: &str| -> String {
            if cfg!(windows) {
                cmd_safe(s)
            } else {
                s.to_string()
            }
        };
        command
            .env("GPV_EVENT_KIND", env_token(event.kind))
            .env("GPV_EVENT_SEVERITY", env_token(event.severity))
            .env("GPV_EVENT_CONFIDENCE", env_token(event.confidence))
            .env("GPV_EVENT_TITLE", text(&event.title))
            .env("GPV_EVENT_EVIDENCE", text(&event.evidence))
            .env("GPV_EVENT_DEVICE", text(&event.device.0))
            .env("GPV_EVENT_TS_MS", event.ts_ms.to_string());
        if !cfg!(windows) {
            command.env("GPV_EVENT_JSON", &json);
        }
        // stdin carries the event as one JSON line — and is never the TUI's terminal: an
        // inherited tty stdin let a hook (`read`, an ssh prompt) steal keystrokes.
        command.stdin(std::process::Stdio::piped());
        match command.spawn() {
            Ok(mut child) => {
                if let Some(mut stdin) = child.stdin.take() {
                    // Off-thread: a hook that never reads must not block the collector
                    // once the pipe buffer is full. EPIPE from a hook that exited without
                    // reading is expected and ignored.
                    let line = format!("{json}\n");
                    std::thread::spawn(move || {
                        use std::io::Write;
                        let _ = stdin.write_all(line.as_bytes());
                    });
                }
                self.window.push(now);
                self.children.push((child, now));
            }
            Err(e) => eprintln!("gpuviewer: --on-event spawn failed: {e}"),
        }
    }

    /// Reap any finished children without blocking — a hook that is still running stays in the
    /// list and is checked again next time, unless it outlived [`SINK_HOOK_TIMEOUT`], in which
    /// case it is killed and reaped now.
    pub(super) fn reap(&mut self) {
        let now = Instant::now();
        self.children.retain_mut(|(c, spawned)| {
            if matches!(c.try_wait(), Ok(Some(_))) {
                return false;
            }
            if now.duration_since(*spawned) >= SINK_HOOK_TIMEOUT {
                let _ = c.kill();
                let _ = c.wait();
                return false;
            }
            true
        });
    }

    /// Hooks currently alive (test visibility for the live cap; the never-exiting-hook
    /// fixture is `sleep`, so unix-only).
    #[cfg(all(test, unix))]
    pub(super) fn live(&self) -> usize {
        self.children.len()
    }

    /// Block until every live hook has exited (tests only).
    #[cfg(test)]
    pub(super) fn wait_all(&mut self) {
        for (c, _) in &mut self.children {
            let _ = c.wait();
        }
        self.children.clear();
    }

    /// Kill every live hook (tests only — the never-exiting-hook fixture, unix-only).
    #[cfg(all(test, unix))]
    pub(super) fn kill_all(&mut self) {
        for (c, _) in &mut self.children {
            let _ = c.kill();
            let _ = c.wait();
        }
        self.children.clear();
    }
}

impl Drop for EventSink {
    fn drop(&mut self) {
        // Best-effort reap on shutdown; we do not block on a long-running hook.
        self.reap();
    }
}

/// Serialize an enum to its bare wire token (the same `snake_case`/`lowercase` spelling the
/// NDJSON contract uses), for the `GPV_EVENT_*` environment. Infallible for these C-like enums.
pub(super) fn env_token<T: Serialize>(v: T) -> String {
    serde_json::to_string(&v)
        .ok()
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_default()
}

/// Format a duration as a compact human string for narration ("1.2s", "8s", "3m 20s").
pub(super) fn fmt_dur(d: Duration) -> String {
    // Saturating throughout: `--interval 18446744073709551615` reached here on the first
    // tick and `ms + 500` overflowed — the collector panicked at startup (debug) or
    // narrated a wrapped "0s" (release).
    let ms = u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    if ms < 10_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        let s = ms.saturating_add(500) / 1000;
        if s >= 60 {
            format!("{}m {}s", s / 60, s % 60)
        } else {
            format!("{s}s")
        }
    }
}

/// Format a unix-millis instant as a wall HH:MM:SS for the "last good frame at …" narration.
pub(super) fn fmt_clock(ms: u64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "--:--:--".into())
}

/// Date + time of day, for session-boundary narration: a dangling start mark can be days
/// old, where a bare HH:MM:SS would be ambiguous.
pub(super) fn fmt_stamp(ms: u64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| "????-??-?? --:--:--".into())
}
