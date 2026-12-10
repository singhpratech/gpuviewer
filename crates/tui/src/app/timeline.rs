//! The timeline overview's types: the zoom ladder and one queried window.

use gpuviewer_core::Event;
use gpuviewer_history::{SampleRollup, Tier};

pub(super) const HOUR_MS: u64 = 60 * 60 * 1000;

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

/// The tier a window of `span_ms` across `cols` columns actually reads: the rung's,
/// unless a column is narrower than HALF a 1m bucket — then each minute would paint
/// several columns solid, and a hole shorter than a minute (two sessions inside the
/// same few minutes) would render as recorded under a caption claiming sub-minute
/// columns. There the 10s tier is read, while the 10s detail is retained across the
/// span (well inside [`gpuviewer_history::RETAIN_10S_MS`]).
pub(super) fn timeline_tier(rung: Tier, span_ms: u64, cols: usize) -> Tier {
    let col_ms = span_ms / cols.max(1) as u64;
    if rung == Tier::OneMin
        && col_ms < Tier::OneMin.width_ms() / 2
        && span_ms <= gpuviewer_history::RETAIN_10S_MS / 2
    {
        Tier::TenSec
    } else {
        rung
    }
}

/// One queried timeline-overview window, cached like [`super::ReplayWindow`] so rendering never
/// touches SQLite. Holds the raw rollup rows: bucket→column aggregation happens at render
/// time because it depends on the terminal width.
pub struct TimelineWindow {
    pub from_ms: u64,
    pub to_ms: u64,
    /// The rollup tier the window was queried at: 10s for the 1h zoom and for any window
    /// whose columns are finer than half a minute ([`timeline_tier`]), else 1m.
    pub tier: Tier,
    /// True when `from_ms` was pulled in to the start of recorded history — the requested
    /// zoom is wider than the recording, and the UI must show the actual span.
    pub clamped: bool,
    /// The earliest recorded bucket when `clamped` (else `from_ms`), BEFORE `from_ms` was
    /// aligned down to the tier width. The "(N recorded)" footer measures from here: the
    /// aligned start can sit up to 50 s before anything was recorded at the 1m tier, and
    /// counting that slack as "recorded" overstated the coverage.
    pub recorded_from_ms: u64,
    /// How much of `[recorded_from_ms, to_ms)` is actually recorded — the buckets
    /// summed, so a hole between two sessions counts as nothing — and whether a
    /// minute-granular (pruned 10s) stretch made that an upper bound. The footer says
    /// "N recorded of M" whenever N falls short of the span.
    pub recorded_ms: (u64, bool),
    /// Rollups per device across `[from_ms, to_ms]`, oldest first; indexed like
    /// `Shared::infos`.
    pub samples: Vec<Vec<SampleRollup>>,
    /// Events in the window, oldest first — all devices, like the story feed (event
    /// titles name their GPU).
    pub events: Vec<Event>,
    /// The oldest recorded bucket when the window was queried (`None` = nothing yet).
    pub recorded_since: Option<u64>,
}
