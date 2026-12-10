//! The live feed: folding NDJSON lines from the tray stream or our own child, and the
//! 1 s → 60 s restart backoff for a child that died.

use super::*;

impl App {
    pub(super) fn on_feed(&mut self, f: Feed) -> Task<Message> {
        // Every live delivery doubles as the heartbeat (the pacer sends a bare Tick only
        // when nothing else came).
        let mut tasks = vec![self.fold_feed(f)];
        tasks.push(self.periodic());
        Task::batch(tasks)
    }

    pub(super) fn fold_feed(&mut self, f: Feed) -> Task<Message> {
        match f {
            Feed::Tick => {}
            Feed::Batch(items) => {
                let paced = items.len() > 1;
                let tasks: Vec<_> = items.into_iter().map(|i| self.fold_feed(i)).collect();
                // After the fold: each frame inside clears the flag as it lands.
                self.paced = paced;
                return Task::batch(tasks);
            }
            Feed::Source(src) => {
                let left_tray = matches!(
                    self.live_source,
                    Some(crate::livesource::LiveSource::Tray { .. })
                ) && !matches!(src, crate::livesource::LiveSource::Tray { .. });
                self.live_source = Some(src);
                // The tray's stream ended (it quit, crashed, or dropped us): ask its lock
                // now, not at the next 10 s poll, so a tray that is gone stops being
                // credited with the recording at once.
                if left_tray {
                    self.probe_tray();
                }
                self.refresh_rec_status();
            }
            Feed::Started { pid } => {
                self.child = ChildState::Running(pid);
                self.child_restart.started_ms = Some(self.now());
            }
            Feed::Line(Line::Frame(fr)) => {
                self.paced = false;
                let first = self.model.frames == 0;
                self.model.fold_frame(*fr);
                if first {
                    self.refresh_rec_status();
                }
                // The recording behind the live window loads as soon as there is a device
                // to load it for: the periodic poll may have run (and found no devices)
                // just before, and would otherwise retry only 10 s later — drawing the
                // recorded history as "not recorded" hatching until then.
                if self.screen == Screen::Live && self.range_cache_stale_device() {
                    self.refresh_range(false);
                }
            }
            Feed::Line(Line::Event(e)) => {
                use gpuviewer_core::EventKind as K;
                let rec = matches!(
                    e.kind,
                    K::RecordingStarted | K::RecordingStopped | K::RecordingDegraded
                )
                .then_some((e.kind, e.ts_ms));
                self.model.fold_event(*e);
                // The recording pill follows the recorder's own session marks at once
                // (the database only shows a new session once its first bucket lands,
                // and a stopped one keeps looking fresh for ~90 s).
                if let Some((kind, ts)) = rec {
                    self.on_recording_mark(kind, ts);
                }
            }
            Feed::Line(Line::Ignored) => {}
            Feed::Note(n) => {
                // A launch warning (a backend that failed, a GPU it could not open) is
                // raised as a toast: the notes are shown only while waiting for a first
                // frame, and a faulted GPU missing from a running dashboard said nothing.
                if gpuviewer_core::is_launch_warning(&n) {
                    let msg = n.strip_prefix("gpuviewer: ").unwrap_or(&n);
                    self.toast = Some((
                        gpuviewer_core::printable(msg).into_owned(),
                        true,
                        self.now(),
                    ));
                }
                self.notes.push(n);
                if self.notes.len() > 8 {
                    self.notes.remove(0);
                }
            }
            Feed::Exited(m) => {
                self.child = ChildState::Exited(m);
                return self.schedule_child_restart();
            }
            Feed::Failed(m) => {
                self.child = ChildState::Failed(m);
                return self.schedule_child_restart();
            }
        }
        Task::none()
    }

    /// Arm the restart of a dead live child after the current backoff (see
    /// [`ChildRestart`]), then double the backoff — unless the child ran long enough to
    /// count as healthy, which resets it first.
    pub(super) fn schedule_child_restart(&mut self) -> Task<Message> {
        let now = self.now();
        let r = &mut self.child_restart;
        if r.started_ms
            .take()
            .is_some_and(|s| now.saturating_sub(s) >= CHILD_HEALTHY_RUN_MS)
        {
            r.backoff_ms = CHILD_RESTART_MIN_MS;
        }
        let delay = r.backoff_ms;
        r.backoff_ms = (r.backoff_ms * 2).min(CHILD_RESTART_MAX_MS);
        r.due_ms = Some(now + delay);
        let g = r.generation;
        Task::perform(
            procs::blocking(move || {
                std::thread::sleep(std::time::Duration::from_millis(delay));
                Ok(())
            }),
            move |_: Result<(), String>| Message::RestartChild(g),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checklist 3.1/5.4: a GPU the collector could not open (NVML handle error 999) is
    /// named on the child's stderr at launch; with frames already flowing the notes are
    /// never shown, so the GUI said nothing. A launch warning is a toast; other stderr
    /// chatter is not.
    #[test]
    fn a_launch_warning_from_the_child_is_raised_as_a_toast() {
        let mut app = crate::polish_tests::fresh_app();
        let _ = app.update(Message::Feed(Feed::Note(
            "gpuviewer: recording to history.db".into(),
        )));
        assert!(app.toast.is_none(), "ordinary stderr stays in the notes");
        let line = "gpuviewer: nvidia backend skipped: unavailable: NVML counts 1 NVIDIA GPU \
                    but could not open it (index 0: Unknown Error (NVML_ERROR_UNKNOWN = 999))";
        let _ = app.update(Message::Feed(Feed::Note(line.into())));
        let (msg, err, _) = app.toast.as_ref().expect("a toast");
        assert!(*err, "shown as an error");
        assert!(msg.starts_with("nvidia backend skipped") && msg.contains("Unknown Error"));
        assert_eq!(app.notes.len(), 2, "still kept in the notes");
    }
}
