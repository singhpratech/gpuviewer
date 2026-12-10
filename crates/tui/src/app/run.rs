//! The TUI's run loop: terminal setup, input polling (stdin `poll(2)` on unix — a hung-up
//! tty must end the session, not spin), drawing, and the clean exit with the stop mark.

use super::*;

impl App {
    pub fn run(mut self) -> Result<()> {
        // A bare pty (e.g. `script` captures) reports a 0×0 size; the fullscreen viewport
        // would autoresize to an empty buffer and draw nothing. Pin a fixed 80×24 viewport
        // instead — `Viewport::Fixed` is never autoresized, and a pty that can't report a
        // size won't deliver meaningful resize events either. Real terminals report a
        // nonzero size and keep the normal resize-tracking fullscreen path.
        let zero_sized = ratatui::crossterm::terminal::size()
            .map(|(w, h)| w == 0 || h == 0)
            .unwrap_or(false);
        // The hook in force before ratatui wraps it (the default one that prints the
        // panic): non-UI panics go straight to it — see `install_ui_panic_hook`.
        let base: SharedHook = std::sync::Arc::new(std::panic::take_hook());
        {
            let b = std::sync::Arc::clone(&base);
            std::panic::set_hook(Box::new(move |info| b(info)));
        }
        let init = if zero_sized {
            let (w, h) = FALLBACK_SIZE;
            ratatui::try_init_with_options(TerminalOptions {
                viewport: Viewport::Fixed(Rect::new(0, 0, w, h)),
            })
        } else {
            ratatui::try_init()
        };
        // No terminal to draw on (cron, a service, no controlling tty): `ratatui::init`
        // panicked here ("failed to initialize terminal", exit 101). Say what is wrong and
        // name the modes that need no terminal — after undoing what did get set up and
        // stopping the collector cleanly, so the recording still gets its stop mark.
        let mut terminal = match init {
            Ok(t) => t,
            Err(e) => {
                let _ = ratatui::crossterm::terminal::disable_raw_mode();
                let _ = std::panic::take_hook();
                let b = std::sync::Arc::clone(&base);
                std::panic::set_hook(Box::new(move |info| b(info)));
                self.collector.shutdown();
                anyhow::bail!(
                    "cannot open a terminal for the TUI ({e}) — run it in a terminal, or use \
                     --json / --once (or `gpuviewer report`) for scripts, services and pipes"
                );
            }
        };
        // Mouse capture must be released on EVERY way out, or the user's shell receives
        // raw mouse escape sequences after we exit: the normal return below, a UI-thread
        // panic (the hook wraps ratatui's own restoring hook), the first termination
        // signal (it leaves the loop through the normal return), and the second,
        // immediate-exit signal (signals.rs writes the release sequence while
        // `terminal_dirty` is set).
        let mouse = self.mouse;
        if mouse {
            set_mouse_capture(true);
        }
        mark_ui_thread();
        let restoring = std::panic::take_hook();
        install_ui_panic_hook(base, restoring, mouse);
        crate::signals::set_terminal_dirty(true);
        let res = self.event_loop(&mut terminal);
        if mouse {
            set_mouse_capture(false);
        }
        // NOT `ratatui::restore()`: on a hung-up terminal its failure is `eprintln!`ed to
        // that same dead tty, which panics ("failed printing to stderr"), whose restoring
        // panic hook prints again — a double panic, SIGABRT and a core dump, with the
        // collector never stopped (no stop mark, recording tail lost). Nothing is
        // listening, so a failed restore is simply ignored — and the Terminal is not
        // dropped either: its Drop `eprintln!`s a failed show-cursor the same way.
        if ratatui::try_restore().is_err() {
            std::mem::forget(terminal);
        }
        crate::signals::set_terminal_dirty(false);
        // A detached collector thread would be killed mid-recording when main returns —
        // losing the partial rollup tail AND the session's `recording_stopped` mark, so
        // every TUI quit would read as a crash to the next session. Stop it cooperatively
        // (bounded — see `Collector::shutdown`) after the terminal is restored, so the
        // screen is back even if the wait runs its full grace.
        self.collector.shutdown();
        res
    }

    /// Wait up to `timeout` for terminal input: `Some(true)` when crossterm has an event
    /// to read, `Some(false)` when none came, `None` when the terminal hung up.
    ///
    /// Why not just `event::poll`: crossterm 0.29's unix reader loops on `read()` until
    /// it parses an event and never breaks on EOF — on a hung-up tty (the window closed,
    /// an SSH session dropped) it spun at 100% CPU forever, inside the poll, so the loop
    /// never got back to the SIGHUP flag either. Here crossterm is only ever asked with a
    /// zero timeout, after `poll(2)` has shown the fd alive; the wait itself is ours, and
    /// a POLLHUP ends the session. (Residual: a hangup landing in the microseconds
    /// between our check and crossterm's read still spins — far from "every time".)
    #[cfg(unix)]
    pub(super) fn poll_input_unix(timeout: Duration) -> Result<Option<bool>> {
        enum Tty {
            Ready,
            Idle,
            Gone,
        }
        fn wait(timeout: Duration) -> Tty {
            let mut p = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
            // SAFETY: one valid pollfd on the stack, for the duration of the call.
            let r = unsafe { libc::poll(&mut p, 1, ms) };
            if r <= 0 {
                // Timeout, or EINTR from a signal — the caller re-checks the flag.
                Tty::Idle
            } else if p.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                Tty::Gone
            } else {
                Tty::Ready
            }
        }
        if matches!(wait(Duration::ZERO), Tty::Gone) {
            return Ok(None);
        }
        // Events crossterm already buffered (several keys from one read) never show on
        // the fd again: drain those first.
        if event::poll(Duration::ZERO)? {
            return Ok(Some(true));
        }
        Ok(match wait(timeout) {
            Tty::Gone => None,
            Tty::Idle => Some(false),
            Tty::Ready => Some(event::poll(Duration::ZERO)?),
        })
    }

    /// See [`Self::poll_input_unix`]. crossterm reads stdin when it is a tty and opens
    /// `/dev/tty` otherwise; only the former is `gated` (and is every normal launch).
    /// Decided ONCE, at session start: after a hangup `isatty(0)` itself fails (EIO), so
    /// asking per call would drop back to the spinning path exactly when it matters.
    pub(super) fn poll_input(gated: bool, timeout: Duration) -> Result<Option<bool>> {
        #[cfg(unix)]
        if gated {
            return Self::poll_input_unix(timeout);
        }
        #[cfg(not(unix))]
        let _ = gated;
        Ok(Some(event::poll(timeout)?))
    }

    pub(super) fn stdin_is_tty() -> bool {
        #[cfg(unix)]
        // SAFETY: isatty on fd 0 has no preconditions.
        return unsafe { libc::isatty(0) } == 1;
        #[cfg(not(unix))]
        false
    }

    pub(super) fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
        let gated = Self::stdin_is_tty();
        loop {
            // Re-query the timeline overview if the collector ticked since it was built
            // — a stale window presented as "ending now" would be a quiet lie.
            self.timeline_tick();
            // Same rule for the live chart window where it reaches past the RAM ring.
            self.chart_backfill_tick(false);
            // And for the live story selection: new events shift the newest-first feed.
            self.live_story_follow();
            let area = {
                let shared = self.collector.shared.lock().unwrap();
                let n = shared.infos.len();
                if n > 0 && self.selected >= n {
                    self.selected = n - 1;
                }
                terminal.draw(|f| crate::ui::render(f, self, &shared))?.area
            };
            // The timeline cursor steps by one rendered column, so the key handler needs
            // the width the strips were actually drawn at; the mouse needs the whole area.
            self.timeline_cols = crate::ui::timeline_strip_cols(area.width);
            self.last_area = area;

            // SIGTERM/SIGHUP (a dropped SSH session, `kill`): leave through the same door
            // as `q`, so `run` restores the terminal and the collector writes its stop
            // mark and flushes the recording tail.
            if crate::signals::requested() {
                return Ok(());
            }
            let Some(ready) = Self::poll_input(gated, Duration::from_millis(250))? else {
                // The terminal hung up (window closed, SSH dropped): there is no one to
                // draw for — leave through the same door as `q`.
                return Ok(());
            };
            if ready {
                let ev = event::read()?;
                if let TermEvent::Mouse(m) = ev {
                    self.handle_mouse(m);
                    continue;
                }
                if let TermEvent::Key(key) = ev {
                    if key.kind != KeyEventKind::Press {
                        continue;
                    }
                    // Raw mode turns Ctrl-C into a key event instead of SIGINT. Without
                    // this arm it fell through to the bare 'c' binding and toggled the
                    // chart style — the universal "quit" key did something else entirely.
                    if is_ctrl_c(key.code, key.modifiers) {
                        return Ok(());
                    }
                    if self.handle_key(key.code) == KeyOutcome::Quit {
                        return Ok(());
                    }
                }
            }
        }
    }
}
