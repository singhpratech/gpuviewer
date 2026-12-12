//! Reference lines (limit, slowdown temperature, pre-throttle clock) and their label
//! chips, laid out TOGETHER so no chip covers another or has a line run through it.

use super::*;

/// A reference line label's backing chip height (10 px mono text).
pub const REF_LABEL_H: f32 = 13.0;

/// The top of a reference line's label chip for a line at `y`: 2 px above the line, or
/// 2 px below it when above would cross the plot's top edge (a "limit 450 W" line near
/// the top of a short plot was cut in half at 320×240); `None` when neither fits inside
/// the plot — the dashed line still shows, a half label never does. (A lone line's
/// [`layout_ref_labels`]; the chart lays its lines out together.)
#[cfg(test)]
pub fn ref_label_top(y: f32, plot: Rectangle) -> Option<f32> {
    layout_ref_labels(&[(y, Some(0.0))], plot)[0].map(|r| r.y)
}

/// The least room kept between two reference label chips, and between a chip and any
/// reference line other than its own (whose line it sits 2 px from).
pub const REF_LABEL_GAP: f32 = 2.0;

/// Lays out every reference line's label chip TOGETHER: `lines` is each line's `y` and its
/// chip width (`None` = no label). Chips are right-aligned at the plot's right edge, so
/// any two can collide; each goes 2 px above its line, else 2 px below it, and only where
/// it stays inside the plot, keeps [`REF_LABEL_GAP`] from every chip already placed, and
/// no reference line runs through it. A chip that fits nowhere is not drawn — its dashed
/// line still is. Lines are placed top-down. At 320×240 "slowdown 84 °C" and "limit
/// 450 W" were drawn on top of each other, the limit's dashed line through its label.
pub fn layout_ref_labels(lines: &[(f32, Option<f32>)], plot: Rectangle) -> Vec<Option<Rectangle>> {
    let mut out = vec![None; lines.len()];
    let mut order: Vec<usize> = (0..lines.len()).collect();
    order.sort_by(|&a, &b| lines[a].0.total_cmp(&lines[b].0));
    let bottom = plot.y + plot.height;
    let right = plot.x + plot.width - 1.0;
    let mut placed: Vec<Rectangle> = Vec::new();
    for &i in &order {
        let (y, Some(w)) = lines[i] else {
            continue;
        };
        let w = w.max(0.0);
        if !y.is_finite() || w > plot.width - 1.0 {
            continue;
        }
        let fits = |top: f32| {
            let end = top + REF_LABEL_H;
            top >= plot.y
                && end <= bottom
                && placed
                    .iter()
                    .all(|p| top >= p.y + p.height + REF_LABEL_GAP || end + REF_LABEL_GAP <= p.y)
                && lines.iter().enumerate().all(|(j, &(ly, _))| {
                    let room = if j == i { 1.0 } else { REF_LABEL_GAP };
                    !ly.is_finite() || ly <= top - room || ly >= end + room
                })
        };
        let top = [y - 2.0 - REF_LABEL_H, y + 2.0]
            .into_iter()
            .find(|&t| fits(t));
        if let Some(top) = top {
            let r = Rectangle {
                x: (right - w).max(plot.x),
                y: top,
                width: w,
                height: REF_LABEL_H,
            };
            placed.push(r);
            out[i] = Some(r);
        }
    }
    out
}

/// A reference label's chip width: 10 px mono ≈ 6.1 px per char, plus 3 px each side.
pub fn ref_label_w(label: &str) -> f32 {
    label.chars().count() as f32 * 6.1 + 6.0
}

impl<Message> TimeChart<Message> {
    /// Each reference line's `y` in `map` (`None`: it has no scale to be drawn in).
    pub(crate) fn ref_ys(&self, map: &Map) -> Vec<Option<f32>> {
        self.refs
            .iter()
            .map(|r| {
                r.range(self.series.first())
                    .map(|(lo, hi)| map.y(r.v, lo, hi))
            })
            .collect()
    }

    /// Each reference line's label chip as drawn ([`layout_ref_labels`]), `None` where it
    /// has no label, no scale, or no room.
    pub(crate) fn ref_label_chips(&self, map: &Map) -> Vec<Option<Rectangle>> {
        let lines: Vec<(f32, Option<f32>)> = self
            .refs
            .iter()
            .zip(self.ref_ys(map))
            .map(|(r, y)| {
                (
                    y.unwrap_or(f32::NAN),
                    (!r.label.is_empty() && y.is_some()).then(|| ref_label_w(&r.label)),
                )
            })
            .collect();
        layout_ref_labels(&lines, map.plot)
    }

    /// Strokes every reference line, then draws the labels [`Self::ref_label_chips`]
    /// placed (lines first: no later line is stroked across an earlier chip).
    pub(super) fn draw_refs(&self, frame: &mut Frame, map: &Map) {
        let p = &self.pal;
        let plot = map.plot;
        // Reference lines, each in its own series' scale; then their labels, laid out
        // together so no chip covers another or has a line run through it.
        for (r, y) in self.refs.iter().zip(self.ref_ys(map)) {
            let Some(y) = y else {
                continue;
            };
            frame.stroke(
                &Path::line(Point::new(plot.x, y), Point::new(plot.x + plot.width, y)),
                Stroke {
                    line_dash: LineDash {
                        segments: r.dash.segments(),
                        offset: 0,
                    },
                    ..Stroke::default().with_color(r.color).with_width(1.2)
                },
            );
        }
        for (r, chip) in self.refs.iter().zip(self.ref_label_chips(map)) {
            let Some(chip) = chip else {
                continue;
            };
            // A backing chip in the background colour: the label stays legible where a
            // data line crosses it.
            frame.fill_rectangle(chip.position(), chip.size(), Pal::alpha(p.panel, 0.88));
            frame.fill_text(Text {
                content: r.label.clone(),
                position: Point::new(chip.x + chip.width - 3.0, chip.y + REF_LABEL_H - 1.0),
                color: r.color,
                size: Pixels(10.0),
                align_x: iced::alignment::Horizontal::Right.into(),
                align_y: alignment::Vertical::Bottom,
                font: crate::view::widgets::MONO,
                ..Text::default()
            });
        }
    }
}
