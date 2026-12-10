//! TUI event loop and app state: the live dashboard, the scroll-back replay mode —
//! the product's headline feature ("scroll back to 02:14 — it'll tell you why") — and
//! the timeline overview, the zoomed-out altitude above replay (hours per screen,
//! Enter drills back down).

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;
use gpuviewer_core::{now_ms, DeviceId, Event, EventKind};
use gpuviewer_history::{ProcessRollup, SampleRollup, SqliteStore, Tier};
use ratatui::crossterm::event::{
    self, Event as TermEvent, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ratatui::layout::Rect;
use ratatui::{TerminalOptions, Viewport};

use crate::collector::Collector;
use crate::proc_view::{
    contiguous_run, live_detail, replay_detail, ProcDetail, ProcPopup, ProcRow, ProcRows, ProcView,
};
use crate::setup::{SetupState, ViewLayout};

/// How far either side of the replay cursor the process popup looks for the selected
/// pid's recorded run — the 10s process tier's whole retention.
const PROC_RUN_SEARCH_MS: u64 = gpuviewer_history::RETAIN_10S_MS;

/// Viewport assumed when the terminal reports a 0×0 size (bare ptys: `script`, some CI).
const FALLBACK_SIZE: (u16, u16) = (80, 24);

/// Half-width of the replay window queried around the cursor: ±5 min of 10s rollups.
const REPLAY_HALF_WINDOW_MS: u64 = 300_000;
/// Left/Right scrub step in replay.
const SCRUB_STEP_MS: u64 = 10_000;
/// PgUp/PgDn scrub step in replay.
const SCRUB_PAGE_MS: u64 = 300_000;
/// PgUp/PgDn jump for the timeline cursor, in rendered columns.
const TIMELINE_PAGE_COLS: u64 = 10;

const HOUR_MS: u64 = 60 * 60 * 1000;

/// One rung of the timeline zoom ladder: the window it spans and the rollup tier that
/// feeds it. The 1h rung reads the 10s tier; everything wider reads the 1m tier (a 3h
/// window already holds more 10s buckets than any terminal has columns).
pub struct TimelineZoom {
    pub label: &'static str,
    pub span_ms: u64,
    pub tier: Tier,
}

/// '-' walks down this ladder (wider window), '+' climbs back up (narrower).
pub const TIMELINE_ZOOMS: [TimelineZoom; 7] = [
    TimelineZoom {
        label: "1h",
        span_ms: HOUR_MS,
        tier: Tier::TenSec,
    },
    TimelineZoom {
        label: "3h",
        span_ms: 3 * HOUR_MS,
        tier: Tier::OneMin,
    },
    TimelineZoom {
        label: "6h",
        span_ms: 6 * HOUR_MS,
        tier: Tier::OneMin,
    },
    TimelineZoom {
        label: "12h",
        span_ms: 12 * HOUR_MS,
        tier: Tier::OneMin,
    },
    TimelineZoom {
        label: "24h",
        span_ms: 24 * HOUR_MS,
        tier: Tier::OneMin,
    },
    TimelineZoom {
        label: "48h",
        span_ms: 48 * HOUR_MS,
        tier: Tier::OneMin,
    },
    TimelineZoom {
        label: "7d",
        span_ms: 7 * 24 * HOUR_MS,
        tier: Tier::OneMin,
    },
];

/// The rung the timeline opens at: 6h — wide enough to frame "the run stalled hours
/// ago", narrow enough that one column is still a couple of minutes.
pub const TIMELINE_DEFAULT_ZOOM: usize = 2;

/// Which timeline the dashboard shows: the live tick stream, a recorded window scrolled
/// back to [`App::cursor_ms`], or the zoomed-out timeline overview above both.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Live,
    Replay,
    /// Hours of recorded history per screen, with a column cursor that Enter drills
    /// back down into replay — the core loop is overview → drill → replay → live.
    Timeline,
}

/// Why a replay/timeline key did nothing. The footer prints a different sentence per
/// variant: "replay needs persistence" is only true when recording is actually off, and
/// asserting it for an unreadable database would tell the user a flag was set that they
/// never passed — the confidently-wrong narration the trust thesis rules out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayBlock {
    /// No database path at all — `--no-persist`, or a session that never had one.
    NoPersistence,
    /// A database path exists but would not open read-only (corrupt, quarantined,
    /// permissions). Recording itself may be running perfectly.
    Unreadable,
}

/// How the live/replay charts paint the square wave: a braille step outline (the
/// shipped default) or the filled half-block silhouette. Both walk the same
/// hold-then-step points with the same gap-breaking — strictly a paint choice, cycled
/// with 's'. The timeline overview ignores it: its strips are always solid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChartStyle {
    Braille,
    Solid,
}

impl ChartStyle {
    /// The other style — 's' cycles between the two.
    pub fn toggled(self) -> Self {
        match self {
            ChartStyle::Braille => ChartStyle::Solid,
            ChartStyle::Solid => ChartStyle::Braille,
        }
    }
}

/// Which set of charts fills the charts area; `v` cycles it in live and replay. Each set
/// is two stacked charts over the same window; the gauge row below them never changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChartPanel {
    /// Utilization + VRAM — the shipped default.
    UtilVram,
    /// Power vs. the enforced limit + temperatures against the slowdown threshold.
    PowerTemp,
    /// SM and memory clocks + fan duty.
    ClocksFan,
    /// Encoder/decoder/memory-controller busy % + the per-engine breakdown.
    Engines,
}

impl ChartPanel {
    pub const ALL: [ChartPanel; 4] = [
        ChartPanel::UtilVram,
        ChartPanel::PowerTemp,
        ChartPanel::ClocksFan,
        ChartPanel::Engines,
    ];

    /// The set's name, shown in the chart titles so the active set is never a guess.
    pub fn label(self) -> &'static str {
        match self {
            ChartPanel::UtilVram => "util·vram",
            ChartPanel::PowerTemp => "power·temp",
            ChartPanel::ClocksFan => "clocks·fan",
            ChartPanel::Engines => "engines",
        }
    }
}

/// One rung of the live chart window ladder (`-` wider, `+` narrower).
pub struct ChartZoom {
    pub label: &'static str,
    pub span_ms: u64,
}

/// The live chart windows. The RAM ring holds 1800 samples (30 min at the default 1s
/// cadence, less at a faster `--interval`), so the widest rung reads its older part from
/// the 10s rollups when a store is available ([`LiveBackfill`]) and otherwise clamps to
/// what the ring actually holds, saying so in the title.
pub const CHART_ZOOMS: [ChartZoom; 4] = [
    ChartZoom {
        label: "1m",
        span_ms: 60_000,
    },
    ChartZoom {
        label: "5m",
        span_ms: 300_000,
    },
    ChartZoom {
        label: "15m",
        span_ms: 900_000,
    },
    ChartZoom {
        label: "1h",
        span_ms: HOUR_MS,
    },
];

/// The live window the charts open at: 5m, the shipped window.
pub const CHART_DEFAULT_ZOOM: usize = 1;

/// The live backfill re-queries the rollups at most this often: the 10s tier gains at
/// most one bucket per device in that time, and rendering must stay off SQLite.
const BACKFILL_REFRESH_MS: u64 = 10_000;

/// A ring whose oldest sample is within this of the window start covers the window —
/// one backed-off cadence (10s cap) plus margin, the same tolerance as the chart's gap
/// bridge, so a ring that starts a tick late does not trigger a query.
const BACKFILL_RING_SLACK_MS: u64 = 15_000;

/// 10s rollups for the live window's span, cached so rendering never touches SQLite.
/// Only rows OLDER than a device's RAM ring are drawn (the ring is the finer source for
/// everything it still holds); the rest of the cache is ignored at render time.
pub struct LiveBackfill {
    /// 10s rollups per device across the window as queried (`now - span ..= now`),
    /// oldest first; indexed like `Shared::infos`.
    pub samples: Vec<Vec<SampleRollup>>,
    /// The [`CHART_ZOOMS`] rung this was queried for.
    zoom: usize,
}

/// Which events the story feed shows; `f` cycles it in live and replay. Filtering is
/// presentation only — every event is still recorded, streamed, and on the timeline lane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoryFilter {
    All,
    /// Warning and Critical only — the "what went wrong overnight" view.
    Warnings,
    /// Observed facts only: the inferences ("likely …") are hidden.
    Facts,
}

impl StoryFilter {
    pub fn next(self) -> Self {
        match self {
            StoryFilter::All => StoryFilter::Warnings,
            StoryFilter::Warnings => StoryFilter::Facts,
            StoryFilter::Facts => StoryFilter::All,
        }
    }

    pub fn admits(self, e: &Event) -> bool {
        match self {
            StoryFilter::All => true,
            StoryFilter::Warnings => e.severity != gpuviewer_core::Severity::Info,
            StoryFilter::Facts => e.confidence == gpuviewer_core::Confidence::Fact,
        }
    }

    /// Shown in the story pane's title while a filter is active.
    pub fn label(self) -> Option<&'static str> {
        match self {
            StoryFilter::All => None,
            StoryFilter::Warnings => Some("warnings+"),
            StoryFilter::Facts => Some("facts only"),
        }
    }
}

/// One queried replay window, cached between seeks so rendering never touches SQLite.
/// `samples`/`processes` are indexed like `Shared::infos`, so the device tabs keep working
/// unchanged in replay.
pub struct ReplayWindow {
    pub from_ms: u64,
    pub to_ms: u64,
    /// 10s-tier rollups per device across `[from_ms, to_ms]`, oldest first.
    pub samples: Vec<Vec<SampleRollup>>,
    /// Per-device process rollups for the bucket at the cursor.
    pub processes: Vec<Vec<ProcessRollup>>,
    /// Events in the window, oldest first (the store's order).
    pub events: Vec<Event>,
}

/// One queried timeline-overview window, cached like [`ReplayWindow`] so rendering never
/// touches SQLite. Holds the raw rollup rows: bucket→column aggregation happens at render
/// time because it depends on the terminal width.
pub struct TimelineWindow {
    pub from_ms: u64,
    pub to_ms: u64,
    /// The rollup tier the window was queried at (10s for the 1h zoom, else 1m).
    pub tier: Tier,
    /// True when `from_ms` was pulled in to the start of recorded history — the requested
    /// zoom is wider than the recording, and the UI must show the actual span.
    pub clamped: bool,
    /// Rollups per device across `[from_ms, to_ms]`, oldest first; indexed like
    /// `Shared::infos`.
    pub samples: Vec<Vec<SampleRollup>>,
    /// Events in the window, oldest first — all devices, like the story feed (event
    /// titles name their GPU).
    pub events: Vec<Event>,
}

/// What a key press asks the event loop to do. Returned instead of acted on inline so the
/// whole key dispatch — including "q quits from both modes, Esc only from live" — is
/// unit-testable without a terminal.
#[derive(Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    Quit,
    Continue,
}

/// Which list the arrow keys and Enter act on in live and replay — Tab cycles it. The
/// process list is the default (↑↓ move the process selection, like nvtop/htop and the
/// GUI); `w`/`s` always move the story and `j`/`k` always the processes, whatever has
/// focus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus {
    #[default]
    Procs,
    Story,
}

impl Focus {
    pub fn toggled(self) -> Self {
        match self {
            Focus::Procs => Focus::Story,
            Focus::Story => Focus::Procs,
        }
    }
}

/// The process `K` armed: what will be signalled if the next key confirms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalConfirm {
    pub pid: u32,
    pub name: String,
    pub start_ms: Option<u64>,
}

pub struct App {
    pub selected: usize,
    pub mode: Mode,
    /// The pane ↑↓/Enter act on (live and replay); Tab cycles it.
    pub focus: Focus,
    /// Replay cursor in unix millis; meaningful only in `Mode::Replay`.
    pub cursor_ms: u64,
    /// The selected story-feed row, shared by both modes: in Live it indexes the
    /// newest-first feed, in Replay the window's chronological event list.
    pub story_selected: Option<usize>,
    /// Live only: the IDENTITY of the selected story event (the store's dedupe key —
    /// ts, device, kind, title). The live feed is newest-first, so every arriving event
    /// shifts each row down one index; a bare index then silently re-pointed the
    /// highlight (and Enter's replay seek) at a different, newer event.
    /// [`Self::live_story_follow`] re-resolves the index from this every pass, and clears
    /// the selection when its event has left the feed — exactly the replay window's rule.
    story_anchor: Option<StoryKey>,
    /// Set after a replay/timeline key was pressed with no usable history store — the
    /// footer explains why nothing happened instead of silently swallowing the key.
    /// Carries the CAUSE, because the two causes need different sentences: blaming
    /// `--no-persist` when the user never passed it is exactly the confidently-wrong
    /// narration the honesty contract forbids.
    pub replay_hint: Option<ReplayBlock>,
    /// How the live/replay charts are painted; 'c' cycles it.
    pub chart_style: ChartStyle,
    /// Which chart set the charts area shows; 'v' cycles it (live and replay).
    pub chart_panel: ChartPanel,
    /// Current rung on [`CHART_ZOOMS`] — the LIVE chart window; '+' / '-' step it.
    /// Replay keeps its fixed ±5 min window around the cursor.
    pub chart_zoom: usize,
    /// Which events the story feed lists; 'f' cycles it. In Live, `story_selected`
    /// indexes the FILTERED newest-first feed; in Replay it stays an index into the
    /// window's full event list (selection just skips hidden rows).
    pub story_filter: StoryFilter,
    /// Timeline cursor in unix millis; meaningful only in `Mode::Timeline`.
    pub timeline_cursor_ms: u64,
    /// Current rung on [`TIMELINE_ZOOMS`].
    pub timeline_zoom: usize,
    /// Columns the timeline strips spanned at the last draw — written by the event loop
    /// before each draw so the cursor keys step exactly one rendered column.
    pub timeline_cols: usize,
    /// The process pane's interactive state: sort, filter, stable selection, the exited
    /// section and all-GPUs toggles, and the detail popup ([`Self::handle_proc_key`]).
    pub procs: ProcView,
    /// The 'o' multi-GPU overview is open. Live-only: read it through
    /// [`Self::overview_active`], and leaving live closes it.
    pub overview: bool,
    /// The 'i' device info panel is open (live and replay).
    pub info_open: bool,
    /// The recording file this session is pinned to (`gpuviewer view`); `Some` means there
    /// is no live source behind the UI, so the app never leaves replay.
    view_file: Option<String>,
    /// Cached replay window, re-queried on every seek.
    replay: Option<ReplayWindow>,
    /// Cached timeline window, re-queried on entry, zoom changes, and — in a live
    /// session — every collector tick (see [`Self::timeline_tick`]).
    timeline: Option<TimelineWindow>,
    /// `Shared::tick_seq` at the moment the cached timeline window was built. The event
    /// loop re-queries the window once the collector has folded a newer frame, so a live
    /// overview's right edge keeps tracking "now" instead of silently freezing at the
    /// instant 't' was pressed.
    timeline_built_seq: u64,
    /// Cached rollups backing the live chart window where it reaches past the RAM ring.
    live_backfill: Option<LiveBackfill>,
    /// When the backfill was last (re)queried or attempted — rate limit, see
    /// [`BACKFILL_REFRESH_MS`].
    backfill_tried_ms: Option<u64>,
    /// Second, read-only store connection (WAL lets it read while the collector's writer
    /// keeps appending). Opened lazily on the first replay entry; stays `None` when
    /// persistence is off or the store cannot be opened.
    store: Option<SqliteStore>,
    /// The `?` help overlay is open: it consumes every key first (highest overlay
    /// precedence) and Esc closes it instead of quitting.
    pub help_open: bool,
    /// `e`: the event detail popup over the selected story row (a copy of the event, so
    /// ring eviction or a replay re-query never changes what the open popup shows).
    pub event_popup: Option<Event>,
    /// `K`: the confirm step before signalling the selected live process.
    pub signal_confirm: Option<SignalConfirm>,
    /// A one-shot footer notice (the signal's outcome); cleared by the next key.
    pub notice: Option<String>,
    /// Lines scrolled off the top of the help overlay.
    pub help_scroll: u16,
    /// Paint colors (`false` under `NO_COLOR` / `--color never`: the renderer moves the
    /// meaning of color onto bold/reverse/dim instead).
    pub color: bool,
    /// Capture the mouse (`--no-mouse` / config `mouse = false` turn it off, for
    /// terminals where capture breaks text selection).
    pub mouse: bool,
    /// The frame area of the last draw — the mouse hit-test maps clicks against it.
    pub last_area: Rect,
    /// Process columns and chart panels as the setup screen (F2/C) left them.
    pub layout: ViewLayout,
    /// The open setup screen (modal; highest precedence after help).
    pub setup: Option<SetupState>,
    /// Where the setup screen saves (`config.toml`); `None` = unsaved, session only
    /// (tests, or no config directory resolvable from the environment).
    pub config_path: Option<std::path::PathBuf>,
    collector: Collector,
}

/// Turn terminal mouse reporting on or off. Best-effort: a terminal that cannot do it
/// simply keeps working keyboard-only.
fn set_mouse_capture(on: bool) {
    use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
    use ratatui::crossterm::execute;
    let mut out = std::io::stdout();
    let _ = if on {
        execute!(out, EnableMouseCapture)
    } else {
        execute!(out, DisableMouseCapture)
    };
}

type PanicHook = Box<dyn Fn(&std::panic::PanicHookInfo<'_>) + Sync + Send + 'static>;
type SharedHook = std::sync::Arc<PanicHook>;

thread_local! {
    /// Set on the thread that owns the terminal (the one running [`App::run`]).
    static UI_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Mark the calling thread as the UI thread: only a panic HERE takes the terminal down.
fn mark_ui_thread() {
    UI_THREAD.with(|c| c.set(true));
}

fn on_ui_thread() -> bool {
    UI_THREAD.with(std::cell::Cell::get)
}

/// The process-global panic hook for a TUI session. Panics are process-wide, but only a
/// panic on the UI thread ends the UI; the collector thread's tick panics are caught by
/// its firewall (`Engine::tick_guarded`, `catch_unwind`) and collection — and the UI —
/// carry on. Restoring the terminal (leaving raw mode and the alternate screen, turning
/// mouse capture off) for THOSE left the still-running TUI drawing into a cooked,
/// scrolled terminal. So: a UI-thread panic runs `restoring` (ratatui's hook: restore,
/// then print) after releasing the mouse; any other thread's panic runs only `base` (the
/// pre-TUI hook, which prints the message — never swallowed) and never touches the
/// terminal. A collector that gives up for good says so through `Shared::stopped` (the
/// STOPPED banner and STALE tags), which needs the terminal intact to be seen.
fn install_ui_panic_hook(base: SharedHook, restoring: PanicHook, mouse: bool) {
    std::panic::set_hook(Box::new(move |info| {
        if !on_ui_thread() {
            base(info);
            return;
        }
        if mouse {
            set_mouse_capture(false);
        }
        restoring(info);
    }));
}

/// An event's identity — the event log's dedupe key (ts, device, kind, title).
type StoryKey = (u64, DeviceId, EventKind, String);

fn story_key(e: &Event) -> StoryKey {
    (e.ts_ms, e.device.clone(), e.kind, e.title.clone())
}

fn is_story_key(e: &Event, k: &StoryKey) -> bool {
    e.ts_ms == k.0 && e.device == k.1 && e.kind == k.2 && e.title == k.3
}

/// Ctrl-C in raw mode: quit, in every mode — including the file viewer and timeline,
/// where a bare 'c' means something else (or nothing).
pub fn is_ctrl_c(code: KeyCode, modifiers: KeyModifiers) -> bool {
    modifiers.contains(KeyModifiers::CONTROL) && matches!(code, KeyCode::Char('c' | 'C'))
}

impl App {
    pub fn new(collector: Collector) -> Self {
        Self {
            selected: 0,
            mode: Mode::Live,
            focus: Focus::Procs,
            cursor_ms: 0,
            story_selected: None,
            story_anchor: None,
            replay_hint: None,
            chart_style: ChartStyle::Braille,
            chart_panel: ChartPanel::UtilVram,
            chart_zoom: CHART_DEFAULT_ZOOM,
            story_filter: StoryFilter::All,
            timeline_cursor_ms: 0,
            timeline_zoom: TIMELINE_DEFAULT_ZOOM,
            timeline_cols: (FALLBACK_SIZE.0 - 2) as usize,
            procs: ProcView::default(),
            overview: false,
            info_open: false,
            view_file: None,
            replay: None,
            timeline: None,
            timeline_built_seq: 0,
            live_backfill: None,
            backfill_tried_ms: None,
            store: None,
            help_open: false,
            event_popup: None,
            signal_confirm: None,
            notice: None,
            help_scroll: 0,
            color: true,
            mouse: true,
            last_area: Rect::new(0, 0, FALLBACK_SIZE.0, FALLBACK_SIZE.1),
            layout: ViewLayout::default(),
            setup: None,
            config_path: None,
            collector,
        }
    }

    /// An app pinned to a recording file (`gpuviewer view FILE.gpvr`): starts in replay at
    /// the file's newest event (or its newest bucket when it holds none) and never drops to
    /// Live — there is no collector ticking and no live source, only the file. Esc/'r' are
    /// inert; 'q' quits. Pair with [`Collector::stationary`].
    pub fn viewer(collector: Collector, store: SqliteStore, file: String) -> Self {
        let mut app = Self::new(collector);
        let anchor = store.latest_event_ms(None).ok().flatten();
        app.store = Some(store);
        app.view_file = Some(file);
        app.enter_replay(anchor);
        app
    }

    /// The pinned recording's display name (`gpuviewer view`), `None` in a live session.
    pub fn view_file(&self) -> Option<&str> {
        self.view_file.as_deref()
    }

    pub fn paused(&self) -> bool {
        self.collector.paused.load(Ordering::Relaxed)
    }

    /// The collector's shared state, for the torture tests outside this module.
    #[cfg(test)]
    pub(crate) fn collector_shared(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<crate::collector::Shared>> {
        std::sync::Arc::clone(&self.collector.shared)
    }

    /// The collector's pause flag, for the torture tests outside this module.
    #[cfg(test)]
    pub(crate) fn collector_paused(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.collector.paused)
    }

    /// The cached replay window when in replay mode. Rendering reads through here so a
    /// stale cache can never leak into the live view.
    pub fn replay_window(&self) -> Option<&ReplayWindow> {
        match self.mode {
            Mode::Replay => self.replay.as_ref(),
            Mode::Live | Mode::Timeline => None,
        }
    }

    /// The cached timeline window when in timeline mode — the same staleness guard as
    /// [`Self::replay_window`].
    pub fn timeline_window(&self) -> Option<&TimelineWindow> {
        match self.mode {
            Mode::Timeline => self.timeline.as_ref(),
            Mode::Live | Mode::Replay => None,
        }
    }

    /// Whether the full-screen multi-GPU overview should render: only in live mode — it
    /// shows the present, so it never stands in for a replay or timeline view.
    pub fn overview_active(&self) -> bool {
        self.mode == Mode::Live && self.overview
    }

    /// The cached rollup backfill for the live chart window, in live mode and only when
    /// it was queried for the CURRENT zoom — a narrower rung's cache would leave the
    /// window's older part looking unrecorded while claiming a store backs it.
    pub fn live_backfill(&self) -> Option<&LiveBackfill> {
        match self.mode {
            Mode::Live => self
                .live_backfill
                .as_ref()
                .filter(|b| b.zoom == self.chart_zoom),
            Mode::Replay | Mode::Timeline => None,
        }
    }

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
    fn poll_input_unix(timeout: Duration) -> Result<Option<bool>> {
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
    fn poll_input(gated: bool, timeout: Duration) -> Result<Option<bool>> {
        #[cfg(unix)]
        if gated {
            return Self::poll_input_unix(timeout);
        }
        #[cfg(not(unix))]
        let _ = gated;
        Ok(Some(event::poll(timeout)?))
    }

    fn stdin_is_tty() -> bool {
        #[cfg(unix)]
        // SAFETY: isatty on fd 0 has no preconditions.
        return unsafe { libc::isatty(0) } == 1;
        #[cfg(not(unix))]
        false
    }

    fn event_loop(&mut self, terminal: &mut ratatui::DefaultTerminal) -> Result<()> {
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

    /// Dispatch one key press according to the current mode.
    ///
    /// Ctrl-C never reaches here: the event loop quits on it first ([`is_ctrl_c`]).
    ///
    /// Every navigation key has a letter alias, because Mac laptops have no
    /// PgUp/PgDn/Home/End keys and terminal emulators routinely swallow the Fn+arrow
    /// substitutes (scrolling their own buffer instead of sending the key). The rule is
    /// uniform across modes so it can be learned once: `w`/`a`/`s`/`d` mirror the
    /// arrows, shifted `A`/`D` mirror PgUp/PgDn (a bigger step of the same motion), and
    /// `g`/`G` mirror Home/End. Chart style lives on `c` — `s` is wasd-down.
    pub fn handle_key(&mut self, code: KeyCode) -> KeyOutcome {
        // Events may have arrived since the last draw: re-pin the live selection to its
        // event before any key reads or moves it.
        self.live_story_follow();
        // Overlays first, highest precedence first (help > process detail > filter
        // input > mode handlers): an open overlay consumes the key, and Esc closes it
        // rather than quitting or leaving the mode underneath.
        if self.help_open {
            return self.handle_key_help(code);
        }
        // '?' opens help from anywhere — except inside the filter input, which takes it
        // as a literal character (a filter for "?" must be typeable).
        let typing_filter = self.procs.filter_editing && self.procs.popup.is_none();
        if code == KeyCode::Char('?') && !(typing_filter && self.mode != Mode::Timeline) {
            self.help_open = true;
            self.help_scroll = 0;
            return KeyOutcome::Continue;
        }
        self.notice = None;
        // The setup screen is modal: it takes every key until it closes.
        if self.setup.is_some() {
            return self.handle_key_setup(code);
        }
        // The signal confirm step consumes the very next key: only `y`/`K` act.
        if let Some(c) = self.signal_confirm.take() {
            let sig = match code {
                KeyCode::Char('y') => Some(gpuviewer_core::proc_signal::Sig::Term),
                KeyCode::Char('K') => Some(gpuviewer_core::proc_signal::Sig::Kill),
                _ => None,
            };
            self.notice = Some(match sig {
                Some(sig) => gpuviewer_core::proc_signal::send(c.pid, c.start_ms, sig)
                    .notice(sig, c.pid, &c.name),
                None => "cancelled — nothing sent".into(),
            });
            return KeyOutcome::Continue;
        }
        // The event detail popup is modal like the process one.
        if self.event_popup.is_some() {
            return self.handle_key_event_popup(code);
        }
        // Process-pane overlays (detail popup, filter input) consume keys before any
        // mode handler, so Esc closes them instead of quitting.
        if let Some(out) = self.handle_proc_key(code) {
            return out;
        }
        let out = match self.mode {
            Mode::Live => self.handle_key_live(code),
            Mode::Replay => self.handle_key_replay(code),
            Mode::Timeline => self.handle_key_timeline(code),
        };
        // The overview is live-only: leaving live closes it rather than parking it.
        if self.mode != Mode::Live {
            self.overview = false;
        }
        out
    }

    /// Keys while the multi-GPU overview is open: row selection (the row IS the selected
    /// GPU), Enter/o/Esc back to the dashboard. Esc closes, never quits. Anything else
    /// (digits, p, r, t…) falls through to the live handler (`None`).
    fn handle_key_overview(&mut self, code: KeyCode) -> Option<KeyOutcome> {
        let n = self.collector.shared.lock().unwrap().infos.len().max(1);
        match code {
            KeyCode::Char('q') => return Some(KeyOutcome::Quit),
            KeyCode::Char('o') | KeyCode::Esc | KeyCode::Enter => self.overview = false,
            KeyCode::Up | KeyCode::Char('w' | 'k') => {
                self.selected = self.selected.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('s' | 'j') => {
                self.selected = (self.selected + 1).min(n - 1)
            }
            _ => return None,
        }
        Some(KeyOutcome::Continue)
    }

    /// '0'-'9': jump to the GPU with that index — the number its tab chip shows (and the
    /// "GPU<N>" in event titles). Out-of-range digits are ignored.
    fn jump_to_gpu(&mut self, c: char) {
        let n = self.collector.shared.lock().unwrap().infos.len();
        if let Some(d) = c.to_digit(10).map(|d| d as usize).filter(|d| *d < n) {
            self.selected = d;
        }
    }

    /// F2 / `C`: open the setup screen on the first row.
    fn open_setup(&mut self) {
        self.setup = Some(SetupState {
            cursor: 0,
            opened_with: self.layout.clone(),
        });
    }

    /// Keys while the setup screen is open. Changes apply at once; closing saves them
    /// to `config.toml` when anything changed.
    fn handle_key_setup(&mut self, code: KeyCode) -> KeyOutcome {
        let Some(mut st) = self.setup.take() else {
            return KeyOutcome::Continue;
        };
        let rows = self.layout.row_count();
        match code {
            KeyCode::Esc | KeyCode::F(2) | KeyCode::Char('C' | 'q') => {
                if self.layout != st.opened_with {
                    self.notice = Some(self.save_layout());
                }
                return KeyOutcome::Continue;
            }
            KeyCode::Up | KeyCode::Char('k' | 'w') => st.cursor = st.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j' | 's') => {
                st.cursor = (st.cursor + 1).min(rows.saturating_sub(1))
            }
            KeyCode::Home | KeyCode::Char('g') => st.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => st.cursor = rows.saturating_sub(1),
            KeyCode::Char(' ') | KeyCode::Enter => {
                if let Some(why) = self.layout.toggle(st.cursor) {
                    self.notice = Some(why.into());
                }
            }
            KeyCode::Char('[' | '<' | '-') => st.cursor = self.layout.move_row(st.cursor, true),
            KeyCode::Char(']' | '>' | '+') => st.cursor = self.layout.move_row(st.cursor, false),
            _ => {}
        }
        self.chart_panel = self.layout.valid_panel(self.chart_panel);
        self.setup = Some(st);
        KeyOutcome::Continue
    }

    /// Write `process_columns` / `chart_panels` into `config.toml`, editing only those
    /// two lines. Returns the notice: where it went, or why it stays session-only.
    fn save_layout(&self) -> String {
        use gpuviewer_ipc::config::{render_value, update_file};
        let Some(path) = &self.config_path else {
            return "layout applied for this session — not saved (no config directory \
                    could be resolved)"
                .into();
        };
        let cols = render_value(&self.layout.columns_value());
        let panels = render_value(&self.layout.panels_value());
        match update_file(path, |d| {
            d.set("process_columns", &cols);
            d.set("chart_panels", &panels);
        }) {
            Ok(()) => format!("layout saved to {}", path.display()),
            Err(e) => format!("layout applied for this session — not saved: {e}"),
        }
    }

    /// '[' / ']' (every mode), and ←→ in live: the previous / next GPU, wrapping.
    fn step_gpu(&mut self, delta: isize) {
        let n = self.collector.shared.lock().unwrap().infos.len().max(1);
        self.selected = (self.selected + n).saturating_add_signed(delta) % n;
    }

    /// ↑↓ in live and replay: move the selection of the FOCUSED pane (Tab cycles focus).
    fn move_focused(&mut self, delta: i64) {
        match self.focus {
            Focus::Procs => self.move_proc_selection(delta as isize),
            Focus::Story => self.move_story_selection(delta),
        }
    }

    /// Keys while the event popup is open: Enter jumps (live → replay at the event,
    /// replay → seek to it), Esc/`e`/`q` close it, everything else is swallowed.
    fn handle_key_event_popup(&mut self, code: KeyCode) -> KeyOutcome {
        match code {
            KeyCode::Esc | KeyCode::Char('e' | 'q') => self.event_popup = None,
            KeyCode::Enter => {
                if let Some(ts) = self.event_popup.take().map(|e| e.ts_ms) {
                    match self.mode {
                        Mode::Replay => self.seek(ts),
                        _ => self.enter_replay(Some(ts)),
                    }
                }
            }
            _ => {}
        }
        KeyOutcome::Continue
    }

    /// `e`: open the detail popup on the selected story event — selecting the newest
    /// visible one first when nothing is selected. No event, no popup.
    fn open_event_popup(&mut self) {
        // The event popup is about the story feed: the arrows follow it there.
        self.focus = Focus::Story;
        if self.story_selected.is_none() {
            self.move_story_selection(1);
        }
        let Some(i) = self.story_selected else { return };
        self.event_popup = match self.mode {
            Mode::Live => {
                let filter = self.story_filter;
                let sh = self.collector.shared.lock().unwrap();
                sh.history
                    .events()
                    .iter()
                    .rev()
                    .filter(|e| filter.admits(e))
                    .nth(i)
                    .cloned()
            }
            Mode::Replay => self.replay.as_ref().and_then(|w| w.events.get(i).cloned()),
            Mode::Timeline => None,
        };
    }

    /// Keys while the help overlay is open: close on `?`/Esc/`q` (q closes the overlay
    /// like a pager's help, it does not quit underneath it — Ctrl-C still quits), scroll
    /// on the arrows and their aliases; everything else is swallowed.
    fn handle_key_help(&mut self, code: KeyCode) -> KeyOutcome {
        let max = crate::ui::help::line_count() as u16;
        match code {
            KeyCode::Char('?') | KeyCode::Esc | KeyCode::Char('q') => {
                self.help_open = false;
                self.help_scroll = 0;
            }
            KeyCode::Up | KeyCode::Char('w' | 'k') => {
                self.help_scroll = self.help_scroll.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('s' | 'j') => {
                self.help_scroll = (self.help_scroll + 1).min(max)
            }
            KeyCode::PageUp | KeyCode::Char('A') => {
                self.help_scroll = self.help_scroll.saturating_sub(10)
            }
            KeyCode::PageDown | KeyCode::Char('D') => {
                self.help_scroll = (self.help_scroll + 10).min(max)
            }
            KeyCode::Home | KeyCode::Char('g') => self.help_scroll = 0,
            KeyCode::End | KeyCode::Char('G') => self.help_scroll = max,
            _ => {}
        }
        KeyOutcome::Continue
    }

    /// Mouse dispatch, mapped through the same layout the renderer drew
    /// ([`crate::ui::hit_test`] against [`Self::last_area`]): a click on a tab selects
    /// that GPU, the wheel over the story feed moves its selection, the wheel over the
    /// process pane goes to [`Self::process_scroll`], and a click on the timeline strips
    /// moves the timeline cursor. With the help overlay open the wheel scrolls it and
    /// clicks do nothing underneath it.
    pub fn handle_mouse(&mut self, m: MouseEvent) {
        let delta: i64 = match m.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            MouseEventKind::Down(MouseButton::Left) => 0,
            _ => return,
        };
        if self.help_open {
            if delta != 0 {
                let max = crate::ui::help::line_count() as u16;
                self.help_scroll = self
                    .help_scroll
                    .saturating_add_signed(delta as i16)
                    .min(max);
            }
            return;
        }
        // The process detail popup is modal too: nothing underneath reacts to the mouse.
        if (self.procs.popup.is_some() && self.mode != Mode::Timeline)
            || self.event_popup.is_some()
            || self.setup.is_some()
        {
            return;
        }
        let hit = {
            let sh = self.collector.shared.lock().unwrap();
            crate::ui::hit_test(self, &sh, self.last_area, m.column, m.row)
        };
        use crate::ui::Hit;
        match (hit, delta) {
            (Hit::Tab(i), 0) => self.selected = i,
            (Hit::TimelineAt(ts), 0) => self.timeline_cursor_ms = ts,
            (Hit::TimelineAt(_), d) => self.timeline_step(d),
            // The wheel or a click on a pane also FOCUSES it, so the arrows then act
            // on the list the pointer just used.
            (Hit::Story(_), d) if d != 0 => {
                self.focus = Focus::Story;
                self.move_story_selection(d)
            }
            (Hit::Procs(_), d) if d != 0 => {
                self.focus = Focus::Procs;
                self.process_scroll(d)
            }
            // A click selects the row under the pointer — the same state the keys drive.
            (Hit::Story(Some(i)), 0) => {
                self.focus = Focus::Story;
                self.story_selected = Some(i);
                self.story_anchor = None;
                self.live_story_follow();
            }
            (Hit::Procs(Some(i)), 0) => {
                self.focus = Focus::Procs;
                let rows = self.proc_rows();
                self.procs.selected = rows.get(i).map(|r| r.key);
            }
            _ => {}
        }
    }

    /// Mouse wheel over the process pane (`delta` rows; negative = up): the same stable,
    /// identity-keyed selection j/k drive, so the wheel and the keys never disagree.
    pub fn process_scroll(&mut self, delta: i64) {
        if self.mode == Mode::Timeline {
            return;
        }
        self.move_proc_selection(delta as isize);
    }

    fn handle_key_live(&mut self, code: KeyCode) -> KeyOutcome {
        if self.overview {
            if let Some(out) = self.handle_key_overview(code) {
                return out;
            }
        }
        match code {
            // An open info panel is closed by Esc first — Esc never quits past a panel.
            KeyCode::Esc if self.info_open => self.info_open = false,
            KeyCode::Char('q') | KeyCode::Esc => return KeyOutcome::Quit,
            KeyCode::Right | KeyCode::Char('d' | ']') => self.step_gpu(1),
            KeyCode::Left | KeyCode::Char('a' | '[') => self.step_gpu(-1),
            KeyCode::Tab | KeyCode::BackTab => self.focus = self.focus.toggled(),
            KeyCode::Char('p') => {
                let p = &self.collector.paused;
                p.store(!p.load(Ordering::Relaxed), Ordering::Relaxed);
            }
            KeyCode::Up => self.move_focused(-1),
            KeyCode::Down => self.move_focused(1),
            KeyCode::Char('w') => self.move_story_selection(-1),
            KeyCode::Char('s') => self.move_story_selection(1),
            // Enter acts on the focused pane: the process detail, or replay at the event.
            KeyCode::Enter if self.focus == Focus::Procs => self.open_proc_popup(),
            KeyCode::Enter => {
                // Enter on a selected event scrolls back to it. The feed displays
                // newest-first, so the visual index maps back from the end of the log.
                let filter = self.story_filter;
                let ts = self.story_selected.and_then(|i| {
                    let sh = self.collector.shared.lock().unwrap();
                    sh.history
                        .events()
                        .iter()
                        .rev()
                        .filter(|e| filter.admits(e))
                        .nth(i)
                        .map(|e| e.ts_ms)
                });
                if let Some(ts) = ts {
                    self.enter_replay(Some(ts));
                }
            }
            KeyCode::Char('r') => self.enter_replay(None),
            KeyCode::Char('e') => self.open_event_popup(),
            KeyCode::Char('t') => self.enter_timeline(),
            KeyCode::Char('c') => self.chart_style = self.chart_style.toggled(),
            KeyCode::Char('f') => self.cycle_story_filter(),
            KeyCode::Char('o') => self.overview = true,
            KeyCode::Char('i') => self.info_open = !self.info_open,
            KeyCode::Char(c) if c.is_ascii_digit() => self.jump_to_gpu(c),
            KeyCode::Char('v') => self.chart_panel = self.layout.next_panel(self.chart_panel),
            KeyCode::F(2) | KeyCode::Char('C') => self.open_setup(),
            // '=' is unshifted '+' on common layouts; accept both (as the timeline does).
            KeyCode::Char('+' | '=') => self.chart_rezoom(-1),
            KeyCode::Char('-') => self.chart_rezoom(1),
            _ => {}
        }
        KeyOutcome::Continue
    }

    /// Step the live chart window by `delta` rungs ('-' wider, '+' narrower), clamped at
    /// both ends, and re-query the rollup backfill at once for the new span.
    fn chart_rezoom(&mut self, delta: isize) {
        self.chart_zoom = self
            .chart_zoom
            .saturating_add_signed(delta)
            .min(CHART_ZOOMS.len() - 1);
        self.chart_backfill_tick(true);
    }

    /// (Re)query the 10s rollups behind the live chart window when the window reaches
    /// past some device's RAM ring — older than its oldest sample, or the ring is empty.
    /// Rate-limited to [`BACKFILL_REFRESH_MS`] unless `force` (a zoom change). With no
    /// usable store (`--no-persist`, unreadable db) the cache is cleared and the charts
    /// clamp to what the ring holds — silently here: the footer's replay hint is for
    /// keys the user pressed, not for a background read.
    fn chart_backfill_tick(&mut self, force: bool) {
        if self.mode != Mode::Live || self.view_file.is_some() {
            return;
        }
        let now = now_ms();
        let span = CHART_ZOOMS[self.chart_zoom].span_ms;
        let from_ms = now.saturating_sub(span);
        let (ids, need) = {
            let sh = self.collector.shared.lock().unwrap();
            let need = sh.infos.iter().any(|i| {
                match sh.history.device(&i.id).and_then(|h| h.iter().next()) {
                    Some(oldest) => oldest.ts_ms > from_ms + BACKFILL_RING_SLACK_MS,
                    None => true,
                }
            });
            let ids: Vec<_> = sh.infos.iter().map(|i| i.id.clone()).collect();
            (ids, need)
        };
        if !need {
            return;
        }
        if !force
            && self
                .backfill_tried_ms
                .is_some_and(|t| now.saturating_sub(t) < BACKFILL_REFRESH_MS)
        {
            return;
        }
        self.backfill_tried_ms = Some(now);
        if self.open_store().is_err() {
            self.live_backfill = None;
            return;
        }
        let Some(store) = &self.store else { return };
        let samples = ids
            .iter()
            .map(|id| {
                store
                    .samples_between(id, from_ms, now, Tier::TenSec)
                    .unwrap_or_default()
            })
            .collect();
        self.live_backfill = Some(LiveBackfill {
            samples,
            zoom: self.chart_zoom,
        });
    }

    fn handle_key_replay(&mut self, code: KeyCode) -> KeyOutcome {
        match code {
            // q always quits; Esc must NOT — in replay it returns to the live view.
            KeyCode::Char('q') => return KeyOutcome::Quit,
            KeyCode::Esc | KeyCode::Char('r') => {
                // Inert in the file viewer: there is no live view behind a recording to
                // return to, and swapping in an empty "live" pane would be a lie.
                if self.view_file.is_none() {
                    self.mode = Mode::Live;
                    self.story_selected = None;
                }
            }
            KeyCode::Left | KeyCode::Char('a') => self.scrub(-(SCRUB_STEP_MS as i64)),
            KeyCode::Right | KeyCode::Char('d') => self.scrub(SCRUB_STEP_MS as i64),
            KeyCode::PageUp | KeyCode::Char('A') => self.scrub(-(SCRUB_PAGE_MS as i64)),
            KeyCode::PageDown | KeyCode::Char('D') => self.scrub(SCRUB_PAGE_MS as i64),
            KeyCode::Home | KeyCode::Char('g') => {
                if let Some((earliest, _)) = self.recorded_range() {
                    self.seek(earliest);
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let Some((_, latest)) = self.recorded_range() {
                    self.seek(latest);
                }
            }
            KeyCode::Char(']') => self.step_gpu(1),
            KeyCode::Char('[') => self.step_gpu(-1),
            KeyCode::Tab | KeyCode::BackTab => self.focus = self.focus.toggled(),
            KeyCode::Up => self.move_focused(-1),
            KeyCode::Down => self.move_focused(1),
            KeyCode::Char('w') => self.move_story_selection(-1),
            KeyCode::Char('s') => self.move_story_selection(1),
            KeyCode::Enter if self.focus == Focus::Procs => self.open_proc_popup(),
            KeyCode::Enter => {
                // Re-anchor the cursor to the selected event, then keep the selection
                // pointing at that same event inside the re-centered window.
                let ts = self
                    .story_selected
                    .zip(self.replay.as_ref())
                    .and_then(|(i, w)| w.events.get(i).map(|e| e.ts_ms));
                if let Some(ts) = ts {
                    self.seek(ts);
                    self.story_selected = self
                        .replay
                        .as_ref()
                        .and_then(|w| w.events.iter().position(|e| e.ts_ms == ts));
                }
            }
            KeyCode::Char('t') => self.enter_timeline(),
            KeyCode::Char('e') => self.open_event_popup(),
            KeyCode::Char('c') => self.chart_style = self.chart_style.toggled(),
            KeyCode::Char('f') => self.cycle_story_filter(),
            KeyCode::Char('i') => self.info_open = !self.info_open,
            KeyCode::Char(c) if c.is_ascii_digit() => self.jump_to_gpu(c),
            KeyCode::Char('v') => self.chart_panel = self.layout.next_panel(self.chart_panel),
            KeyCode::F(2) | KeyCode::Char('C') => self.open_setup(),
            _ => {}
        }
        KeyOutcome::Continue
    }

    /// Timeline keys: the zoom ladder on '+'/'-', a column cursor on the arrows, Enter to
    /// drill down into replay at the cursor — overview → drill → replay → live.
    fn handle_key_timeline(&mut self, code: KeyCode) -> KeyOutcome {
        match code {
            // q always quits; Esc/'t' climb back down the altitude ladder — to the pinned
            // replay in the file viewer (there is no live view behind a recording), to
            // the live view otherwise.
            KeyCode::Char('q') => return KeyOutcome::Quit,
            KeyCode::Char('t') | KeyCode::Esc => {
                self.mode = if self.view_file.is_some() {
                    Mode::Replay
                } else {
                    Mode::Live
                };
            }
            // '=' is unshifted '+' on common layouts; accept both.
            KeyCode::Char('+') | KeyCode::Char('=') => self.timeline_rezoom(-1),
            KeyCode::Char('-') => self.timeline_rezoom(1),
            KeyCode::Left | KeyCode::Char('a') => self.timeline_step(-1),
            KeyCode::Right | KeyCode::Char('d') => self.timeline_step(1),
            KeyCode::PageUp | KeyCode::Char('A') => {
                self.timeline_step(-(TIMELINE_PAGE_COLS as i64))
            }
            KeyCode::PageDown | KeyCode::Char('D') => self.timeline_step(TIMELINE_PAGE_COLS as i64),
            KeyCode::Home | KeyCode::Char('g') => {
                if let Some(w) = &self.timeline {
                    self.timeline_cursor_ms = w.from_ms;
                }
            }
            KeyCode::End | KeyCode::Char('G') => {
                if let Some(w) = &self.timeline {
                    self.timeline_cursor_ms = w.to_ms;
                }
            }
            // No panes to focus here: Tab keeps meaning "next GPU", beside '[' / ']'.
            KeyCode::Tab | KeyCode::Char(']') => self.step_gpu(1),
            KeyCode::BackTab | KeyCode::Char('[') => self.step_gpu(-1),
            KeyCode::Enter => self.enter_replay(Some(self.timeline_cursor_ms)),
            KeyCode::Char(c) if c.is_ascii_digit() => self.jump_to_gpu(c),
            _ => {}
        }
        KeyOutcome::Continue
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
    fn ensure_store(&mut self) -> bool {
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
    fn open_store(&mut self) -> Result<(), ReplayBlock> {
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
    fn timeline_refresh(&mut self, cursor: Option<u64>) {
        let zoom = &TIMELINE_ZOOMS[self.timeline_zoom];
        let to_ms = match (self.view_file.is_some(), self.recorded_end()) {
            (true, Some(end)) => end,
            _ => now_ms(),
        };
        let mut from_ms = to_ms.saturating_sub(zoom.span_ms);
        let mut clamped = false;
        if let Some((earliest, _)) = self.recorded_range() {
            // `earliest <= to_ms`: a recording that starts after "now" (the clock
            // stepped back) must not drag the window start past its end.
            if earliest > from_ms && earliest <= to_ms {
                from_ms = earliest;
                clamped = true;
            }
        }
        from_ms -= from_ms % zoom.tier.width_ms();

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
                    .samples_between(id, from_ms, to_ms, zoom.tier)
                    .unwrap_or_default()
            })
            .collect();
        let events = store.events_between(from_ms, to_ms).unwrap_or_default();
        self.timeline_cursor_ms =
            gpuviewer_history::clamp_ms(cursor.unwrap_or(to_ms), from_ms, to_ms);
        self.timeline_built_seq = seq;
        self.timeline = Some(TimelineWindow {
            from_ms,
            to_ms,
            tier: zoom.tier,
            clamped,
            samples,
            events,
        });
    }

    /// Re-query the cached timeline window when the collector has folded a new frame
    /// since it was built, so the live overview's right edge keeps tracking "now" and
    /// rollups recorded after entry keep arriving on screen. Called once per event-loop
    /// pass — a u64 compare unless a tick actually landed, so rendering stays off
    /// SQLite. The file viewer never refreshes: a recording does not grow. A cursor
    /// sitting on the newest edge rides it; anywhere else it keeps its wall-clock
    /// position (clamped, like every refresh).
    fn timeline_tick(&mut self) {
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
    fn timeline_rezoom(&mut self, delta: isize) {
        self.timeline_zoom = self
            .timeline_zoom
            .saturating_add_signed(delta)
            .min(TIMELINE_ZOOMS.len() - 1);
        self.timeline_refresh(Some(self.timeline_cursor_ms));
    }

    /// Move the timeline cursor by `cols` rendered columns (the event loop records the
    /// strip width before each draw), clamped to the window.
    fn timeline_step(&mut self, cols: i64) {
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
    fn seek(&mut self, cursor_ms: u64) {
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
        });
    }

    /// Scrub by `delta_ms`, clamped to the recorded range so the cursor cannot wander into
    /// the void past either end of the recording. (Seeking to an event's exact ts is NOT
    /// clamped — events can sit just past the last flushed bucket.)
    fn scrub(&mut self, delta_ms: i64) {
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

    /// `(earliest, latest)` recorded bucket across both tiers, when the store holds any.
    fn recorded_range(&self) -> Option<(u64, u64)> {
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
    fn recorded_end(&self) -> Option<u64> {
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
    fn cycle_story_filter(&mut self) {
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

    fn move_story_selection(&mut self, delta: i64) {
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
    fn open_signal_confirm(&mut self) {
        let rows = self.proc_rows();
        let Some(row) = rows.position(self.procs.selected).and_then(|i| rows.get(i)) else {
            self.notice = Some("select a process first (↑↓ or j/k)".into());
            return;
        };
        if row.exit.is_some() {
            self.notice = Some(format!("pid {} already exited", row.key.pid));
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
    fn move_proc_selection(&mut self, delta: isize) {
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
    fn open_proc_popup(&mut self) {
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
    fn replay_proc_detail(&self, row: &ProcRow) -> ProcDetail {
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
    fn proc_popup_jump(&mut self) {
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

#[cfg(test)]
mod tests {
    #[test]
    fn ctrl_c_quits_but_bare_c_still_toggles_the_chart() {
        use ratatui::crossterm::event::KeyModifiers;
        assert!(super::is_ctrl_c(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(super::is_ctrl_c(
            KeyCode::Char('C'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        ));
        assert!(!super::is_ctrl_c(KeyCode::Char('c'), KeyModifiers::NONE));
        assert!(!super::is_ctrl_c(KeyCode::Char('x'), KeyModifiers::CONTROL));
    }

    /// Round-1 regression: the process-global terminal-restoring hook ran for EVERY
    /// panic, including the collector's tick panics its `catch_unwind` firewall recovers
    /// — so one recovered probe panic left the still-running TUI without raw mode, the
    /// alternate screen, or mouse capture. Only a UI-thread panic may restore.
    #[test]
    fn recovered_collector_panics_never_restore_the_terminal() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::Arc;
        static RESTORED: AtomicUsize = AtomicUsize::new(0);
        static BASE: AtomicUsize = AtomicUsize::new(0);
        let prev: super::SharedHook = Arc::new(std::panic::take_hook());
        let p = Arc::clone(&prev);
        let base: super::SharedHook = Arc::new(Box::new(move |info| {
            // Other tests' panics may pass through while this hook is installed; they
            // still reach the previous hook.
            BASE.fetch_add(1, Ordering::SeqCst);
            p(info)
        }));
        super::install_ui_panic_hook(
            base,
            Box::new(|_| {
                RESTORED.fetch_add(1, Ordering::SeqCst);
            }),
            false,
        );

        // The collector thread: a tick panic caught by its firewall.
        std::thread::spawn(|| {
            let caught = std::panic::catch_unwind(|| panic!("decoder choked (test)"));
            assert!(caught.is_err());
        })
        .join()
        .unwrap();
        assert_eq!(RESTORED.load(Ordering::SeqCst), 0, "terminal left alone");
        assert!(
            BASE.load(Ordering::SeqCst) >= 1,
            "the message still printed"
        );

        // The UI thread: a panic there ends the UI and must restore the terminal.
        std::thread::spawn(|| {
            super::mark_ui_thread();
            let _ = std::panic::catch_unwind(|| panic!("ui panicked (test)"));
        })
        .join()
        .unwrap();
        assert_eq!(RESTORED.load(Ordering::SeqCst), 1);

        let _ = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| prev(info)));
    }

    use std::path::PathBuf;
    use std::sync::atomic::Ordering;

    use gpuviewer_core::{
        Confidence, DeviceId, DynamicSample, Event, EventKind, ProcessKind, ProcessSample,
        Severity, ThrottleReasons, Vendor,
    };
    use gpuviewer_history::{Recorder, SqliteStore, Tier};
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::Terminal;

    use super::{App, ChartStyle, KeyOutcome, Mode, ReplayBlock, TIMELINE_ZOOMS};
    use crate::collector::test_collector;

    /// Base timestamp of the seeded recording: aligned to BOTH the 10s and 1m buckets so
    /// earliest/latest are exact, and fixed so the tests are deterministic.
    const BASE: u64 = 1_000_000_080_000;

    fn scratch_path() -> PathBuf {
        use std::sync::atomic::AtomicU64;
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "gpuviewer-replay-test-{}-{n}.db",
            std::process::id()
        ))
    }

    fn cleanup(path: &PathBuf) {
        let _ = std::fs::remove_file(path);
        for ext in ["-wal", "-shm"] {
            let mut p = path.as_os_str().to_os_string();
            p.push(ext);
            let _ = std::fs::remove_file(p);
        }
    }

    fn full_sample(ts_ms: u64, util: f32) -> DynamicSample {
        DynamicSample {
            ts_ms,
            util_pct: Some(util),
            util_engine: None,
            mem_used_bytes: Some(2 << 30),
            power_mw: Some(150_000),
            temp_c: Some(65.0),
            fan_pct: Some(45.0),
            sm_clock_mhz: Some(1600),
            mem_clock_mhz: Some(8000),
            encoder_pct: None,
            decoder_pct: None,
            throttle: Some(ThrottleReasons::default()),
            power_limit_mw: None,
            pcie_gen: None,
            pcie_width: None,
            ecc_uncorrected: None,
            mem_bw_util_pct: None,
            energy_mj: None,
            pstate: None,
            fan_rpm: None,
            temp_junction_c: None,
            temp_mem_c: None,
            voltage_mv: None,
            engines: None,
            ..Default::default()
        }
    }

    /// A process that exists ONLY in the seeded history — the live mock never produces a
    /// "ghost-train", so seeing it on screen proves replay reads the store, not the live
    /// process list.
    fn ghost_proc() -> ProcessSample {
        ProcessSample {
            pid: 4242,
            name: "ghost-train".into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(2 << 30),
            util_pct: Some(35.0),
            cpu_pct: Some(150.0),
            container: Some("docker:3f2a9c1b".into()),
            cmdline: None,
            user: None,
            start_ms: None,
            ppid: None,
            host_mem_bytes: None,
            enc_pct: None,
            dec_pct: None,
        }
    }

    fn throttle_event(ts_ms: u64, dev: &DeviceId) -> Event {
        Event {
            ts_ms,
            device: dev.clone(),
            kind: EventKind::ThrottleStart,
            severity: Severity::Warning,
            confidence: Confidence::Fact,
            title: "GPU0 began throttling (thermal)".into(),
            evidence: "throttle bits: [thermal]; 84C".into(),
        }
    }

    fn likely_event(ts_ms: u64, dev: &DeviceId) -> Event {
        Event {
            ts_ms,
            device: dev.clone(),
            kind: EventKind::IdleGap,
            severity: Severity::Info,
            confidence: Confidence::Likely,
            title: "GPU0 sat idle 14s — likely a dataloader stall".into(),
            evidence: "util 92% -> mean 2% over 14s".into(),
        }
    }

    /// Seed a recording for `dev`: three 10s buckets (BASE util_avg 50, BASE+10s util 20,
    /// BASE+20s util 80), the ghost-train process in every bucket, and two events at
    /// BASE+5s (fact) and BASE+15s (inference).
    fn seed_store(path: &PathBuf, dev: &DeviceId) {
        let (store, _) = SqliteStore::open(path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        rec.observe(dev, &full_sample(BASE + 1_000, 40.0), &[ghost_proc()]);
        rec.observe(dev, &full_sample(BASE + 3_000, 60.0), &[ghost_proc()]);
        rec.observe(dev, &full_sample(BASE + 11_000, 20.0), &[ghost_proc()]);
        rec.observe(dev, &full_sample(BASE + 21_000, 80.0), &[ghost_proc()]);
        rec.record_events(&[
            throttle_event(BASE + 5_000, dev),
            likely_event(BASE + 15_000, dev),
        ]);
        rec.flush();
    }

    /// An app over a seeded store: returns it plus the scratch path for cleanup.
    fn seeded_app() -> (App, PathBuf) {
        let path = scratch_path();
        let collector = test_collector(Some(path.clone()));
        let dev = collector.shared.lock().unwrap().infos[0].id.clone();
        seed_store(&path, &dev);
        (App::new(collector), path)
    }

    /// An app pinned to the recording at `path` (`gpuviewer view incident.gpvr`),
    /// with `dev` as its one device. Split from [`seeded_viewer`] so tests can seed a
    /// custom store first.
    fn viewer_over(path: &PathBuf, dev: &DeviceId) -> App {
        let store = SqliteStore::open_readonly(path).unwrap();
        let infos = vec![gpuviewer_core::StaticInfo {
            id: dev.clone(),
            vendor: Vendor::Unknown,
            name: "Seeded GPU".into(),
            backend: "file".into(),
            mem_total_bytes: Some(24 << 30),
            power_limit_mw: None,
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            driver_version: None,
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: None,
            pcie_max_width: None,
        }];
        let collector = crate::collector::Collector::stationary(infos, Some(path.clone()));
        App::viewer(collector, store, "incident.gpvr".into())
    }

    /// Regression: `gpuviewer view` on a `.gpvr` with ONE negative `bucket_ms` aborted
    /// (the earliest bucket wrapped to ~1.8e19, past the latest, and the replay/timeline
    /// clamp asserted min <= max). Hostile metric cells must also render as unknown, not
    /// as a wrapped "17179869184.0 GiB" or "inf%".
    #[test]
    fn hostile_gpvr_views_without_panic_or_fabricated_numbers() {
        let path = scratch_path();
        let dev = DeviceId("0000:09:00.0".into());
        seed_store(&path, &dev);
        {
            let c = rusqlite::Connection::open(&path).unwrap();
            c.execute_batch(
                "UPDATE samples_10s SET bucket_ms = -5000 WHERE rowid = \
                   (SELECT MIN(rowid) FROM samples_10s);
                 UPDATE samples_1m SET bucket_ms = -60000 - rowid;
                 UPDATE samples_10s SET mem_max = -1, mem_avg = -1, util_avg = 9e999, \
                   util_max = 9e999, util_min = 9e999;
                 UPDATE processes_10s SET mem_max = -1, util_avg = 9e999;",
            )
            .unwrap();
        }
        let mut app = viewer_over(&path, &dev);
        let screen = draw(&app);
        app.handle_key(KeyCode::Char('t'));
        let timeline = draw(&app);
        for k in ['+', '-', '-', '-'] {
            app.handle_key(KeyCode::Char(k));
            let _ = draw(&app);
        }
        app.handle_key(KeyCode::Left);
        app.handle_key(KeyCode::Enter);
        let replay = draw(&app);
        for s in [&screen, &timeline, &replay] {
            assert!(!s.contains("17179869184"), "wrapped memory rendered:\n{s}");
            assert!(!s.contains("inf"), "non-finite util rendered:\n{s}");
        }
        cleanup(&path);
    }

    /// A viewer over the standard [`seed_store`] recording, plus the scratch path for
    /// cleanup and the device the file records.
    fn seeded_viewer() -> (App, PathBuf, DeviceId) {
        let path = scratch_path();
        let dev = DeviceId("0000:09:00.0".into());
        seed_store(&path, &dev);
        (viewer_over(&path, &dev), path, dev)
    }

    fn draw(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(200, 40)).unwrap();
        {
            let sh = app.collector.shared.lock().unwrap();
            terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        terminal.backend().to_string()
    }

    /// 'r' enters replay anchored at the newest recorded bucket, and everything on screen
    /// comes from the store: chart title shows the cursor bucket's util_avg, the process
    /// table shows a process that exists only in history (with cpu column and container
    /// after the name), and the story feed lists the window's events.
    #[test]
    fn replay_enters_at_latest_and_renders_from_store() {
        let (mut app, path) = seeded_app();

        assert_eq!(app.handle_key(KeyCode::Char('r')), KeyOutcome::Continue);
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(
            app.cursor_ms,
            BASE + 20_000,
            "r anchors at the newest recorded bucket"
        );

        let screen = draw(&app);
        assert!(screen.contains("REPLAY"), "must say REPLAY:\n{screen}");
        assert!(
            screen.contains("util 80% REPLAY"),
            "chart must show the cursor bucket's util_avg from the store:\n{screen}"
        );
        assert!(
            screen.contains("ghost-train"),
            "process present only in history must render:\n{screen}"
        );
        assert!(
            screen.contains("[docker:3f2a9c1b]"),
            "container shown after the process name:\n{screen}"
        );
        assert!(
            screen.contains("150%"),
            "cpu column from cpu_avg:\n{screen}"
        );
        assert!(
            screen.contains("began throttling"),
            "window events must reach the story feed:\n{screen}"
        );
        cleanup(&path);
    }

    /// Left/Right scrub ±10s and PgUp/PgDn ±5min, all clamped to the recorded range;
    /// Home jumps to the earliest bucket; '[' / ']' switch devices.
    #[test]
    fn replay_scrub_clamps_to_recorded_range() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.cursor_ms, BASE + 20_000);

        app.handle_key(KeyCode::Left);
        assert_eq!(app.cursor_ms, BASE + 10_000, "left scrubs back 10s");
        app.handle_key(KeyCode::Right);
        app.handle_key(KeyCode::Right);
        assert_eq!(
            app.cursor_ms,
            BASE + 20_000,
            "right scrub clamps at the newest bucket"
        );
        app.handle_key(KeyCode::PageUp);
        assert_eq!(app.cursor_ms, BASE, "PgUp clamps at the earliest bucket");
        app.handle_key(KeyCode::PageDown);
        assert_eq!(app.cursor_ms, BASE + 20_000, "PgDn clamps at the newest");
        app.handle_key(KeyCode::Home);
        assert_eq!(app.cursor_ms, BASE, "Home jumps to the earliest bucket");

        app.handle_key(KeyCode::Char(']'));
        assert_eq!(app.selected, 1, "']' switches devices in replay");
        app.handle_key(KeyCode::Char('['));
        assert_eq!(app.selected, 0, "'[' switches back");
        app.handle_key(KeyCode::Tab);
        assert_eq!(
            app.selected, 0,
            "Tab moves focus, never the device, in replay"
        );
        assert_eq!(app.focus, super::Focus::Story);
        cleanup(&path);
    }

    /// Up/Down select events within the replay window and Enter re-anchors the cursor to
    /// the selected event's ts (the selection follows the event into the new window).
    #[test]
    fn replay_enter_anchors_cursor_to_selected_event() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
        app.handle_key(KeyCode::Char('r'));

        app.handle_key(KeyCode::Down); // first press selects the oldest window event
        assert_eq!(app.story_selected, Some(0));
        app.handle_key(KeyCode::Enter);
        assert_eq!(
            app.cursor_ms,
            BASE + 5_000,
            "Enter re-anchors the cursor to the event ts"
        );
        assert_eq!(
            app.story_selected,
            Some(0),
            "selection follows the event into the re-centered window"
        );

        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.cursor_ms, BASE + 15_000);
        cleanup(&path);
    }

    /// From live: Up selects the newest story row and Enter enters replay anchored at
    /// that event's ts.
    #[test]
    fn live_enter_on_selected_event_enters_replay() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let dev = sh.infos[0].id.clone();
            sh.history.push_events([throttle_event(BASE + 5_000, &dev)]);
        }
        app.handle_key(KeyCode::Up);
        assert_eq!(
            app.story_selected,
            Some(0),
            "first press selects the top row"
        );
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(
            app.cursor_ms,
            BASE + 5_000,
            "cursor anchors at the selected event's ts"
        );
        cleanup(&path);
    }

    /// Live story drift: the feed is newest-first, so each arriving event pushes every
    /// row down one index. A bare index re-pointed the highlight — and Enter's replay
    /// seek — at whatever newer event now sat there. The selection must follow the SAME
    /// event by identity (in a filtered feed too), and clear once it leaves the ring.
    #[test]
    fn live_story_selection_follows_its_event_as_new_events_arrive() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
        let dev = app.collector.shared.lock().unwrap().infos[0].id.clone();
        app.collector
            .shared
            .lock()
            .unwrap()
            .history
            .push_events([throttle_event(BASE + 5_000, &dev)]);
        app.story_filter = super::StoryFilter::Facts;
        app.handle_key(KeyCode::Up);
        assert_eq!(app.story_selected, Some(0));

        // Three newer events land while the row is selected; one is an inference, which
        // the facts filter hides — so the event moves two VISIBLE rows down.
        app.collector.shared.lock().unwrap().history.push_events([
            throttle_event(BASE + 6_000, &dev),
            likely_event(BASE + 7_000, &dev),
            throttle_event(BASE + 8_000, &dev),
        ]);
        app.live_story_follow();
        assert_eq!(app.story_selected, Some(2), "the same event, two rows down");
        {
            // What the renderer will highlight IS the selected event.
            let sh = app.collector.shared.lock().unwrap();
            let shown = sh
                .history
                .events()
                .iter()
                .rev()
                .filter(|e| super::StoryFilter::Facts.admits(e))
                .nth(2)
                .unwrap();
            assert_eq!(shown.ts_ms, BASE + 5_000);
        }
        // A key press resolves before it acts: Down steps from the event's real row.
        app.collector
            .shared
            .lock()
            .unwrap()
            .history
            .push_events([throttle_event(BASE + 9_000, &dev)]);
        app.handle_key(KeyCode::Up);
        let sh = app.collector.shared.lock().unwrap();
        let sel = sh
            .history
            .events()
            .iter()
            .rev()
            .filter(|e| super::StoryFilter::Facts.admits(e))
            .nth(app.story_selected.unwrap())
            .unwrap()
            .ts_ms;
        drop(sh);
        assert_eq!(
            sel,
            BASE + 6_000,
            "Up moved one row newer than the anchored event"
        );

        // Enter seeks the anchored event, never a drifted neighbour.
        app.collector
            .shared
            .lock()
            .unwrap()
            .history
            .push_events([throttle_event(BASE + 10_000, &dev)]);
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(app.cursor_ms, BASE + 6_000);
        cleanup(&path);
    }

    /// The anchored event leaving the ring (capacity eviction) clears the selection
    /// rather than handing it to whichever event slid into its index.
    #[test]
    fn live_story_selection_clears_when_its_event_is_evicted() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
        let dev = app.collector.shared.lock().unwrap().infos[0].id.clone();
        app.collector.shared.lock().unwrap().history = gpuviewer_history::HistoryStore::new(16, 2);
        app.collector
            .shared
            .lock()
            .unwrap()
            .history
            .push_events([throttle_event(BASE + 1_000, &dev)]);
        app.handle_key(KeyCode::Up);
        assert_eq!(app.story_selected, Some(0));
        app.collector.shared.lock().unwrap().history.push_events([
            throttle_event(BASE + 2_000, &dev),
            throttle_event(BASE + 3_000, &dev),
        ]);
        app.live_story_follow();
        assert_eq!(
            app.story_selected, None,
            "its event is gone, so is the selection"
        );
        cleanup(&path);
    }

    /// Live filter: with "facts only", the newest row is the fact even though a newer
    /// inference exists, and Enter jumps to THAT fact — selection indexes the filtered feed.
    #[test]
    fn live_story_filter_hides_inferences_and_enter_follows_the_filtered_row() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let dev = sh.infos[0].id.clone();
            sh.history.push_events([
                throttle_event(BASE + 5_000, &dev),
                likely_event(BASE + 15_000, &dev),
            ]);
        }
        app.handle_key(KeyCode::Char('f')); // warnings+
        assert_eq!(app.story_filter, super::StoryFilter::Warnings);
        app.handle_key(KeyCode::Char('f')); // facts only
        assert_eq!(app.story_filter, super::StoryFilter::Facts);
        app.handle_key(KeyCode::Up);
        app.handle_key(KeyCode::Down); // only one visible row: stays on it
        assert_eq!(app.story_selected, Some(0));
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(
            app.cursor_ms,
            BASE + 5_000,
            "the fact, not the newer inference"
        );
        app.handle_key(KeyCode::Char('f')); // back to all
        assert_eq!(app.story_filter, super::StoryFilter::All);
        assert_eq!(
            app.story_selected, None,
            "a filter change drops the stale index"
        );
        cleanup(&path);
    }

    /// Replay filter: selection steps over hidden rows, and the stored index is still
    /// the real window index (Enter seeks to the right event).
    #[test]
    fn replay_story_filter_skips_hidden_rows() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Tab); // the arrows act on the story feed now
        app.enter_replay(Some(BASE + 10_000));
        app.handle_key(KeyCode::Char('f'));
        app.handle_key(KeyCode::Char('f')); // facts only: the BASE+15s inference is hidden
        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Down);
        let w = app.replay_window().expect("replay window");
        let sel = app.story_selected.expect("a row is selected");
        assert_eq!(
            w.events[sel].ts_ms,
            BASE + 5_000,
            "only the fact is selectable"
        );
        cleanup(&path);
    }

    /// Break-it regression (key mash, 16 devices): scrubbing re-queries the replay window,
    /// but the story selection was a bare index into the OLD window's events — after a
    /// scrub it highlighted (and Enter jumped to) a different event, or pointed past the
    /// end of the new list. The selection must follow the same event, or clear once that
    /// event leaves the window.
    #[test]
    fn replay_scrub_keeps_the_story_selection_on_the_same_event() {
        let path = scratch_path();
        let collector = test_collector(Some(path.clone()));
        let dev = collector.shared.lock().unwrap().infos[0].id.clone();
        {
            let (store, _) = SqliteStore::open(&path).unwrap();
            let mut rec = Recorder::new(store);
            rec.store_mut()
                .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
                .unwrap();
            // 40 minutes of buckets, one event every minute.
            for s in 0..(40 * 6) {
                rec.observe(&dev, &full_sample(BASE + s * 10_000, 50.0), &[]);
            }
            let evs: Vec<Event> = (1..40)
                .map(|m| {
                    let mut e = throttle_event(BASE + m * 60_000 + 500, &dev);
                    e.title = format!("event at minute {m}");
                    e
                })
                .collect();
            rec.record_events(&evs);
            rec.flush();
        }
        let mut app = App::new(collector);
        app.focus = super::Focus::Story;
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Replay);
        // Select the newest event in the window (the last row).
        app.handle_key(KeyCode::Char('G'));
        for _ in 0..20 {
            app.handle_key(KeyCode::Down);
        }
        let picked = {
            let w = app.replay_window().unwrap();
            w.events[app.story_selected.expect("a row is selected")].clone()
        };
        // Scrub back one step at a time: while the picked event is in the window, the
        // selection stays on it; once it leaves, nothing is selected.
        for step in 0..40 {
            app.handle_key(KeyCode::Left);
            let w = app.replay_window().unwrap();
            match app.story_selected {
                Some(i) => {
                    let e = w
                        .events
                        .get(i)
                        .unwrap_or_else(|| panic!("step {step}: row {i} of {}", w.events.len()));
                    assert_eq!(
                        (e.ts_ms, &e.title),
                        (picked.ts_ms, &picked.title),
                        "step {step}: the selection moved to a different event"
                    );
                }
                None => assert!(
                    !w.events.iter().any(|e| e.ts_ms == picked.ts_ms),
                    "step {step}: the selection was dropped while its event is still listed"
                ),
            }
        }
        cleanup(&path);
    }

    /// q quits from BOTH modes; Esc quits only from live — in replay it returns to live
    /// (and 'r' toggles back out too).
    #[test]
    fn quit_and_escape_semantics_per_mode() {
        let (mut app, path) = seeded_app();

        assert_eq!(app.handle_key(KeyCode::Char('q')), KeyOutcome::Quit);
        assert_eq!(
            app.handle_key(KeyCode::Esc),
            KeyOutcome::Quit,
            "Esc quits live"
        );

        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(
            app.handle_key(KeyCode::Esc),
            KeyOutcome::Continue,
            "Esc must NOT quit while in replay"
        );
        assert_eq!(app.mode, Mode::Live, "Esc returns to live");

        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(
            app.handle_key(KeyCode::Char('q')),
            KeyOutcome::Quit,
            "q still quits from replay"
        );
        assert_eq!(app.handle_key(KeyCode::Char('r')), KeyOutcome::Continue);
        assert_eq!(app.mode, Mode::Live, "'r' in replay returns to live");

        // Esc back in live quits again, and the footer no longer says REPLAY.
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
        let screen = draw(&app);
        assert!(
            !screen.contains("REPLAY"),
            "live view must not be labeled REPLAY:\n{screen}"
        );
        cleanup(&path);
    }

    /// `gpuviewer view`: the app opens pinned to the file — replay from the first frame,
    /// anchored at the newest event — and Esc/'r' must NOT drop to Live (there is no live
    /// behind a recording); 'q' still quits; the footer names the file as read-only.
    #[test]
    fn viewer_pins_replay_and_never_drops_to_live() {
        let (mut app, path, _dev) = seeded_viewer();

        assert_eq!(app.mode, Mode::Replay, "the viewer starts in replay");
        assert_eq!(
            app.cursor_ms,
            BASE + 15_000,
            "cursor anchors at the file's newest event"
        );

        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert_eq!(
            app.mode,
            Mode::Replay,
            "Esc must not drop to Live — there is no live behind the file"
        );
        assert_eq!(app.handle_key(KeyCode::Char('r')), KeyOutcome::Continue);
        assert_eq!(app.mode, Mode::Replay, "'r' is inert in the viewer too");

        let screen = draw(&app);
        assert!(
            screen.contains("viewing incident.gpvr (read-only)"),
            "footer must name the file and promise read-only:\n{screen}"
        );
        assert!(
            screen.contains("REPLAY"),
            "viewer is labeled REPLAY:\n{screen}"
        );
        assert!(
            screen.contains("ghost-train"),
            "the file's recorded processes must render:\n{screen}"
        );

        assert_eq!(
            app.handle_key(KeyCode::Char('q')),
            KeyOutcome::Quit,
            "q quits the viewer"
        );
        cleanup(&path);
    }

    /// Replay keys with no store (persistence disabled) stay live and surface the footer
    /// hint instead of doing nothing silently.
    #[test]
    fn replay_without_store_shows_footer_hint() {
        let mut app = App::new(test_collector(None));
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Live, "no store: replay must not engage");
        assert_eq!(app.replay_hint, Some(ReplayBlock::NoPersistence));
        let screen = draw(&app);
        assert!(
            screen.contains("replay needs persistence"),
            "footer must explain the dead key:\n{screen}"
        );
    }

    /// 't' opens the timeline overview at the 6h rung with the window ending at "now"
    /// and the cursor on the newest edge; '+'/'-' walk the zoom ladder and clamp at both
    /// ends; the cursor steps by rendered column, jumps by page, and pins to the window
    /// edges; Enter drills down into replay anchored exactly at the cursor; 't' from
    /// replay climbs back up with the cursor carried over; Esc drops to live.
    #[test]
    fn timeline_zooms_steps_and_drills_into_replay() {
        let (mut app, path) = seeded_app();

        app.handle_key(KeyCode::Char('t'));
        assert_eq!(app.mode, Mode::Timeline);
        let w = app.timeline_window().expect("entering builds a window");
        let (from, to) = (w.from_ms, w.to_ms);
        let span = TIMELINE_ZOOMS[2].span_ms;
        assert!(
            to - from >= span && to - from < span + 60_000,
            "default window spans the 6h rung (start aligned down to the 1m tier)"
        );
        assert_eq!(w.tier, Tier::OneMin, "6h reads the 1m tier");
        assert_eq!(
            app.timeline_cursor_ms, to,
            "cursor starts at the newest edge"
        );

        // Zoom ladder: '+' narrows and clamps at 1h, '-' widens and clamps at 7d.
        app.handle_key(KeyCode::Char('+'));
        app.handle_key(KeyCode::Char('+'));
        assert_eq!(app.timeline_zoom, 0);
        assert_eq!(
            app.timeline_window().unwrap().tier,
            Tier::TenSec,
            "the 1h rung reads the 10s tier"
        );
        app.handle_key(KeyCode::Char('+'));
        assert_eq!(app.timeline_zoom, 0, "'+' clamps at the narrowest rung");
        for _ in 0..10 {
            app.handle_key(KeyCode::Char('-'));
        }
        assert_eq!(
            app.timeline_zoom,
            TIMELINE_ZOOMS.len() - 1,
            "'-' clamps at 7d"
        );

        // Cursor: Home/End pin to the edges, arrows step one rendered column, PgDn
        // jumps ten, and steps clamp at the window edges.
        app.timeline_cols = 100;
        app.handle_key(KeyCode::Home);
        let w = app.timeline_window().unwrap();
        let (from, to) = (w.from_ms, w.to_ms);
        let col_ms = ((to - from).max(1) / 100).max(1);
        assert_eq!(
            app.timeline_cursor_ms, from,
            "Home pins to the window start"
        );
        app.handle_key(KeyCode::Left);
        assert_eq!(app.timeline_cursor_ms, from, "Left clamps at the start");
        app.handle_key(KeyCode::Right);
        assert_eq!(
            app.timeline_cursor_ms,
            from + col_ms,
            "Right steps exactly one rendered column"
        );
        app.handle_key(KeyCode::PageDown);
        assert_eq!(app.timeline_cursor_ms, from + 11 * col_ms, "PgDn jumps ten");
        app.handle_key(KeyCode::End);
        assert_eq!(app.timeline_cursor_ms, to, "End pins to the window end");
        app.handle_key(KeyCode::PageUp);
        assert_eq!(app.timeline_cursor_ms, to - 10 * col_ms);

        // Enter drills down; 't' climbs back up with the cursor carried over.
        let cursor = app.timeline_cursor_ms;
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(
            app.cursor_ms, cursor,
            "Enter drills into replay at the timeline cursor"
        );
        app.handle_key(KeyCode::Char('t'));
        assert_eq!(app.mode, Mode::Timeline);
        assert_eq!(
            app.timeline_cursor_ms, cursor,
            "re-entering from replay keeps the cursor"
        );
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert_eq!(app.mode, Mode::Live, "Esc drops from the overview to live");

        // Tab still switches devices in the overview.
        app.handle_key(KeyCode::Char('t'));
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.selected, 1);
        assert_eq!(
            app.handle_key(KeyCode::Char('q')),
            KeyOutcome::Quit,
            "q quits from the timeline too"
        );
        cleanup(&path);
    }

    /// A db path that exists but will not open is NOT the same as persistence being off.
    /// The old footer asserted "--no-persist is set" for both, telling the user a flag was
    /// set that they never passed — the exact confidently-wrong narration the honesty
    /// contract rules out. Each cause gets its own sentence.
    #[test]
    fn unreadable_db_blames_the_db_not_the_flag() {
        // A path that is not there — the file was deleted or quarantined out from under a
        // running session. A read-only open refuses to create it, so this is the real
        // Err branch. (Junk CONTENT would not do: SQLite parses lazily and opens fine.)
        let path = scratch_path();
        cleanup(&path);

        let mut app = App::new(test_collector(Some(path.clone())));
        app.handle_key(KeyCode::Char('r'));

        assert_eq!(
            app.mode,
            Mode::Live,
            "unreadable store: replay must not engage"
        );
        assert_eq!(app.replay_hint, Some(ReplayBlock::Unreadable));

        let screen = draw(&app);
        assert!(
            screen.contains("history db unreadable"),
            "footer must name the real cause:\n{screen}"
        );
        assert!(
            !screen.contains("--no-persist"),
            "footer must not assert a flag the user never passed:\n{screen}"
        );
        cleanup(&path);
    }

    /// 't' with no store behaves like 'r': stays live and surfaces the footer hint.
    #[test]
    fn timeline_without_store_shows_footer_hint() {
        let mut app = App::new(test_collector(None));
        app.handle_key(KeyCode::Char('t'));
        assert_eq!(
            app.mode,
            Mode::Live,
            "no store: the overview must not engage"
        );
        assert_eq!(app.replay_hint, Some(ReplayBlock::NoPersistence));
    }

    /// In the file viewer the timeline window ends at the END of the file's newest
    /// bucket — its key plus the 10s width, never the key itself, which would clip the
    /// final recorded bucket to a zero-width slice rendered as a gap (a recording has
    /// no "now" either way). The start clamps to the recorded span, the replay cursor
    /// carries over, the screen labels itself TIMELINE with solid strips and lane
    /// markers, and Esc returns to the pinned replay — never to a live view that does
    /// not exist.
    #[test]
    fn viewer_timeline_clamps_to_file_span_and_returns_to_replay() {
        let (mut app, path, _dev) = seeded_viewer();

        app.handle_key(KeyCode::Char('t'));
        assert_eq!(app.mode, Mode::Timeline);
        let w = app.timeline_window().expect("viewer builds a window");
        assert_eq!(
            w.to_ms,
            BASE + 30_000,
            "the viewer window ends at the END of the file's newest bucket (key + 10s)"
        );
        assert_eq!(
            w.from_ms, BASE,
            "the start clamps to the file's oldest bucket"
        );
        assert!(w.clamped, "a 20s file inside a 6h zoom is clamped");
        assert_eq!(
            app.timeline_cursor_ms,
            BASE + 15_000,
            "the replay cursor (the file's newest event) carries over"
        );

        let screen = draw(&app);
        assert!(
            screen.contains("TIMELINE") && screen.contains("peak per col"),
            "the overview labels itself and its aggregation:\n{screen}"
        );
        assert!(
            screen.contains('█'),
            "strips paint solid filled columns:\n{screen}"
        );
        assert!(
            screen.contains('⚠'),
            "the lane marks the throttle fact with its severity icon:\n{screen}"
        );
        assert!(
            screen.contains('?'),
            "the lane marks the inference as '?' — not a fact icon:\n{screen}"
        );
        assert!(
            screen.contains("viewing incident.gpvr (read-only)"),
            "the viewer keeps naming the file:\n{screen}"
        );
        assert!(
            screen.contains("(30s recorded)"),
            "a clamped window must state the actual recorded span — three full 10s \
             buckets, not one bucket short:\n{screen}"
        );

        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert_eq!(
            app.mode,
            Mode::Replay,
            "the viewer's overview exits to the pinned replay, not to live"
        );
        cleanup(&path);
    }

    /// Window-end defect guard at the 1h/TenSec rung, where the newest 10s bucket's KEY
    /// always equals the old (buggy) window end: the window must extend to the bucket's
    /// END, so the file's final recorded bucket paints and the End-cursor readout shows
    /// its values — never "util — · vram —" over recorded data.
    #[test]
    fn viewer_timeline_tensec_rung_covers_the_final_bucket() {
        let (mut app, path, _dev) = seeded_viewer();

        app.handle_key(KeyCode::Char('t'));
        app.handle_key(KeyCode::Char('+'));
        app.handle_key(KeyCode::Char('+'));
        let w = app.timeline_window().expect("viewer builds a window");
        assert_eq!(w.tier, Tier::TenSec, "the 1h rung reads the 10s tier");
        assert_eq!(
            w.to_ms,
            BASE + 30_000,
            "the window ends at the newest 10s bucket's END — ending on its key clips \
             the final bucket to a zero-width slice that renders as a gap"
        );

        app.handle_key(KeyCode::End);
        assert_eq!(app.timeline_cursor_ms, BASE + 30_000);
        let screen = draw(&app);
        assert!(
            screen.contains("util 80%"),
            "the End cursor sits over the final recorded bucket, not a phantom gap:\n{screen}"
        );
        assert!(
            screen.contains("vram 2.0 GiB"),
            "vram at the End cursor comes from the final bucket too:\n{screen}"
        );
        cleanup(&path);
    }

    /// The OneMin-rung variant of the window-end defect: when a recording's final frame
    /// lands in the first 10s slot of a minute (the newest 10s key equals the 1m key —
    /// about one in six recordings), a window ending on the bucket KEY clips the entire
    /// final minute to nothing. The recorded minute must render.
    #[test]
    fn viewer_timeline_keeps_final_minute_when_file_ends_at_minute_start() {
        let path = scratch_path();
        let dev = DeviceId("0000:09:00.0".into());
        {
            let (store, _) = SqliteStore::open(&path).unwrap();
            let mut rec = Recorder::new(store);
            rec.store_mut()
                .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
                .unwrap();
            rec.observe(&dev, &full_sample(BASE + 1_000, 40.0), &[]);
            // The final frame sits just past a minute boundary: 10s key == 1m key.
            rec.observe(&dev, &full_sample(BASE + 61_000, 70.0), &[]);
            rec.flush();
        }
        let mut app = viewer_over(&path, &dev);

        app.handle_key(KeyCode::Char('t'));
        let w = app.timeline_window().expect("viewer builds a window");
        assert_eq!(
            w.tier,
            Tier::OneMin,
            "the default 6h rung reads the 1m tier"
        );
        assert_eq!(
            w.to_ms,
            BASE + 70_000,
            "the window ends at the newest 10s bucket's END (BASE+60s key + 10s)"
        );

        app.handle_key(KeyCode::End);
        let screen = draw(&app);
        assert!(
            screen.contains("util 70%"),
            "the file's final minute must render under the End cursor, not vanish:\n{screen}"
        );
        assert!(
            screen.contains("(1m10s recorded)"),
            "the clamped span states the full recorded coverage:\n{screen}"
        );
        cleanup(&path);
    }

    /// Events land in the store the moment they happen, while their bucket may never be
    /// flushed (the recording can end first) — an event past the last flushed bucket
    /// must stretch the viewer's window so it still appears in the event lane.
    #[test]
    fn viewer_timeline_stretches_to_an_event_past_the_last_bucket() {
        let (mut app, path, dev) = seeded_viewer();
        {
            let (mut store, _) = SqliteStore::open(&path).unwrap();
            store
                .insert_events(&[throttle_event(BASE + 45_000, &dev)])
                .unwrap();
        }

        app.handle_key(KeyCode::Char('t'));
        let w = app.timeline_window().expect("viewer builds a window");
        assert_eq!(
            w.to_ms,
            BASE + 45_000,
            "the window end stretches to the newest event past the last bucket"
        );
        assert!(
            w.events.iter().any(|e| e.ts_ms == BASE + 45_000),
            "the late event must be inside the window, not silently dropped"
        );
        cleanup(&path);
    }

    /// Tick-invalidation defect guard: a live overview must not freeze at the instant
    /// 't' was pressed. Between ticks the cache holds (no SQLite on the render path);
    /// once the collector folds a new frame the window is re-queried with its right
    /// edge back at "now" — an edge-pinned cursor rides the edge, a scrolled-back
    /// cursor keeps its wall-clock position.
    #[test]
    fn timeline_refreshes_on_collector_tick() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Char('t'));
        assert_eq!(app.mode, Mode::Timeline);

        // No tick since the window was built: the cache holds (sentinel survives).
        app.timeline.as_mut().unwrap().to_ms = 12_345;
        app.timeline_tick();
        assert_eq!(
            app.timeline.as_ref().unwrap().to_ms,
            12_345,
            "no tick → no re-query"
        );

        // A tick landed: the window is rebuilt ending at "now", and the cursor —
        // sitting on the newest edge — rides it.
        let before = gpuviewer_core::now_ms();
        app.collector.shared.lock().unwrap().tick_seq += 1;
        app.timeline_tick();
        let to_ms = app.timeline.as_ref().unwrap().to_ms;
        assert!(
            to_ms >= before,
            "a tick must pull the stale right edge back to now"
        );
        assert_eq!(
            app.timeline_cursor_ms, to_ms,
            "a cursor pinned to the newest edge rides the refreshed edge"
        );

        // A scrolled-back cursor stays put across a refresh.
        app.timeline_cols = 100;
        app.handle_key(KeyCode::Home);
        app.handle_key(KeyCode::Right);
        app.handle_key(KeyCode::Right);
        let scrolled = app.timeline_cursor_ms;
        app.collector.shared.lock().unwrap().tick_seq += 1;
        app.timeline_tick();
        assert_eq!(
            app.timeline_cursor_ms, scrolled,
            "a scrolled-back cursor must keep its wall-clock position on refresh"
        );
        cleanup(&path);
    }

    /// The file viewer's overview never tick-refreshes — a recording does not grow (and
    /// its stationary collector never ticks; the guard holds even if the seq moved).
    #[test]
    fn viewer_timeline_never_tick_refreshes() {
        let (mut app, path, _dev) = seeded_viewer();
        app.handle_key(KeyCode::Char('t'));
        app.timeline.as_mut().unwrap().to_ms = 12_345;
        app.collector.shared.lock().unwrap().tick_seq += 1;
        app.timeline_tick();
        assert_eq!(
            app.timeline.as_ref().unwrap().to_ms,
            12_345,
            "a pinned recording must never be re-queried on ticks"
        );
        cleanup(&path);
    }

    /// 'c' cycles braille↔solid in live and replay — same data, same gaps, different
    /// paint — and the timeline ignores it (its strips are always solid). 's' must NOT
    /// touch the style: it is wasd-down (story selection) since the Mac-alias change.
    #[test]
    fn chart_style_toggles_in_live_and_replay_but_not_timeline() {
        let (mut app, path) = seeded_app();
        assert_eq!(
            app.chart_style,
            ChartStyle::Braille,
            "braille is the default"
        );

        fn has_braille(s: &str) -> bool {
            s.chars().any(|c| ('\u{2800}'..='\u{28FF}').contains(&c))
        }

        app.handle_key(KeyCode::Char('s'));
        assert_eq!(
            app.chart_style,
            ChartStyle::Braille,
            "'s' is story-down now, never the style toggle"
        );
        app.handle_key(KeyCode::Char('c'));
        assert_eq!(app.chart_style, ChartStyle::Solid, "'c' toggles in live");
        app.handle_key(KeyCode::Char('r'));
        let screen = draw(&app);
        assert!(
            screen.contains("util 80% REPLAY"),
            "solid replay shows the same cursor value:\n{screen}"
        );
        assert!(
            !has_braille(&screen),
            "solid mode must not draw braille outlines:\n{screen}"
        );

        app.handle_key(KeyCode::Char('c'));
        assert_eq!(
            app.chart_style,
            ChartStyle::Braille,
            "'c' toggles in replay"
        );
        let screen = draw(&app);
        assert!(
            has_braille(&screen),
            "braille mode draws the step outline:\n{screen}"
        );
        // The footer keeps only the essentials now; the help overlay advertises 'c'.
        app.handle_key(KeyCode::Char('?'));
        let screen = draw(&app);
        assert!(
            screen.contains("chart style (braille / solid)"),
            "the help overlay advertises the toggle:\n{screen}"
        );
        app.handle_key(KeyCode::Esc);

        app.handle_key(KeyCode::Char('t'));
        app.handle_key(KeyCode::Char('c'));
        assert_eq!(
            app.chart_style,
            ChartStyle::Braille,
            "the timeline ignores 'c' — its strips are always solid"
        );
        cleanup(&path);
    }

    /// Mac laptops have no PgUp/PgDn/Home/End and terminals eat Fn+arrows, so every
    /// navigation key has a letter alias: wasd = arrows, A/D = PgUp/PgDn, g/G =
    /// Home/End. The aliases must land in the SAME match arms as the keys they mirror —
    /// this walks each mode through the letters and asserts identical movement.
    #[test]
    fn mac_letter_aliases_mirror_navigation_keys() {
        let (mut app, path) = seeded_app();

        // Live: a/d switch device exactly like ←/→. (The live story ring is empty in
        // this harness — w/s are exercised against the replay window below.)
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(app.selected, 1, "'d' switches device forward in live");
        app.handle_key(KeyCode::Char('a'));
        assert_eq!(app.selected, 0, "'a' switches device back in live");

        // Replay: a/d scrub 10s, A/D scrub a 5m page, g/G jump to the recorded ends —
        // all clamped to the recorded range exactly like the keys they alias — and
        // w/s walk the story feed like ↑/↓.
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.cursor_ms, BASE + 20_000);
        app.handle_key(KeyCode::Char('s'));
        assert_eq!(
            app.story_selected,
            Some(0),
            "'s' selects down the story feed"
        );
        app.handle_key(KeyCode::Char('s'));
        assert_eq!(app.story_selected, Some(1), "'s' again steps deeper");
        app.handle_key(KeyCode::Char('w'));
        assert_eq!(app.story_selected, Some(0), "'w' selects back up");
        app.handle_key(KeyCode::Char('a'));
        assert_eq!(app.cursor_ms, BASE + 10_000, "'a' scrubs back 10s");
        app.handle_key(KeyCode::Char('d'));
        assert_eq!(app.cursor_ms, BASE + 20_000, "'d' scrubs forward 10s");
        app.handle_key(KeyCode::Char('A'));
        assert_eq!(
            app.cursor_ms, BASE,
            "'A' pages back, clamped at the earliest"
        );
        app.handle_key(KeyCode::Char('D'));
        assert_eq!(app.cursor_ms, BASE + 20_000, "'D' pages forward, clamped");
        app.handle_key(KeyCode::Char('g'));
        assert_eq!(app.cursor_ms, BASE, "'g' jumps to the earliest bucket");
        app.handle_key(KeyCode::Char('G'));
        assert_eq!(
            app.cursor_ms,
            BASE + 20_000,
            "'G' jumps to the newest bucket"
        );
        app.handle_key(KeyCode::End);
        assert_eq!(
            app.cursor_ms,
            BASE + 20_000,
            "End matches 'G' (new alias pair)"
        );

        // Timeline: a/d move the cursor one column, A/D a page of columns, g/G the
        // window edges.
        app.handle_key(KeyCode::Char('t'));
        app.timeline_cols = 100;
        app.handle_key(KeyCode::Char('g'));
        let from = app.timeline_cursor_ms;
        app.handle_key(KeyCode::Char('d'));
        assert!(app.timeline_cursor_ms > from, "'d' steps the cursor right");
        app.handle_key(KeyCode::Char('a'));
        assert_eq!(app.timeline_cursor_ms, from, "'a' steps it back");
        app.handle_key(KeyCode::Char('D'));
        let paged = app.timeline_cursor_ms;
        assert!(paged > from, "'D' pages the cursor right");
        app.handle_key(KeyCode::Char('A'));
        assert_eq!(app.timeline_cursor_ms, from, "'A' pages it back");
        app.handle_key(KeyCode::Char('G'));
        let to = app.timeline_cursor_ms;
        assert!(to > from, "'G' jumps to the window's newest edge");
        app.handle_key(KeyCode::Char('g'));
        assert_eq!(
            app.timeline_cursor_ms, from,
            "'g' jumps back to the oldest edge"
        );
        cleanup(&path);
    }

    fn draw_at(app: &App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        {
            let sh = app.collector.shared.lock().unwrap();
            terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        terminal.backend().to_string()
    }

    /// '?' opens the help overlay from every mode; while open it swallows keys (Esc and
    /// q close it instead of quitting or leaving the mode underneath), and the mode
    /// beneath is untouched when it closes.
    #[test]
    fn help_overlay_has_top_precedence_and_esc_closes_it() {
        let (mut app, path) = seeded_app();

        assert_eq!(app.handle_key(KeyCode::Char('?')), KeyOutcome::Continue);
        assert!(app.help_open);
        let screen = draw(&app);
        for needle in [
            "gpuviewer help",
            "Live",
            "Replay",
            "Timeline",
            "Processes",
            "jump to GPU N",
        ] {
            assert!(
                screen.contains(needle),
                "help must list {needle:?}:\n{screen}"
            );
        }
        assert_eq!(
            app.handle_key(KeyCode::Esc),
            KeyOutcome::Continue,
            "Esc closes help, it must not quit live"
        );
        assert!(!app.help_open);

        // Keys are swallowed while open: 'r' must not enter replay, 'd' must not switch.
        app.handle_key(KeyCode::Char('?'));
        app.handle_key(KeyCode::Char('d'));
        app.handle_key(KeyCode::Char('r'));
        assert_eq!(app.mode, Mode::Live);
        assert_eq!(app.selected, 0);
        assert_eq!(
            app.handle_key(KeyCode::Char('q')),
            KeyOutcome::Continue,
            "q closes the overlay like a pager's help"
        );
        assert!(!app.help_open);

        // In replay: Esc closes help and stays in replay; a second Esc goes live.
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(KeyCode::Char('?'));
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.mode, Mode::Replay, "Esc closed the overlay, not replay");
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.mode, Mode::Live);
        cleanup(&path);
    }

    /// A help list taller than the terminal must say how much is hidden, and scrolling
    /// reveals the rest.
    #[test]
    fn help_overlay_announces_hidden_lines_and_scrolls() {
        let mut app = App::new(test_collector(None));
        app.handle_key(KeyCode::Char('?'));
        let screen = draw_at(&app, 80, 24);
        assert!(
            screen.contains("more lines"),
            "truncation must be announced:\n{screen}"
        );
        assert!(
            !screen.contains("click strips"),
            "the last rows start hidden"
        );
        app.handle_key(KeyCode::Char('G'));
        let screen = draw_at(&app, 80, 24);
        assert!(
            screen.contains("click strips"),
            "End scrolls to the last rows:\n{screen}"
        );
        assert!(!screen.contains("more lines"));
    }

    fn mouse(kind: super::MouseEventKind, column: u16, row: u16) -> super::MouseEvent {
        super::MouseEvent {
            kind,
            column,
            row,
            modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
        }
    }

    /// Clicking a tab selects that GPU; the wheel over the story feed moves its
    /// selection; the wheel over the process pane reaches the (no-op) hook harmlessly;
    /// with help open, the wheel scrolls help and clicks do nothing underneath.
    #[test]
    fn mouse_clicks_tabs_and_scrolls_panes() {
        use super::{MouseButton, MouseEventKind};
        let (mut app, path) = seeded_app();
        app.last_area = ratatui::layout::Rect::new(0, 0, 200, 40);
        // The second tab starts after tab 0: pad + " 0 " + " name " + pad + divider.
        let name0 = app.collector.shared.lock().unwrap().infos[0].name.clone();
        let col = (1 + 3 + name0.chars().count() + 2 + 1 + 1) as u16 + 2;
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, 0));
        assert_eq!(app.selected, 1, "click on the second tab selects GPU1");
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 1, 0));
        assert_eq!(app.selected, 0, "click on the first tab selects GPU0");

        // Story pane: rows 30..39 at 200x40 (tabs 1 + main 29 + story 9 + footer 1).
        app.handle_key(KeyCode::Char('r'));
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 33));
        assert_eq!(
            app.story_selected,
            Some(0),
            "wheel down selects the first event"
        );
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 10, 33));
        assert_eq!(app.story_selected, Some(1));
        app.handle_mouse(mouse(MouseEventKind::ScrollUp, 10, 33));
        assert_eq!(app.story_selected, Some(0));

        // Process pane (right 38%): the hook is a no-op today; it must not disturb state.
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 190, 10));
        assert_eq!(app.story_selected, Some(0));
        assert_eq!(app.mode, Mode::Replay);

        // Help open: wheel scrolls help, a click on a tab does nothing underneath.
        app.handle_key(KeyCode::Char('?'));
        app.handle_mouse(mouse(MouseEventKind::ScrollDown, 100, 20));
        assert_eq!(app.help_scroll, 1);
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), col, 0));
        assert_eq!(app.selected, 0, "clicks never reach through the overlay");
        cleanup(&path);
    }

    /// A click on the timeline strips moves the cursor to the clicked column — exactly
    /// the column the renderer maps that timestamp back to.
    #[test]
    fn mouse_click_moves_the_timeline_cursor() {
        use super::{MouseButton, MouseEventKind};
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Char('t'));
        app.last_area = ratatui::layout::Rect::new(0, 0, 102, 40);
        let (from, to) = {
            let w = app.timeline_window().unwrap();
            (w.from_ms, w.to_ms)
        };
        // 100 strip columns; column 25 is at x = 26 (left border at x = 0).
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 26, 5));
        let span = to - from;
        let ts = app.timeline_cursor_ms;
        assert_eq!(
            ((ts - from) * 100 / span) as usize,
            25,
            "cursor lands in column 25"
        );
        // The border and the footer rows are not strip columns.
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 0, 5));
        app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 50, 39));
        assert_eq!(app.timeline_cursor_ms, ts);
        cleanup(&path);
    }

    /// README screenshot source (not a check): with `GPV_SHOTS_DIR` set, seeds the real
    /// 8h demo recording, renders the replay view (at the last throttle onset) and the
    /// timeline overview through the real `ui::render` into a 144×32 buffer, and writes
    /// every cell (symbol, fg, bg, modifiers) as JSON. `tools/make-screenshots.py` turns
    /// those into `docs/assets/{replay,timeline,process,overview}.svg`. Run:
    /// `GPV_SHOTS_DIR=/tmp/shots cargo test -p gpuviewer-tui --bin gpuviewer -- --ignored screenshot_dump`
    #[test]
    #[ignore = "screenshot generator, run on demand"]
    fn screenshot_dump() {
        let Ok(dir) = std::env::var("GPV_SHOTS_DIR") else {
            eprintln!("GPV_SHOTS_DIR not set — nothing to do");
            return;
        };
        let dir = PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = scratch_path();
        let now = gpuviewer_core::now_ms();
        crate::seed_demo(&path, now - 8 * 3_600_000, now).unwrap();
        let anchor = SqliteStore::open_readonly(&path)
            .unwrap()
            .latest_event_ms(Some(EventKind::ThrottleStart))
            .unwrap();
        let collector = test_collector(Some(path.clone()));
        let mut app = App::new(collector);

        let dump_sized = |app: &App, name: &str, h: u16| {
            let mut terminal = Terminal::new(TestBackend::new(144, h)).unwrap();
            {
                let sh = app.collector.shared.lock().unwrap();
                terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
            }
            let buf = terminal.backend().buffer().clone();
            let mut rows = Vec::new();
            for y in 0..buf.area.height {
                let mut row = Vec::new();
                for x in 0..buf.area.width {
                    let c = &buf[(x, y)];
                    row.push(serde_json::json!([
                        c.symbol(),
                        format!("{:?}", c.fg),
                        format!("{:?}", c.bg),
                        format!("{:?}", c.modifier),
                    ]));
                }
                rows.push(row);
            }
            std::fs::write(
                dir.join(format!("{name}.json")),
                serde_json::to_string(&rows).unwrap(),
            )
            .unwrap();
        };
        let dump = |app: &App, name: &str| dump_sized(app, name, 32);

        app.enter_replay(anchor);
        // Select the onset row so the feed shows the selection highlight, as a user
        // pressing Enter on it would see.
        let sel = app
            .replay_window()
            .and_then(|w| w.events.iter().position(|e| Some(e.ts_ms) == anchor));
        app.story_selected = sel;
        dump(&app, "replay");

        app.enter_timeline();
        // 1h rung (10s tier): narrow enough that the stalls and throttle episodes show as
        // real dips, instead of every column's peak reading ~99%. Cursor on the onset.
        while app.timeline_zoom > 0 {
            app.handle_key(KeyCode::Char('+'));
        }
        if let Some(a) = anchor {
            app.timeline_cursor_ms = a;
        }
        dump(&app, "timeline");

        // The process detail popup over the same replay moment: the demo's top process at
        // the onset, with its recorded run, peaks, and device energy while it ran.
        app.enter_replay(anchor);
        app.story_selected = sel;
        app.handle_key(KeyCode::Char(' '));
        dump(&app, "process");
        app.handle_key(KeyCode::Esc);

        // The multi-GPU overview is live-only: a separate mock session (not recorded)
        // ticking fast enough to fill every card and the host line.
        let engine = crate::collector::Engine::new(crate::collector::EngineConfig {
            force_mock: true,
            persist: false,
            ..Default::default()
        });
        let live = crate::collector::Collector::start(
            engine,
            std::time::Duration::from_millis(250),
            false,
        );
        std::thread::sleep(std::time::Duration::from_secs(3));
        let mut live_app = App::new(live);
        live_app.handle_key(KeyCode::Char('o'));
        // Three 2-row cards + host line + frame, at the minimum dashboard height: a short
        // image, not a mostly-blank one.
        dump_sized(&live_app, "overview", crate::ui::MIN_H);
        cleanup(&path);
    }

    // ---- the process pane: selection, sort, filter, exited section, popup ----

    fn gpu_proc(pid: u32, name: &str, mem_gib: u64, util: f32) -> ProcessSample {
        ProcessSample {
            pid,
            name: name.into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(mem_gib << 30),
            util_pct: Some(util),
            ..Default::default()
        }
    }

    fn set_procs(app: &App, dev: usize, procs: Vec<ProcessSample>) {
        app.collector.shared.lock().unwrap().processes[dev] = procs;
    }

    fn selected_pid(app: &App) -> Option<u32> {
        app.procs.selected.map(|k| k.pid)
    }

    fn draw_sized(app: &App, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        {
            let sh = app.collector.shared.lock().unwrap();
            terminal.draw(|f| crate::ui::render(f, app, &sh)).unwrap();
        }
        terminal.backend().to_string()
    }

    /// `e` opens the event popup on the newest event with its raw evidence and the
    /// inference label spelled out; Enter jumps into replay at it; Esc closes.
    #[test]
    fn event_popup_shows_evidence_and_jumps_to_replay() {
        let (mut app, path) = seeded_app();
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let dev = sh.infos[0].id.clone();
            sh.history.push_events([
                throttle_event(BASE + 5_000, &dev),
                likely_event(BASE + 7_000, &dev),
            ]);
        }
        app.handle_key(KeyCode::Char('e'));
        assert_eq!(
            app.story_selected,
            Some(0),
            "e selects the newest row first"
        );
        let e = app.event_popup.clone().expect("popup opened");
        assert_eq!(e.ts_ms, BASE + 7_000);
        let screen = draw_sized(&app, 120, 40);
        assert!(screen.contains("util 92% -> mean 2% over 14s"), "{screen}");
        assert!(screen.contains("likely — an inference"), "{screen}");
        // Modal: a story key does not move the selection underneath.
        app.handle_key(KeyCode::Down);
        assert_eq!(app.story_selected, Some(0));
        app.handle_key(KeyCode::Esc);
        assert!(app.event_popup.is_none());
        assert_eq!(app.mode, Mode::Live, "Esc closes the popup, never quits");
        app.handle_key(KeyCode::Down);
        app.handle_key(KeyCode::Char('e'));
        assert_eq!(
            app.event_popup.as_ref().map(|e| e.ts_ms),
            Some(BASE + 5_000)
        );
        let screen = draw_sized(&app, 120, 40);
        assert!(screen.contains("fact — observed directly"), "{screen}");
        app.handle_key(KeyCode::Enter);
        assert!(app.event_popup.is_none());
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(app.cursor_ms, BASE + 5_000);
        cleanup(&path);
    }

    /// `K` arms a confirm in the footer; any key but `y`/`K` cancels with nothing sent;
    /// `y` sends SIGTERM to exactly the selected (own, same-identity) process.
    #[cfg(target_os = "linux")]
    #[test]
    fn k_confirms_before_ending_the_selected_process() {
        use std::os::unix::process::ExitStatusExt;
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let start = gpuviewer_core::proc_meta::ProcIdentity::new().lookup(pid).1;
        let mut app = App::new(test_collector(None));
        let mut p = gpu_proc(pid, "sleep", 1, 5.0);
        p.start_ms = start;
        set_procs(&app, 0, vec![p]);
        app.handle_key(KeyCode::Char('K'));
        assert!(app.signal_confirm.is_none(), "nothing selected yet");
        assert!(app.notice.is_some());
        app.handle_key(KeyCode::Char('j'));
        app.handle_key(KeyCode::Char('K'));
        assert_eq!(app.signal_confirm.as_ref().map(|c| c.pid), Some(pid));
        let screen = draw_sized(&app, 140, 40);
        assert!(screen.contains("y SIGTERM"), "{screen}");
        app.handle_key(KeyCode::Char('n'));
        assert!(app.signal_confirm.is_none());
        assert!(child.try_wait().unwrap().is_none(), "cancel sends nothing");
        app.handle_key(KeyCode::Char('K'));
        assert_eq!(app.handle_key(KeyCode::Char('y')), KeyOutcome::Continue);
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGTERM));
        assert!(app.notice.as_deref().unwrap().contains("sent SIGTERM"));
    }

    /// The 0.3 focus model: ↑↓ move the PROCESS selection by default (nvtop/htop and the
    /// GUI agree); Tab hands the arrows to the story feed and back; `j`/`k` and `w`/`s`
    /// keep their panes whatever has focus; Enter acts on the focused pane; devices move
    /// on ←→ and `[`/`]`, the live chart zoom on `+`/`-`.
    #[test]
    fn arrows_follow_focus_and_brackets_switch_gpus() {
        let (mut app, path) = seeded_app();
        set_procs(
            &app,
            0,
            vec![
                gpu_proc(111, "alpha", 4, 10.0),
                gpu_proc(222, "bravo", 2, 20.0),
            ],
        );
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let dev = sh.infos[0].id.clone();
            sh.history.push_events([
                throttle_event(BASE + 5_000, &dev),
                throttle_event(BASE + 6_000, &dev),
            ]);
        }
        assert_eq!(
            app.focus,
            super::Focus::Procs,
            "processes have focus at start"
        );
        app.handle_key(KeyCode::Down);
        assert_eq!(selected_pid(&app), Some(111), "↓ selects the first process");
        assert_eq!(app.story_selected, None, "…and leaves the story alone");
        app.handle_key(KeyCode::Down);
        assert_eq!(selected_pid(&app), Some(222));
        app.handle_key(KeyCode::Up);
        assert_eq!(selected_pid(&app), Some(111));

        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, super::Focus::Story);
        app.handle_key(KeyCode::Down);
        assert_eq!(app.story_selected, Some(0), "↓ now moves the story");
        assert_eq!(selected_pid(&app), Some(111), "…and not the processes");
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(selected_pid(&app), Some(222), "j is always the processes");
        app.handle_key(KeyCode::Tab);
        assert_eq!(app.focus, super::Focus::Procs);
        app.handle_key(KeyCode::Char('s'));
        assert_eq!(app.story_selected, Some(1), "s is always the story");
        app.handle_key(KeyCode::BackTab);
        assert_eq!(app.focus, super::Focus::Story, "Shift-Tab cycles too");

        // Enter on the focused process opens its detail; on the story it replays.
        app.handle_key(KeyCode::Tab);
        app.handle_key(KeyCode::Enter);
        assert!(
            app.procs.popup.is_some(),
            "Enter on a process opens the detail"
        );
        app.handle_key(KeyCode::Esc);
        assert_eq!(app.mode, Mode::Live);

        // Devices: ']' / '[' and ←→; Tab never moves the device any more.
        assert_eq!(app.selected, 0);
        app.handle_key(KeyCode::Char(']'));
        assert_eq!(app.selected, 1);
        app.handle_key(KeyCode::Char('['));
        app.handle_key(KeyCode::Char('['));
        let n = app.collector.shared.lock().unwrap().infos.len();
        assert_eq!(app.selected, n - 1, "'[' wraps to the last device");
        app.handle_key(KeyCode::Right);
        assert_eq!(app.selected, 0, "→ wraps forward");

        // Live chart zoom moved to '+' / '-'.
        let z = app.chart_zoom;
        app.handle_key(KeyCode::Char('-'));
        assert_eq!(app.chart_zoom, (z + 1).min(super::CHART_ZOOMS.len() - 1));
        app.handle_key(KeyCode::Char('+'));
        assert_eq!(app.chart_zoom, z);
        cleanup(&path);
    }

    /// The setup screen (nvtop's F2): hide and reorder process columns, choose the chart
    /// panels `v` cycles, and persist both into config.toml without touching its other
    /// lines.
    #[test]
    fn setup_screen_hides_reorders_and_saves_columns_and_panels() {
        use crate::setup::ProcCol;
        let dir = std::env::temp_dir().join(format!("gpv-setup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        std::fs::write(
            &cfg,
            "# mine\ncolor = \"never\"   # keep\ngui_theme = dark\n",
        )
        .unwrap();

        let mut app = App::new(test_collector(None));
        app.config_path = Some(cfg.clone());
        set_procs(&app, 0, vec![gpu_proc(111, "alpha", 4, 10.0)]);
        let header = |app: &App| -> String {
            draw_sized(app, 160, 40)
                .lines()
                .find(|l| l.contains("name") && l.contains("mem"))
                .unwrap_or_default()
                .to_string()
        };
        assert!(header(&app).contains("pid"), "{}", header(&app));

        app.handle_key(KeyCode::F(2));
        assert!(app.setup.is_some());
        let screen = draw_sized(&app, 160, 40);
        assert!(
            screen.contains("setup — columns & chart panels"),
            "{screen}"
        );
        assert!(screen.contains("[x] pid"), "{screen}");
        // Modal: q closes the screen, never quits underneath it.
        app.handle_key(KeyCode::Char(' ')); // hide pid (row 0)
        assert!(!app.layout.col_shown(ProcCol::Pid));
        // Name cannot be hidden.
        let name_row = app.layout.col_pos(ProcCol::Name);
        for _ in 0..name_row {
            app.handle_key(KeyCode::Down);
        }
        app.handle_key(KeyCode::Char(' '));
        assert!(app.layout.col_shown(ProcCol::Name));
        assert!(app.notice.as_deref().unwrap().contains("always shown"));
        // Move name to the end of the shown columns' order: after mem.
        for _ in 0..12 {
            app.handle_key(KeyCode::Char(']'));
        }
        assert_eq!(app.layout.cols.last().unwrap().0, ProcCol::Name);
        // Panels: turn off all but engines.
        let first_panel = app.layout.cols.len();
        app.setup.as_mut().unwrap().cursor = first_panel;
        for _ in 0..3 {
            app.handle_key(KeyCode::Char(' '));
            app.handle_key(KeyCode::Down);
        }
        assert_eq!(
            app.chart_panel,
            super::ChartPanel::Engines,
            "a hidden panel is left"
        );
        assert_eq!(app.handle_key(KeyCode::Char('q')), KeyOutcome::Continue);
        assert!(app.setup.is_none());
        assert!(
            app.notice.as_deref().unwrap().contains("layout saved"),
            "{:?}",
            app.notice
        );

        let h = header(&app);
        assert!(!h.contains("pid"), "pid hidden: {h}");
        assert!(
            h.find("mem").unwrap() < h.find("name").unwrap(),
            "name last: {h}"
        );
        app.handle_key(KeyCode::Char('v'));
        assert_eq!(
            app.chart_panel,
            super::ChartPanel::Engines,
            "v cycles only engines"
        );
        assert!(draw_sized(&app, 160, 40).contains("v:engines 1/1"));

        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(
            text.starts_with("# mine\ncolor = \"never\"   # keep\ngui_theme = dark\n"),
            "{text}"
        );
        assert!(text.contains("chart_panels = engines\n"), "{text}");
        let (parsed, warnings) = crate::config::parse(&text);
        assert!(warnings.is_empty(), "{warnings:?}");
        // What shows, and in what order, survives the round trip (hidden entries are not
        // listed in the file, so they come back at the end, still hidden).
        let back = crate::setup::ViewLayout {
            cols: parsed.process_columns.unwrap(),
            panels: parsed.chart_panels.unwrap(),
        };
        assert_eq!(back.columns_value(), app.layout.columns_value());
        assert_eq!(back.panels_value(), "engines");

        // Reopen with C and close without changes: nothing is rewritten.
        std::fs::write(&cfg, "# untouched\n").unwrap();
        app.handle_key(KeyCode::Char('C'));
        app.handle_key(KeyCode::Esc);
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), "# untouched\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The focused pane is marked where the user looks: a "▸" in its title.
    #[test]
    fn the_focused_pane_is_marked() {
        let mut app = App::new(test_collector(None));
        let screen = draw_sized(&app, 140, 40);
        assert!(screen.contains("▸ processes"), "{screen}");
        assert!(!screen.contains("▸ story"), "{screen}");
        app.handle_key(KeyCode::Tab);
        let screen = draw_sized(&app, 140, 40);
        assert!(!screen.contains("▸ processes"), "{screen}");
        assert!(screen.contains("▸ story"), "{screen}");
    }

    /// An empty live feed explains itself instead of drawing a blank box.
    #[test]
    fn empty_story_feed_says_what_will_appear() {
        let app = App::new(test_collector(None));
        let screen = draw_sized(&app, 140, 40);
        assert!(screen.contains("no events yet"), "{screen}");
    }

    /// A click on a process row selects exactly the row drawn under the pointer, and a
    /// click on a story row selects that event — through the renderer's own layout.
    #[test]
    fn clicking_a_row_selects_the_row_drawn_there() {
        use super::{MouseButton, MouseEventKind};
        let mut app = App::new(test_collector(None));
        set_procs(
            &app,
            0,
            vec![
                gpu_proc(111, "alpha", 4, 10.0),
                gpu_proc(222, "bravo", 2, 20.0),
                gpu_proc(333, "charlie", 1, 30.0),
            ],
        );
        let area = ratatui::layout::Rect::new(0, 0, 140, 40);
        app.last_area = area;
        let screen = draw_sized(&app, 140, 40);
        let lines: Vec<&str> = screen.lines().collect();
        let mut clicked = 0;
        for y in 0..area.height {
            let hit = {
                let sh = app.collector.shared.lock().unwrap();
                crate::ui::hit_test(&app, &sh, area, 120, y)
            };
            if let crate::ui::Hit::Procs(Some(i)) = hit {
                app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 120, y));
                let pid = selected_pid(&app).expect("a click selects");
                assert_eq!(app.proc_rows().position(app.procs.selected), Some(i));
                assert!(
                    lines[y as usize].contains(&pid.to_string()),
                    "row {y} drawn as {:?} but selected pid {pid}",
                    lines[y as usize]
                );
                clicked += 1;
            }
        }
        assert_eq!(clicked, 3, "every drawn row is clickable, nothing else is");

        let dev = app.collector.shared.lock().unwrap().infos[0].id.clone();
        app.collector.shared.lock().unwrap().history.push_events([
            throttle_event(BASE + 1_000, &dev),
            throttle_event(BASE + 2_000, &dev),
        ]);
        let mut story_rows = Vec::new();
        for y in 0..area.height {
            for x in [2, 100] {
                let hit = {
                    let sh = app.collector.shared.lock().unwrap();
                    crate::ui::hit_test(&app, &sh, area, x, y)
                };
                if let crate::ui::Hit::Story(Some(i)) = hit {
                    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), x, y));
                    assert_eq!(app.story_selected, Some(i));
                    story_rows.push(i);
                    break;
                }
            }
        }
        assert_eq!(story_rows, vec![0, 1], "both event rows, newest first");
    }

    /// j/k select by IDENTITY: a re-sort (memory changed) keeps the same process
    /// selected, and a process that exits is followed into the exited section.
    #[test]
    fn process_selection_is_stable_by_pid_across_ticks() {
        let app_collector = test_collector(None);
        let mut app = App::new(app_collector);
        let tick = |app: &App, ts: u64, procs: Vec<ProcessSample>| {
            let mut sh = app.collector.shared.lock().unwrap();
            let s = DynamicSample {
                ts_ms: ts,
                ..Default::default()
            };
            sh.ledger.observe(0, &s, &procs);
            sh.processes[0] = procs;
        };
        tick(
            &app,
            1_000,
            vec![
                gpu_proc(1, "a", 1, 0.0),
                gpu_proc(2, "b", 2, 0.0),
                gpu_proc(3, "c", 3, 0.0),
            ],
        );
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(
            selected_pid(&app),
            Some(3),
            "first press selects the top row"
        );
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(selected_pid(&app), Some(2));
        // pid 2 becomes the biggest: it moves to the top and stays selected.
        tick(
            &app,
            2_000,
            vec![
                gpu_proc(1, "a", 1, 0.0),
                gpu_proc(2, "b", 9, 0.0),
                gpu_proc(3, "c", 3, 0.0),
            ],
        );
        assert_eq!(selected_pid(&app), Some(2));
        assert_eq!(app.proc_rows().position(app.procs.selected), Some(0));
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(selected_pid(&app), Some(3), "moves from where pid 2 is now");
        app.handle_key(KeyCode::Char('k'));
        // pid 2 exits: the selection follows it into the exited section.
        tick(
            &app,
            3_000,
            vec![gpu_proc(1, "a", 1, 0.0), gpu_proc(3, "c", 3, 0.0)],
        );
        let rows = app.proc_rows();
        let pos = rows.position(app.procs.selected).unwrap();
        assert_eq!(pos, 2, "live rows first, then the exited one");
        assert!(rows.get(pos).unwrap().exit.is_some());
        let screen = draw(&app);
        assert!(
            screen.contains("recently exited · this session"),
            "{screen}"
        );
        assert!(screen.contains("seen for"), "{screen}");
        // x hides the section and says how many it hides.
        app.handle_key(KeyCode::Char('x'));
        let screen = draw(&app);
        assert!(!screen.contains("recently exited"), "{screen}");
        assert!(screen.contains("1 exited (x shows)"), "{screen}");
    }

    /// S cycles the sort key, and the active key is in the pane title.
    #[test]
    fn sort_key_cycles_and_shows_in_the_title() {
        let mut app = App::new(test_collector(None));
        set_procs(
            &app,
            0,
            vec![gpu_proc(10, "big", 8, 5.0), gpu_proc(20, "busy", 1, 95.0)],
        );
        let screen = draw(&app);
        assert!(screen.contains("processes · mem↓"), "{screen}");
        let order = |app: &App| {
            app.proc_rows()
                .live
                .iter()
                .map(|r| r.key.pid)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&app), vec![10, 20]);
        app.handle_key(KeyCode::Char('S'));
        assert_eq!(order(&app), vec![20, 10], "util↓");
        let screen = draw(&app);
        assert!(screen.contains("processes · util↓"), "{screen}");
        // 's' (lowercase) is still the story feed's down key, not the sort.
        app.handle_key(KeyCode::Char('s'));
        assert_eq!(app.procs.sort, crate::proc_view::ProcSort::Util);
    }

    /// '/' opens the filter input, which consumes every key (even 'q'); Enter keeps the
    /// filter; Esc clears an active filter before it may quit.
    #[test]
    fn filter_input_consumes_keys_and_esc_clears_before_quitting() {
        let mut app = App::new(test_collector(None));
        set_procs(
            &app,
            0,
            vec![
                gpu_proc(1, "ollama", 4, 5.0),
                gpu_proc(2, "blender", 1, 9.0),
            ],
        );
        app.handle_key(KeyCode::Char('/'));
        for c in "olq".chars() {
            assert_eq!(app.handle_key(KeyCode::Char(c)), KeyOutcome::Continue);
        }
        app.handle_key(KeyCode::Backspace);
        assert_eq!(app.procs.filter, "ol");
        let screen = draw(&app);
        assert!(
            screen.contains("/ol▏"),
            "the input shows in the title:\n{screen}"
        );
        assert!(
            screen.contains("ollama") && !screen.contains("blender"),
            "{screen}"
        );
        app.handle_key(KeyCode::Enter);
        assert!(!app.procs.filter_editing);
        let screen = draw(&app);
        assert!(screen.contains("filter \"ol\""), "{screen}");
        // Esc clears the filter; it does not quit.
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert!(app.procs.filter.is_empty());
        assert!(draw(&app).contains("blender"));
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
        // Esc inside the input clears AND closes.
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(KeyCode::Char('z'));
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert!(!app.procs.filter_editing && app.procs.filter.is_empty());
    }

    /// More processes than rows: the pane says "+N more", and scrolling with j keeps
    /// the selection visible.
    #[test]
    fn truncated_process_list_says_plus_n_more() {
        let mut app = App::new(test_collector(None));
        set_procs(
            &app,
            0,
            (1..=40)
                .map(|i| gpu_proc(i, &format!("w{i:02}"), i as u64, 1.0))
                .collect(),
        );
        let screen = draw(&app);
        let more = screen
            .lines()
            .find(|l| l.contains("more ↓"))
            .unwrap_or_else(|| panic!("no +N more:\n{screen}"));
        assert!(more.contains("+14 more ↓"), "{more}");
        for _ in 0..30 {
            app.handle_key(KeyCode::Char('j'));
        }
        assert_eq!(selected_pid(&app), Some(11), "30th row by mem desc");
        let screen = draw(&app);
        assert!(
            screen.contains("w11"),
            "selection scrolled into view:\n{screen}"
        );
        assert!(screen.contains("more ↑↓"), "{screen}");
    }

    /// The exited section is capped; what fell off is counted, never silently lost.
    #[test]
    fn exited_section_is_capped_with_plus_n_older() {
        let app = App::new(test_collector(None));
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let n = crate::proc_ledger::EXITED_CAP as u32 + 3;
            for pid in 0..n {
                let ts = 1_000 + pid as u64 * 2_000;
                let s = |ts_ms| DynamicSample {
                    ts_ms,
                    ..Default::default()
                };
                sh.ledger
                    .observe(0, &s(ts), &[gpu_proc(pid + 100, "short", 1, 1.0)]);
                sh.ledger.observe(0, &s(ts + 1_000), &[]);
            }
        }
        let rows = app.proc_rows();
        assert_eq!(rows.exited.len(), crate::proc_ledger::EXITED_CAP);
        assert_eq!(rows.exited_older, 3);
        let screen = draw(&app);
        assert!(screen.contains("+3 older"), "{screen}");
    }

    /// Narrow terminals drop the nice-to-have columns instead of wrapping garbage.
    #[test]
    fn narrow_pane_drops_columns() {
        let app = App::new(test_collector(None));
        set_procs(&app, 0, vec![gpu_proc(1, "trainer", 4, 50.0)]);
        let wide = draw(&app);
        assert!(wide.contains("runtime") && wide.contains("user"), "{wide}");
        let narrow = draw_sized(&app, 80, 30);
        assert!(narrow.contains("trainer"), "{narrow}");
        assert!(narrow.contains("4.0 GiB"), "{narrow}");
        assert!(
            !narrow.contains("runtime") && !narrow.contains("user"),
            "{narrow}"
        );
    }

    /// u lists every GPU's processes with a GPU column.
    #[test]
    fn all_gpus_list_tags_rows_with_the_device() {
        let mut app = App::new(test_collector(None));
        set_procs(&app, 0, vec![gpu_proc(1, "on-zero", 1, 1.0)]);
        set_procs(&app, 1, vec![gpu_proc(2, "on-one", 2, 1.0)]);
        assert!(!draw(&app).contains("on-one"));
        app.handle_key(KeyCode::Char('u'));
        let screen = draw(&app);
        assert!(screen.contains("all GPUs"), "{screen}");
        assert!(
            screen.contains("on-zero") && screen.contains("on-one"),
            "{screen}"
        );
        assert!(screen.contains("gpu"), "{screen}");
        let devs: Vec<usize> = app.proc_rows().live.iter().map(|r| r.key.dev).collect();
        assert_eq!(devs, vec![1, 0], "sorted across devices by mem");
    }

    /// Space opens the popup, which outranks everything: '/' and 'j' are swallowed and
    /// Esc closes it instead of quitting. The popup states device energy while it ran
    /// with the sharing qualifier.
    #[test]
    fn popup_opens_consumes_keys_and_esc_closes_it() {
        let mut app = App::new(test_collector(None));
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let procs = vec![gpu_proc(7, "trainer", 4, 60.0), gpu_proc(8, "viz", 1, 5.0)];
            for i in 0..=10u64 {
                let s = DynamicSample {
                    ts_ms: 1_000 + i * 1_000,
                    power_mw: Some(360_000),
                    ..Default::default()
                };
                sh.ledger.observe(0, &s, &procs);
            }
            sh.processes[0] = procs;
        }
        app.handle_key(KeyCode::Char(' '));
        assert!(app.procs.popup.is_some());
        assert_eq!(
            selected_pid(&app),
            Some(7),
            "Space with no selection picks the top row"
        );
        let screen = draw(&app);
        assert!(screen.contains("trainer · pid 7"), "{screen}");
        assert!(
            screen.contains("device energy while it ran: 1.00 Wh (shared with 1 other process)"),
            "{screen}"
        );
        assert!(
            screen.contains("already running when gpuviewer started"),
            "{screen}"
        );
        app.handle_key(KeyCode::Char('/'));
        app.handle_key(KeyCode::Char('j'));
        assert!(
            !app.procs.filter_editing,
            "the popup outranks the filter input"
        );
        assert_eq!(selected_pid(&app), Some(7));
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Continue);
        assert!(app.procs.popup.is_none(), "Esc closes the popup");
        assert!(!draw(&app).contains("device energy while it ran"));
        assert_eq!(app.handle_key(KeyCode::Esc), KeyOutcome::Quit);
    }

    /// Unobservable device power renders "—", never "0 Wh".
    #[test]
    fn popup_energy_is_a_dash_when_power_is_unobservable() {
        let mut app = App::new(test_collector(None));
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let procs = vec![gpu_proc(7, "trainer", 4, 60.0)];
            for i in 0..3u64 {
                let s = DynamicSample {
                    ts_ms: 1_000 + i * 1_000,
                    ..Default::default()
                };
                sh.ledger.observe(0, &s, &procs);
            }
            sh.processes[0] = procs;
        }
        app.handle_key(KeyCode::Char(' '));
        let screen = draw(&app);
        assert!(
            screen.contains("device energy while it ran: — (device power not observable)"),
            "{screen}"
        );
        assert!(!screen.contains("0.000 Wh"), "{screen}");
    }

    /// Enter in a live popup jumps to replay at the process's first observation.
    #[test]
    fn popup_enter_jumps_to_replay_at_first_seen() {
        let (mut app, path) = seeded_app();
        {
            let mut sh = app.collector.shared.lock().unwrap();
            let procs = vec![ghost_proc()];
            for ts in [BASE + 10_000, BASE + 11_000] {
                let s = DynamicSample {
                    ts_ms: ts,
                    ..Default::default()
                };
                sh.ledger.observe(0, &s, &procs);
            }
            sh.processes[0] = procs;
        }
        app.handle_key(KeyCode::Char(' '));
        app.handle_key(KeyCode::Enter);
        assert!(app.procs.popup.is_none());
        assert_eq!(app.mode, Mode::Replay);
        assert_eq!(
            app.cursor_ms,
            BASE + 10_000,
            "first seen, not the latest tick"
        );
        cleanup(&path);
    }

    /// In replay the popup reads the recorded run from the store: first recorded
    /// bucket, energy from 10s power averages (labeled approximate), and Enter rewinds
    /// to the run's first bucket.
    #[test]
    fn replay_popup_reads_the_recorded_run() {
        let (mut app, path) = seeded_app();
        app.handle_key(KeyCode::Char('r'));
        app.handle_key(KeyCode::Char('j'));
        assert_eq!(selected_pid(&app), Some(4242));
        app.handle_key(KeyCode::Char(' '));
        let d = app
            .procs
            .popup
            .as_ref()
            .and_then(|p| p.replay.clone())
            .expect("replay detail");
        assert_eq!(d.first_seen_ms, Some(BASE));
        assert_eq!(d.mem_series.len(), 3);
        // 150 W for three 10s buckets = 4500 J = 1.25 Wh, alone on the device.
        assert!((d.energy.wh().unwrap() - 1.25).abs() < 1e-9);
        let screen = draw(&app);
        assert!(
            screen.contains("ghost-train · pid 4242 · REPLAY"),
            "{screen}"
        );
        assert!(
            screen.contains("device energy while it ran: ~1.25 Wh (from 10s power averages)"),
            "{screen}"
        );
        assert!(screen.contains("first recorded"), "{screen}");
        app.handle_key(KeyCode::Enter);
        assert_eq!(app.cursor_ms, BASE, "rewinds to the first recorded bucket");
        cleanup(&path);
    }

    /// The real collector thread folds every collected process list into the ledger, so
    /// each row on screen has a session record behind its popup.
    #[test]
    fn collector_thread_feeds_the_process_ledger() {
        use crate::collector::{Collector, Engine, EngineConfig};
        let engine = Engine::new(EngineConfig {
            force_mock: true,
            ..Default::default()
        });
        let mut collector = Collector::start(engine, std::time::Duration::from_millis(20), false);
        let mut fed = false;
        for _ in 0..500 {
            {
                let sh = collector.shared.lock().unwrap();
                if sh.tick_seq >= 2 && !sh.processes[0].is_empty() {
                    for p in &sh.processes[0] {
                        let rec = sh.ledger.live(0, p.pid).expect("ledger record");
                        assert!(rec.before_session || rec.first_seen_ms > 0);
                        assert!(!rec.series.is_empty());
                    }
                    fed = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        collector.shutdown();
        assert!(fed, "the mock never produced a process list");
    }
}
