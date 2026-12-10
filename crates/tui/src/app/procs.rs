//! The process pane's keys and popups: selection, sort/filter keys, the detail popup
//! (live ledger or replayed rows) and the `K` end-process confirm.

use super::*;

/// The process pane: its keys, overlays, and popup data.
impl App {
    /// Process-pane keys, checked before the mode handlers (live and replay only — the
    /// timeline has no process pane). `None` = not a process key; fall through.
    ///
    /// Overlay precedence: an open detail popup consumes every key (Esc/Space/q close
    /// it, Enter jumps to replay at the process's first observation); then an open
    /// filter input consumes every key (Esc clears and closes, Enter keeps the filter).
    /// With the input closed, Esc clears an active filter before it may quit or leave
    /// replay.
    pub fn handle_proc_key(&mut self, code: KeyCode) -> Option<KeyOutcome> {
        // The full-screen overview hides the process pane and owns j/k for its own row
        // selection. Neither the popup nor the filter input can be open here: both
        // consume every key, 'o' included, so the overview can't open over them.
        if self.mode == Mode::Timeline || self.overview_active() {
            return None;
        }
        if self.procs.popup.is_some() {
            match code {
                KeyCode::Esc | KeyCode::Char(' ') | KeyCode::Char('q') => self.procs.popup = None,
                KeyCode::Enter => self.proc_popup_jump(),
                _ => {}
            }
            return Some(KeyOutcome::Continue);
        }
        if self.procs.filter_editing {
            match code {
                KeyCode::Esc => {
                    self.procs.filter.clear();
                    self.procs.filter_editing = false;
                }
                KeyCode::Enter => self.procs.filter_editing = false,
                KeyCode::Backspace => {
                    self.procs.filter.pop();
                }
                KeyCode::Char(c) => self.procs.filter.push(c),
                _ => {}
            }
            return Some(KeyOutcome::Continue);
        }
        match code {
            KeyCode::Char('j') => self.move_proc_selection(1),
            KeyCode::Char('k') => self.move_proc_selection(-1),
            KeyCode::Char('S') => self.procs.sort = self.procs.sort.next(),
            KeyCode::Char('R') => self.procs.reverse = !self.procs.reverse,
            KeyCode::Char('K') if self.mode == Mode::Live => self.open_signal_confirm(),
            KeyCode::Char('T') if self.mode != Mode::Replay => self.procs.tree = !self.procs.tree,
            KeyCode::Char('/') => self.procs.filter_editing = true,
            KeyCode::Char(' ') => self.open_proc_popup(),
            KeyCode::Char('x') => self.procs.show_exited = !self.procs.show_exited,
            KeyCode::Char('u') => self.procs.all_gpus = !self.procs.all_gpus,
            KeyCode::Esc if !self.procs.filter.is_empty() => self.procs.filter.clear(),
            _ => return None,
        }
        Some(KeyOutcome::Continue)
    }

    /// `K`: arm the confirm step for the selected LIVE row (exited rows and replay have
    /// nothing left to signal). The row's identity — pid and start time — is captured
    /// now, so the confirm acts on the process the user saw, or refuses.
    pub(super) fn open_signal_confirm(&mut self) {
        let rows = self.proc_rows();
        let Some(row) = rows.position(self.procs.selected).and_then(|i| rows.get(i)) else {
            self.notice = Some("select a process first (↑↓ or j/k)".into());
            return;
        };
        if row.exit.is_some() {
            self.notice = Some(format!("pid {} already exited", row.key.pid));
            return;
        }
        // A simulated row's pid is invented: arming a confirm would aim a REAL signal at
        // whatever real process owns that number (it was stopped only by the start-time
        // check, which then told the user the false "pid N is now a different process").
        let simulated = {
            let sh = self.collector.shared.lock().unwrap();
            sh.infos
                .get(row.key.dev)
                .is_some_and(|i| i.id.0.starts_with("mock:") || i.backend == "mock")
        };
        if simulated {
            self.notice = Some(format!(
                "pid {} is a simulated process (--mock) — nothing to end",
                row.key.pid
            ));
            return;
        }
        self.signal_confirm = Some(SignalConfirm {
            pid: row.key.pid,
            name: row.name.clone(),
            start_ms: row.start_ms,
        });
    }

    /// The process rows exactly as the pane renders them (live or the replay bucket).
    pub fn proc_rows(&self) -> ProcRows {
        let sh = self.collector.shared.lock().unwrap();
        match self.replay_window() {
            Some(w) => self.procs.replay_rows(w, self.selected),
            None => self.procs.live_rows(&sh, self.selected),
        }
    }

    /// Step the process selection by `delta` rows (live rows, then the exited section).
    /// The selection is stored as the row's identity, so it stays on the same process
    /// across ticks and re-sorts; a first press selects the top row.
    pub(super) fn move_proc_selection(&mut self, delta: isize) {
        let rows = self.proc_rows();
        let n = rows.all().count();
        if n == 0 {
            self.procs.selected = None;
            return;
        }
        let i = match rows.position(self.procs.selected) {
            None => 0,
            Some(p) => p.saturating_add_signed(delta).min(n - 1),
        };
        self.procs.selected = rows.get(i).map(|r| r.key);
    }

    /// Space: open the detail popup on the selected row (the top row when nothing is
    /// selected yet). In replay the detail is queried from the store once, here.
    pub(super) fn open_proc_popup(&mut self) {
        let rows = self.proc_rows();
        let Some(row) = rows
            .get(rows.position(self.procs.selected).unwrap_or(0))
            .cloned()
        else {
            return;
        };
        self.procs.selected = Some(row.key);
        let replay = (self.mode == Mode::Replay).then(|| self.replay_proc_detail(&row));
        self.procs.popup = Some(ProcPopup {
            key: row.key,
            replay,
        });
    }

    /// The replay popup's detail: the pid's contiguous recorded run around the cursor,
    /// its device's 10s sample rollups over that run (energy), and the co-resident count.
    /// Any failed query degrades to the bare row — energy "—", never a guess.
    pub(super) fn replay_proc_detail(&self, row: &ProcRow) -> ProcDetail {
        let fallback = || ProcDetail::from_row(row.clone(), true);
        let Some(store) = &self.store else {
            return fallback();
        };
        let Some((id, mem_total)) = self
            .collector
            .shared
            .lock()
            .unwrap()
            .infos
            .get(row.key.dev)
            .map(|i| (i.id.clone(), i.mem_total_bytes))
        else {
            return fallback();
        };
        let pid = row.key.pid;
        let Ok(buckets) = store.process_buckets(
            &id,
            pid,
            self.cursor_ms.saturating_sub(PROC_RUN_SEARCH_MS),
            self.cursor_ms.saturating_add(PROC_RUN_SEARCH_MS),
        ) else {
            return fallback();
        };
        let run = contiguous_run(&buckets, self.cursor_ms);
        let (Some(first), Some(last)) = (run.first(), run.last()) else {
            return fallback();
        };
        let (from, to) = (first.bucket_ms, last.bucket_ms);
        let (Ok(samples), Ok(others)) = (
            store.samples_between(&id, from, to, Tier::TenSec),
            store.coresident_pids(&id, pid, from, to),
        ) else {
            return fallback();
        };
        let mut d = replay_detail(row.clone(), run, &samples, others);
        d.mem_total = mem_total;
        d
    }

    /// Enter in the popup: replay from the moment the process was first observed (first
    /// recorded bucket in replay). Closes the popup either way — with no store the
    /// footer hint explains the dead key.
    pub(super) fn proc_popup_jump(&mut self) {
        let Some(p) = self.procs.popup.take() else {
            return;
        };
        let first = match p.replay {
            Some(d) => d.first_seen_ms,
            None => {
                let sh = self.collector.shared.lock().unwrap();
                live_detail(&sh, p.key).and_then(|d| d.first_seen_ms)
            }
        };
        if let Some(ts) = first {
            self.enter_replay(Some(ts));
        }
    }
}
