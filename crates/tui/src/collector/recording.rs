//! Which recording a session reads and who records it: the read-only history a
//! `--no-persist` session may replay, and the recording lock's holder.

use std::path::{Path, PathBuf};

use gpuviewer_history::{DataSource, SqliteStore};

/// The recording a `--no-persist` session may replay: `explicit` (`--db`) else the
/// default file for the session's flavor — only when it exists, opens read-only, and
/// holds THIS session's kind of data. A mock session must never replay real history
/// under its "(mock data)" label (nor the reverse), so the file's data-source stamp must
/// match; an unstamped (pre-marker) file qualifies only as the default file, whose
/// name encodes its flavor.
pub fn existing_history(explicit: Option<&Path>, mock: bool) -> Option<PathBuf> {
    let path = match explicit {
        Some(p) => p.to_path_buf(),
        None => SqliteStore::default_path(mock).ok()?,
    };
    if !path.is_file() {
        return None;
    }
    let want = if mock {
        DataSource::Mock
    } else {
        DataSource::Real
    };
    match SqliteStore::open_readonly(&path).ok()?.data_source() {
        Ok(Some(s)) if s == want => Some(path),
        Ok(None) if explicit.is_none() => Some(path),
        _ => None,
    }
}

/// The holder label of whoever holds the recording lock on `db` (its note, else plain
/// "gpuviewer" — a holder that predates the note is still some gpuviewer).
pub fn recorder_label(db: &Path) -> String {
    gpuviewer_history::store::lock_holder(db).unwrap_or_else(|| "gpuviewer".into())
}

/// The clean tray handoff, said out loud: when the lock on `db` belongs to
/// gpuviewer-tray's recorder, this session does not compete for it — it runs live-only
/// and replays the tray's recording. `None` when the holder is anyone else.
pub fn tray_handoff_note(db: &Path) -> Option<String> {
    (gpuviewer_history::store::lock_holder(db).as_deref()
        == Some(gpuviewer_history::store::TRAY_RECORDER))
    .then(|| {
        format!(
            "recording is handled by gpuviewer-tray (it holds {}) — this session runs \
             live-only and its replay reads the tray's recording",
            db.display()
        )
    })
}
