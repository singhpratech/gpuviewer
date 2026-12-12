//! History loads, all in `update` (views never query): the live range backfill, replay,
//! timeline, report (shelled out to `gpuviewer report --json`), process records and export.

use super::*;

impl App {
    /// (Re)load the recorded rows behind the live chart's window — whatever reaches past
    /// the live buffer reads the recording. A window following now is refetched every
    /// 30 s; a fixed (zoomed or panned) one is fetched with half a span of margin on
    /// each side, so panning inside it costs no query.
    pub fn refresh_range(&mut self, force: bool) {
        let Some(dev) = self.model.devices.get(self.sel).map(|d| d.id.clone()) else {
            return;
        };
        let now = self.now();
        let key = self.live_key();
        let (t0, t1) = self.live_window();
        let c = &self.range_cache;
        let fresh = match key.1 {
            None => c.key == Some(key) && now.saturating_sub(c.fetched_ms) < 30_000,
            Some(_) => c.key.map(|k| k.0) == Some(key.0) && c.fetched.0 <= t0 && c.fetched.1 >= t1,
        };
        if !force && c.dev.as_ref() == Some(&dev) && fresh {
            return;
        }
        let (from, to) = match key.1 {
            None => (now.saturating_sub(key.0), now),
            Some(_) => (
                t0.saturating_sub(key.0 / 2),
                t1.saturating_add(key.0 / 2).min(now.max(t1)),
            ),
        };
        if self.db.is_none() {
            self.open_db();
        }
        let Some(db) = &self.db else {
            self.range_cache = RangeCache {
                dev: Some(dev),
                key: Some(key),
                fetched: (from, to),
                fetched_ms: now,
                ..Default::default()
            };
            return;
        };
        let (tier, rows) = db.rollups_auto(&dev, from, to, now);
        let events = db.events(from, to);
        self.range_cache = RangeCache {
            dev: Some(dev),
            key: Some(key),
            fetched: (from, to),
            fetched_ms: now,
            tier: Some(tier),
            rows,
            events,
        };
    }

    /// The overview's 5-minute sparklines reach back past this window's own session:
    /// every device's recorded 10 s rows for the window, refetched at most every 10 s.
    pub fn refresh_overview(&mut self, force: bool) {
        let now = self.now();
        if !force
            && self
                .overview_rows
                .as_ref()
                .is_some_and(|(at, _)| now.saturating_sub(*at) < 10_000)
        {
            return;
        }
        if self.db.is_none() {
            self.open_db();
        }
        let Some(db) = &self.db else {
            self.overview_rows = None;
            return;
        };
        let t1 = self.model.last_frame_ms.unwrap_or(now);
        let t0 = t1.saturating_sub(crate::view::overview::SPARK_MS);
        let rows = self
            .model
            .devices
            .iter()
            .map(|d| (d.id.clone(), db.rollups(&d.id, t0, t1, Tier::TenSec)))
            .collect();
        self.overview_rows = Some((now, rows));
    }

    /// The cached range rows belong to another device than the selected one (or were
    /// never loaded): the live chart cannot tell recorded from unrecorded time yet.
    pub fn range_cache_stale_device(&self) -> bool {
        self.range_cache.dev.as_ref() != self.model.devices.get(self.sel).map(|d| &d.id)
    }

    pub fn rewind(&mut self, dev: Option<DeviceId>, at: u64) {
        if self.db.is_none() {
            self.open_db();
        }
        if self.db.is_none() {
            self.toast = Some((
                "Nothing to rewind: no recording is readable yet.".into(),
                true,
                self.now(),
            ));
            return;
        }
        if !matches!(self.screen, Screen::Replay) {
            self.prev_screen = self.screen;
        }
        self.screen = Screen::Replay;
        self.replay.at = at;
        self.replay.devices = self.db.as_ref().map(Db::devices).unwrap_or_default();
        if let Some(d) = dev {
            if let Some(i) = self.replay.devices.iter().position(|r| r.device_id == d) {
                self.replay.sel = i;
            }
        }
        self.replay_follow_cursor();
        self.load_replay();
    }

    pub fn load_replay(&mut self) {
        let Some(db) = &self.db else { return };
        let r = &mut self.replay;
        if r.devices.is_empty() {
            r.devices = db.devices();
        }
        r.span = db.span();
        if let Some((a, b)) = r.span {
            r.at = gpuviewer_history::clamp_ms(r.at, a, b);
        }
        r.sel = r.sel.min(r.devices.len().saturating_sub(1));
        let at = r.at;
        let (from, to) = r.zoom.unwrap_or((
            at.saturating_sub(45 * 60_000),
            at.saturating_add(15 * 60_000),
        ));
        r.window = (from, to);
        r.rows.clear();
        r.procs.clear();
        r.at_rows.clear();
        let now = self.fixed_now.unwrap_or_else(now_ms);
        for (i, d) in r.devices.iter().enumerate() {
            let rows = db.rollups(
                &d.device_id,
                at.saturating_sub(20_000),
                at + 10_000,
                Tier::TenSec,
            );
            let at_row = rows
                .iter()
                .rev()
                .find(|x| x.bucket_ms <= at)
                .or(rows.first())
                .cloned();
            r.at_rows.push(at_row);
            if i == r.sel {
                let (tier, rows) = db.rollups_auto(&d.device_id, from, to, now.max(to));
                r.tier = Some(tier);
                r.rows = rows;
                r.procs = db.processes_at(&d.device_id, at);
            }
        }
        r.events = db.events(from, to);
    }

    pub fn load_timeline(&mut self) {
        if self.db.is_none() {
            self.open_db();
        }
        let Some(db) = &self.db else { return };
        self.timeline.span = db.span();
        let now = self.now();
        let span = ZOOMS[self.timeline.zoom].0;
        let end = self.timeline.end.unwrap_or(now);
        let from = end.saturating_sub(span);
        let tier = if self.timeline.zoom == 0 || span <= 3 * 3_600_000 {
            Tier::TenSec
        } else {
            Tier::OneMin
        };
        self.timeline.window = (from, end);
        // A zoom or pan keeps the keyboard cursor inside the new window.
        self.timeline.cursor = self.timeline.cursor.map(|c| c.clamp(from, end));
        self.timeline.strips = db
            .devices()
            .into_iter()
            .map(|d| {
                let mut rows = db.rollups(&d.device_id, from, end, tier);
                let mut t = tier;
                if rows.is_empty() && tier == Tier::TenSec {
                    t = Tier::OneMin;
                    rows = db.rollups(&d.device_id, from, end, t);
                }
                (d, t, rows)
            })
            .collect();
        self.timeline.events = db.events(from, end);
    }

    /// No report yet, or the shown one is older than [`REPORT_MAX_AGE_MS`].
    pub(super) fn report_stale(&self) -> bool {
        !self.report.loading
            && (self.report.result.is_none()
                || self.now().saturating_sub(self.report.loaded_ms) >= REPORT_MAX_AGE_MS)
    }

    pub(super) fn load_report(&mut self) -> Task<Message> {
        let Some(bin) = self.gpuviewer_bin.clone() else {
            self.report.result = Some(Err("the gpuviewer binary was not found".into()));
            return Task::none();
        };
        self.report.loading = true;
        let args = self.opts.report_args(self.report.span);
        Task::perform(
            procs::blocking(move || {
                procs::run_capture(&bin, &args).and_then(|out| wire::parse_report(&out))
            }),
            Message::ReportLoaded,
        )
    }

    pub fn open_record(&mut self, key: ProcKey) {
        if self.db.is_none() {
            self.open_db();
        }
        let live = self.model.ledger.find(&key);
        let device = self.model.device(&key.dev);
        let label = self.device_label(&key.dev);
        let extra: Vec<Event> = self.model.events.iter().cloned().collect();
        self.record = Some(record::build(
            &key,
            live,
            device,
            label,
            self.db.as_ref(),
            &extra,
        ));
        if !matches!(self.screen, Screen::Record) {
            self.prev_screen = self.screen;
        }
        self.screen = Screen::Record;
    }

    pub fn device_label(&self, id: &DeviceId) -> String {
        if let Some(i) = self.model.device_index(id) {
            return format!("GPU{i} {}", self.model.devices[i].name);
        }
        let rows = self.db.as_ref().map(Db::devices).unwrap_or_default();
        rows.iter()
            .position(|d| d.device_id == *id)
            .map(|i| format!("GPU{i} {}", rows[i].name))
            .unwrap_or_else(|| gpuviewer_core::printable(&id.0).into_owned())
    }

    pub(super) fn export(&mut self) -> Task<Message> {
        let Some(r) = &self.record else {
            return Task::none();
        };
        let Some(bin) = self.gpuviewer_bin.clone() else {
            self.toast = Some((
                "Export needs the gpuviewer binary (not found)".into(),
                true,
                self.now(),
            ));
            return Task::none();
        };
        let Some(dir) = cli::downloads_dir() else {
            self.toast = Some((
                "No Downloads or data folder to export into".into(),
                true,
                self.now(),
            ));
            return Task::none();
        };
        let now = self.now();
        let safe: String = r
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let out = dir.join(format!(
            "gpuviewer-{}-{}-{}.gpvr",
            if safe.is_empty() {
                "process".into()
            } else {
                safe
            },
            r.pid,
            crate::fmt::file_stamp(r.first_ms)
        ));
        let args = self
            .opts
            .export_args(r.first_ms, r.last_ms.min(now), now, &out);
        Task::perform(
            procs::blocking(move || {
                procs::run_capture(&bin, &args).map(|_| out.display().to_string())
            }),
            Message::Exported,
        )
    }
}
