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

/// The tray's recorder said it stopped: its `recording_stopped` mark arrived on the
/// tray's own stream at `at_ms` (the mark's own time). Rows keep looking "fresh" for up
/// to ~90 s after a recorder stops (the 10 s buckets land when they close), so without
/// this the pill kept saying "Recording · 1m kept" — and the rail "keeps recording in the
/// tray" — for two minutes after the tray had quit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrayStop {
    pub at_ms: u64,
}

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

    /// Re-probe whether a gpuviewer-tray runs (its instance lock is held).
    pub fn probe_tray(&mut self) {
        if let Some(l) = &self.tray_lock {
            self.tray_state = Some(crate::trayctl::probe(l));
        }
    }

    /// A tray is recording in the background although this window was told to record
    /// itself: the settings text and the rail note must say so.
    pub fn tray_running(&self) -> bool {
        matches!(
            self.tray_state,
            Some(crate::trayctl::TrayState::Running { .. })
        )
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
        // The tray's instance lock is FREE (a definite probe, not "unknown"): no
        // gpuviewer-tray runs, so rows whose holder note names it are a recording that
        // has ended, however fresh they still look.
        let tray_gone = matches!(self.tray_state, Some(crate::trayctl::TrayState::NotRunning));
        let tray_rows = holder.as_deref() == Some(gpuviewer_history::store::TRAY_RECORDER);
        let stopped = self.tray_stop_open(span);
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
            // The tray's own stop mark outranks the freshness window below.
            (true, _) if stopped.is_some() => {
                let at = stopped.unwrap_or_default();
                RecStatus::Off(if tray_gone {
                    format!(
                        "recording stopped at {} (gpuviewer-tray exited)",
                        crate::fmt::clock(at)
                    )
                } else {
                    format!(
                        "recording stopped at {} (gpuviewer-tray's recorder stopped: paused, \
                         or the tray is quitting)",
                        crate::fmt::clock(at)
                    )
                })
            }
            // The 10s buckets land when they close: fresh = within ~90 s.
            (true, Some((a, b))) if fresh(b) && !(tray_gone && tray_rows) => RecStatus::Recording {
                kept_ms: now.saturating_sub(a),
                holder,
            },
            (true, _) if self.recorder_starting().is_some() => {
                RecStatus::Starting(self.recorder_starting().unwrap_or_default())
            }
            // Fresh rows, but the tray that wrote them is gone (it exited without a stop
            // mark reaching this window: a crash, or our stream had already ended).
            (true, Some((_, b))) if fresh(b) => RecStatus::Off(format!(
                "gpuviewer-tray is not running — last recorded at {}",
                crate::fmt::clock(b.min(now))
            )),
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

    /// The tray's stop mark, while nothing newer says a recorder runs again: a 10 s
    /// bucket that STARTS after the mark (the stopped recorder's tail bucket starts at or
    /// before it), a later `recording_started` on our stream, or a lock-holder note
    /// written after it (a new recorder won the lock). `span` = [`Db::span`] (its end is
    /// the newest bucket's END, so the start is one 10 s width earlier).
    pub fn tray_stop_open(&self, span: Option<(u64, u64)>) -> Option<u64> {
        let at = self.tray_stop?.at_ms;
        let newer_rows = span.is_some_and(|(_, b)| {
            b.saturating_sub(gpuviewer_history::Tier::TenSec.width_ms()) > at
        });
        let restarted = self.model.child_recording == ChildRecording::Recording
            && self.model.recording_started_ms.is_some_and(|t| t > at);
        let new_holder = self
            .db_path
            .as_deref()
            .and_then(gpuviewer_history::store::lock_holder_since)
            .and_then(|(_, t)| t.duration_since(std::time::UNIX_EPOCH).ok())
            .is_some_and(|d| d.as_millis() as u64 > at);
        (!newer_rows && !restarted && !new_holder).then_some(at)
    }

    /// The live feed delivered a recording session mark. From the tray's stream, while
    /// the tray is this window's recorder, a `recording_stopped` is authoritative: the
    /// pill and the rail note stop claiming a recording at once, and the tray is
    /// re-probed so the wording can say whether it exited.
    pub(super) fn on_recording_mark(&mut self, kind: gpuviewer_core::EventKind, ts_ms: u64) {
        let via_tray = matches!(
            self.live_source,
            Some(crate::livesource::LiveSource::Tray { .. })
        );
        if kind == gpuviewer_core::EventKind::RecordingStopped
            && via_tray
            && self.tray_owns_recording()
        {
            self.tray_stop = Some(TrayStop { at_ms: ts_ms });
            self.probe_tray();
        }
        self.refresh_rec_status();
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
        // Our launch's answer counts only while no probe has since found the tray's lock
        // free: a tray that started and then exited must not keep crediting its note.
        let tray_up = self.tray_running()
            || (matches!(
                self.tray,
                Some(TrayLaunch::Started | TrayLaunch::AlreadyRunning)
            ) && !matches!(self.tray_state, Some(crate::trayctl::TrayState::NotRunning)));
        let (holder, at) = self
            .db_path
            .as_deref()
            .and_then(gpuviewer_history::store::lock_holder_since)?;
        let at_ms = at
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64)?;
        // A note older than the tray's stop mark is the stopped recorder's own.
        let after_stop = self.tray_stop.is_none_or(|s| at_ms > s.at_ms);
        (tray_up
            && holder == gpuviewer_history::store::TRAY_RECORDER
            && recent(at_ms)
            && after_stop)
            .then(|| {
                format!(
                    "gpuviewer-tray took the recording lock at {}; its first 10 s bucket \
                     lands within about 10 s.",
                    crate::fmt::day_clock(at_ms)
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::livesource::LiveSource;
    use crate::snapshots::{has_text, simulator, SNAP_SIZE};
    use gpuviewer_core::{Confidence, Severity};

    const TRAY_RECORDS: &str = "keeps recording in the tray";

    fn mark(kind: EventKind, ts_ms: u64) -> Message {
        Message::Feed(Feed::Line(Line::Event(Box::new(Event {
            ts_ms,
            device: DeviceId("host".into()),
            kind,
            severity: Severity::Info,
            confidence: Confidence::Fact,
            title: format!("{kind:?}"),
            evidence: "test".into(),
        }))))
    }

    fn tray_source() -> Message {
        Message::Feed(Feed::Source(LiveSource::Tray {
            pid: Some(7),
            interval_ms: None,
        }))
    }

    fn own_source() -> Message {
        Message::Feed(Feed::Source(LiveSource::Own {
            why: "gpuviewer-tray is not running".into(),
        }))
    }

    /// The holder note the tray's child writes when it wins the lock, dated `at_ms` (the
    /// seeded rows run on a synthetic clock, so the note must too).
    fn tray_note(db: &std::path::Path, at_ms: u64) {
        let note = format!("{}.lock.holder", db.display());
        std::fs::write(&note, "gpuviewer-tray\npid 4242\n").unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&note).unwrap();
        f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(at_ms))
            .unwrap();
    }

    /// A window streaming from the tray (its default), the tray's rows fresh in `db`.
    fn tray_app(db: &std::path::Path, now: u64) -> App {
        let mut app = App::with(
            Options {
                db: Some(db.to_path_buf()),
                mock: true,
                ..Default::default()
            },
            Settings::default(),
        );
        assert!(app.tray_owns_recording());
        app.fixed_now = Some(now);
        app.child = ChildState::Detached;
        app.tray = Some(TrayLaunch::Started);
        app
    }

    fn assert_not_claimed(app: &App, ctx: &str) {
        assert!(
            !matches!(
                app.rec,
                RecStatus::Recording { .. } | RecStatus::Starting(_)
            ),
            "{ctx}: the pill still claims a recording: {:?}",
            app.rec
        );
        let note = crate::view::dashboard::recording_note(app);
        assert!(!note.contains(TRAY_RECORDS), "{ctx}: the rail note: {note}");
        let (settings, _) = crate::view::settings::tray_note(app);
        assert!(
            settings.contains("nothing is recording") && !settings.contains("tray records"),
            "{ctx}: the settings note: {settings}"
        );
        let mut sim = simulator(SNAP_SIZE, crate::view::view(app));
        assert!(
            has_text(&mut sim, "Not recording"),
            "{ctx}: the pill on screen"
        );
        assert!(
            !has_text(&mut sim, "Recording ·"),
            "{ctx}: no recording pill"
        );
    }

    /// Checklist cycle 4: the tray quit (SIGTERM) while the window was open. Its stream
    /// said `recording_stopped`, the window fell back to its own `--no-persist`
    /// collector — and the pill kept "Recording · 23s kept" → "1m kept", the rail kept
    /// "Closing this window keeps recording in the tray", for ~2 minutes: the last
    /// 10 s rows stay "fresh" for 90 s. The tray's own stop mark is authoritative.
    #[test]
    fn the_trays_stop_mark_ends_the_recording_claim_at_once() {
        let db = crate::history::tests::scratch("tray-stop-mark");
        let t0 = 1_780_000_000_000u64;
        let stop = t0 + 25_000;
        crate::history::tests::seed(&db, t0, stop, None);
        tray_note(&db, t0);
        let lock = db.with_file_name("tray.lock");
        let held = crate::trayctl::hold(&lock, 4242);
        let mut app = tray_app(&db, stop + 1_000);
        app.tray_lock = Some(lock.clone());
        app.probe_tray();
        let _ = app.update(tray_source());
        let _ = app.update(mark(EventKind::RecordingStarted, t0));
        app.refresh_rec_status();
        assert!(
            matches!(&app.rec, RecStatus::Recording { .. }),
            "before: {:?}",
            app.rec
        );
        assert!(crate::view::dashboard::recording_note(&app).contains(TRAY_RECORDS));

        // The tray quits: its stop mark arrives while its process still holds the lock.
        let _ = app.update(mark(EventKind::RecordingStopped, stop));
        assert!(
            matches!(&app.rec, RecStatus::Off(m) if m.contains("recording stopped at")
                && m.contains("recorder stopped")),
            "{:?}",
            app.rec
        );
        assert_not_claimed(&app, "stop mark");
        // …then its process exits and the stream ends: this window falls back to its
        // own (no-persist) collector, and the wording says the tray exited.
        drop(held);
        let _ = app.update(own_source());
        assert!(
            matches!(&app.rec, RecStatus::Off(m) if m.contains("gpuviewer-tray exited")),
            "{:?}",
            app.rec
        );
        assert_not_claimed(&app, "own child");
        assert!(crate::view::dashboard::recording_note(&app).starts_with("Nothing is recording"));
        // Every later poll inside the old freshness window agrees.
        for dt in [5_000, 25_000, 50_000, 85_000] {
            app.fixed_now = Some(stop + dt);
            app.probe_tray();
            app.refresh_rec_status();
            assert_not_claimed(&app, &format!("+{dt} ms"));
        }

        // A recorder that starts again is credited again: its recording_started on the
        // stream (the tray restarted, or resumed from pause)…
        let mut again = tray_app(&db, stop + 30_000);
        let _ = again.update(tray_source());
        let _ = again.update(mark(EventKind::RecordingStopped, stop));
        assert_not_claimed(&again, "stopped");
        let _ = again.update(mark(EventKind::RecordingStarted, stop + 29_000));
        assert!(
            matches!(
                &again.rec,
                RecStatus::Recording { .. } | RecStatus::Starting(_)
            ),
            "restarted: {:?}",
            again.rec
        );
        // …or rows from a bucket that starts after the mark.
        let mut rows = tray_app(&db, stop + 60_000);
        let _ = rows.update(tray_source());
        let _ = rows.update(mark(EventKind::RecordingStopped, stop));
        assert_not_claimed(&rows, "stopped");
        crate::history::tests::seed(&db, stop + 30_000, stop + 55_000, None);
        tray_note(&db, stop + 30_000);
        rows.refresh_rec_status();
        assert!(
            matches!(&rows.rec, RecStatus::Recording { .. }),
            "new rows: {:?}",
            rows.rec
        );
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }

    /// The same, without a stop mark reaching this window (the tray was killed, or our
    /// stream had already ended): the stream ends, the tray's lock is free, and rows
    /// whose holder note names the tray are an ended recording however fresh they look.
    #[test]
    fn a_tray_that_is_gone_is_not_credited_with_fresh_rows() {
        let db = crate::history::tests::scratch("tray-gone");
        let t0 = 1_780_000_000_000u64;
        let end = t0 + 25_000;
        crate::history::tests::seed(&db, t0, end, None);
        tray_note(&db, t0);
        let lock = db.with_file_name("tray.lock");
        let held = crate::trayctl::hold(&lock, 4242);
        let mut app = tray_app(&db, end + 1_000);
        app.tray_lock = Some(lock.clone());
        app.probe_tray();
        let _ = app.update(tray_source());
        app.refresh_rec_status();
        assert!(
            matches!(&app.rec, RecStatus::Recording { .. }),
            "{:?}",
            app.rec
        );
        drop(held);
        let _ = app.update(own_source());
        assert!(
            matches!(&app.rec, RecStatus::Off(m) if m.contains("not running")),
            "{:?}",
            app.rec
        );
        assert_not_claimed(&app, "tray gone");
        // A TUI that holds the lock and writes the rows is still named as the recorder.
        let note = format!("{}.lock.holder", db.display());
        std::fs::write(&note, "gpuviewer\npid 99\n").unwrap();
        app.refresh_rec_status();
        assert!(
            matches!(&app.rec, RecStatus::Recording { holder: Some(h), .. } if h == "gpuviewer"),
            "{:?}",
            app.rec
        );
        let _ = std::fs::remove_dir_all(db.parent().unwrap());
    }
}
