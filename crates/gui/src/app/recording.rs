//! Where recording stands: the read-only database handle and the header pill's status,
//! derived from the database itself plus what is known about who should be writing it.

use super::*;

/// Where recording stands, for the header pill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecStatus {
    /// The recording is being written: `kept` = how far back it reaches. `holder` is
    /// the lock holder's own note (`<db>.lock.holder`, e.g. "gpuviewer-tray" or
    /// "gpuviewer") when one is readable — so the pill never credits the tray with a
    /// recording another gpuviewer is writing while the tray's child waits its turn.
    Recording {
        kept_ms: u64,
        holder: Option<String>,
    },
    Paused(String),
    /// The recorder announced itself (its `recording_started` on the live stream, or a
    /// fresh lock-holder note) but its first 10 s bucket has not landed yet.
    Starting(String),
    Off(String),
    Unknown,
}

/// How long a just-started recorder is credited as "Recording · starting" without a
/// fresh row — after that the database's own freshness decides again.
pub const REC_STARTING_GRACE_MS: u64 = 90_000;

impl App {
    pub fn open_db(&mut self) {
        let Some(p) = self.db_path.clone() else {
            self.db_error = Some("no data directory ($HOME unset)".into());
            return;
        };
        match Db::open(&p) {
            Ok(db) => {
                self.db = Some(db);
                self.db_error = None;
            }
            Err(e) => self.db_error = Some(e),
        }
    }

    /// Re-derive the recording status from the database itself (the honest source: what
    /// is actually being written), plus what we know about who should be writing it.
    pub fn refresh_rec_status(&mut self) {
        let now = self.now();
        if self.db.is_none() {
            self.open_db();
        }
        let span = self.db.as_ref().and_then(Db::span);
        let fresh = |b: u64| now.saturating_sub(b) <= 90_000;
        // The holder note is only meaningful while rows are still landing (a note left
        // by a holder that has since exited is stale by construction).
        let holder = match span {
            Some((_, b)) if fresh(b) => self
                .db_path
                .as_deref()
                .and_then(gpuviewer_history::store::lock_holder),
            _ => None,
        };
        self.rec = match (self.tray_owns_recording(), span) {
            (false, _) => match self.model.child_recording {
                ChildRecording::Recording => RecStatus::Recording {
                    kept_ms: span.map_or(0, |(a, _)| now.saturating_sub(a)),
                    holder: None,
                },
                ChildRecording::Degraded => RecStatus::Off("history writes are failing".into()),
                ChildRecording::Stopped => RecStatus::Off("recording stopped".into()),
                // Our child never announced a recording, yet rows are landing and someone
                // holds the lock: it lost the lock to that recorder (e.g. the tray).
                ChildRecording::Unknown => match (span, holder) {
                    (Some((a, _)), Some(h)) => RecStatus::Recording {
                        kept_ms: now.saturating_sub(a),
                        holder: Some(h),
                    },
                    _ => RecStatus::Unknown,
                },
            },
            // The 10s buckets land when they close: fresh = within ~90 s.
            (true, Some((a, b))) if fresh(b) => RecStatus::Recording {
                kept_ms: now.saturating_sub(a),
                holder,
            },
            (true, _) if self.recorder_starting().is_some() => {
                RecStatus::Starting(self.recorder_starting().unwrap_or_default())
            }
            (true, Some((_, b))) => RecStatus::Off(format!(
                "last recorded {} ago — is gpuviewer-tray running (or paused)?",
                crate::fmt::dur(now.saturating_sub(b))
            )),
            (true, None) => match &self.tray {
                Some(TrayLaunch::NotFound) => {
                    RecStatus::Off("gpuviewer-tray was not found — nothing is recording".into())
                }
                Some(TrayLaunch::Failed(e)) => RecStatus::Off(format!("tray failed: {e}")),
                _ => RecStatus::Paused("starting — no rows recorded yet".into()),
            },
        };
    }

    /// With the tray not recording for this window (`--no-tray` / the setting Off): the
    /// OTHER gpuviewer that holds this database's recording lock and is writing it, while
    /// this window's own collector — which lost the lock — records nothing. `None` when
    /// our child records, or when no other holder is writing fresh rows.
    pub fn foreign_recorder(&self) -> Option<&str> {
        if self.tray_owns_recording() || self.model.child_recording == ChildRecording::Recording {
            return None;
        }
        match &self.rec {
            RecStatus::Recording {
                holder: Some(h), ..
            } => Some(h),
            _ => None,
        }
    }

    /// Why the tray's recorder counts as recording although no fresh row has landed:
    /// the window that follows its start, before the first 10 s bucket closes. `None`
    /// when nothing says a recorder just started.
    pub fn recorder_starting(&self) -> Option<String> {
        let now = self.now();
        let recent = |t: u64| now.saturating_sub(t) <= REC_STARTING_GRACE_MS;
        // The tray's own stream said recording_started (and nothing stopped it since).
        let via_tray = matches!(
            self.live_source,
            Some(crate::livesource::LiveSource::Tray { .. })
        );
        if via_tray && self.model.child_recording == ChildRecording::Recording {
            if let Some(t) = self.model.recording_started_ms.filter(|&t| recent(t)) {
                return Some(format!(
                    "gpuviewer-tray started recording at {}; its first 10 s bucket lands \
                     within about 10 s.",
                    crate::fmt::day_clock(t)
                ));
            }
        }
        // The recorder's lock-holder note, written the moment it won the lock — only
        // while the tray is known to run (a note outlives an exited holder).
        let tray_up = self.tray_running()
            || matches!(
                self.tray,
                Some(TrayLaunch::Started | TrayLaunch::AlreadyRunning)
            );
        let (holder, at) = self
            .db_path
            .as_deref()
            .and_then(gpuviewer_history::store::lock_holder_since)?;
        let at_ms = at
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64)?;
        (tray_up && holder == gpuviewer_history::store::TRAY_RECORDER && recent(at_ms)).then(|| {
            format!(
                "gpuviewer-tray took the recording lock at {}; its first 10 s bucket \
                     lands within about 10 s.",
                crate::fmt::day_clock(at_ms)
            )
        })
    }
}
