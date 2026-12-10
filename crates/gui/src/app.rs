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

pub(crate) mod update;

mod feed;

mod keys;

mod loaders;

mod shortcuts;
pub use shortcuts::*;

/// Set when a `--smoke-exit-after` run closes without having proven what it exists to
/// prove (a window the window manager opened, and at least one live frame); `main` then
/// exits 1 instead of 0 — an exit code alone used to pass a run that showed nothing.
pub static SMOKE_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The line a `--smoke-exit-after` run prints as it closes, and whether it passed.
pub fn smoke_verdict(window_opened: bool, source: Option<&str>, frames: u64) -> (String, bool) {
    let ok = window_opened && frames > 0;
    let line = format!(
        "gpuviewer-gui: smoke {}: window opened: {}; live source: {}; frames: {frames}",
        if ok { "OK" } else { "FAILED" },
        if window_opened { "yes" } else { "no" },
        source.unwrap_or("none yet"),
    );
    (line, ok)
}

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
    /// Every reading on (the owner's call): the live chart starts with the whole trend —
    /// util, VRAM, power, temperature, clock, fan — and a legend chip click hides one.
    /// A reading this device does not report draws nothing and its chip says why.
    fn default() -> Self {
        Shown::all()
    }
}

impl Shown {
    pub fn has(self, m: Metric) -> bool {
        self.0 & m.bit() != 0
    }

    pub fn toggle(&mut self, m: Metric) {
        self.0 ^= m.bit();
    }

    pub fn all() -> Shown {
        Shown(Metric::ALL.iter().fold(0, |b, m| b | m.bit()))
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

impl Col {
    /// The table's columns left to right — the order `S` cycles through, as in the TUI.
    pub const ALL: [Col; 7] = [
        Col::Pid,
        Col::Process,
        Col::User,
        Col::Vram,
        Col::Gpu,
        Col::Cpu,
        Col::Runtime,
    ];

    pub fn next(self) -> Col {
        let i = Col::ALL.iter().position(|c| *c == self).unwrap_or(0);
        Col::ALL[(i + 1) % Col::ALL.len()]
    }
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
    /// `f` cycles all → warnings → facts, as the TUI's story filter.
    pub fn next(self) -> FeedFilter {
        match self {
            FeedFilter::All => FeedFilter::Warnings,
            FeedFilter::Warnings => FeedFilter::Facts,
            FeedFilter::Facts => FeedFilter::All,
        }
    }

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
    /// Another launch asked this window forward (`true`: and to open About).
    Raise(bool),
    DisplayInfo {
        /// The window to refit (`None` in tests).
        id: Option<iced::window::Id>,
        os: f32,
        monitor: Option<iced::Size>,
        /// The interface scale in effect when the monitor size was measured.
        scale_then: f32,
    },
    Nav(Screen),
    /// The window was resized to this logical width.
    Resized(f32),
    SelectDevice(usize),
    /// A card in the COLLAPSED rail: select that GPU and expand the rail (the owner's
    /// call — a collapsed card opens the list, on top of the chevron). `narrow` as in
    /// [`Message::ToggleRail`].
    OpenDevice {
        idx: usize,
        narrow: bool,
    },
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
    /// Expand / collapse the hero's Details row.
    ToggleDetails,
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
    /// A wheel/drag gesture on a timeline strip or the event lane.
    TlGesture(Gesture),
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
    /// Open / close the shortcut list (`?`, or the header's `?` button).
    Shortcuts(bool),
    /// Open / close the About box (logo click, F1, Settings, the shortcut list).
    About(bool),
    /// Open one of the About box's links in the system browser.
    OpenUrl(&'static str),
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
    /// The recorder announced itself (its `recording_started` on the live stream, or a
    /// fresh lock-holder note) but its first 10 s bucket has not landed yet.
    Starting(String),
    Off(String),
    Unknown,
}

/// How long a just-started recorder is credited as "Recording · starting" without a
/// fresh row — after that the database's own freshness decides again.
pub const REC_STARTING_GRACE_MS: u64 = 90_000;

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
    /// The recording's (earliest, latest) bucket at the last load (`None` = empty).
    pub span: Option<(u64, u64)>,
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

/// A recording younger than this gets the first-run note on the timeline and replay
/// (the TUI uses the same 10 minutes).
pub const YOUNG_HISTORY_MS: u64 = 10 * 60_000;

/// Recorded rows per device (the overview sparklines' backfill).
pub type DeviceRows = Vec<(DeviceId, Vec<SampleRollup>)>;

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
    /// The window manager reported our window open (iced's open event) — what a
    /// `--smoke-exit-after` run must prove, beside a live frame.
    pub window_opened: bool,
    pub notes: Vec<String>,
    pub rec: RecStatus,
    pub range_cache: RangeCache,
    /// The overview cards' recorded 10 s rows for their 5-minute window, per device, and
    /// when they were read (`None` = not loaded: no database). Loaded by `update`.
    pub overview_rows: Option<(u64, DeviceRows)>,
    pub replay: Replay,
    pub timeline: Timeline,
    pub report: ReportState,
    pub record: Option<RecordData>,
    pub toast: Option<(String, bool, u64)>,
    /// `?`: the keyboard-shortcut overlay is open (Esc or `?` closes it).
    pub shortcuts_open: bool,
    /// The About box (logo, version, author, license, links, credits) is open.
    pub about_open: bool,
    /// `i`: the selected GPU's static facts dialog is open.
    pub info_open: bool,
    /// `e`: the selected event in full (a copy, so a feed scrolling on cannot swap it).
    pub event_detail: Option<Event>,
    /// `u`: the live process list shows every GPU's processes.
    pub all_gpus: bool,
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
    /// The hero's "Details" row (the vendor readings and limits: clocks, PCIe traffic,
    /// encoder, BAR1, ECC, temperature limits, …) is expanded. Starts closed: as an
    /// always-open wall of chips it took the big chart's height.
    pub details_open: bool,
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
    /// The window size (layout units) last requested after a scale change (tests read it).
    pub refit: Option<(f32, f32)>,
    /// The open window (from its open/rescale events), for raise requests.
    pub window_id: Option<iced::window::Id>,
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
        let about_open = opts.about;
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
            window_opened: false,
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
            about_open,
            info_open: false,
            event_detail: None,
            all_gpus: false,
            win_w: crate::WINDOW_SIZE.0,
            fixed_now: None,
            last_db_poll: 0,
            child_restart: ChildRestart::default(),
            shown: Shown::default(),
            rail_narrow_open: false,
            drawer_small_open: false,
            details_open: false,
            overview_rows: None,
            tray_lock: None,
            tray_state: None,
            focus: Focus::Procs,
            sel_event: None,
            live_zoom: None,
            proc_menu: None,
            kill: None,
            display: Display::default(),
            refit: None,
            window_id: None,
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

    /// The first-run note for the timeline and replay: while the recording is younger
    /// than [`YOUNG_HISTORY_MS`] (or empty), say since when it holds history and point
    /// at `gpuviewer demo` — a new user otherwise meets an empty screen with no word on
    /// why. `span` = the screen's last-loaded (earliest, latest); `None` = nothing.
    pub fn young_history_note(&self, span: Option<(u64, u64)>) -> Option<String> {
        self.db.as_ref()?;
        let start = match span {
            None => "Nothing recorded yet".to_string(),
            Some((a, _)) if self.now().saturating_sub(a) < YOUNG_HISTORY_MS => {
                format!("Recorded since {}", crate::fmt::clock(a))
            }
            Some(_) => return None,
        };
        Some(format!(
            "{start} — history fills in as gpuviewer records. Run `gpuviewer demo` to see \
             8 h of example history."
        ))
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
            (true, _) if self.recorder_starting().is_some() => {
                RecStatus::Starting(self.recorder_starting().unwrap_or_default())
            }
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

    /// Why the tray's recorder counts as recording although no fresh row has landed:
    /// the window that follows its start, before the first 10 s bucket closes. `None`
    /// when nothing says a recorder just started.
    pub fn recorder_starting(&self) -> Option<String> {
        let now = self.now();
        let recent = |t: u64| now.saturating_sub(t) <= REC_STARTING_GRACE_MS;
        // The tray's own stream said recording_started (and nothing stopped it since).
        let via_tray = matches!(
            self.live_source,
            Some(crate::livesource::LiveSource::Tray { .. })
        );
        if via_tray && self.model.child_recording == ChildRecording::Recording {
            if let Some(t) = self.model.recording_started_ms.filter(|&t| recent(t)) {
                return Some(format!(
                    "gpuviewer-tray started recording at {}; its first 10 s bucket lands \
                     within about 10 s.",
                    crate::fmt::day_clock(t)
                ));
            }
        }
        // The recorder's lock-holder note, written the moment it won the lock — only
        // while the tray is known to run (a note outlives an exited holder).
        let tray_up = self.tray_running()
            || matches!(
                self.tray,
                Some(TrayLaunch::Started | TrayLaunch::AlreadyRunning)
            );
        let (holder, at) = self
            .db_path
            .as_deref()
            .and_then(gpuviewer_history::store::lock_holder_since)?;
        let at_ms = at
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64)?;
        (tray_up && holder == gpuviewer_history::store::TRAY_RECORDER && recent(at_ms)).then(|| {
            format!(
                "gpuviewer-tray took the recording lock at {}; its first 10 s bucket \
                     lands within about 10 s.",
                crate::fmt::day_clock(at_ms)
            )
        })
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
            keyboard::listen().filter_map(shortcuts::key_message),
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
        // Another launch's raise request (see gpuviewer_ipc::gui_instance).
        if let Some(lock) = &self.opts.instance_lock {
            subs.push(
                Subscription::run_with(lock.clone(), procs::raise_requests).map(Message::Raise),
            );
        }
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
            Message::Raise(about) => {
                if about {
                    self.about_open = true;
                }
                if let Some(id) = self.window_id {
                    // Un-minimize, ask for focus, and (where a compositor refuses focus
                    // stealing — most Wayland ones) at least flag the window for attention.
                    return Task::batch([
                        iced::window::minimize(id, false),
                        iced::window::gain_focus(id),
                        iced::window::request_user_attention(
                            id,
                            Some(iced::window::UserAttention::Informational),
                        ),
                    ]);
                }
            }
            Message::WindowSeen(id) => {
                self.window_id = Some(id);
                self.window_opened = true;
                let scale_then = self.ui_scale();
                return iced::window::scale_factor(id).then(move |os| {
                    iced::window::monitor_size(id).map(move |monitor| Message::DisplayInfo {
                        id: Some(id),
                        os,
                        monitor,
                        scale_then,
                    })
                });
            }
            Message::DisplayInfo {
                id,
                os,
                monitor,
                scale_then,
            } => {
                let before = self.ui_scale();
                self.display = Display {
                    os_scale: Some(os),
                    monitor_px_w: monitor
                        .map(|m| crate::settings::physical_width(m.width, os, scale_then)),
                };
                // A new interface scale keeps the window's physical size, so a 4K panel
                // at ×2 opened a 720×470 compact layout. Refit it to the default
                // workspace at the new scale (within the monitor).
                let fit = crate::settings::refit_window(
                    monitor.map(|m| (m.width, m.height)),
                    scale_then,
                    before,
                    self.ui_scale(),
                );
                self.refit = fit;
                if let (Some(id), Some((w, h))) = (id, fit) {
                    return iced::window::resize(id, iced::Size::new(w, h));
                }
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
                if !err && sig.may_end_process() {
                    // The recording collector narrates the exit with it (never a pause or
                    // resume: those do not end a process).
                    gpuviewer_ipc::signals::record_sent(a.pid, a.start_ms, sig.delivered_name());
                }
                self.toast = Some((
                    capitalize(&out.notice(sig, a.pid, &a.name)),
                    err,
                    self.now(),
                ));
            }
            Message::CloseOverlay => {
                self.proc_menu = None;
                self.kill = None;
                self.about_open = false;
                self.info_open = false;
                self.event_detail = None;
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
            // Say what the run proved — CI greps this line (and, on the default path,
            // "live via tray") — and fail the exit code when it proved nothing.
            let (line, ok) = smoke_verdict(
                self.window_opened,
                self.live_source.as_ref().map(|s| s.label()),
                self.model.frames,
            );
            {
                use std::io::Write as _;
                let _ = writeln!(std::io::stderr(), "{line}");
            }
            if !ok {
                SMOKE_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
            }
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
            if self.screen == Screen::Overview {
                self.refresh_overview(false);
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
                // Back at the preset's own span, following now: that is no zoom at all
                // (the "reset" chip would offer to undo nothing).
                if self
                    .live_zoom
                    .is_some_and(|z| z.end.is_none() && z.span_ms == self.range.ms())
                {
                    self.live_zoom = None;
                }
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
}

#[cfg(test)]
mod tests;
