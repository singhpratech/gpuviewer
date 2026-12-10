//! The dashboard's screen-size policy: the too-small floor, the full and compact layouts,
//! the process pane's width, and the `z` (process table maximized) and `i` (info panel)
//! splits — one set of functions shared by the renderer, the mouse hit-test and `S`, so
//! a click or a sort can never disagree with what is on screen.

use ratatui::layout::{Constraint, Layout, Rect};

use super::info;
use crate::app::App;

/// Below this size nothing renders but a "terminal too small" notice. 60 columns is the
/// narrowest the gauge row (three gauges of ~20 cells: "power 312/450 W") and the
/// footer's essential keys stay legible; 16 rows is tabs + footer + a 4-row story pane +
/// the 10 rows the chart column needs to plot anything at all (two bordered charts with
/// at least one data row each, plus the 3-row gauge strip). Below that the panes
/// collapse into bare borders that would read as "no data", which is a lie.
pub const MIN_W: u16 = 60;
pub const MIN_H: u16 = 16;
/// At or above this size the full dashboard layout applies; between [`MIN_W`]×[`MIN_H`]
/// and this, the compact layout (shorter story pane; side-by-side processes from 80
/// columns, stacked or hidden-with-a-note below that).
pub const FULL_W: u16 = 100;
pub const FULL_H: u16 = 30;
/// Narrowest width that keeps the process pane beside the charts in the compact layout.
const SIDE_BY_SIDE_W: u16 = 80;
/// Main-area height from which a narrow terminal stacks the process pane under the charts
/// instead of hiding it.
const STACK_MIN_H: u16 = 20;

/// Where the dashboard's panes go at a given frame size. `procs` is `None` when the
/// terminal is too narrow and short for a process pane; `note` is then the one-row strip
/// that says so (a hidden list must never pass for an empty one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DashLayout {
    pub tabs: Rect,
    pub charts: Rect,
    pub procs: Option<Rect>,
    pub note: Option<Rect>,
    pub story: Rect,
    pub footer: Rect,
}

/// The process pane's width in the full layout: wide enough for every default column
/// (pid, mem, util, cpu, runtime, host mem, enc+dec, type, a 13-letter user and a
/// 20-cell name ≈ [`PROCS_WANT_W`]) when the terminal can spare it, never below the 0.2
/// share (38%), never more than half, and never squeezing the charts' column below
/// [`CHARTS_MIN_W`] (the gauge row's three ~20-cell gauges). At 200 columns 38%
/// dropped user, type and dec.
const PROCS_WANT_W: u16 = 100;
const CHARTS_MIN_W: u16 = 62;

pub(crate) fn full_procs_width(w: u16) -> u16 {
    let lo = (u32::from(w) * 38 / 100) as u16;
    let hi = (w / 2).min(w.saturating_sub(CHARTS_MIN_W));
    PROCS_WANT_W.clamp(lo, hi.max(lo))
}

/// `z` (process table maximized): the table takes the whole main area — the charts'
/// column too — at every size, even where the compact layout would hide it.
fn maximized_layout(lay: DashLayout) -> DashLayout {
    let main = match (lay.procs, lay.note) {
        (Some(p), _) => lay.charts.union(p),
        (None, Some(n)) => lay.charts.union(n),
        (None, None) => lay.charts,
    };
    DashLayout {
        charts: Rect::new(main.x, main.y, 0, 0),
        procs: Some(main),
        note: None,
        ..lay
    }
}

/// The dashboard's panes, honoring the `z` maximize toggle.
pub(crate) fn app_layout(app: &App, area: Rect) -> DashLayout {
    let lay = dashboard_layout(area);
    if app.procs.maximized {
        maximized_layout(lay)
    } else {
        lay
    }
}

/// The charts' column, the process pane and the `i` info panel as drawn: the info panel
/// splits the charts' column, or — with the process table maximized — the table's.
/// Shared by the renderer, the mouse hit-test and `S` (which sorts by shown columns).
pub(crate) fn pane_areas(app: &App, area: Rect) -> (Rect, Option<Rect>, Option<Rect>) {
    let lay = app_layout(app, area);
    match lay.procs {
        Some(p) if app.procs.maximized => {
            let (procs, info) = info::split_for_info(p, app.info_open);
            let procs = (procs.width > 0 && procs.height > 0).then_some(procs);
            (lay.charts, procs, info)
        }
        procs => {
            let (charts, info) = info::split_for_info(lay.charts, app.info_open);
            (charts, procs, info)
        }
    }
}

/// The process pane's rect at `area` (None when the layout hides it).
pub(crate) fn procs_area(app: &App, area: Rect) -> Option<Rect> {
    pane_areas(app, area).1
}

pub(crate) fn dashboard_layout(area: Rect) -> DashLayout {
    if area.width >= FULL_W && area.height >= FULL_H {
        // The full layout: the 0.2 rows; the process pane widens from 38% toward the
        // width its default columns need (see `full_procs_width`).
        let [tabs, main, story, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(12),
            Constraint::Length(9),
            Constraint::Length(1),
        ])
        .areas(area);
        let [charts, procs] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length(full_procs_width(main.width)),
        ])
        .areas(main);
        return DashLayout {
            tabs,
            charts,
            procs: Some(procs),
            note: None,
            story,
            footer,
        };
    }
    // Compact: the story pane gives rows back first (2..7 visible events).
    let story_h = (area.height / 4).clamp(4, 9);
    let [tabs, main, story, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(10),
        Constraint::Length(story_h),
        Constraint::Length(1),
    ])
    .areas(area);
    let (charts, procs, note) = if area.width >= SIDE_BY_SIDE_W {
        let [c, p] = Layout::horizontal([Constraint::Percentage(60), Constraint::Percentage(40)])
            .areas(main);
        (c, Some(p), None)
    } else if main.height >= STACK_MIN_H {
        let [c, p] =
            Layout::vertical([Constraint::Percentage(60), Constraint::Percentage(40)]).areas(main);
        (c, Some(p), None)
    } else {
        let [c, n] = Layout::vertical([Constraint::Min(9), Constraint::Length(1)]).areas(main);
        (c, None, Some(n))
    };
    DashLayout {
        tabs,
        charts,
        procs,
        note,
        story,
        footer,
    }
}
