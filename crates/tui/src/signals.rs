//! Termination signals → a cooperative shutdown flag.
//!
//! Without this, the recommended always-on setup (`gpuviewer --json` under the shipped
//! systemd user unit) lost its recording tail on every `systemctl stop`: SIGTERM's
//! default action kills the process outright, so the partial 10s/1m buckets and the
//! session's `recording_stopped` mark never reached the store, and the NEXT session
//! narrated a clean stop as an unclean one ("previous session ended uncleanly") — a
//! confidently-wrong fact about the recorder itself. The same held for an SSH session
//! dropping under the TUI (SIGHUP) and Ctrl-C in `--json` mode (SIGINT).
//!
//! Policy: the first signal sets [`requested`]; the live loops poll it at their sleep
//! slices and take the same clean-exit path a `q` or a closed stdout takes (stop mark,
//! tail flush, terminal restored). A LATER signal — at least [`ESCALATE_AFTER`] after the
//! first — while that is still being honoured exits immediately with status 1: a tick
//! wedged inside a hung driver must never make the process unkillable by Ctrl-C.
//!
//! Signals arriving INSIDE that window are the same request, not an escalation. Bursts
//! are ordinary: systemd's default `KillMode=control-group` signals every process in the
//! unit, so a wrapper that also forwards SIGTERM delivers two within microseconds; a
//! supervisor and a terminal can both send SIGHUP on a dropped SSH session. Treating the
//! second of those as "exit NOW" (the previous policy) threw away exactly the recording
//! tail and stop mark this module exists to save — and the next session then narrated
//! the clean stop as a crash.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static FLAG: OnceLock<Arc<AtomicBool>> = OnceLock::new();

/// A further termination signal escalates to an immediate exit only this long after the
/// first. Long enough to coalesce any burst a supervisor produces and to cover a normal
/// clean shutdown (one 100 ms sleep slice + the stop mark + the tail flush); short enough
/// that a human pressing Ctrl-C again at a hung shutdown is obeyed.
pub const ESCALATE_AFTER: Duration = Duration::from_secs(2);

/// Monotonic origin for the handlers' clock (set before any handler is registered).
static ORIGIN: OnceLock<Instant> = OnceLock::new();
/// Millis since [`ORIGIN`] (+1, so 0 means "no signal yet") of the FIRST signal.
static FIRST_SIGNAL_MS: AtomicU64 = AtomicU64::new(0);

/// What a termination signal arriving at `now_ms` (millis since origin, ≥ 1) does, given
/// the first signal's stamp (0 = none yet). Pure, so the coalescing window is unit-tested
/// without delivering real signals.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SignalAction {
    /// The first request: start the clean shutdown.
    RequestShutdown,
    /// Inside the window: the same request again.
    Coalesce,
    /// The clean shutdown has had its chance: exit now.
    ExitNow,
}

pub(crate) fn classify_signal(first_ms: u64, now_ms: u64) -> SignalAction {
    if first_ms == 0 {
        SignalAction::RequestShutdown
    } else if now_ms.saturating_sub(first_ms) >= ESCALATE_AFTER.as_millis() as u64 {
        SignalAction::ExitNow
    } else {
        SignalAction::Coalesce
    }
}

/// Install the handlers once, for the live modes (`--json` and the TUI). Read-only
/// subcommands (`report`, `export`, `view`) keep the default dispositions: they hold no
/// recording, so dying on a signal loses nothing. Failure to register is not fatal — the
/// process simply keeps the default (kill) behaviour, which is what it had before.
pub fn install() {
    let flag = FLAG.get_or_init(|| Arc::new(AtomicBool::new(false)));
    let origin = *ORIGIN.get_or_init(Instant::now);
    #[cfg(unix)]
    let signals: &[i32] = &[
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGHUP,
    ];
    #[cfg(windows)]
    let signals: &[i32] = &[signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT];
    for &sig in signals {
        let flag = Arc::clone(flag);
        // SAFETY: the action only reads the monotonic clock (clock_gettime /
        // QueryPerformanceCounter — async-signal-safe), touches atomics, and on the
        // escalation path issues one write(2) on fd 1 through a never-dropped `File` (no
        // allocation, no locks) before `_exit` — all async-signal-safe.
        let res = unsafe {
            signal_hook::low_level::register(sig, move || {
                let now = u64::try_from(origin.elapsed().as_millis())
                    .unwrap_or(u64::MAX - 1)
                    .saturating_add(1);
                let first = match FIRST_SIGNAL_MS.compare_exchange(
                    0,
                    now,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => 0,
                    Err(first) => first,
                };
                match classify_signal(first, now) {
                    SignalAction::RequestShutdown | SignalAction::Coalesce => {
                        flag.store(true, Ordering::SeqCst)
                    }
                    SignalAction::ExitNow => {
                        // The immediate exit skips the TUI's own restore: hand the
                        // terminal back first (mouse reporting off, main screen, cursor
                        // shown), or the shell keeps receiving mouse escape sequences.
                        #[cfg(unix)]
                        release_terminal_if_dirty();
                        signal_hook::low_level::exit(1);
                    }
                }
            })
        };
        if let Err(e) = res {
            eprintln!("gpuviewer: could not install handler for signal {sig}: {e}");
        }
    }
}

/// Keep `SIGXFSZ` from killing the process. A write past `RLIMIT_FSIZE` (`ulimit -f`, a
/// container's file-size cap) raises it, and its default action terminates with a core
/// dump — the recorder's "a full disk must not kill the live view" promise ended in a
/// crash instead of a `recording_degraded` narration. With a handler installed the write
/// fails with `EFBIG` instead, SQLite reports the error, and the recorder's degraded path
/// runs. Installed for every mode: an export or demo seed past the limit then fails with
/// an error message instead of a core dump. No-op off unix.
pub fn survive_file_size_limit() {
    #[cfg(unix)]
    {
        // SAFETY: an empty action is trivially async-signal-safe.
        let res = unsafe { signal_hook::low_level::register(signal_hook::consts::SIGXFSZ, || {}) };
        if let Err(e) = res {
            eprintln!("gpuviewer: could not install handler for SIGXFSZ: {e}");
        }
    }
}

/// Set while the TUI owns the terminal (raw mode, alternate screen, maybe mouse
/// capture) — the escalation exit only writes to a terminal it dirtied.
static TERMINAL_DIRTY: AtomicBool = AtomicBool::new(false);

pub fn set_terminal_dirty(dirty: bool) {
    TERMINAL_DIRTY.store(dirty, Ordering::Relaxed);
}

/// Mouse reporting off (every mode crossterm's EnableMouseCapture turns on), leave the
/// alternate screen, show the cursor.
#[cfg(unix)]
const TERMINAL_RELEASE: &[u8] =
    b"\x1b[?1006l\x1b[?1015l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1049l\x1b[?25h";

/// Called from a signal handler: loads one atomic and issues one write(2) on fd 1
/// through a never-dropped `File` (no allocation, no locks) — async-signal-safe.
#[cfg(unix)]
fn release_terminal_if_dirty() {
    if TERMINAL_DIRTY.load(Ordering::Relaxed) {
        use std::io::Write;
        use std::os::fd::FromRawFd;
        // SAFETY: fd 1 outlives the process and ManuallyDrop never closes it.
        let out = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(1) });
        let _ = (&*out).write(TERMINAL_RELEASE);
    }
}

/// True once a termination signal arrived. Always false when [`install`] never ran
/// (tests, read-only subcommands).
pub fn requested() -> bool {
    FLAG.get().is_some_and(|f| f.load(Ordering::Relaxed))
}

/// Sleep for `d` in short slices, returning early (`true`) as soon as a shutdown was
/// requested — so a backoff-stretched 10s cadence cannot delay a `systemctl stop` past
/// its TimeoutStopSec.
pub fn sleep_or_shutdown(d: std::time::Duration) -> bool {
    const SLICE: std::time::Duration = std::time::Duration::from_millis(100);
    let deadline = std::time::Instant::now() + d;
    loop {
        if requested() {
            return true;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return false;
        }
        std::thread::sleep((deadline - now).min(SLICE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_of_signals_is_one_shutdown_request() {
        assert_eq!(classify_signal(0, 1), SignalAction::RequestShutdown);
        // 100 signals in one second: every one after the first coalesces.
        for i in 1..100u64 {
            assert_eq!(
                classify_signal(5, 5 + i * 10),
                SignalAction::Coalesce,
                "{i}"
            );
        }
    }

    #[test]
    fn a_signal_after_the_window_escalates_to_exit() {
        let first = 1_000;
        let window = ESCALATE_AFTER.as_millis() as u64;
        assert_eq!(
            classify_signal(first, first + window - 1),
            SignalAction::Coalesce
        );
        assert_eq!(
            classify_signal(first, first + window),
            SignalAction::ExitNow
        );
        assert_eq!(classify_signal(first, u64::MAX), SignalAction::ExitNow);
    }
}
