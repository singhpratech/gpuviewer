//! The bulk of `update`: every message that is not a gesture, feed line or key.

use super::*;

impl App {
    pub(super) fn update_rest(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::SystemDark(d) => self.system_dark = d,
            Message::Nav(s) => return self.nav(s),
            // Kept in the OS's logical pixels (iced reports layout units).
            Message::Resized(w, h) => {
                self.win_w = w * self.ui_scale();
                self.win_h = h * self.ui_scale();
            }
            Message::SelectDevice(i) => {
                if self.screen == Screen::Replay {
                    self.replay.sel = i;
                    self.load_replay();
                } else {
                    self.sel = i;
                    if self.screen == Screen::Overview {
                        self.screen = Screen::Live;
                    }
                    self.refresh_range(true);
                }
            }
            Message::OpenDevice { idx, narrow } => {
                if narrow {
                    self.rail_narrow_open = true;
                } else if self.settings.rail_collapsed {
                    self.settings.rail_collapsed = false;
                    self.save_settings();
                }
                return self.update(Message::SelectDevice(idx));
            }
            Message::Range(r) => {
                self.range = r;
                self.live_zoom = None;
                self.refresh_range(true);
            }
            Message::ToggleSeries(m) => self.shown.toggle(m),
            // Promoting the reading that is already the sole series brings every
            // series back (the way out of a promote without unticking chips one by one).
            Message::Promote(m) => {
                self.shown = if self.shown.sole() == Some(m) {
                    Shown::all()
                } else {
                    Shown::only(m)
                }
            }
            Message::ToggleRail { narrow } => {
                if narrow {
                    self.rail_narrow_open = !self.rail_narrow_open;
                } else {
                    self.settings.rail_collapsed = !self.settings.rail_collapsed;
                    self.save_settings();
                }
            }
            Message::ToggleDetails => self.details_open = !self.details_open,
            Message::ToggleDrawer { small } => {
                if small {
                    self.drawer_small_open = !self.drawer_small_open;
                } else {
                    self.settings.drawer_open = !self.settings.drawer_open;
                    self.save_settings();
                }
            }
            Message::QuitTray => {
                let Some(lock) = self.tray_lock.clone() else {
                    return Task::none();
                };
                return Task::perform(
                    procs::blocking(move || {
                        crate::trayctl::quit(&lock)?;
                        // Its clean stop writes the recording's tail first: give it a
                        // moment before the re-probe says whether it is gone.
                        std::thread::sleep(std::time::Duration::from_millis(1500));
                        Ok(())
                    }),
                    Message::TrayQuit,
                );
            }
            Message::TrayQuit(r) => {
                self.probe_tray();
                let now = self.now();
                self.toast = Some(match r {
                    Ok(()) if self.tray_running() => (
                        "gpuviewer-tray was asked to quit and is still finishing.".into(),
                        false,
                        now,
                    ),
                    Ok(()) => ("gpuviewer-tray quit.".into(), false, now),
                    Err(e) => (format!("Could not quit gpuviewer-tray: {e}"), true, now),
                });
                self.refresh_rec_status();
            }
            Message::ProcTab(t) => self.proc_tab = t,
            Message::Filter(f) => self.filter = f,
            Message::Sort(c) => {
                self.sort = if self.sort.0 == c {
                    (c, !self.sort.1)
                } else {
                    (c, !matches!(c, Col::Pid | Col::Process | Col::User))
                };
            }
            Message::SelectProc(k) => {
                self.sel_proc = Some(k);
                self.focus = Focus::Procs;
            }
            Message::OpenProc(k) => self.open_record(k),
            Message::OpenRecorded(dev, pid, at) => {
                self.open_record(ProcKey {
                    dev,
                    pid,
                    first_seen_ms: at,
                });
            }
            Message::FeedFilter(f) => self.feed_filter = f,
            Message::Rewind(dev, at) => self.rewind(dev, at),
            Message::TlZoom(z) => {
                self.timeline.zoom = z.min(ZOOMS.len() - 1);
                self.load_timeline();
            }
            Message::TlPan(dir) => {
                let span = ZOOMS[self.timeline.zoom].0;
                let end = self.timeline.end.unwrap_or_else(|| self.now());
                let new = (end as i64 + dir * span as i64 / 2).max(span as i64) as u64;
                self.timeline.end = (new < self.now()).then_some(new);
                self.load_timeline();
            }
            Message::TlGesture(g) => {
                let (zoom, end) =
                    timeline_gesture(self.timeline.zoom, self.timeline.end, g, self.now());
                self.timeline.zoom = zoom;
                self.timeline.end = end;
                self.load_timeline();
            }
            Message::TlNow => {
                self.timeline.end = None;
                self.load_timeline();
            }
            Message::ReplayAt(t) => {
                self.replay.at = t;
                self.replay_follow_cursor();
                self.load_replay();
            }
            Message::ReplayStep(d) => {
                let (a, b) = self.replay.span.unwrap_or((0, u64::MAX));
                self.replay.at =
                    gpuviewer_history::clamp_ms(self.replay.at.saturating_add_signed(d), a, b);
                self.replay_follow_cursor();
                self.load_replay();
            }
            Message::ReplayEvent(next) => {
                let at = self.replay.at;
                let evs = self.db.as_ref().map(|db| {
                    if next {
                        db.events(at.saturating_add(1), self.now())
                    } else {
                        db.events(0, at.saturating_sub(1))
                    }
                });
                let pick = evs.and_then(|v| {
                    let v: Vec<_> = v
                        .into_iter()
                        .filter(|e| e.kind != EventKind::ProcessAttached)
                        .collect();
                    if next {
                        v.first().cloned()
                    } else {
                        v.last().cloned()
                    }
                });
                if let Some(e) = pick {
                    self.replay.at = e.ts_ms;
                    if let Some(i) = self
                        .replay
                        .devices
                        .iter()
                        .position(|d| d.device_id == e.device)
                    {
                        self.replay.sel = i;
                    }
                    self.replay_follow_cursor();
                    self.load_replay();
                }
            }
            Message::Export => return self.export(),
            Message::Exported(r) => {
                let now = self.now();
                self.toast = Some(match r {
                    Ok(p) => (format!("Exported {p}"), false, now),
                    Err(e) => (format!("Export failed: {e}"), true, now),
                });
            }
            Message::ReportSpan(s) => {
                self.report.span = s;
                return self.load_report();
            }
            Message::ReportLoaded(r) => {
                self.report.loading = false;
                self.report.result = Some(r);
                self.report.loaded_ms = self.now();
            }
            Message::SetTheme(t) => {
                self.settings.theme = t;
                self.save_settings();
            }
            Message::SetUiScale(p) => {
                self.settings.ui_scale_pct = p;
                self.save_settings();
            }
            Message::SetMemUnits(u) => {
                self.settings.units.mem = u;
                self.save_settings();
            }
            Message::SetTempUnits(u) => {
                self.settings.units.temp = u;
                self.save_settings();
            }
            Message::SetInterval(ms) => {
                // A new spec restarts the child at the new cadence.
                self.settings.interval_ms = ms;
                self.save_settings();
            }
            Message::SetKeepTray(on) => {
                self.settings.keep_tray = on;
                self.save_settings();
                self.probe_tray();
                if self.tray_owns_recording() && !matches!(self.child, ChildState::Detached) {
                    return self.launch_tray_task();
                }
            }
            Message::SetAutostart(on) => {
                let Some(bin) = self.tray_bin.clone() else {
                    self.autostart = Some(Err("gpuviewer-tray was not found".into()));
                    return Task::none();
                };
                let src = self.opts.source_args();
                return Task::perform(
                    procs::blocking(move || procs::tray_autostart(&bin, &src, Some(on))),
                    Message::Autostart,
                );
            }
            Message::Autostart(r) => self.autostart = Some(r),
            Message::TrayLaunched(t) => {
                if let TrayLaunch::Failed(e) = &t {
                    // Visible, not only in the recording pill's tooltip: nothing records.
                    self.toast = Some((
                        format!("The recording tray did not start: {e}"),
                        true,
                        self.now(),
                    ));
                }
                self.tray = Some(t);
                self.probe_tray();
                self.refresh_rec_status();
            }
            Message::Key(k) => return self.on_key(k, keyboard::Modifiers::empty()),
            Message::DismissToast => self.toast = None,
            Message::Shortcuts(open) => {
                self.shortcuts_open = open;
                if open {
                    self.about_open = false;
                }
            }
            Message::About(open) => {
                self.about_open = open;
                if open {
                    self.shortcuts_open = false;
                }
            }
            Message::OpenUrl(url) => {
                if let Err(e) = crate::procs::open_url(url) {
                    self.toast = Some((format!("Could not open {url}: {e}"), true, self.now()));
                }
            }
            _ => {}
        }
        Task::none()
    }
}

/// The timeline after a chart gesture: `(zoom rung, right edge or None = now)`. The
/// wheel steps one rung of [`ZOOMS`] keeping the time under the cursor in place; a drag
/// pans; a drag-select picks the smallest rung that holds the selection, centred on it;
/// a double-click follows now again. A window never reaches past `now`.
pub fn timeline_gesture(
    zoom: usize,
    end: Option<u64>,
    g: Gesture,
    now: u64,
) -> (usize, Option<u64>) {
    let zoom = zoom.min(ZOOMS.len() - 1);
    let span = ZOOMS[zoom].0;
    let t1 = end.unwrap_or(now).min(now);
    let t0 = t1.saturating_sub(span);
    let settle = |z: usize, e: u64| -> (usize, Option<u64>) {
        let e = e.max(ZOOMS[z].0);
        (z, (e < now).then_some(e))
    };
    match g {
        Gesture::Reset => (zoom, None),
        Gesture::Pan(ms) => settle(zoom, t1.saturating_add_signed(ms)),
        Gesture::Zoom { at, factor } => {
            let z = if factor < 1.0 {
                zoom.saturating_sub(1)
            } else if factor > 1.0 {
                (zoom + 1).min(ZOOMS.len() - 1)
            } else {
                zoom
            };
            let at = at.clamp(t0, t1);
            // Keep `at` at the same fraction of the window.
            let frac = (t1 - at) as f64 / span.max(1) as f64;
            let e = at.saturating_add((frac * ZOOMS[z].0 as f64) as u64);
            settle(z, e)
        }
        Gesture::Select(a, b) => {
            let (a, b) = (a.min(b), a.max(b));
            let z = ZOOMS
                .iter()
                .position(|(s, _)| *s >= b - a)
                .unwrap_or(ZOOMS.len() - 1);
            settle(z, (a + (b - a) / 2).saturating_add(ZOOMS[z].0 / 2))
        }
    }
}
