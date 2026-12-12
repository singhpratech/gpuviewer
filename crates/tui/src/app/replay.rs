//! Replay and timeline: entering them, the read-only store, seeking/scrubbing, the
//! timeline zoom ladder, and the story selection in both live and replay.

use super::*;

impl App {
    /// "Now" for rendering: the pinned clock in golden snapshots, else the wall clock.
    /// Every live-relative window, age and staleness label reads this, so a golden of
    /// the live screens is the same bytes at any time of day.
    pub(crate) fn now(&self) -> u64 {
        self.fixed_now.unwrap_or_else(now_ms)
    }

    /// Enter replay at `cursor` (an event's ts), or at the newest recorded bucket when
    /// `None` ('r'). Public because `gpuviewer demo` opens the session already scrolled
    /// back to the last throttle onset — the user's first sight is the answer to "why did
    /// it slow down", not a live gauge. With no store available (persistence disabled, or
    /// the database unreadable) this sets the footer hint and stays live — a replay view
    /// with no recording behind it would be an empty lie.
    pub fn enter_replay(&mut self, cursor: Option<u64>) {
        if !self.ensure_store() {
            return;
        }
        // An empty store still enters replay (anchored at "now"): blank charts plus a
        // cursor time read more honestly than a key that silently does nothing.
        let anchor = cursor
            .or_else(|| self.recorded_range().map(|(_, latest)| latest))
            .unwrap_or_else(now_ms);
        self.mode = Mode::Replay;
        self.replay_hint = None;
        self.story_selected = None;
        self.seek(anchor);
        // When entering on an event, keep the selection anchored to it in the new window.
        if let Some(ts) = cursor {
            self.story_selected = self
                .replay
                .as_ref()
                .and_then(|w| w.events.iter().position(|e| e.ts_ms == ts));
        }
    }

    /// Enter the timeline overview ('t') from live or replay. Coming from replay the
    /// cursor carries over, so the overview frames where you already were; from live it
    /// starts at the window's newest edge. Needs the same store replay does — without one
    /// the footer hint explains the dead key.
    pub fn enter_timeline(&mut self) {
        if !self.ensure_store() {
            return;
        }
        let anchor = (self.mode == Mode::Replay).then_some(self.cursor_ms);
        self.mode = Mode::Timeline;
        self.replay_hint = None;
        self.story_selected = None;
        self.timeline_refresh(anchor);
    }

    /// Open the lazy read-only store connection on first use. `false` (with the footer
    /// hint set) when persistence is off or the database is unreadable — the two are
    /// recorded separately so the footer can name the real cause.
    pub(super) fn ensure_store(&mut self) -> bool {
        match self.open_store() {
            Ok(()) => true,
            Err(block) => {
                self.replay_hint = Some(block);
                false
            }
        }
    }

    /// [`Self::ensure_store`] without the footer hint, for background reads (the live
    /// chart backfill) where no key press is waiting on an explanation.
    pub(super) fn open_store(&mut self) -> Result<(), ReplayBlock> {
        if self.store.is_some() {
            return Ok(());
        }
        let db_path = self.collector.shared.lock().unwrap().db_path.clone();
        // No path at all: recording is genuinely off.
        let Some(path) = db_path else {
            return Err(ReplayBlock::NoPersistence);
        };
        match SqliteStore::open_readonly(path) {
            Ok(s) => {
                self.store = Some(s);
                Ok(())
            }
            // A path exists but will not open — corrupt, mid-quarantine, or unreadable.
            // Recording may be perfectly enabled, so the footer must not blame a flag.
            Err(_) => Err(ReplayBlock::Unreadable),
        }
    }

    /// (Re)query the timeline window at the current zoom. The window ends at "now" in a
    /// live session but at the end of recorded coverage in the file viewer
    /// ([`Self::recorded_end`]) — a recording has no "now", and hours of empty future
    /// would squeeze the data into the left margin. The start clamps to the oldest
    /// recorded bucket so a recording younger than the zoom shows its actual span
    /// (flagged via `clamped`), then aligns down to the tier width so the inclusive
    /// bucket query and the column mapping agree on the window's first bucket. `cursor`
    /// keeps an existing cursor where the new window still contains it; `None` lands on
    /// the newest edge.
    pub(super) fn timeline_refresh(&mut self, cursor: Option<u64>) {
        let zoom = &TIMELINE_ZOOMS[self.timeline_zoom];
        let to_ms = match (self.view_file.is_some(), self.recorded_end()) {
            (true, Some(end)) => end,
            _ => now_ms(),
        };
        let mut from_ms = to_ms.saturating_sub(zoom.span_ms);
        let mut clamped = false;
        let mut recorded_from_ms = from_ms;
        let range = self.recorded_range();
        if let Some((earliest, _)) = range {
            // `earliest <= to_ms`: a recording that starts after "now" (the clock
            // stepped back) must not drag the window start past its end.
            if earliest > from_ms && earliest <= to_ms {
                from_ms = earliest;
                clamped = true;
                // The footer's "(N recorded)" counts from the first recorded 10s
                // bucket, not the minute floor `earliest` (MIN across tiers) is.
                recorded_from_ms = self
                    .store
                    .as_ref()
                    .and_then(|s| s.earliest_recorded_ms().ok().flatten())
                    .filter(|&e| e >= earliest && e <= to_ms)
                    .unwrap_or(earliest);
            }
        }
        // A window narrower than its rung (a young recording, clamped) can have columns
        // finer than the rung's tier: each 1m bucket then painted ~60 columns and filled
        // the hole between two sessions. `timeline_tier` reads the 10s tier there.
        let tier = timeline_tier(zoom.tier, to_ms.saturating_sub(from_ms), self.timeline_cols);
        from_ms -= from_ms % tier.width_ms();

        let (ids, seq) = {
            let sh = self.collector.shared.lock().unwrap();
            let ids: Vec<_> = sh.infos.iter().map(|i| i.id.clone()).collect();
            (ids, sh.tick_seq)
        };
        let Some(store) = &self.store else { return };
        let samples = ids
            .iter()
            .map(|id| {
                store
                    .samples_between(id, from_ms, to_ms, tier)
                    .unwrap_or_default()
            })
            .collect();
        let events = store.events_between(from_ms, to_ms).unwrap_or_default();
        let (mut covered, upper_bound) = store
            .recorded_ms_between(recorded_from_ms, to_ms)
            .unwrap_or((0, false));
        // Live only: the bucket being folded right now is not written until it closes,
        // so up to two 10s buckets behind "now" are recording, not a hole. A recording
        // that stopped longer ago than that keeps its trailing gap.
        if self.view_file.is_none() {
            if let Some(end) = range.map(|(_, latest)| latest + Tier::TenSec.width_ms()) {
                let tail = to_ms.saturating_sub(end.max(recorded_from_ms));
                if tail <= 2 * Tier::TenSec.width_ms() {
                    covered = (covered + tail).min(to_ms.saturating_sub(recorded_from_ms));
                }
            }
        }
        self.timeline_cursor_ms =
            gpuviewer_history::clamp_ms(cursor.unwrap_or(to_ms), from_ms, to_ms);
        self.timeline_built_seq = seq;
        self.timeline = Some(TimelineWindow {
            from_ms,
            to_ms,
            tier,
            clamped,
            recorded_from_ms,
            recorded_ms: (covered, upper_bound),
            samples,
            events,
            // The first recorded bucket, like the footer's "(N recorded)" — not the
            // minute floor the range's MIN across tiers is.
            recorded_since: range.map(|(earliest, _)| {
                store
                    .earliest_recorded_ms()
                    .ok()
                    .flatten()
                    .filter(|&e| e >= earliest)
                    .unwrap_or(earliest)
            }),
        });
    }

    /// Re-query the cached timeline window when the collector has folded a new frame
    /// since it was built, so the live overview's right edge keeps tracking "now" and
    /// rollups recorded after entry keep arriving on screen. Called once per event-loop
    /// pass — a u64 compare unless a tick actually landed, so rendering stays off
    /// SQLite. The file viewer never refreshes: a recording does not grow. A cursor
    /// sitting on the newest edge rides it; anywhere else it keeps its wall-clock
    /// position (clamped, like every refresh).
    pub(super) fn timeline_tick(&mut self) {
        if self.mode != Mode::Timeline || self.view_file.is_some() {
            return;
        }
        let seq = self.collector.shared.lock().unwrap().tick_seq;
        if seq == self.timeline_built_seq {
            return;
        }
        let cursor = self
            .timeline
            .as_ref()
            .filter(|w| self.timeline_cursor_ms < w.to_ms)
            .map(|_| self.timeline_cursor_ms);
        self.timeline_refresh(cursor);
    }

    /// Step the zoom ladder by `delta` rungs ('+' narrower, '-' wider) and re-query; the
    /// cursor keeps its wall-clock position wherever the new window still contains it.
    pub(super) fn timeline_rezoom(&mut self, delta: isize) {
        self.timeline_zoom = self
            .timeline_zoom
            .saturating_add_signed(delta)
            .min(TIMELINE_ZOOMS.len() - 1);
        self.timeline_refresh(Some(self.timeline_cursor_ms));
    }

    /// Move the timeline cursor by `cols` rendered columns (the event loop records the
    /// strip width before each draw), clamped to the window.
    pub(super) fn timeline_step(&mut self, cols: i64) {
        let Some(w) = &self.timeline else { return };
        let span = w.to_ms.saturating_sub(w.from_ms).max(1);
        let col_ms = (span / self.timeline_cols.max(1) as u64).max(1);
        let delta = col_ms.saturating_mul(cols.unsigned_abs());
        let target = if cols < 0 {
            self.timeline_cursor_ms.saturating_sub(delta)
        } else {
            self.timeline_cursor_ms.saturating_add(delta)
        };
        self.timeline_cursor_ms = gpuviewer_history::clamp_ms(target, w.from_ms, w.to_ms);
    }

    /// Move the cursor and re-query the cached window (cursor ± 5 min). The queries are
    /// cheap indexed range reads, so a re-query per keypress is fine; a failed query leaves
    /// the affected slice empty rather than crashing the UI.
    pub(super) fn seek(&mut self, cursor_ms: u64) {
        self.cursor_ms = cursor_ms;
        let from_ms = cursor_ms.saturating_sub(REPLAY_HALF_WINDOW_MS);
        let to_ms = cursor_ms.saturating_add(REPLAY_HALF_WINDOW_MS);
        let ids: Vec<_> = {
            let sh = self.collector.shared.lock().unwrap();
            sh.infos.iter().map(|i| i.id.clone()).collect()
        };
        let Some(store) = &self.store else { return };
        let samples = ids
            .iter()
            .map(|id| {
                store
                    .samples_between(id, from_ms, to_ms, Tier::TenSec)
                    .unwrap_or_default()
            })
            .collect();
        let processes = ids
            .iter()
            .map(|id| store.processes_at(id, cursor_ms).unwrap_or_default())
            .collect();
        let events = store.events_between(from_ms, to_ms).unwrap_or_default();
        // The first recorded bucket, as the timeline's note says — not the minute floor
        // `earliest_bucket_ms` (MIN across tiers) is, which claimed up to 59 s more.
        let recorded_since = store.earliest_recorded_ms().ok().flatten();
        // The story selection is an index into the window's events, and the window was
        // just re-queried: carry it over by identity (the store's dedupe key), so a scrub
        // never leaves it on a different event — or past the end of the new list. An
        // event that left the window takes the selection with it.
        let picked = self
            .story_selected
            .zip(self.replay.as_ref())
            .and_then(|(i, w)| w.events.get(i))
            .map(|e| (e.ts_ms, e.device.clone(), e.kind, e.title.clone()));
        self.story_selected = picked.and_then(|(ts, dev, kind, title)| {
            events.iter().position(|e| {
                e.ts_ms == ts && e.device == dev && e.kind == kind && e.title == title
            })
        });
        self.replay = Some(ReplayWindow {
            from_ms,
            to_ms,
            samples,
            processes,
            events,
            recorded_since,
        });
    }

    /// Scrub by `delta_ms`, clamped to the recorded range so the cursor cannot wander into
    /// the void past either end of the recording. (Seeking to an event's exact ts is NOT
    /// clamped — events can sit just past the last flushed bucket.)
    pub(super) fn scrub(&mut self, delta_ms: i64) {
        let target = if delta_ms < 0 {
            self.cursor_ms.saturating_sub(delta_ms.unsigned_abs())
        } else {
            self.cursor_ms.saturating_add(delta_ms as u64)
        };
        let clamped = match self.recorded_range() {
            Some((earliest, latest)) => gpuviewer_history::clamp_ms(target, earliest, latest),
            None => target,
        };
        self.seek(clamped);
    }

    /// The first-run note for replay/timeline: while the recording is younger than
    /// [`YOUNG_HISTORY_MS`] (or empty), say when history starts and point at `gpuviewer
    /// demo` — a new user otherwise meets an empty replay with no word on why. Never in
    /// the file viewer (a recording is what it is). Returns the full sentence and a
    /// compact form for a narrow pane.
    pub fn young_history_note(&self, recorded_since: Option<u64>) -> Option<(String, String)> {
        if !self.history_hint {
            return None;
        }
        let now = self.now();
        let start = match recorded_since {
            None => "Nothing recorded yet".to_string(),
            Some(t) if now.saturating_sub(t) < YOUNG_HISTORY_MS => {
                format!("Recorded since {}", crate::ui::fmt_clock(t))
            }
            Some(_) => return None,
        };
        Some((
            format!(
                "{start} — it fills in as gpuviewer records. Run `gpuviewer demo` to see \
                 8 h of example history."
            ),
            format!("{start} · `gpuviewer demo`: 8 h of example history"),
        ))
    }

    /// `(earliest, latest)` recorded bucket across both tiers, when the store holds any.
    pub(super) fn recorded_range(&self) -> Option<(u64, u64)> {
        let store = self.store.as_ref()?;
        let earliest = store.earliest_bucket_ms().ok().flatten()?;
        let latest = store.latest_bucket_ms().ok().flatten()?;
        Some((earliest, latest))
    }

    /// End of recorded coverage: the newest bucket's key PLUS its width.
    /// `latest_bucket_ms` is a bucket START, and a window ending exactly on it would
    /// clip the recording's final bucket to a zero-width slice that renders as a blank
    /// column — recorded data shown as a recording gap, the exact lie the strips
    /// promise never to tell. The recorder folds every frame into both tiers, so the
    /// newest key across tiers is always a 10s key and +10s is the coverage end.
    /// Events are inserted the moment they happen while their bucket may never be
    /// flushed (the recording can end first), so the newest event can sit past the
    /// last bucket and extends the end too.
    pub(super) fn recorded_end(&self) -> Option<u64> {
        let store = self.store.as_ref()?;
        let bucket_end = store
            .latest_bucket_ms()
            .ok()
            .flatten()
            .map(|key| key + Tier::TenSec.width_ms());
        let event_ts = store.latest_event_ms(None).ok().flatten();
        match (bucket_end, event_ts) {
            (Some(b), Some(e)) => Some(b.max(e)),
            (b, e) => b.or(e),
        }
    }

    /// Move the story selection by `delta` within the active feed (live ring or replay
    /// window). A first press selects the top row; the index clamps at both ends.
    pub(super) fn cycle_story_filter(&mut self) {
        self.story_filter = self.story_filter.next();
        // The old index points into a different list now.
        self.story_selected = None;
    }

    /// Indices into the replay window's events that the current filter shows.
    pub fn replay_visible(&self) -> Vec<usize> {
        self.replay
            .as_ref()
            .map(|w| {
                w.events
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| self.story_filter.admits(e))
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Keep the LIVE story selection on the same event as the feed grows: re-resolve its
    /// newest-first (filtered) index from the anchored identity, or clear the selection
    /// when that event has left the feed (ring eviction). A selection without an anchor
    /// yet (just made, or set by a test) adopts the event currently at its index. Outside
    /// Live the anchor is dropped — replay keeps its own identity carry-over in `seek`.
    pub(crate) fn live_story_follow(&mut self) {
        if self.mode != Mode::Live {
            self.story_anchor = None;
            return;
        }
        let Some(i) = self.story_selected else {
            self.story_anchor = None;
            return;
        };
        let filter = self.story_filter;
        let sh = self.collector.shared.lock().unwrap();
        let mut feed = sh
            .history
            .events()
            .iter()
            .rev()
            .filter(|e| filter.admits(e));
        match &self.story_anchor {
            None => {
                self.story_anchor = feed.nth(i).map(story_key);
                if self.story_anchor.is_none() {
                    self.story_selected = None;
                }
            }
            Some(k) => {
                self.story_selected = feed.position(|e| is_story_key(e, k));
                if self.story_selected.is_none() {
                    self.story_anchor = None;
                }
            }
        }
    }

    pub(super) fn move_story_selection(&mut self, delta: i64) {
        match self.mode {
            Mode::Live => {
                let filter = self.story_filter;
                let count = self
                    .collector
                    .shared
                    .lock()
                    .unwrap()
                    .history
                    .events()
                    .iter()
                    .filter(|e| filter.admits(e))
                    .count();
                if count == 0 {
                    self.story_selected = None;
                    self.story_anchor = None;
                    return;
                }
                // Resolve first: the index must be the anchored event's CURRENT row, or
                // a step after new arrivals would start from a stale position.
                self.live_story_follow();
                self.story_selected = Some(match self.story_selected {
                    None => 0,
                    Some(i) => i.saturating_add_signed(delta as isize).min(count - 1),
                });
                self.story_anchor = None;
                self.live_story_follow();
            }
            Mode::Replay => {
                // Step through the VISIBLE rows; the stored index stays a real index into
                // the window's events so Enter and the renderer need no remapping.
                let visible = self.replay_visible();
                if visible.is_empty() {
                    self.story_selected = None;
                    return;
                }
                let pos = match self
                    .story_selected
                    .and_then(|s| visible.iter().position(|&v| v == s))
                {
                    None => 0,
                    Some(p) => p
                        .saturating_add_signed(delta as isize)
                        .min(visible.len() - 1),
                };
                self.story_selected = Some(visible[pos]);
            }
            // The timeline has no story pane; its event lane is cursor-driven.
            Mode::Timeline => self.story_selected = None,
        }
    }
}
