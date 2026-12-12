//! The process pane's keys and popups: selection, sort/filter keys, the detail popup
//! (live ledger or replayed rows), the `K` end-process confirm and the `!` send-a-signal
//! prompt.

use super::*;
use crate::proc_view::{EnvView, Mark};
use gpuviewer_core::proc_signal::{self, Sig};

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
        if let Some(p) = &mut self.procs.popup {
            if let Some(env) = &mut p.env {
                // The environment page: ↑↓ j/k scroll, `e`/Esc back to the detail.
                match code {
                    KeyCode::Up | KeyCode::Char('k') => env.scroll = env.scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => {
                        let n = env.lines.as_ref().map_or(0, Vec::len);
                        env.scroll = (env.scroll + 1).min(u16::try_from(n).unwrap_or(u16::MAX));
                    }
                    KeyCode::Esc | KeyCode::Char('e') => p.env = None,
                    KeyCode::Char(' ') | KeyCode::Char('q') => self.procs.popup = None,
                    _ => {}
                }
                return Some(KeyOutcome::Continue);
            }
            match code {
                KeyCode::Esc | KeyCode::Char(' ') | KeyCode::Char('q') => self.procs.popup = None,
                KeyCode::Enter => self.proc_popup_jump(),
                KeyCode::Char('e') => self.open_proc_env(),
                _ => {}
            }
            return Some(KeyOutcome::Continue);
        }
        if self.procs.filter_editing {
            let fresh = std::mem::replace(&mut self.procs.filter_fresh, false);
            match code {
                KeyCode::Esc => {
                    self.procs.filter.clear();
                    self.procs.filter_editing = false;
                }
                KeyCode::Enter => {
                    self.procs.filter_editing = false;
                    self.select_first_match();
                }
                // The re-opened needle is "selected": Backspace deletes all of it.
                KeyCode::Backspace if fresh => self.procs.filter.clear(),
                KeyCode::Backspace => {
                    self.procs.filter.pop();
                }
                // →/End deselect: keep the old needle and type after it.
                KeyCode::Right | KeyCode::End => {}
                KeyCode::Char(c) => {
                    if fresh {
                        self.procs.filter.clear();
                    }
                    self.procs.filter.push(c);
                }
                _ => self.procs.filter_fresh = fresh,
            }
            return Some(KeyOutcome::Continue);
        }
        match code {
            KeyCode::Char('j') => self.move_proc_selection(1),
            KeyCode::Char('k') => self.move_proc_selection(-1),
            KeyCode::Char('S') => self.cycle_sort(),
            KeyCode::Char('R') => self.procs.reverse = !self.procs.reverse,
            KeyCode::Char('K') if self.mode == Mode::Live => self.open_signal_confirm(false),
            KeyCode::Char('!') if self.mode == Mode::Live => self.open_signal_confirm(true),
            KeyCode::Char('m') if self.mode == Mode::Live => self.toggle_mark(),
            KeyCode::Char('T') if self.mode != Mode::Replay => self.procs.tree = !self.procs.tree,
            KeyCode::Char('/') => {
                self.procs.filter_editing = true;
                self.procs.filter_fresh = !self.procs.filter.is_empty();
            }
            KeyCode::Char(' ') => self.open_proc_popup(),
            KeyCode::Char('x') => self.procs.show_exited = !self.procs.show_exited,
            KeyCode::Char('u') => self.procs.all_gpus = !self.procs.all_gpus,
            KeyCode::Char('z') => self.procs.maximized = !self.procs.maximized,
            KeyCode::Esc if !self.procs.filter.is_empty() => self.procs.filter.clear(),
            // Marks are cleared before Esc may quit or leave the view (like the filter).
            KeyCode::Esc if !self.procs.marks.is_empty() && self.mode == Mode::Live => {
                self.procs.marks.clear()
            }
            _ => return None,
        }
        Some(KeyOutcome::Continue)
    }

    /// `S`: the next sort key whose column is ON SCREEN — at this width and with the
    /// setup screen's choices, a sort by a dropped column reordered rows by a value the
    /// user could not see. Stays put when no other column qualifies.
    pub(super) fn cycle_sort(&mut self) {
        let rows = self.proc_rows();
        let replay = self.mode == Mode::Replay;
        let shown = crate::ui::shown_proc_sorts(self, &rows, replay);
        let mut next = self.procs.sort.next();
        while next != self.procs.sort {
            if shown.contains(&next) {
                self.procs.sort = next;
                return;
            }
            next = next.next();
        }
    }

    /// `m`: mark / unmark the selected live process for a multi-process `K`.
    pub(super) fn toggle_mark(&mut self) {
        let rows = self.proc_rows();
        let Some(row) = rows.position(self.procs.selected).and_then(|i| rows.get(i)) else {
            self.notice = Some("select a process first (↑↓ or j/k), then m marks it".into());
            return;
        };
        let row = row.clone();
        if !self.procs.toggle_mark(&row) {
            self.notice = Some(format!(
                "pid {} already exited — nothing to mark",
                row.key.pid
            ));
            return;
        }
        // Step down so repeated `m` marks a run of rows, as in nvitop.
        self.move_proc_selection(1);
    }

    /// `K` (`more == false`: end it) or `!` (`more == true`: send one of the other
    /// signals): arm the confirm step for every `m`-marked process, else the selected
    /// LIVE row (exited rows and replay have nothing left to signal). Each identity —
    /// pid and start time — was captured when the row was marked or is captured now, so
    /// the confirm acts on the processes the user saw, or refuses them one by one.
    pub(super) fn open_signal_confirm(&mut self, more: bool) {
        if more && proc_signal::more_signals().is_empty() {
            self.notice =
                Some("this OS has no other signals — K ends a process (TerminateProcess)".into());
            return;
        }
        if !self.procs.marks.is_empty() {
            return self.open_marked_confirm(more);
        }
        let rows = self.proc_rows();
        let Some(row) = rows.position(self.procs.selected).and_then(|i| rows.get(i)) else {
            self.notice = Some("select a process first (↑↓ or j/k), or mark some with m".into());
            return;
        };
        if row.exit.is_some() {
            self.notice = Some(format!("pid {} already exited", row.key.pid));
            return;
        }
        // A simulated row's pid is invented: arming a confirm would aim a REAL signal at
        // whatever real process owns that number (it was stopped only by the start-time
        // check, which then told the user the false "pid N is now a different process").
        if self.simulated_dev(row.key.dev) {
            self.notice = Some(format!(
                "pid {} is a simulated process (--mock) — nothing to end",
                row.key.pid
            ));
            return;
        }
        self.signal_confirm = Some(SignalConfirm {
            targets: vec![Mark::of(row)],
            marked: false,
            more,
        });
    }

    /// Whether device `dev` is simulated (its pids are invented).
    fn simulated_dev(&self, dev: usize) -> bool {
        let sh = self.collector.shared.lock().unwrap();
        sh.infos
            .get(dev)
            .is_some_and(|i| i.id.0.starts_with("mock:") || i.backend == "mock")
    }

    /// `K` with marks: marks whose process has left the GPU are dropped (and counted),
    /// simulated ones refused; the rest are armed together.
    fn open_marked_confirm(&mut self, more: bool) {
        let live = |m: &Mark| {
            let sh = self.collector.shared.lock().unwrap();
            sh.processes
                .get(m.key.dev)
                .is_some_and(|ps| ps.iter().any(|p| p.pid == m.key.pid))
        };
        let before = self.procs.marks.len();
        let marks: Vec<Mark> = self
            .procs
            .marks
            .iter()
            .filter(|m| live(m))
            .cloned()
            .collect();
        let gone = before - marks.len();
        self.procs.marks = marks;
        let (sim, real): (Vec<Mark>, Vec<Mark>) = self
            .procs
            .marks
            .iter()
            .cloned()
            .partition(|m| self.simulated_dev(m.key.dev));
        let mut why = Vec::new();
        if gone > 0 {
            why.push(format!("{gone} marked process(es) already exited"));
        }
        if !sim.is_empty() {
            why.push(format!("{} simulated (--mock) — nothing to end", sim.len()));
        }
        if real.is_empty() {
            why.push("no marked process left to signal".into());
            self.notice = Some(why.join(" · "));
            return;
        }
        // The prompt names exactly the targets; marks that left are already dropped.
        self.signal_confirm = Some(SignalConfirm {
            targets: real,
            marked: true,
            more,
        });
    }

    /// Send `sig` to each target through `gpuviewer_core::proc_signal` (every guard, per
    /// process), note each delivery for the recording's exit narration (when the signal
    /// can end a process) and in the session ledger (always — SIGSTOP/SIGCONT included),
    /// and return the notice: the single outcome, or a per-outcome summary.
    pub(super) fn deliver_signal(&mut self, targets: &[Mark], sig: Sig) -> String {
        let mut sent = 0usize;
        let mut refusals = Vec::new();
        for t in targets {
            let out = proc_signal::send(t.key.pid, t.start_ms, sig);
            if out == proc_signal::Outcome::Sent {
                sent += 1;
                if sig.may_end_process() {
                    // The collector (this one, or the tray's) narrates the exit with it
                    // — the why survives into the recording.
                    gpuviewer_ipc::signals::record_sent(
                        t.key.pid,
                        t.start_ms,
                        sig.delivered_name(),
                    );
                }
                self.collector.shared.lock().unwrap().ledger.note_signal(
                    &t.key.dev,
                    t.key.pid,
                    now_ms(),
                    sig.delivered_name(),
                );
            }
            if targets.len() == 1 {
                return out.notice(sig, t.key.pid, &t.name);
            }
            if out != proc_signal::Outcome::Sent {
                refusals.push(out.notice(sig, t.key.pid, &t.name));
            }
        }
        let mut s = format!(
            "{} sent to {sent} of {} marked processes",
            sig.delivered_name(),
            targets.len()
        );
        if !refusals.is_empty() {
            s.push_str(" · ");
            s.push_str(&refusals.join(" · "));
        }
        s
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

    /// After a filter is applied: when the selection is not among the matching rows,
    /// select the first match — filtering down to one process and pressing `K` or Space
    /// must act on that process, not answer "select a process first".
    pub(super) fn select_first_match(&mut self) {
        let rows = self.proc_rows();
        if rows.position(self.procs.selected).is_none() {
            self.procs.selected = rows.get(0).map(|r| r.key);
        }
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
            env: None,
        });
    }

    /// `e` in the detail popup: read the process's environment once (live rows only —
    /// a recording never held it), through `gpuviewer_core::proc_env`'s rules: your own
    /// process, the same identity the row showed, secrets redacted, never stored.
    pub(super) fn open_proc_env(&mut self) {
        let Some(key) = self.procs.popup.as_ref().map(|p| p.key) else {
            return;
        };
        let lines = if self.mode != Mode::Live {
            Err("the environment is live-only — a recording never holds it".to_string())
        } else if key.gone_ms.is_some() {
            Err(format!("pid {} already exited", key.pid))
        } else if self.simulated_dev(key.dev) {
            Err(format!(
                "pid {} is a simulated process (--mock) — no environment to read",
                key.pid
            ))
        } else {
            let start = {
                let sh = self.collector.shared.lock().unwrap();
                sh.processes
                    .get(key.dev)
                    .and_then(|ps| ps.iter().find(|p| p.pid == key.pid))
                    .map(|p| p.start_ms)
            };
            match start {
                Some(start) => gpuviewer_core::proc_env::environ_of(key.pid, start),
                None => Err(format!("pid {} has left the GPU", key.pid)),
            }
        };
        if let Some(p) = &mut self.procs.popup {
            p.env = Some(EnvView { lines, scroll: 0 });
        }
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
