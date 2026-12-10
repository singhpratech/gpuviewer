//! The terminal app's display preferences that `config.toml` names: the chart paint
//! style, the chart panel sets and the story filter. Defined here, beside the config
//! parser (`crate::config`), and re-exported by the app.

use gpuviewer_core::Event;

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
