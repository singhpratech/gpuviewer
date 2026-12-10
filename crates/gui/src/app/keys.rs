//! Keyboard handling (`on_key`): the TUI's keys where the two overlap, chart zoom keys,
//! and screen navigation.

use super::*;

impl App {
    /// The keyboard model, shared with the TUI where the two overlap: 0-9 pick a GPU,
    /// Tab moves focus between the processes and the events, ↑/↓ select in the focused
    /// pane and Enter acts on the selection, `K` ends the selected process (after a
    /// confirm: `i` SIGINT, `y` SIGTERM, `K` SIGKILL), `[`/`]` switch GPU (as in the TUI), `+`/`-` zoom
    /// the chart (Ctrl+0 resets), `t`/`r`/`o` open the timeline, replay and overview.
    pub(super) fn on_key(&mut self, k: Key, m: keyboard::Modifiers) -> Task<Message> {
        let ch = match &k {
            Key::Character(c) => Some(c.as_str()),
            _ => None,
        };
        let esc = matches!(&k, Key::Named(Named::Escape));
        // F1 opens the About box from anywhere; it is modal like the shortcut list.
        if matches!(&k, Key::Named(Named::F1)) {
            return self.update(Message::About(!self.about_open));
        }
        if self.about_open {
            if esc {
                self.about_open = false;
            }
            return Task::none();
        }
        // The `i` and `e` dialogs: modal, closed by Esc or their own key.
        if self.info_open {
            if esc || ch == Some("i") {
                self.info_open = false;
            }
            return Task::none();
        }
        if self.event_detail.is_some() {
            if esc || ch == Some("e") {
                self.event_detail = None;
            }
            return Task::none();
        }
        if self.env_view.is_some() {
            if esc || ch == Some("e") {
                self.env_view = None;
            }
            return Task::none();
        }
        // The shortcut overlay is modal: Esc or `?` closes it, nothing else acts under it.
        if self.shortcuts_open {
            if esc || ch == Some("?") {
                self.shortcuts_open = false;
            }
            return Task::none();
        }
        // The end-process confirm is modal too, and takes the TUI's answers: `i` SIGINT
        // (unix), `y` SIGTERM, `K` SIGKILL, Enter the menu's choice — and, as in the
        // TUI, ANY other key cancels (a bare modifier does not: Shift comes before `K`).
        if let Some(ask) = &self.kill {
            // A "more signals" dialog (pause, resume, checkpoint) answers only to its own
            // key and Enter: its buttons offer nothing else, so neither does the keyboard.
            let more = !Sig::ALL.contains(&ask.sig);
            let one = ch.and_then(|c| {
                let mut it = c.chars();
                it.next().filter(|_| it.next().is_none())
            });
            let sig = match (&k, one) {
                (Key::Named(Named::Enter), _) => Some(ask.sig),
                (_, Some(c)) => Sig::from_key(c, more).filter(|s| !more || *s == ask.sig),
                _ => None,
            };
            return match sig {
                Some(sig) => self.update(Message::ConfirmKill(sig)),
                None => {
                    if !is_modifier(&k) {
                        self.kill = None;
                    }
                    Task::none()
                }
            };
        }
        if self.proc_menu.is_some() {
            if esc {
                self.proc_menu = None;
            }
            return Task::none();
        }
        let dash = matches!(self.screen, Screen::Live | Screen::Replay);
        if m.command() {
            match ch {
                // The header's screens, left to right.
                Some("1") => return self.nav(Screen::Live),
                Some("2") => return self.nav(Screen::Timeline),
                Some("3") => return self.nav(Screen::Replay),
                Some("4") => return self.nav(Screen::Report),
                Some("0") if dash => self.on_gesture(Gesture::Reset),
                _ => {}
            }
            return Task::none();
        }
        if let Some(c) = ch {
            match c {
                "?" => self.shortcuts_open = true,
                "o" => return self.nav(Screen::Overview),
                "t" => return self.nav(Screen::Timeline),
                "r" if self.screen != Screen::Replay => return self.nav(Screen::Replay),
                // As in the TUI: `r` in replay goes back to live.
                "r" => return self.nav(Screen::Live),
                // The TUI's timeline cursor: a/d one step, A/D ten, g/G the edges.
                "a" | "d" if self.screen == Screen::Timeline => {
                    return self.tl_cursor(if c == "d" { 1 } else { -1 });
                }
                "A" | "D" if self.screen == Screen::Timeline => {
                    return self.tl_cursor(if c == "D" { 10 } else { -10 });
                }
                "g" | "G" if self.screen == Screen::Timeline => {
                    return self.tl_edge(c == "G");
                }
                // Replay: A/D scrub 5 minutes, g/G the oldest / newest recorded moment.
                "A" | "D" if self.screen == Screen::Replay => {
                    return self.update(Message::ReplayStep(if c == "D" {
                        REPLAY_PAGE_MS
                    } else {
                        -REPLAY_PAGE_MS
                    }));
                }
                "g" | "G" if self.screen == Screen::Replay => return self.replay_edge(c == "G"),
                // The process record: `e` its environment (the TUI's detail-popup `e`).
                "e" if self.screen == Screen::Record => self.open_env(),
                // A GPU by its index, as the TUI's tab chips count (from 0).
                d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                    let i = usize::from(d.as_bytes()[0] - b'0');
                    let n = if self.screen == Screen::Replay {
                        self.replay.devices.len()
                    } else {
                        self.model.devices.len()
                    };
                    if i < n {
                        return self.update(Message::SelectDevice(i));
                    }
                }
                "+" | "=" if dash => self.zoom_key(0.5),
                "-" if dash => self.zoom_key(2.0),
                "+" | "=" if self.screen == Screen::Timeline => {
                    return self.update(Message::TlZoom(self.timeline.zoom.saturating_sub(1)));
                }
                "-" if self.screen == Screen::Timeline => {
                    return self.update(Message::TlZoom(self.timeline.zoom + 1));
                }
                // As in the TUI: `[` / `]` step through the GPUs in every dashboard mode
                // (the range presets are their buttons; +/− zoom the chart).
                "[" | "]" if dash => return self.step_device(if c == "]" { 1 } else { -1 }),
                // j/k always move the process selection, w/s the events (TUI parity).
                "j" | "k" if dash => {
                    let keys = crate::view::procs::visible_keys(self);
                    self.sel_proc = step_sel(&keys, self.sel_proc.as_ref(), c == "j");
                    self.focus = Focus::Procs;
                }
                "w" | "s" if dash => {
                    let keys = crate::view::feed::visible_keys(self);
                    self.sel_event = step_sel(&keys, self.sel_event.as_ref(), c == "s");
                    self.focus = Focus::Events;
                }
                // The TUI's process keys: `/` filter, `S` sort column, `R` reverse,
                // `x` exited, `u` every GPU, Space the selected process's record.
                "/" if dash => {
                    self.open_drawer();
                    return iced::widget::operation::focus(crate::view::procs::FILTER_ID);
                }
                "S" if dash => return self.update(Message::Sort(self.sort.0.next())),
                "R" if dash => self.sort.1 = !self.sort.1,
                "x" if self.screen == Screen::Live => {
                    self.proc_tab = match self.proc_tab {
                        ProcTab::Running => ProcTab::Exited,
                        ProcTab::Exited => ProcTab::Running,
                    };
                }
                "u" if self.screen == Screen::Live => self.all_gpus = !self.all_gpus,
                " " if dash => {
                    if let Some(k) = self.sel_proc.clone() {
                        self.open_record(k);
                    }
                }
                // `a`/`d`: previous/next GPU live, scrub 10 s in replay (as in the TUI).
                "a" | "d" if self.screen == Screen::Replay => {
                    return self.update(Message::ReplayStep(if c == "d" {
                        10_000
                    } else {
                        -10_000
                    }));
                }
                "a" | "d" if self.screen == Screen::Live => {
                    return self.step_device(if c == "d" { 1 } else { -1 });
                }
                "f" if dash => self.feed_filter = self.feed_filter.next(),
                "p" if self.screen == Screen::Live => self.toggle_live_pause(),
                "e" if dash => self.open_event_detail(),
                "i" if matches!(self.screen, Screen::Live | Screen::Replay) => {
                    self.info_open = true
                }
                "q" => return iced::exit(),
                "K" if self.screen == Screen::Live => match self.sel_proc.clone() {
                    Some(key) => self.ask_kill(key, Sig::Term),
                    None => {
                        self.toast = Some(("Select a process first (↑/↓)".into(), true, self.now()))
                    }
                },
                _ => {}
            }
            return Task::none();
        }
        match k {
            Key::Named(Named::Escape) => match self.screen {
                Screen::Record | Screen::Settings => self.screen = self.prev_screen,
                Screen::Replay | Screen::Timeline | Screen::Report | Screen::Overview => {
                    self.screen = Screen::Live
                }
                Screen::Live => {
                    if !self.filter.is_empty() {
                        self.filter.clear();
                    }
                }
            },
            Key::Named(Named::Tab) if dash => {
                self.focus = match self.focus {
                    Focus::Procs => Focus::Events,
                    Focus::Events => Focus::Procs,
                };
                // Focus on a closed drawer would be invisible: open it.
                self.open_drawer();
            }
            // Replay: PgUp/PgDn scrub 5 minutes, Home/End the recording's edges.
            Key::Named(Named::PageUp | Named::PageDown) if self.screen == Screen::Replay => {
                let later = matches!(k, Key::Named(Named::PageDown));
                return self.update(Message::ReplayStep(if later {
                    REPLAY_PAGE_MS
                } else {
                    -REPLAY_PAGE_MS
                }));
            }
            Key::Named(Named::Home | Named::End) if self.screen == Screen::Replay => {
                return self.replay_edge(matches!(k, Key::Named(Named::End)));
            }
            // Timeline: the keyboard cursor and Enter to replay there (the TUI's drill).
            Key::Named(Named::ArrowLeft | Named::ArrowRight)
                if self.screen == Screen::Timeline && !m.shift() =>
            {
                return self.tl_cursor(if matches!(k, Key::Named(Named::ArrowRight)) {
                    1
                } else {
                    -1
                });
            }
            Key::Named(Named::PageUp | Named::PageDown) if self.screen == Screen::Timeline => {
                return self.tl_cursor(if matches!(k, Key::Named(Named::PageDown)) {
                    10
                } else {
                    -10
                });
            }
            Key::Named(Named::Home | Named::End) if self.screen == Screen::Timeline => {
                return self.tl_edge(matches!(k, Key::Named(Named::End)));
            }
            Key::Named(Named::Enter) if self.screen == Screen::Timeline => {
                let (_, end) = self.timeline.window;
                let at = self.timeline.cursor.unwrap_or(end);
                return self.update(Message::Rewind(None, at));
            }
            // The process record: Enter = its "Rewind to …" button (the TUI detail's
            // Enter: replay from when it was first seen).
            Key::Named(Named::Enter) if self.screen == Screen::Record => {
                let target = self
                    .record
                    .as_ref()
                    .map(|r| (r.dev_id.clone(), r.rewind_ms, r.session_only));
                match target {
                    Some((dev, at, false)) if self.db.is_some() => {
                        return self.update(Message::Rewind(dev, at));
                    }
                    Some(_) => {
                        self.toast = Some((
                            "No recording covers this run, so there is nothing to rewind to."
                                .into(),
                            false,
                            self.now(),
                        ))
                    }
                    None => {}
                }
            }
            // Space: iced names it rather than sending a " " character.
            Key::Named(Named::Space) if dash => {
                if let Some(k) = self.sel_proc.clone() {
                    self.open_record(k);
                }
            }
            Key::Named(Named::Enter) if dash => match self.focus {
                Focus::Procs => {
                    if let Some(k) = self.sel_proc.clone() {
                        self.open_record(k);
                    }
                }
                Focus::Events => {
                    let replay = self.screen == Screen::Replay;
                    if let Some(e) = self.sel_event.clone() {
                        if replay {
                            return self.update(Message::ReplayAt(e.ts_ms));
                        }
                        self.rewind(Some(e.device), e.ts_ms);
                    }
                }
            },
            Key::Named(Named::ArrowDown) | Key::Named(Named::ArrowUp) if dash => {
                let down = matches!(k, Key::Named(Named::ArrowDown));
                match self.focus {
                    Focus::Procs => {
                        let keys = crate::view::procs::visible_keys(self);
                        self.sel_proc = step_sel(&keys, self.sel_proc.as_ref(), down);
                    }
                    Focus::Events => {
                        let keys = crate::view::feed::visible_keys(self);
                        self.sel_event = step_sel(&keys, self.sel_event.as_ref(), down);
                    }
                }
            }
            // Shift+←/→ pan the chart a quarter of its window (the timeline: half a rung).
            Key::Named(Named::ArrowLeft | Named::ArrowRight) if m.shift() => {
                let later = matches!(k, Key::Named(Named::ArrowRight));
                if dash {
                    self.pan_key(later);
                } else if self.screen == Screen::Timeline {
                    return self.update(Message::TlPan(if later { 1 } else { -1 }));
                }
            }
            Key::Named(Named::ArrowLeft) if self.screen == Screen::Replay => {
                return self.update(Message::ReplayStep(-10_000));
            }
            Key::Named(Named::ArrowRight) if self.screen == Screen::Replay => {
                return self.update(Message::ReplayStep(10_000));
            }
            // Live: ←/→ switch GPU, as in the TUI.
            Key::Named(Named::ArrowLeft) if self.screen == Screen::Live => {
                return self.step_device(-1);
            }
            Key::Named(Named::ArrowRight) if self.screen == Screen::Live => {
                return self.step_device(1);
            }
            _ => {}
        }
        Task::none()
    }

    /// Move the timeline's keyboard cursor `steps` of [`TL_CURSOR_STEPS`] (from the
    /// window's right edge when it has none yet), clamped to the window.
    fn tl_cursor(&mut self, steps: i64) -> Task<Message> {
        let (a, b) = self.timeline.window;
        let step = (b.saturating_sub(a) / TL_CURSOR_STEPS).max(1);
        let from = self.timeline.cursor.unwrap_or(b);
        let moved = from.saturating_add_signed(steps.saturating_mul(step as i64));
        self.timeline.cursor = Some(moved.clamp(a, b));
        Task::none()
    }

    /// Home/End (g/G) on the timeline: the cursor to the window's left / right edge.
    fn tl_edge(&mut self, end: bool) -> Task<Message> {
        let (a, b) = self.timeline.window;
        self.timeline.cursor = Some(if end { b } else { a });
        Task::none()
    }

    /// Home/End (g/G) in replay: the oldest / newest recorded moment.
    fn replay_edge(&mut self, newest: bool) -> Task<Message> {
        let span = self
            .replay
            .span
            .or_else(|| self.db.as_ref().and_then(Db::span));
        match span {
            Some((a, b)) => self.update(Message::ReplayAt(if newest { b } else { a })),
            None => Task::none(),
        }
    }

    /// `e` on the process record: the process's environment, under the TUI's rules —
    /// a running, real process of THIS user, re-identified by its start time
    /// (`gpuviewer_core::proc_env`), read once, shown, never kept or recorded.
    fn open_env(&mut self) {
        let Some(r) = &self.record else { return };
        let title = format!("Environment of {} (pid {})", r.name, r.pid);
        let live = r
            .key
            .as_ref()
            .and_then(|k| self.model.ledger.find(k).map(|(rec, gone)| (k, rec, gone)));
        let lines = match live {
            _ if !r.running => Err(format!(
                "pid {} is not running — the environment is read live, never recorded",
                r.pid
            )),
            None => Err(format!(
                "pid {} is not in this session's live list — the environment is read live",
                r.pid
            )),
            Some((_, _, Some(_))) => Err(format!("pid {} already exited", r.pid)),
            Some((k, _, _))
                if self
                    .model
                    .device(&k.dev)
                    .is_some_and(crate::live::Device::is_simulated) =>
            {
                Err(format!(
                    "pid {} is a simulated process (--mock) — no environment to read",
                    r.pid
                ))
            }
            Some((_, rec, None)) => {
                gpuviewer_core::proc_env::environ_of(r.pid, rec.sample.start_ms)
            }
        };
        self.env_view = Some((title, lines));
    }

    /// Open the "Processes & events" drawer (the keyboard acts on it).
    fn open_drawer(&mut self) {
        self.drawer_small_open = true;
        if !self.settings.drawer_open {
            self.settings.drawer_open = true;
            self.save_settings();
        }
    }

    /// `p`: freeze the live chart's window where it is, or follow now again — the TUI's
    /// pause. Frames keep arriving (and recording); only the picture stops moving, and
    /// the chart caption says so.
    pub(super) fn toggle_live_pause(&mut self) {
        let (span, end) = self.live_key();
        self.live_zoom = match end {
            Some(_) => (span != self.range.ms()).then_some(LiveZoom {
                span_ms: span,
                end: None,
            }),
            None => Some(LiveZoom {
                span_ms: span,
                end: Some(self.live_edge()),
            }),
        };
        self.refresh_range(false);
    }

    /// `e`: the selected event (else the newest shown) in full.
    fn open_event_detail(&mut self) {
        let replay_at = (self.screen == Screen::Replay).then_some(self.replay.at);
        let evs = crate::view::feed::events(self, replay_at);
        let pick = match &self.sel_event {
            Some(k) => evs.iter().find(|e| EvKey::of(e) == *k),
            None => evs.first(),
        };
        match pick {
            Some(e) => self.event_detail = Some(e.clone()),
            None => self.toast = Some(("No event to show here".into(), false, self.now())),
        }
    }

    /// Shift+←/→: pan the main chart a quarter of its window, earlier or later.
    pub(super) fn pan_key(&mut self, later: bool) {
        let (a, b) = match self.screen {
            Screen::Replay => self.replay.window,
            _ => self.live_window(),
        };
        let q = (b.saturating_sub(a) / 4).min(i64::MAX as u64) as i64;
        self.on_gesture(Gesture::Pan(if later { q } else { -q }));
    }

    /// `+`/`-`: zoom the main chart. On Live while following now the zoom is anchored
    /// at the live edge, so the chart KEEPS following now — as the TUI's `+`/`-` step its
    /// live window and stay live (cycle-1 grading: zooming around the window's middle
    /// left "now" and froze the chart on a past, often unrecorded, window). A held Live
    /// window and Replay zoom around their middle.
    pub(super) fn zoom_key(&mut self, factor: f64) {
        let (a, b) = match self.screen {
            Screen::Replay => self.replay.window,
            _ => self.live_window(),
        };
        let following = self.screen != Screen::Replay && self.live_key().1.is_none();
        let at = if following { b } else { a + (b - a) / 2 };
        self.on_gesture(Gesture::Zoom { at, factor });
    }

    pub(super) fn nav(&mut self, s: Screen) -> Task<Message> {
        if matches!(s, Screen::Record | Screen::Settings)
            && !matches!(self.screen, Screen::Record | Screen::Settings)
        {
            self.prev_screen = self.screen;
        }
        self.screen = s;
        match s {
            Screen::Timeline => self.load_timeline(),
            Screen::Replay => {
                if self.replay.at == 0 {
                    let at = self
                        .db
                        .as_ref()
                        .and_then(Db::span)
                        .map(|(_, b)| b)
                        .unwrap_or(0);
                    let dev = self.model.devices.get(self.sel).map(|d| d.id.clone());
                    self.rewind(dev, at);
                } else {
                    self.load_replay();
                }
            }
            Screen::Report => {
                if self.report_stale() {
                    return self.load_report();
                }
            }
            Screen::Live => self.refresh_range(true),
            Screen::Overview => self.refresh_overview(true),
            _ => {}
        }
        Task::none()
    }

    pub(super) fn save_settings(&mut self) {
        if self.fixed_now.is_some() {
            return; // tests never write the user's config
        }
        if let Err(e) = self.settings.save() {
            self.toast = Some((format!("Settings not saved: {e}"), true, self.now()));
        }
    }
}

/// PgUp/PgDn and A/D in replay: five minutes, as in the TUI.
pub const REPLAY_PAGE_MS: i64 = 5 * 60_000;

/// A key that only modifies another (Shift before `K`, Ctrl, Alt, …) — never an answer
/// to the end-process confirm, so it must not cancel it.
pub(super) fn is_modifier(k: &Key) -> bool {
    matches!(
        k,
        Key::Named(
            Named::Shift
                | Named::Control
                | Named::Alt
                | Named::AltGraph
                | Named::Super
                | Named::Meta
                | Named::Hyper
                | Named::Fn
                | Named::FnLock
                | Named::CapsLock
                | Named::NumLock
                | Named::ScrollLock
                | Named::Symbol
                | Named::SymbolLock
        )
    )
}
