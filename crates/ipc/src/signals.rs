//! Signal notes: "this user ended pid N (started at S) with SIGTERM at T, from gpuviewer".
//!
//! The process that SENDS a signal (the TUI's `K`, the GUI's process actions) is often not
//! the process that RECORDS what happens next (the tray's collector child, or the GUI's
//! own). Without a note, the recording later shows only "python3 (pid 225273) left GPU0" —
//! the why of an exit gpuviewer itself caused was lost. The sender drops a note here; every
//! collector of the same user reads the notes each tick and the event engine folds a
//! matching one into the `process_exited` narration as a fact.
//!
//! Same privacy rules as the rest of the state directory: the `signals/` directory is
//! private to this user (0700, ours, never a symlink — [`crate::prepare_private_dir`]),
//! notes are opened through [`crate::open_private_file`], and a directory that is not
//! private is never read. A note is tiny and self-describing: the file NAME carries
//! `pid-start-ts` and the content the signal's name, so a reader never parses free text.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::{is_private_dir, open_private_file, prepare_private_dir, Access};

/// Notes older than this are ignored and removed: a process that has not exited ten
/// minutes after the signal is no longer "ended by it" in any useful sense.
pub const NOTE_TTL_MS: u64 = 10 * 60 * 1000;

/// One delivered signal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalNote {
    pub pid: u32,
    /// The start time the row showed (`None` when the row did not know it).
    pub start_ms: Option<u64>,
    /// "SIGINT" / "SIGTERM" / "SIGKILL" / "TerminateProcess".
    pub sig: String,
    /// When it was sent, unix ms.
    pub ts_ms: u64,
}

/// The notes directory inside a state directory.
pub fn dir_in(state_dir: &Path) -> PathBuf {
    state_dir.join("signals")
}

/// A note's file name, `pid-start-ts` (`x` for an unknown start): the reader's only
/// parsed input besides the signal name ([`parse_note_name`] reads it back).
pub fn note_file_name(n: &SignalNote) -> String {
    let start = n
        .start_ms
        .map_or_else(|| "x".to_string(), |s| s.to_string());
    format!("{}-{start}-{}", n.pid, n.ts_ms)
}

/// `(pid, start_ms, ts_ms)` from a note's file name ([`note_file_name`]); `None` for
/// anything else — a name in the notes directory is untrusted text (any local process of
/// this user can create one), so junk is skipped and removed, never guessed at.
pub fn parse_note_name(name: &str) -> Option<(u32, Option<u64>, u64)> {
    let mut it = name.split('-');
    let pid = it.next()?.parse().ok()?;
    let start = match it.next()? {
        "x" => None,
        s => Some(s.parse().ok()?),
    };
    let ts = it.next()?.parse().ok()?;
    it.next().is_none().then_some((pid, start, ts))
}

/// A signal name worth keeping: short, ASCII letters only.
fn valid_sig(s: &str) -> bool {
    (1..=24).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Record a delivered signal in `state_dir`'s notes. Best-effort by design: a note that
/// cannot be written costs the attribution, never the signal.
pub fn record(state_dir: &Path, note: &SignalNote) -> std::io::Result<()> {
    if !valid_sig(&note.sig) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "signal name",
        ));
    }
    let dir = dir_in(state_dir);
    prepare_private_dir(&dir)?;
    let mut f = open_private_file(&dir.join(note_file_name(note)), Access::Replace)?;
    f.write_all(note.sig.as_bytes())
}

/// [`record`] into this user's [`crate::state_dir`], stamped now — what the TUI's `K` and
/// the GUI's process actions call after a signal was delivered. `sig` is the name the
/// notice used ("SIGTERM"; on Windows "TerminateProcess"). Errors are ignored: a lost
/// note costs the attribution, never the signal.
pub fn record_sent(pid: u32, start_ms: Option<u64>, sig: &str) {
    let ts_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let _ = record(
        &crate::state_dir(),
        &SignalNote {
            pid,
            start_ms,
            sig: sig.to_string(),
            ts_ms,
        },
    );
}

/// Every live note in `state_dir` (newer than [`NOTE_TTL_MS`] at `now_ms`); expired ones
/// and junk are removed. A notes directory that is not private to this user is never read.
pub fn read(state_dir: &Path, now_ms: u64) -> Vec<SignalNote> {
    let dir = dir_in(state_dir);
    if !is_private_dir(&dir) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in entries.flatten() {
        let path = e.path();
        let parsed = e.file_name().to_str().and_then(parse_note_name);
        let Some((pid, start_ms, ts_ms)) = parsed else {
            let _ = std::fs::remove_file(&path);
            continue;
        };
        if now_ms.saturating_sub(ts_ms) > NOTE_TTL_MS {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let mut sig = String::new();
        let ok = open_private_file(&path, Access::Read)
            .and_then(|f| f.take(32).read_to_string(&mut sig))
            .is_ok();
        if ok && valid_sig(sig.trim()) {
            out.push(SignalNote {
                pid,
                start_ms,
                sig: sig.trim().to_string(),
                ts_ms,
            });
        }
    }
    out.sort_by_key(|n| n.ts_ms);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "gpv-signals-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ))
    }

    /// The file-name grammar (the `ipc_text` cargo-fuzz target's invariant, fixed-seed
    /// here): what `note_file_name` writes reads back exactly; anything else is `None`.
    #[test]
    fn note_names_round_trip_and_junk_is_none() {
        for (pid, start_ms, ts_ms) in [(1, None, 0), (u32::MAX, Some(u64::MAX), u64::MAX)] {
            let n = SignalNote {
                pid,
                start_ms,
                sig: "SIGTERM".into(),
                ts_ms,
            };
            assert_eq!(
                parse_note_name(&note_file_name(&n)),
                Some((pid, start_ms, ts_ms))
            );
        }
        for junk in [
            "",
            "1-2",
            "1-2-3-4",
            "-1-x-3",
            "4294967296-x-1",
            "1-y-2",
            "1--2",
            "1-x-18446744073709551616",
            " 1-x-2",
        ] {
            assert_eq!(parse_note_name(junk), None, "{junk:?}");
        }
    }

    #[test]
    fn notes_round_trip_expire_and_refuse_junk() {
        let state = scratch();
        let now = 1_700_000_000_000;
        let a = SignalNote {
            pid: 4242,
            start_ms: Some(1_699_999_000_000),
            sig: "SIGTERM".into(),
            ts_ms: now - 1_000,
        };
        let b = SignalNote {
            pid: 7,
            start_ms: None,
            sig: "SIGINT".into(),
            ts_ms: now - 2_000,
        };
        record(&state, &a).unwrap();
        record(&state, &b).unwrap();
        let old = SignalNote {
            ts_ms: now - NOTE_TTL_MS - 1,
            ..a.clone()
        };
        record(&state, &old).unwrap();
        std::fs::write(dir_in(&state).join("garbage"), "x").unwrap();
        assert!(record(
            &state,
            &SignalNote {
                sig: "\u{1b}[2J".into(),
                ..a.clone()
            }
        )
        .is_err());
        assert_eq!(read(&state, now), vec![b, a]);
        // Expired and junk notes are gone from disk.
        assert_eq!(std::fs::read_dir(dir_in(&state)).unwrap().count(), 2);
        std::fs::remove_dir_all(&state).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_notes_directory_is_never_read() {
        use std::os::unix::fs::PermissionsExt;
        let state = scratch();
        let dir = dir_in(&state);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("42-x-1700000000000"), "SIGTERM").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(read(&state, 1_700_000_000_500).is_empty());
        std::fs::remove_dir_all(&state).ok();
    }
}
