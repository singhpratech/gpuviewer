//! Application state, messages, update and subscriptions. Rendering lives in `view/`.

use std::path::PathBuf;

use gpuviewer_core::proc_signal::{self, Sig};
use gpuviewer_core::{now_ms, DeviceId, Event, EventKind, Severity};
use gpuviewer_history::{DeviceRow, ProcessRollup, SampleRollup, Tier};
use iced::keyboard::{self, key::Named, Key};
use iced::{Subscription, Task};

use crate::chart::{apply_gesture, Gesture};
use crate::cli::{self, Options};
use crate::fmt::{MemUnits, TempUnits};
use crate::history::Db;
use crate::ledger::ProcKey;
use crate::live::{ChildRecording, LiveModel};
use crate::procs::{self, ChildSpec, Feed, TrayLaunch};
use crate::record::{self, RecordData};
use crate::settings::Settings;
use crate::theme::{Pal, ThemePref};
use crate::wire::{self, Line, Report};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Live,
    Overview,
    Timeline,
    Replay,
    Record,
    Report,
    Settings,
}

/// The live chart's time range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Range {
    M1,
    M5,
    M15,
    H1,
    H24,
}

impl Range {
    pub const ALL: [Range; 5] = [Range::M1, Range::M5, Range::M15, Range::H1, Range::H24];

    pub fn ms(self) -> u64 {
        match self {
            Range::M1 => 60_000,
            Range::M5 => 5 * 60_000,
            Range::M15 => 15 * 60_000,
            Range::H1 => 3_600_000,
            Range::H24 => 24 * 3_600_000,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Range::M1 => "1m",
            Range::M5 => "5m",
            Range::M15 => "15m",
            Range::H1 => "1h",
            Range::H24 => "24h",
        }
    }
}

/// A reading the main chart can plot. The legend chips toggle them; the sparkline strip
/// promotes one to be the only series.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Metric {
    Util,
    Vram,
    Power,
    Temp,
    Clock,
    Fan,
}

impl Metric {
    pub const ALL: [Metric; 6] = [
        Metric::Util,
        Metric::Vram,
        Metric::Power,
        Metric::Temp,
        Metric::Clock,
        Metric::Fan,
    ];

    fn bit(self) -> u8 {
        1 << Metric::ALL.iter().position(|&m| m == self).unwrap_or(0)
    }
}

/// Which readings the main chart plots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown(u8);

impl Default for Shown {
    /// Utilization and VRAM: the questions people open a GPU monitor with.
    fn default() -> Self {
        Shown(Metric::Util.bit() | Metric::Vram.bit())
    }
}

impl Shown {
    pub fn has(self, m: Metric) -> bool {
        self.0 & m.bit() != 0
    }

    pub fn toggle(&mut self, m: Metric) {
        self.0 ^= m.bit();
    }

    pub fn only(m: Metric) -> Shown {
        Shown(m.bit())
    }

    /// The single series on, if exactly one is.
    pub fn sole(self) -> Option<Metric> {
        (self.0.count_ones() == 1).then(|| Metric::ALL.into_iter().find(|&m| self.has(m)))?
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcTab {
    Running,
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Col {
    Pid,
    Process,
    User,
    Vram,
    Gpu,
    Cpu,
    Runtime,
}

/// Which drawer pane the arrow keys and Enter act on (Tab switches), as in the TUI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Procs,
    Events,
}

/// A feed row's identity (selection survives new events arriving above it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvKey {
    pub ts_ms: u64,
    pub device: DeviceId,
    pub title: String,
}

impl EvKey {
    pub fn of(e: &Event) -> EvKey {
        EvKey {
            ts_ms: e.ts_ms,
            device: e.device.clone(),
            title: e.title.clone(),
        }
    }
}

/// The live chart zoomed away from its preset: `span_ms` wide, ending at `end` — or at
/// the newest frame (following now) when `end` is `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveZoom {
    pub span_ms: u64,
    pub end: Option<u64>,
}

/// The confirm step for ending a process: the identity captured when it was asked for
/// (pid AND start time), so the signal reaches the process the user saw or nobody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KillAsk {
    pub key: ProcKey,
    pub pid: u32,
    pub name: String,
    pub user: Option<String>,
    pub start_ms: Option<u64>,
    /// The signal the menu item chose (the dialog's primary button).
    pub sig: Sig,
}

/// What the display reports, for the automatic interface scale (see
/// [`crate::settings::effective_scale`]).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Display {
    /// The OS's own scale factor for the window (1.0 = none).
    pub os_scale: Option<f32>,
    /// The monitor's width in physical pixels.
    pub monitor_px_w: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeedFilter {
    All,
    Warnings,
    Facts,
}

impl FeedFilter {
    pub fn keeps(self, e: &Event) -> bool {
        match self {
            FeedFilter::All => true,
            FeedFilter::Warnings => e.severity != Severity::Info,
            FeedFilter::Facts => e.confidence == gpuviewer_core::Confidence::Fact,
        }
    }
}

/// Timeline zoom ladder (the TUI's 7 rungs, 1h–7d).
pub const ZOOMS: [(u64, &str); 7] = [
    (3_600_000, "1h"),
    (3 * 3_600_000, "3h"),
    (6 * 3_600_000, "6h"),
    (12 * 3_600_000, "12h"),
    (24 * 3_600_000, "24h"),
    (3 * 86_400_000, "3d"),
    (7 * 86_400_000, "7d"),
];

pub const REPORT_SPANS: [&str; 4] = ["1h", "12h", "24h", "7d"];

#[derive(Clone, Debug)]
pub enum Message {
    Feed(Feed),
    Heartbeat,
    SystemDark(bool),
    /// The window opened (or its scale factor changed): ask for its scale and monitor.
    WindowSeen(iced::window::Id),
    DisplayInfo {
        os: f32,
        monitor: Option<iced::Size>,
        /// The interface scale in effect when the monitor size was measured.
        scale_then: f32,
    },
    Nav(Screen),
    /// The window was resized to this logical width.
    Resized(f32),
    SelectDevice(usize),
    Range(Range),
    /// A legend chip: show/hide that series in the main chart.
    ToggleSeries(Metric),
    /// A sparkline: make that reading the main chart's only series.
    Promote(Metric),
    /// The device rail's chevron; `narrow` = the window is below the auto-collapse width
    /// (the toggle then opens the rail for this session instead of changing the setting).
    ToggleRail {
        narrow: bool,
    },
    /// The drawer's toggle; `small` = the window is short enough that the drawer starts
    /// collapsed (the toggle then opens it for this session instead of the setting).
    ToggleDrawer {
        small: bool,
    },
    /// Quit the running gpuviewer-tray (Settings offers it when recording is set to this
    /// window but a tray still records).
    QuitTray,
    TrayQuit(Result<(), String>),
    ProcTab(ProcTab),
    Filter(String),
    Sort(Col),
    SelectProc(ProcKey),
    OpenProc(ProcKey),
    OpenRecorded(DeviceId, u32, u64),
    FeedFilter(FeedFilter),
    /// Open replay at a moment (optionally on a device).
    Rewind(Option<DeviceId>, u64),
    TlZoom(usize),
    TlPan(i64),
    TlNow,
    ReplayAt(u64),
    ReplayStep(i64),
    ReplayEvent(bool),
    Export,
    Exported(Result<String, String>),
    ReportSpan(&'static str),
    ReportLoaded(Result<Report, String>),
    SetTheme(ThemePref),
    SetUiScale(u16),
    SetMemUnits(MemUnits),
    SetTempUnits(TempUnits),
    SetInterval(u64),
    SetKeepTray(bool),
    SetAutostart(bool),
    Autostart(Result<bool, String>),
    TrayLaunched(TrayLaunch),
    /// A key with no modifiers (the views' Back buttons send Esc).
    Key(Key),
    KeyWith(Key, keyboard::Modifiers),
    /// A zoom/pan gesture on the main chart (wheel, drag, keys).
    Chart(Gesture),
    SetFocus(Focus),
    /// Right-click on a process row, or the Actions button: the process actions menu.
    ProcMenu(ProcKey),
    /// "End process…" / "Force kill…": the confirm dialog for that signal.
    AskKill(ProcKey, Sig),
    /// The confirm dialog's button (or `y` = SIGTERM, `K` = SIGKILL, as in the TUI).
    ConfirmKill(Sig),
    /// Close the actions menu / confirm dialog.
    CloseOverlay,
    SetAutoDpi(bool),
    DismissToast,
    /// A dead live child's backoff elapsed: start generation `.0` + 1 (ignored when a
    /// newer restart already happened).
    RestartChild(u32),
}

/// Where recording stands, for the header pill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecStatus {
    /// The recording is being written: `kept` = how far back it reaches. `holder` is
    /// the lock holder's own note (`<db>.lock.holder`, e.g. "gpuviewer-tray" or
    /// "gpuviewer") when one is readable — so the pill never credits the tray with a
    /// recording another gpuviewer is writing while the tray's child waits its turn.
    Recording {
        kept_ms: u64,
        holder: Option<String>,
    },
    Paused(String),
    Off(String),
    Unknown,
}

#[derive(Clone, Debug, Default)]
pub struct RangeCache {
    pub dev: Option<DeviceId>,
    /// The window the rows were fetched for: (span, fixed end or `None` = following now).
    pub key: Option<(u64, Option<u64>)>,
    /// The time range actually fetched (a fixed window is fetched with margin, so a pan
    /// inside it needs no new query).
    pub fetched: (u64, u64),
    pub fetched_ms: u64,
    pub tier: Option<Tier>,
    pub rows: Vec<SampleRollup>,
    /// Recorded events in the window (the live feed only covers this session).
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, Default)]
pub struct Replay {
    pub at: u64,
    pub span: Option<(u64, u64)>,
    pub devices: Vec<DeviceRow>,
    pub sel: usize,
    /// Window rows for the selected device.
    pub window: (u64, u64),
    /// A zoomed/panned window (`None` = the default 45 min before → 15 min after).
    pub zoom: Option<(u64, u64)>,
    pub tier: Option<Tier>,
    pub rows: Vec<SampleRollup>,
    /// The bucket at the cursor, per device (cards).
    pub at_rows: Vec<Option<SampleRollup>>,
    pub procs: Vec<ProcessRollup>,
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, Default)]
pub struct Timeline {
    pub zoom: usize,
    /// Right edge; `None` follows now.
    pub end: Option<u64>,
    pub strips: Vec<(DeviceRow, Tier, Vec<SampleRollup>)>,
    pub events: Vec<Event>,
    pub window: (u64, u64),
}

#[derive(Clone, Debug, Default)]
pub struct ReportState {
    pub span: &'static str,
    pub loading: bool,
    pub result: Option<Result<Report, String>>,
    /// Wall time the shown result was built. A report is a snapshot: it is labeled "as of"
    /// this time and rebuilt once it is [`REPORT_MAX_AGE_MS`] old while on screen, so it
    /// cannot sit next to a live-updating timeline and silently disagree.
    pub loaded_ms: u64,
}

/// A report on screen older than this is rebuilt on the next heartbeat.
pub const REPORT_MAX_AGE_MS: u64 = 60_000;

pub struct App {
    pub opts: Options,
    pub settings: Settings,
    pub system_dark: bool,
    pub model: LiveModel,
    pub screen: Screen,
    /// Where Back/Esc returns from the record/settings screens.
    pub prev_screen: Screen,
    pub sel: usize,
    pub range: Range,
    pub proc_tab: ProcTab,
    pub filter: String,
    pub sort: (Col, bool),
    pub sel_proc: Option<ProcKey>,
    pub feed_filter: FeedFilter,
    pub db_path: Option<PathBuf>,
    pub db: Option<Db>,
    pub db_error: Option<String>,
    pub gpuviewer_bin: Option<PathBuf>,
    pub tray_bin: Option<PathBuf>,
    pub tray: Option<TrayLaunch>,
    pub autostart: Option<Result<bool, String>>,
    pub child: ChildState,
    /// Where the live frames come from (the tray's stream or our own child), for the
    /// header. `None` until the feed has said.
    pub live_source: Option<crate::livesource::LiveSource>,
    pub notes: Vec<String>,
    pub rec: RecStatus,
    pub range_cache: RangeCache,
    pub replay: Replay,
    pub timeline: Timeline,
    pub report: ReportState,
    pub record: Option<RecordData>,
    pub toast: Option<(String, bool, u64)>,
    /// `?`: the keyboard-shortcut overlay is open (Esc or `?` closes it).
    pub shortcuts_open: bool,
    /// The window's logical width (resize events), which the header's layout follows.
    /// Starts at the opening size main.rs requests.
    pub win_w: f32,
    /// Tests pin the wall clock.
    pub fixed_now: Option<u64>,
    last_db_poll: u64,
    /// Restarting a live child that died (the tray's policy, mirrored).
    pub child_restart: ChildRestart,
    /// Which readings the main chart plots.
    pub shown: Shown,
    /// The device rail opened by hand on a window too narrow for it (this session only).
    pub rail_narrow_open: bool,
    /// The drawer opened by hand on a window too short for it (this session only).
    pub drawer_small_open: bool,
    /// The tray's instance lock (set at boot; `None` = never probed — tests).
    pub tray_lock: Option<PathBuf>,
    /// Whether a gpuviewer-tray runs, from the last probe of its lock.
    pub tray_state: Option<crate::trayctl::TrayState>,
    /// The drawer pane the keyboard acts on.
    pub focus: Focus,
    /// The selected feed row (keyboard).
    pub sel_event: Option<EvKey>,
    /// The live chart's custom window (`None` = the preset range, following now).
    pub live_zoom: Option<LiveZoom>,
    /// The process actions menu is open for this row.
    pub proc_menu: Option<ProcKey>,
    /// The end-process confirm dialog is open.
    pub kill: Option<KillAsk>,
    pub display: Display,
    /// Tells the live feed's pacer what the window shows (see `pace.rs`).
    pub pace: crate::pace::Pace,
    /// The last live delivery was a held batch (the chart caption says so).
    pub paced: bool,
}

/// The live child's restart policy: a child that ended — crashed, or never started — is
/// restarted after `backoff_ms`, doubling from [`CHILD_RESTART_MIN_MS`] to
/// [`CHILD_RESTART_MAX_MS`]; one that ran [`CHILD_HEALTHY_RUN_MS`] resets it. Without
/// this, one collector crash left the live view frozen behind a STALE pill until the
/// window was reopened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildRestart {
    /// Part of the child's [`ChildSpec`]: bumping it starts a new child.
    pub generation: u32,
    pub backoff_ms: u64,
    /// When the current child started (wall ms), for the healthy-run reset.
    pub started_ms: Option<u64>,
    /// When the pending restart fires (wall ms), shown on the dashboard.
    pub due_ms: Option<u64>,
}

pub const CHILD_RESTART_MIN_MS: u64 = 1_000;
pub const CHILD_RESTART_MAX_MS: u64 = 60_000;
pub const CHILD_HEALTHY_RUN_MS: u64 = 60_000;

impl Default for ChildRestart {
    fn default() -> Self {
        Self {
            generation: 0,
            backoff_ms: CHILD_RESTART_MIN_MS,
            started_ms: None,
            due_ms: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChildState {
    Starting,
    Running(u32),
    Exited(String),
    Failed(String),
    /// No child (tests, screenshots).
    Detached,
}

impl App {
    /// The real boot: settings, binaries, the recording, the tray, the OS theme.
    pub fn boot(opts: Options) -> (App, Task<Message>) {
        let settings = Settings::load();
        let mut app = App::with(opts, settings);
        app.gpuviewer_bin = cli::resolve_gpuviewer(&app.opts);
        app.tray_bin = cli::resolve_tray();
        app.child = ChildState::Starting;
        app.tray_lock = Some(crate::trayctl::default_lock_path(app.opts.mock));
        app.probe_tray();
        app.open_db();
        let mut tasks =
            vec![iced::system::theme().map(|m| Message::SystemDark(m == iced::theme::Mode::Dark))];
        if app.tray_owns_recording() {
            tasks.push(app.launch_tray_task());
        }
        if let Some(bin) = app.tray_bin.clone() {
            let src = app.opts.source_args();
            tasks.push(Task::perform(
                procs::blocking(move || procs::tray_autostart(&bin, &src, None)),
                Message::Autostart,
            ));
        }
        (app, Task::batch(tasks))
    }

    /// A bare app (tests and screenshots): no child, no tray, nothing spawned.
    pub fn with(opts: Options, settings: Settings) -> App {
        let db_path = opts.db_path();
        App {
            opts,
            settings,
            system_dark: true,
            model: LiveModel::default(),
            screen: Screen::Live,
            prev_screen: Screen::Live,
            sel: 0,
            range: Range::M15,
            proc_tab: ProcTab::Running,
            filter: String::new(),
            sort: (Col::Vram, true),
            sel_proc: None,
            feed_filter: FeedFilter::All,
            db_path,
            db: None,
            db_error: None,
            gpuviewer_bin: None,
            tray_bin: None,
            tray: None,
            autostart: None,
            child: ChildState::Detached,
            live_source: None,
            notes: Vec::new(),
            rec: RecStatus::Unknown,
            range_cache: RangeCache::default(),
            replay: Replay::default(),
            timeline: Timeline::default(),
            report: ReportState {
                span: "24h",
                ..Default::default()
            },
            record: None,
            toast: None,
            shortcuts_open: false,
            win_w: crate::WINDOW_SIZE.0,
            fixed_now: None,
            last_db_poll: 0,
            child_restart: ChildRestart::default(),
            shown: Shown::default(),
            rail_narrow_open: false,
            drawer_small_open: false,
            tray_lock: None,
            tray_state: None,
            focus: Focus::Procs,
            sel_event: None,
            live_zoom: None,
            proc_menu: None,
            kill: None,
            display: Display::default(),
            pace: crate::pace::Pace::default(),
            paced: false,
        }
    }

    /// Start the recording tray in the background (see [`procs::launch_tray`]).
    fn launch_tray_task(&self) -> Task<Message> {
        let (bin, args) = (
            self.tray_bin.clone(),
            self.opts.tray_args(self.gpuviewer_bin.as_deref()),
        );
        let log = self
            .tray_lock
            .as_deref()
            .map(crate::trayctl::launch_log_path);
        Task::perform(
            procs::blocking(move || Ok(procs::launch_tray(bin, args, log))),
            |r| Message::TrayLaunched(r.unwrap_or_else(TrayLaunch::Failed)),
        )
    }

    /// Re-probe whether a gpuviewer-tray runs (its instance lock is held).
    pub fn probe_tray(&mut self) {
        if let Some(l) = &self.tray_lock {
            self.tray_state = Some(crate::trayctl::probe(l));
        }
    }

    /// A tray is recording in the background although this window was told to record
    /// itself: the settings text and the rail note must say so.
    pub fn tray_running(&self) -> bool {
        matches!(
            self.tray_state,
            Some(crate::trayctl::TrayState::Running { .. })
        )
    }

    pub fn now(&self) -> u64 {
        self.fixed_now.unwrap_or_else(now_ms)
    }

    pub fn pal(&self) -> Pal {
        Pal::for_dark(match self.settings.theme {
            ThemePref::Auto => self.system_dark,
            ThemePref::Dark => true,
            ThemePref::Light => false,
        })
    }

    pub fn interval_ms(&self) -> u64 {
        self.opts.interval_ms.unwrap_or(self.settings.interval_ms)
    }

    /// Recording is the tray's job unless `--no-tray` or the setting says otherwise.
    pub fn tray_owns_recording(&self) -> bool {
        !self.opts.no_tray && self.settings.keep_tray
    }

    pub fn child_spec(&self) -> ChildSpec {
        ChildSpec {
            bin: self.gpuviewer_bin.clone(),
            args: self
                .opts
                .child_args(self.interval_ms(), !self.tray_owns_recording()),
            generation: self.child_restart.generation,
            // While the tray records, its collector is already polling: subscribe to its
            // stream when it serves this source instead of polling a second time.
            tray: self
                .tray_owns_recording()
                .then(|| crate::livesource::TrayWant {
                    mock: self.opts.mock,
                    db: self.db_path.clone(),
                    default_db: crate::history::default_path(self.opts.mock),
                    interval_ms: self.interval_ms(),
                }),
        }
    }

    pub fn open_db(&mut self) {
        let Some(p) = self.db_path.clone() else {
            self.db_error = Some("no data directory ($HOME unset)".into());
            return;
        };
        match Db::open(&p) {
            Ok(db) => {
                self.db = Some(db);
                self.db_error = None;
            }
            Err(e) => self.db_error = Some(e),
        }
    }

    /// Re-derive the recording status from the database itself (the honest source: what
    /// is actually being written), plus what we know about who should be writing it.
    pub fn refresh_rec_status(&mut self) {
        let now = self.now();
        if self.db.is_none() {
            self.open_db();
        }
        let span = self.db.as_ref().and_then(Db::span);
        let fresh = |b: u64| now.saturating_sub(b) <= 90_000;
        // The holder note is only meaningful while rows are still landing (a note left
        // by a holder that has since exited is stale by construction).
        let holder = match span {
            Some((_, b)) if fresh(b) => self
                .db_path
                .as_deref()
                .and_then(gpuviewer_history::store::lock_holder),
            _ => None,
        };
        self.rec = match (self.tray_owns_recording(), span) {
            (false, _) => match self.model.child_recording {
                ChildRecording::Recording => RecStatus::Recording {
                    kept_ms: span.map_or(0, |(a, _)| now.saturating_sub(a)),
                    holder: None,
                },
                ChildRecording::Degraded => RecStatus::Off("history writes are failing".into()),
                ChildRecording::Stopped => RecStatus::Off("recording stopped".into()),
                // Our child never announced a recording, yet rows are landing and someone
                // holds the lock: it lost the lock to that recorder (e.g. the tray).
                ChildRecording::Unknown => match (span, holder) {
                    (Some((a, _)), Some(h)) => RecStatus::Recording {
                        kept_ms: now.saturating_sub(a),
                        holder: Some(h),
                    },
                    _ => RecStatus::Unknown,
                },
            },
            // The 10s buckets land when they close: fresh = within ~90 s.
            (true, Some((a, b))) if fresh(b) => RecStatus::Recording {
                kept_ms: now.saturating_sub(a),
                holder,
            },
            (true, Some((_, b))) => RecStatus::Off(format!(
                "last recorded {} ago — is gpuviewer-tray running (or paused)?",
                crate::fmt::dur(now.saturating_sub(b))
            )),
            (true, None) => match &self.tray {
                Some(TrayLaunch::NotFound) => {
                    RecStatus::Off("gpuviewer-tray was not found — nothing is recording".into())
                }
                Some(TrayLaunch::Failed(e)) => RecStatus::Off(format!("tray failed: {e}")),
                _ => RecStatus::Paused("starting — no rows recorded yet".into()),
            },
        };
    }

    /// The interface scale factor iced applies on top of the OS's own: the automatic
    /// DPI factor (only when the OS itself does not scale a high-density monitor) times
    /// the manual Interface scale.
    pub fn ui_scale(&self) -> f32 {
        crate::settings::effective_scale(
            self.display.os_scale,
            self.display.monitor_px_w,
            self.settings.auto_dpi,
            self.settings.ui_scale_pct,
        )
    }

    /// The window width in layout units at the current scale (`win_w` is kept in the
    /// OS's logical pixels, so a scale change re-flows the header at once).
    pub fn layout_width(&self) -> f32 {
        self.win_w / self.ui_scale()
    }

    /// The newest moment the live chart can show.
    pub fn live_edge(&self) -> u64 {
        self.model.last_frame_ms.unwrap_or_else(|| self.now())
    }

    /// The live chart's window: the zoom's, else the preset range ending at the newest
    /// frame.
    pub fn live_window(&self) -> (u64, u64) {
        let (span, end) = self.live_key();
        let t1 = end.unwrap_or_else(|| self.live_edge());
        (t1.saturating_sub(span), t1)
    }

    /// The live window's identity: (span, fixed end or `None` = following now).
    pub fn live_key(&self) -> (u64, Option<u64>) {
        (
            self.live_zoom.map_or(self.range.ms(), |z| z.span_ms),
            self.live_zoom.and_then(|z| z.end),
        )
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = vec![
            // `listen` only sees keys no widget captured, so typing in the process filter
            // never navigates. Ctrl+, (Cmd+, on macOS) opens Settings, as in most apps.
            keyboard::listen().filter_map(|e| match e {
                keyboard::Event::KeyPressed { key, modifiers, .. } => {
                    Some(shortcut(key, modifiers))
                }
                _ => None,
            }),
            iced::window::resize_events().map(|(_, size)| Message::Resized(size.width)),
            iced::system::theme_changes()
                .map(|m| Message::SystemDark(m == iced::theme::Mode::Dark)),
            // The OS scale and the monitor, for the automatic interface scale: asked when
            // the window opens and again whenever its scale factor changes.
            iced::window::open_events().map(Message::WindowSeen),
            iced::event::listen_with(|e, _, id| match e {
                iced::Event::Window(iced::window::Event::Rescaled(_)) => {
                    Some(Message::WindowSeen(id))
                }
                _ => None,
            }),
        ];
        if matches!(self.child, ChildState::Detached) {
            subs.push(Subscription::run(procs::heartbeat_stream).map(|()| Message::Heartbeat));
        } else {
            // The live feed, paced (pace.rs). Its own heartbeat replaces the separate one,
            // so an idle window wakes only when something is due.
            subs.push(
                Subscription::run_with(
                    (self.child_spec(), self.pace.clone()),
                    crate::pace::paced_stream,
                )
                .map(Message::Feed),
            );
        }
        Subscription::batch(subs)
    }

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        let task = self.dispatch(msg);
        // The live feed's pacer holds quiet frames harder on screens with no live chart.
        self.pace.set(match self.screen {
            Screen::Live | Screen::Overview => crate::pace::Mode::Live,
            _ => crate::pace::Mode::Background,
        });
        task
    }

    fn dispatch(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::Feed(f) => return self.on_feed(f),
            Message::RestartChild(g) => {
                if g == self.child_restart.generation
                    && matches!(self.child, ChildState::Exited(_) | ChildState::Failed(_))
                {
                    // Re-resolve: a binary installed (or fixed) meanwhile is picked up.
                    if let Some(bin) = cli::resolve_gpuviewer(&self.opts) {
                        self.gpuviewer_bin = Some(bin);
                    }
                    self.child_restart.generation = g.wrapping_add(1);
                    self.child_restart.due_ms = None;
                    self.child = ChildState::Starting;
                }
            }
            Message::Heartbeat => return self.periodic(),
            Message::WindowSeen(id) => {
                let scale_then = self.ui_scale();
                return iced::window::scale_factor(id).then(move |os| {
                    iced::window::monitor_size(id).map(move |monitor| Message::DisplayInfo {
                        os,
                        monitor,
                        scale_then,
                    })
                });
            }
            Message::DisplayInfo {
                os,
                monitor,
                scale_then,
            } => {
                self.display = Display {
                    os_scale: Some(os),
                    monitor_px_w: monitor
                        .map(|m| crate::settings::physical_width(m.width, os, scale_then)),
                };
            }
            Message::KeyWith(k, m) => return self.on_key(k, m),
            Message::Chart(g) => self.on_gesture(g),
            Message::SetFocus(f) => self.focus = f,
            Message::ProcMenu(k) => {
                self.sel_proc = Some(k.clone());
                self.focus = Focus::Procs;
                self.proc_menu = Some(k);
            }
            Message::AskKill(k, sig) => {
                self.proc_menu = None;
                self.ask_kill(k, sig);
            }
            Message::ConfirmKill(sig) => {
                // Synchronous, as in the TUI: the guards and the signal are a few /proc
                // reads and one syscall, and the notice must name what really happened.
                let Some(a) = self.kill.take() else {
                    return Task::none();
                };
                let out = proc_signal::send(a.pid, a.start_ms, sig);
                let err = out != proc_signal::Outcome::Sent;
                self.toast = Some((
                    capitalize(&out.notice(sig, a.pid, &a.name)),
                    err,
                    self.now(),
                ));
            }
            Message::CloseOverlay => {
                self.proc_menu = None;
                self.kill = None;
            }
            Message::SetAutoDpi(on) => {
                self.settings.auto_dpi = on;
                self.save_settings();
            }
            other => return self.update_rest(other),
        }
        Task::none()
    }

    /// The periodic work (the heartbeat, and every live delivery): the recording status
    /// and the cached history every 10 s, a stale report, a running record, toasts.
    fn periodic(&mut self) -> Task<Message> {
        // CI launch smoke test: close like the window's close button would. Checked on
        // every periodic beat — the pacer's heartbeat AND each live delivery — so it
        // fires whether or not a child is feeding frames.
        if self
            .opts
            .smoke_exit_after_s
            .is_some_and(|s| cli::process_age().as_secs() >= s)
        {
            return iced::exit();
        }
        let now = self.now();
        let mut task = Task::none();
        if now.saturating_sub(self.last_db_poll) >= 10_000 {
            self.last_db_poll = now;
            self.probe_tray();
            self.refresh_rec_status();
            if self.screen == Screen::Live {
                self.refresh_range(false);
            }
            if self.screen == Screen::Report && self.report_stale() {
                task = self.load_report();
            }
            // A running process's record keeps growing: rebuild it.
            if self.screen == Screen::Record {
                if let Some(k) = self
                    .record
                    .as_ref()
                    .filter(|r| r.running)
                    .and_then(|r| r.key.clone())
                {
                    self.open_record(k);
                }
            }
        }
        if self
            .toast
            .as_ref()
            .is_some_and(|t| now.saturating_sub(t.2) > 8_000)
        {
            self.toast = None;
        }
        task
    }

    /// Open the end-process confirm step for a row — refused up front (with the reason)
    /// for a process that already left, or one that only exists in the simulation.
    pub fn ask_kill(&mut self, k: ProcKey, sig: Sig) {
        let now = self.now();
        let Some((rec, gone)) = self.model.ledger.find(&k) else {
            self.toast = Some((
                format!("pid {} is no longer listed — nothing to end", k.pid),
                true,
                now,
            ));
            return;
        };
        if gone.is_some() {
            self.toast = Some((
                format!("pid {} already exited — nothing to end", k.pid),
                true,
                now,
            ));
            return;
        }
        if self
            .model
            .device(&k.dev)
            .is_some_and(crate::live::Device::is_simulated)
        {
            self.toast = Some((
                format!(
                    "pid {} is a simulated process (--mock) — nothing to end",
                    k.pid
                ),
                true,
                now,
            ));
            return;
        }
        self.kill = Some(KillAsk {
            pid: k.pid,
            name: rec.sample.name.clone(),
            user: rec.sample.user.clone(),
            start_ms: rec.sample.start_ms,
            key: k,
            sig,
        });
    }

    /// The next/previous GPU (wrapping), in the screen's own device list.
    fn step_device(&mut self, delta: isize) -> Task<Message> {
        let (n, cur) = if self.screen == Screen::Replay {
            (self.replay.devices.len(), self.replay.sel)
        } else {
            (self.model.devices.len(), self.sel)
        };
        if n == 0 {
            return Task::none();
        }
        let next = (cur.min(n - 1) + n).saturating_add_signed(delta) % n;
        self.update(Message::SelectDevice(next))
    }

    /// A chart gesture on the current screen's main chart.
    fn on_gesture(&mut self, g: Gesture) {
        match self.screen {
            Screen::Live => {
                let edge = self.live_edge();
                self.live_zoom =
                    apply_gesture(self.live_window(), g, edge).map(|(a, b)| LiveZoom {
                        span_ms: b - a,
                        // Reaching the newest frame means following it again.
                        end: (b < edge).then_some(b),
                    });
                self.refresh_range(false);
            }
            Screen::Replay => {
                self.replay.zoom = apply_gesture(self.replay.window, g, self.now());
                self.load_replay();
            }
            _ => {}
        }
    }

    /// Keep the replay cursor inside a zoomed window (re-centred on it when it left).
    fn replay_follow_cursor(&mut self) {
        let at = self.replay.at;
        if let Some((a, b)) = self.replay.zoom {
            if at < a || at > b {
                let half = (b - a) / 2;
                self.replay.zoom =
                    Some((at.saturating_sub(half), at.saturating_sub(half) + (b - a)));
            }
        }
    }

    fn update_rest(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::SystemDark(d) => self.system_dark = d,
            Message::Nav(s) => return self.nav(s),
            // Kept in the OS's logical pixels (iced reports layout units).
            Message::Resized(w) => self.win_w = w * self.ui_scale(),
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
            Message::Range(r) => {
                self.range = r;
                self.live_zoom = None;
                self.refresh_range(true);
            }
            Message::ToggleSeries(m) => self.shown.toggle(m),
            Message::Promote(m) => self.shown = Shown::only(m),
            Message::ToggleRail { narrow } => {
                if narrow {
                    self.rail_narrow_open = !self.rail_narrow_open;
                } else {
                    self.settings.rail_collapsed = !self.settings.rail_collapsed;
                    self.save_settings();
                }
            }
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
            _ => {}
        }
        Task::none()
    }

    fn on_feed(&mut self, f: Feed) -> Task<Message> {
        // Every live delivery doubles as the heartbeat (the pacer sends a bare Tick only
        // when nothing else came).
        let mut tasks = vec![self.fold_feed(f)];
        tasks.push(self.periodic());
        Task::batch(tasks)
    }

    fn fold_feed(&mut self, f: Feed) -> Task<Message> {
        match f {
            Feed::Tick => {}
            Feed::Batch(items) => {
                let paced = items.len() > 1;
                let tasks: Vec<_> = items.into_iter().map(|i| self.fold_feed(i)).collect();
                // After the fold: each frame inside clears the flag as it lands.
                self.paced = paced;
                return Task::batch(tasks);
            }
            Feed::Source(src) => self.live_source = Some(src),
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
            }
            Feed::Line(Line::Event(e)) => self.model.fold_event(*e),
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
    fn schedule_child_restart(&mut self) -> Task<Message> {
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

    /// The keyboard model, shared with the TUI where the two overlap: 0-9 pick a GPU,
    /// Tab moves focus between the processes and the events, ↑/↓ select in the focused
    /// pane and Enter acts on the selection, `K` ends the selected process (after a
    /// confirm: `y` SIGTERM, `K` SIGKILL), `[`/`]` step the range presets, `+`/`-` zoom
    /// the chart (Ctrl+0 resets), `t`/`r`/`o` open the timeline, replay and overview.
    fn on_key(&mut self, k: Key, m: keyboard::Modifiers) -> Task<Message> {
        let ch = match &k {
            Key::Character(c) => Some(c.as_str()),
            _ => None,
        };
        let esc = matches!(&k, Key::Named(Named::Escape));
        // The shortcut overlay is modal: Esc or `?` closes it, nothing else acts under it.
        if self.shortcuts_open {
            if esc || ch == Some("?") {
                self.shortcuts_open = false;
            }
            return Task::none();
        }
        // The end-process confirm is modal too, and takes the TUI's answers.
        if let Some(ask) = &self.kill {
            let sig = match (&k, ch) {
                (_, Some("y")) => Some(Sig::Term),
                (_, Some("K")) => Some(Sig::Kill),
                (Key::Named(Named::Enter), _) => Some(ask.sig),
                _ => None,
            };
            return match sig {
                Some(sig) => self.update(Message::ConfirmKill(sig)),
                None => {
                    if esc {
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
                self.drawer_small_open = true;
                if !self.settings.drawer_open {
                    self.settings.drawer_open = true;
                    self.save_settings();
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

    /// `+`/`-`: zoom the main chart around the middle of its window.
    fn zoom_key(&mut self, factor: f64) {
        let (a, b) = match self.screen {
            Screen::Replay => self.replay.window,
            _ => self.live_window(),
        };
        self.on_gesture(Gesture::Zoom {
            at: a + (b - a) / 2,
            factor,
        });
    }

    fn nav(&mut self, s: Screen) -> Task<Message> {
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
            _ => {}
        }
        Task::none()
    }

    fn save_settings(&mut self) {
        if self.fixed_now.is_some() {
            return; // tests never write the user's config
        }
        if let Err(e) = self.settings.save() {
            self.toast = Some((format!("Settings not saved: {e}"), true, self.now()));
        }
    }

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
    fn report_stale(&self) -> bool {
        !self.report.loading
            && (self.report.result.is_none()
                || self.now().saturating_sub(self.report.loaded_ms) >= REPORT_MAX_AGE_MS)
    }

    fn load_report(&mut self) -> Task<Message> {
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
            .unwrap_or_else(|| id.0.clone())
    }

    fn export(&mut self) -> Task<Message> {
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

/// Every keyboard shortcut, as the `?` overlay lists them — keys first. Kept beside the
/// handlers ([`App::on_key`], [`shortcut`]) so the list cannot drift from what is bound.
pub const SHORTCUTS: &[(&str, &str)] = &[
    (
        "0 – 9  ·  [ ]",
        "select a GPU by its index · previous / next GPU",
    ),
    ("← →", "previous / next GPU (Live) · step 10 s (Replay)"),
    ("Tab", "focus processes ↔ events"),
    ("↑ ↓", "select in the focused pane"),
    (
        "j k  ·  w s",
        "select a process · select an event (any focus)",
    ),
    ("Enter", "open the process record / rewind to the event"),
    ("K", "end the selected process (y = SIGTERM, K = SIGKILL)"),
    (
        "+ −  ·  Ctrl+0",
        "zoom the chart · reset (also: wheel, drag, double-click)",
    ),
    ("t · r · o", "timeline · replay · all-GPUs overview"),
    ("Ctrl+1 · 2 · 3 · 4", "Live · Timeline · Replay · Report"),
    ("Ctrl+,  (Cmd+, on macOS)", "Settings"),
    ("Esc", "close / back / clear the filter"),
    ("?", "this list"),
];

/// The next selection when moving `down` (or up) through `keys` from `cur`: the first
/// row when nothing (or something no longer listed) was selected, clamped at the ends.
pub fn step_sel<K: Clone + PartialEq>(keys: &[K], cur: Option<&K>, down: bool) -> Option<K> {
    if keys.is_empty() {
        return cur.cloned();
    }
    let i = cur.and_then(|c| keys.iter().position(|k| k == c));
    let next = match i {
        None => 0,
        Some(i) if down => (i + 1).min(keys.len() - 1),
        Some(i) => i.saturating_sub(1),
    };
    Some(keys[next].clone())
}

/// A notice's first letter in upper case (the toasts read as sentences).
fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// A key press → its message: Ctrl+, (Cmd+, on macOS) is Settings; everything else goes
/// to [`App::on_key`].
pub(crate) fn shortcut(key: Key, modifiers: keyboard::Modifiers) -> Message {
    match &key {
        Key::Character(c) if modifiers.command() && c.as_str() == "," => {
            Message::Nav(Screen::Settings)
        }
        _ => Message::KeyWith(key, modifiers),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::tests::{frame, sample};

    #[test]
    fn interval_and_recording_owner_drive_the_child_spec() {
        let mut app = App::with(Options::default(), Settings::default());
        app.gpuviewer_bin = Some(PathBuf::from("/x/gpuviewer"));
        assert!(app.child_spec().args.contains(&"--no-persist".to_string()));
        app.settings.keep_tray = false;
        assert!(!app.child_spec().args.contains(&"--no-persist".to_string()));
        app.settings.interval_ms = 2000;
        assert!(app
            .child_spec()
            .args
            .windows(2)
            .any(|w| w == ["--interval", "2000"]));
        let o = Options {
            interval_ms: Some(500),
            no_tray: true,
            ..Default::default()
        };
        let app = App::with(o, Settings::default());
        assert!(!app.tray_owns_recording());
        assert_eq!(app.interval_ms(), 500);
    }

    #[test]
    fn keys_and_sorting() {
        let mut app = App::with(Options::default(), Settings::default());
        app.fixed_now = Some(10_000);
        let _ = app.update(Message::Sort(Col::Vram));
        assert_eq!(app.sort, (Col::Vram, false), "same column flips");
        let _ = app.update(Message::Sort(Col::Process));
        assert_eq!(
            app.sort,
            (Col::Process, false),
            "text columns start ascending"
        );
        let _ = app.update(Message::Nav(Screen::Settings));
        let _ = app.update(Message::Key(Key::Named(Named::Escape)));
        assert_eq!(app.screen, Screen::Live);
        app.filter = "py".into();
        let _ = app.update(Message::Key(Key::Named(Named::Escape)));
        assert!(app.filter.is_empty(), "Esc clears the filter first");
    }

    #[test]
    fn feed_folds_and_reports_child_state() {
        let mut app = App::with(Options::default(), Settings::default());
        app.fixed_now = Some(1000);
        let _ = app.update(Message::Feed(Feed::Started { pid: 42 }));
        assert_eq!(app.child, ChildState::Running(42));
        let _ = app.update(Message::Feed(Feed::Line(Line::Frame(Box::new(frame(
            1000,
            Some(sample(1000, 50.0, Some(false), 2000)),
            Some(vec![]),
        ))))));
        assert_eq!(app.model.frames, 1);
        let _ = app.update(Message::Feed(Feed::Exited("gone".into())));
        assert_eq!(app.child, ChildState::Exited("gone".into()));
    }

    /// Break-it regression: a live child that died (crash, killed, junk) was never
    /// restarted — the dashboard froze behind a STALE pill until the window was reopened.
    /// It is restarted on a doubling backoff (the tray's policy), a stale restart timer
    /// is ignored, and a child that ran a healthy minute resets the backoff.
    #[test]
    fn a_dead_child_is_restarted_on_a_backoff() {
        let mut app = App::with(Options::default(), Settings::default());
        app.fixed_now = Some(1_000_000);
        app.child = ChildState::Starting;
        let g0 = app.child_spec().generation;
        let mut delays = Vec::new();
        for _ in 0..8 {
            let _ = app.update(Message::Feed(Feed::Started { pid: 7 }));
            let _ = app.update(Message::Feed(Feed::Exited("gpuviewer exited (1)".into())));
            let due = app.child_restart.due_ms.expect("a restart is armed");
            delays.push(due - app.now());
            let g = app.child_restart.generation;
            // A timer from an older generation must not restart anything.
            let _ = app.update(Message::RestartChild(g.wrapping_sub(1)));
            assert!(matches!(app.child, ChildState::Exited(_)));
            let _ = app.update(Message::RestartChild(g));
            assert_eq!(app.child, ChildState::Starting);
            assert_eq!(
                app.child_spec().generation,
                g + 1,
                "a new spec = a new child"
            );
        }
        assert_eq!(
            delays,
            [1_000, 2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000]
        );
        assert_ne!(app.child_spec().generation, g0);
        // A child that ran a healthy minute before dying restarts quickly again.
        let _ = app.update(Message::Feed(Feed::Started { pid: 8 }));
        app.fixed_now = Some(1_000_000 + CHILD_HEALTHY_RUN_MS);
        let _ = app.update(Message::Feed(Feed::Failed("boom".into())));
        assert_eq!(app.child_restart.due_ms, Some(app.now() + 1_000));
    }

    #[test]
    fn recording_status_comes_from_the_database() {
        let path = crate::history::tests::scratch("recstatus");
        let t0 = 1_780_000_000_000u64;
        crate::history::tests::seed(&path, t0, t0 + 120_000, None);
        let mut app = App::with(
            Options {
                db: Some(path.clone()),
                mock: true,
                ..Default::default()
            },
            Settings::default(),
        );
        app.fixed_now = Some(t0 + 150_000);
        app.refresh_rec_status();
        assert!(matches!(app.rec, RecStatus::Recording { kept_ms, .. } if kept_ms >= 140_000));
        app.fixed_now = Some(t0 + 3_600_000);
        app.refresh_rec_status();
        assert!(matches!(&app.rec, RecStatus::Off(m) if m.contains("last recorded")));
        // Rewind opens replay at the moment, with rows around it.
        let _ = app.update(Message::Rewind(None, t0 + 60_000));
        assert_eq!(app.screen, Screen::Replay);
        assert!(!app.replay.rows.is_empty());
        assert_eq!(app.replay.devices.len(), 3);
        let _ = app.update(Message::ReplayStep(-3_600_000));
        let (first, _) = app.replay.span.expect("span");
        assert!(
            first <= t0 && t0 - first < 60_000,
            "span starts at the first bucket"
        );
        assert_eq!(app.replay.at, first, "clamped to the recording");
        let _ = app.update(Message::Nav(Screen::Timeline));
        assert_eq!(app.timeline.strips.len(), 3);
    }
}
