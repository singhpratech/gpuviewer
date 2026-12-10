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
                self.live_source = Some(src);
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
                );
                self.model.fold_event(*e);
                // The recording pill follows the recorder's own session marks at once
                // (the database only shows a new session once its first bucket lands).
                if rec {
                    self.refresh_rec_status();
                }
            }
            Feed::Line(Line::Ignored) => {}
            Feed::Note(n) => {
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
