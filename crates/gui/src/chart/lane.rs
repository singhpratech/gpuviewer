//! The event lane's final layout: which dots and counted pills are drawn, and where.
//!
//! [`TimeChart::marker_clusters`] groups dots by distance from a cluster's FIRST dot,
//! but a pill is drawn at its cluster's MIDPOINT and is wider than a dot — so a cluster
//! spanning 28 px sat 14 px from the next one, and the right-edge clamp pushed the last
//! pill further onto its neighbour: "31" and "4" touched and read "314" on the process
//! record (a wrong count on screen). Here the drawn marks are laid out left to right
//! after clustering and clamping; a mark that would come within [`LANE_GAP_PX`] of the
//! previous one is merged into it (counts add, the most severe colour wins), so no two
//! marks ever touch.

use super::*;

/// The least space between two drawn lane marks.
pub const LANE_GAP_PX: f32 = 3.0;
/// A single event's dot diameter.
pub const LANE_DOT_D: f32 = 9.0;

/// One drawn mark on the event lane: a dot (one member) or a counted pill.
#[derive(Clone, Debug, PartialEq)]
pub struct LaneMark {
    /// Centre x, inside the plot.
    pub x: f32,
    /// Drawn width (the dot's diameter for one member).
    pub w: f32,
    /// Indices into `TimeChart::markers`.
    pub members: Vec<usize>,
    /// The raw x span of the member dots (before clamping), for the merged midpoint.
    span: (f32, f32),
}

impl LaneMark {
    /// The count a pill shows (`99+` past 99).
    pub fn label(&self) -> String {
        lane_label(self.members.len())
    }

    /// `[left, right]` as drawn.
    pub fn extent(&self) -> (f32, f32) {
        (self.x - self.w / 2.0, self.x + self.w / 2.0)
    }
}

fn lane_label(n: usize) -> String {
    if n > 99 {
        "99+".to_string()
    } else {
        n.to_string()
    }
}

/// Drawn width of a mark with `n` members: a dot, or a pill fitted to its count.
pub fn lane_width(n: usize) -> f32 {
    if n <= 1 {
        LANE_DOT_D
    } else {
        (lane_label(n).len() as f32 * 5.6 + 6.0).max(13.0)
    }
}

impl<M> TimeChart<M> {
    /// The event lane as drawn, left to right, never two marks within [`LANE_GAP_PX`].
    pub fn lane_marks(&self, map: &Map) -> Vec<LaneMark> {
        let plot = map.plot;
        let place = |span: (f32, f32), members: Vec<usize>| {
            let w = lane_width(members.len());
            // Kept inside the plot: an edge cluster was cut in half.
            let right = (plot.x + plot.width - w / 2.0).max(plot.x + w / 2.0);
            LaneMark {
                x: ((span.0 + span.1) / 2.0).clamp(plot.x + w / 2.0, right),
                w,
                members,
                span,
            }
        };
        let mut out: Vec<LaneMark> = Vec::new();
        for (_, members) in self.marker_clusters(map) {
            let xs = members.iter().map(|&i| map.x(self.markers[i].t));
            let span = xs.fold((f32::INFINITY, f32::NEG_INFINITY), |(a, b), x| {
                (a.min(x), b.max(x))
            });
            let mut mark = place(span, members);
            // Merge backwards while the new mark would touch the one before it.
            while let Some(prev) = out.last() {
                if mark.extent().0 >= prev.extent().1 + LANE_GAP_PX {
                    break;
                }
                let prev = out.pop().expect("checked");
                let mut members = prev.members;
                members.extend(mark.members);
                mark = place((prev.span.0, mark.span.1), members);
            }
            out.push(mark);
        }
        out
    }
}
