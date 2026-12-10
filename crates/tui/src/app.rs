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

mod replay;

mod run;

mod term;
use term::*;

mod procs;

/// How far either side of the replay cursor the process popup looks for the selected
/// pid's recorded run — the 10s process tier's whole retention.
const PROC_RUN_SEARCH_MS: u64 = gpuviewer_history::RETAIN_10S_MS;

/// Viewport assumed when the terminal reports a 0×0 size (bare ptys: `script`, some CI).
const FALLBACK_SIZE: (u16, u16) = (80, 24);

/// Half-width of the replay window queried around the cursor: ±5 min of 10s rollups.
const REPLAY_HALF_WINDOW_MS: u64 = 300_000;
/// Replay and the timeline show the first-run note while the recording is younger than
/// this ([`App::young_history_note`]).
pub const YOUNG_HISTORY_MS: u64 = 10 * 60_000;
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
    /// The oldest recorded bucket when the window was queried (`None` = nothing
    /// recorded yet) — what the young-history note states.
    pub recorded_since: Option<u64>,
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
    /// The earliest recorded bucket when `clamped` (else `from_ms`), BEFORE `from_ms` was
    /// aligned down to the tier width. The "(N recorded)" footer measures from here: the
    /// aligned start can sit up to 50 s before anything was recorded at the 1m tier, and
    /// counting that slack as "recorded" overstated the coverage.
    pub recorded_from_ms: u64,
    /// Rollups per device across `[from_ms, to_ms]`, oldest first; indexed like
    /// `Shared::infos`.
    pub samples: Vec<Vec<SampleRollup>>,
    /// Events in the window, oldest first — all devices, like the story feed (event
    /// titles name their GPU).
    pub events: Vec<Event>,
    /// The oldest recorded bucket when the window was queried (`None` = nothing yet).
    pub recorded_since: Option<u64>,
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
    /// The `i` info panel, while open: ↑↓ scroll it (it lists every reading and every
    /// "—" with its reason — longer than most terminals are tall).
    Info,
}

impl Focus {
    /// Tab (`back` = ⇧Tab): processes → story → info panel (when open) → processes.
    pub fn cycled(self, info_open: bool, back: bool) -> Self {
        let ring: &[Focus] = if info_open {
            &[Focus::Procs, Focus::Story, Focus::Info]
        } else {
            &[Focus::Procs, Focus::Story]
        };
        let i = ring.iter().position(|&f| f == self).unwrap_or(0);
        let n = ring.len();
        ring[if back { (i + n - 1) % n } else { (i + 1) % n }]
    }
}

/// The process `K` armed: what will be signalled if the next key confirms — the
/// selected row, or every `m`-marked process — each with the identity its row showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignalConfirm {
    pub targets: Vec<crate::proc_view::Mark>,
    /// The targets are the `m` marks (the prompt counts them).
    pub marked: bool,
    /// `m` opened "more signals" (HUP/USR1/USR2/STOP/CONT): only then do their keys act.
    pub more: bool,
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
    /// Replay/timeline may show the first-run note ([`Self::young_history_note`]);
    /// off in the file viewer — a recording is what it is.
    pub(crate) history_hint: bool,
    /// Pins "now" for every clock the renderer reads (golden snapshots); `None` = the
    /// wall clock. Read it through [`App::now`].
    pub(crate) fixed_now: Option<u64>,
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
    /// First line of the info panel shown (↑↓ while it has focus; the wheel over it).
    pub info_scroll: u16,
    /// The largest useful `info_scroll`, as the renderer last measured it — the keys
    /// clamp against it so over-scrolling never makes ↑ feel stuck.
    pub info_max_scroll: std::cell::Cell<u16>,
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
    /// "Now" for rendering: the pinned clock in golden snapshots, else the wall clock.
    /// Every live-relative window, age and staleness label reads this, so a golden of
    /// the live screens is the same bytes at any time of day.
    pub(crate) fn now(&self) -> u64 {
        self.fixed_now.unwrap_or_else(now_ms)
    }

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
            history_hint: true,
            fixed_now: None,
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
            info_scroll: 0,
            info_max_scroll: std::cell::Cell::new(0),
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
        app.history_hint = false;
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
        // The signal confirm step consumes the very next key: `i`/`y`/`K` act (`i` =
        // SIGINT, unix only — Windows has nothing gentler than TerminateProcess), `m`
        // opens "more signals" whose keys act only once it is open; anything else
        // cancels.
        if let Some(mut c) = self.signal_confirm.take() {
            let more = gpuviewer_core::proc_signal::more_signals();
            if code == KeyCode::Char('m') && !c.more && !more.is_empty() {
                c.more = true;
                self.signal_confirm = Some(c);
                return KeyOutcome::Continue;
            }
            let sig = match code {
                KeyCode::Char(ch) => gpuviewer_core::proc_signal::Sig::from_key(ch, c.more),
                _ => None,
            };
            self.notice = Some(match sig {
                Some(sig) => self.deliver_signal(&c.targets, sig),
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

    /// `i`: open the info panel focused (↑↓ scroll it at once), or close it and hand
    /// the keys back to the processes.
    pub(crate) fn toggle_info(&mut self) {
        self.info_open = !self.info_open;
        self.info_scroll = 0;
        if self.info_open {
            self.focus = Focus::Info;
        } else if self.focus == Focus::Info {
            self.focus = Focus::Procs;
        }
    }

    /// ↑↓ in live and replay: move the selection of the FOCUSED pane (Tab cycles focus).
    fn move_focused(&mut self, delta: i64) {
        match self.focus {
            Focus::Procs => self.move_proc_selection(delta as isize),
            Focus::Story => self.move_story_selection(delta),
            Focus::Info => self.scroll_info(delta),
        }
    }

    /// Scroll the info panel by `delta` lines, clamped to what the last render had.
    pub(crate) fn scroll_info(&mut self, delta: i64) {
        let max = self.info_max_scroll.get();
        self.info_scroll = self
            .info_scroll
            .saturating_add_signed(delta.clamp(-1000, 1000) as i16)
            .min(max);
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
            (Hit::Info, d) => {
                self.focus = Focus::Info;
                self.scroll_info(d)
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
            KeyCode::Esc if self.info_open => self.toggle_info(),
            KeyCode::Char('q') | KeyCode::Esc => return KeyOutcome::Quit,
            KeyCode::Right | KeyCode::Char('d' | ']') => self.step_gpu(1),
            KeyCode::Left | KeyCode::Char('a' | '[') => self.step_gpu(-1),
            KeyCode::Tab => self.focus = self.focus.cycled(self.info_open, false),
            KeyCode::BackTab => self.focus = self.focus.cycled(self.info_open, true),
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
            KeyCode::Char('i') => self.toggle_info(),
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
            // An open info panel is closed by Esc first, exactly as in live.
            KeyCode::Esc if self.info_open => self.toggle_info(),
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
            KeyCode::Tab => self.focus = self.focus.cycled(self.info_open, false),
            KeyCode::BackTab => self.focus = self.focus.cycled(self.info_open, true),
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
            KeyCode::Char('i') => self.toggle_info(),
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
}

#[cfg(test)]
mod tests;
