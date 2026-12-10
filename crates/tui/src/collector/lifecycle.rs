//! The Engine's guarded tick, panic accounting and the shutdown path (flush, writer
//! drain, the `recording_stopped` mark).

use super::*;

impl Engine {
    /// [`Engine::tick`] behind a panic firewall — the fix for the audit's tick-panic
    /// frozen-UI hole (docs/research/06-production-platform-deepdive.md §1.3): a panic
    /// anywhere in a tick (a backend parsing edge case, an arithmetic overflow in a
    /// decoder) used to kill the collector thread while the TUI kept rendering the last
    /// `Shared` snapshot forever — stale data masquerading as live, the worst possible
    /// failure for a product whose thesis is honest recording.
    ///
    /// Policy: drop the panicked tick, narrate it as a `CollectorStall` FACT (that kind
    /// asserts exactly "the recording has a hole"), and keep collecting — a one-off panic
    /// is the same per-tick weather as `NVML_ERROR_NOT_SUPPORTED` or a blocked probe, and
    /// losing the whole flight recording to one bad frame would contradict the product.
    /// [`MAX_CONSECUTIVE_PANICS`] panics in a row mean the fault is deterministic, not
    /// weather: the outcome turns `fatal` and the caller must stop, loudly. Any clean
    /// tick resets the count.
    pub fn tick_guarded(&mut self) -> TickOutcome {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.tick())) {
            Ok(frame) => {
                self.consecutive_panics = 0;
                TickOutcome::Frame(frame)
            }
            Err(payload) => {
                self.consecutive_panics += 1;
                let summary = panic_summary(payload.as_ref());
                let fatal = self.consecutive_panics >= MAX_CONSECUTIVE_PANICS;
                // The default panic hook already printed the thread/location line at
                // unwind time; this adds the collector's own framing. Either way the
                // payload reaches stderr — a swallowed panic message would be its own
                // honesty bug.
                eprintln!(
                    "gpuviewer: collector tick panicked ({}/{MAX_CONSECUTIVE_PANICS} \
                     consecutive): {summary} (run with RUST_BACKTRACE=1 for a backtrace)",
                    self.consecutive_panics
                );
                let event = self.panic_event(&summary, fatal);
                // Record the fact while the recorder is still reachable — behind its own
                // firewall: if the panic originated inside the recorder fold or the sink,
                // recording the narration would panic again, and the narration must not
                // take down the narrator. stderr above remains the floor.
                let recorded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if let Some(rec) = &mut self.recorder {
                        rec.record_events(std::slice::from_ref(&event));
                    }
                    if let Some(sink) = &mut self.sink {
                        sink.fire(&event);
                    }
                }));
                if recorded.is_err() {
                    eprintln!(
                        "gpuviewer: recording the panic event panicked too — the event \
                         reaches the live view only; stderr holds the full trail"
                    );
                }
                TickOutcome::Panicked {
                    event,
                    summary,
                    fatal,
                }
            }
        }
    }

    /// The `CollectorStall` fact for one panicked tick — reusing the existing kind (it is
    /// exactly "the recording has a hole") keeps the NDJSON contract untouched. Warning
    /// while collection will retry; Critical when this panic spent the budget and
    /// collection stops here.
    pub(super) fn panic_event(&self, summary: &str, fatal: bool) -> Event {
        let anchor = self.anchor_device();
        let n = self.consecutive_panics;
        if fatal {
            Event {
                ts_ms: now_ms(),
                device: anchor,
                kind: EventKind::CollectorStall,
                severity: Severity::Critical,
                confidence: Confidence::Fact,
                title: format!("collection STOPPED — collector panicked {n} ticks in a row"),
                evidence: format!(
                    "panic: {summary}; {n} consecutive tick panics spent the \
                     {MAX_CONSECUTIVE_PANICS}-tick budget — collection will not resume \
                     and the recording ends here; run with RUST_BACKTRACE=1 for a backtrace"
                ),
            }
        } else {
            Event {
                ts_ms: now_ms(),
                device: anchor,
                kind: EventKind::CollectorStall,
                severity: Severity::Warning,
                confidence: Confidence::Fact,
                // The count is in the TITLE, not just the evidence: two consecutive
                // panics can land in the same millisecond, and the event log's dedupe
                // key is (ts, device, kind, title) — identical titles would collapse two
                // distinct dropped frames into one narration. Distinct events must
                // narrate distinctly.
                title: format!(
                    "collector tick panicked ({n}/{MAX_CONSECUTIVE_PANICS}) — frame \
                     dropped, the recording has a hole"
                ),
                evidence: format!(
                    "panic: {summary}; consecutive panic {n} of {MAX_CONSECUTIVE_PANICS} \
                     tolerated, collection retries next tick; run with RUST_BACKTRACE=1 \
                     for a backtrace"
                ),
            }
        }
    }

    /// End the recording session cleanly: write the `recording_stopped` mark, fire it
    /// through `--on-event`, and flush the partial rollup tail. Returns the stop event
    /// when one was written by THIS call so the `--json` path can put it on the stream
    /// while stdout is still open; the TUI path records it without emitting (the session
    /// is over, nobody is watching the feed).
    ///
    /// Idempotent — explicit shutdown paths and `Drop` may both arrive here, and the
    /// session's end must land exactly once. A SIGKILL/OOM-kill/power loss skips this
    /// entirely and writes nothing: that is exactly the asymmetry the next session's
    /// unclean-start narration covers.
    pub fn finish(&mut self) -> Option<Event> {
        let stop = if self.recorder.is_some() && !self.finished {
            self.finished = true;
            // Flush and WAIT for the writer BEFORE composing the mark: its evidence states
            // whether the tail actually reached the store. Composed first, it claimed "the
            // partial rollup tail was flushed" even on a full disk where that very flush
            // then failed — and with the writes on their own thread, "queued" is not
            // "written" either.
            self.flush();
            let drained = self
                .recorder
                .as_ref()
                .is_some_and(|r| r.sync(WRITER_DRAIN_GRACE));
            // Edges the tail itself produced (a failing disk, the end of a shedding
            // episode) are recorded ahead of the mark — store and hook only: the session
            // is ending, and the stop mark is the stream's final line.
            let mut batch = self.drain_write_transitions();
            let tail = if !drained {
                TailState::Unfinished
            } else if self.recorder.as_ref().is_some_and(|r| r.is_degraded()) {
                TailState::Failed
            } else {
                TailState::Written
            };
            let ev = self.stop_event(tail);
            batch.push(ev.clone());
            if let Some(rec) = &mut self.recorder {
                rec.record_events(&batch);
                // The mark is on disk before a `--json` consumer can see it on stdout —
                // when the writer is draining at all. A writer that already missed the
                // grace is not waited on again (the mark says so); stacking a second
                // full grace made a hung disk a minute-plus exit.
                if drained {
                    rec.sync(WRITER_DRAIN_GRACE);
                }
            }
            if let Some(sink) = &mut self.sink {
                for e in &batch {
                    sink.fire(e);
                }
            }
            Some(ev)
        } else {
            None
        };
        self.flush();
        stop
    }

    /// Every persistence edge the recorder queued since the last call, as
    /// `recording_degraded` facts (oldest first). Anchored to the first device; a session
    /// with no device has no frame device to anchor to, so its edges go to stderr only.
    pub(super) fn drain_write_transitions(&mut self) -> Vec<Event> {
        let Some(rec) = &mut self.recorder else {
            return Vec::new();
        };
        let mut out = Vec::new();
        while let Some(t) = rec.take_write_transition() {
            match self.devices.first() {
                Some((_, anchor, _)) => {
                    out.push(recording_degraded_event(now_ms(), anchor.clone(), &t));
                }
                None => eprintln!("gpuviewer: history recording: {t:?}"),
            }
        }
        out
    }

    /// The `recording_stopped` fact — the session-boundary mark on the recording's right
    /// edge, twin of `recording_started`. Info/FACT for the same reasons; the evidence
    /// spells out what the mark means for the timeline: time past it is "gpuviewer not
    /// running", never "the GPU sat idle".
    pub(super) fn stop_event(&self, tail: TailState) -> Event {
        let now = now_ms();
        let dur = Duration::from_millis(now.saturating_sub(self.session_start_ms));
        let frames_word = if self.frames_folded == 1 {
            "frame"
        } else {
            "frames"
        };
        Event {
            ts_ms: now,
            device: self.anchor_device(),
            kind: EventKind::RecordingStopped,
            severity: Severity::Info,
            confidence: Confidence::Fact,
            title: format!("recording stopped — clean shutdown after {}", fmt_dur(dur)),
            evidence: format!(
                "session started {}; {} {frames_word} folded over {}; {}; time between \
                 this mark and the next recording_started is gpuviewer not running, not \
                 the GPU sitting idle",
                fmt_stamp(self.session_start_ms),
                self.frames_folded,
                fmt_dur(dur),
                match tail {
                    TailState::Written => "the partial rollup tail was flushed",
                    TailState::Failed => {
                        "history writes were FAILING at shutdown (see recording_degraded) — \
                         the partial rollup tail could not be written and the end of this \
                         session is missing from replay"
                    }
                    TailState::Unfinished => {
                        "the history writer was still busy when shutdown's wait ran out — \
                         the partial rollup tail may not have been written and the end of \
                         this session may be missing from replay"
                    }
                },
            ),
        }
    }

    /// Whether THIS session records (it holds the database's instance lock and its
    /// recorder is live). A lock loser's [`Self::db_path`] names the holder's file for
    /// replay, but it records nothing — never read `db_path().is_some()` as "recording".
    #[cfg(test)]
    pub(crate) fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    /// Queue every device's partial (uncrossed) bucket for the writer. Called on shutdown
    /// (by [`Self::finish`], which also waits for it) so the last, incomplete 10s/1m
    /// window is not lost. A no-op when not persisting.
    pub fn flush(&mut self) {
        if let Some(rec) = &mut self.recorder {
            rec.flush();
        }
    }
}
