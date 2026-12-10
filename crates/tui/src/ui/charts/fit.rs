//! Fitting a chart's border text to its width. A chart box carries up to four strings
//! on its border — the title (name, headline reading, absence reasons, the REPLAY/STALE
//! tag), the top chart's hint (panel set, zoom, where the older part came from), and a
//! bottom caveat — and at 80 columns they do not all fit. Ratatui draws a right-aligned
//! title straight over a left one, so without a budget the hint erased the headline
//! reading ("┌l·vram 1/4 · +/-:5m · before -4s: 10s rollups ┐" — "util 97%" gone).
//!
//! Priority, highest first: the title's headline and its tag (they say WHAT the numbers
//! are), then the hint, which degrades step by step — the window note shortens, then
//! moves to the bottom border, then the zoom goes, then the set name — and never
//! overlaps the title. A title too wide on its own gives way from its END (absence
//! reasons, then notes) at a word boundary, the cut marked "…", the tag kept whole.

use super::*;

/// Display width of `s` in terminal columns.
pub(super) fn text_width(s: &str) -> usize {
    Span::raw(s).width()
}

/// The longest prefix of `s` that fits `cols` columns.
fn cut(s: &str, cols: usize) -> String {
    let mut out = String::new();
    let mut w = 0;
    let mut buf = [0u8; 4];
    for c in s.chars() {
        let cw = text_width(c.encode_utf8(&mut buf));
        if w + cw > cols {
            break;
        }
        w += cw;
        out.push(c);
    }
    out
}

/// The top chart's right-hand hint, in parts so it can give way to the title.
#[derive(Clone, Debug, Default)]
pub(super) struct PanelHint {
    /// The set showing ("util·vram").
    pub(super) set: String,
    /// Its place in the `v` cycle ("1/4").
    pub(super) ord: String,
    /// The window: "+/-:5m" live, "±5m" in replay.
    pub(super) window: String,
    /// Where the window's data came from, in full, with its leading separator
    /// (" · before -4s: 10s rollups", " (ring holds 30m)"); empty when nothing to say.
    pub(super) note: String,
    /// The same note in a few words, standalone ("+10s rollups", "ring 30m") — what the
    /// top border keeps when the full note does not fit, and what moves to the bottom
    /// border when even that does not.
    pub(super) note_short: String,
}

impl PanelHint {
    /// The longest variant that fits `budget` columns (padded " … "), or `None`; plus
    /// the short note when the variant had to leave the note out — the caller puts it on
    /// the bottom border, so where the data came from is not silently dropped.
    pub(super) fn fit(&self, budget: usize) -> (Option<String>, Option<String>) {
        let set = format!("v:{} {}", self.set, self.ord);
        let mut variants: Vec<(String, bool)> = Vec::new();
        if !self.set.is_empty() {
            variants.push((format!("{set} · {}{}", self.window, self.note), true));
            if !self.note_short.is_empty() {
                variants.push((
                    format!("{set} · {} · {}", self.window, self.note_short),
                    true,
                ));
            }
            variants.push((format!("{set} · {}", self.window), false));
            variants.push((set, false));
            variants.push((format!("v:{}", self.ord), false));
        }
        let moved = (!self.note_short.is_empty()).then(|| self.note_short.clone());
        for (v, with_note) in variants {
            let padded = format!(" {v} ");
            if text_width(&padded) <= budget {
                return (Some(padded), if with_note { None } else { moved });
            }
        }
        (None, moved)
    }
}

/// `body` then the tag ("REPLAY"/"STALE", or empty), within `width` columns. When it
/// does not fit, the tag stays whole and the body is cut from its end at a word
/// boundary, marked "…" — the body is ordered most-important-first (name, readings,
/// rules, reasons, notes), so what goes is what matters least.
pub(super) fn fit_title(body: Vec<Span<'static>>, tag: &str, width: usize) -> Line<'static> {
    let tag = tag.trim();
    let tag_span = (!tag.is_empty()).then(|| Span::raw(format!("{tag} ")));
    let tag_w = tag_span.as_ref().map_or(0, Span::width);
    let body_w: usize = body.iter().map(Span::width).sum();
    if body_w + tag_w <= width {
        return Line::from(body.into_iter().chain(tag_span).collect::<Vec<_>>());
    }
    // "…" plus, before a tag, the space that separates them.
    let mark = if tag_span.is_some() { "… " } else { "…" };
    let Some(room) = width.checked_sub(tag_w + text_width(mark)) else {
        // Not even the tag and a mark fit: the tag alone, as much of it as fits.
        return Line::from(cut(&format!(" {tag} "), width));
    };
    let mut kept: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for s in body {
        let w = s.width();
        if used + w <= room {
            used += w;
            kept.push(s);
            continue;
        }
        let part = cut(&s.content, room - used);
        // Whole words only: a reading cut mid-number ("util 9…") would read as a value.
        let next_is_break = s.content[part.len()..].starts_with(' ');
        let part = if next_is_break {
            part
        } else {
            part.rfind(' ')
                .map(|i| part[..i].to_string())
                .unwrap_or_default()
        };
        kept.push(Span::styled(part, s.style));
        break;
    }
    // No trailing blanks before the mark, and no colour marker whose name was cut.
    while let Some(last) = kept.last_mut() {
        let trimmed = last.content.trim_end().to_string();
        if trimmed.is_empty() || trimmed == "■" || trimmed == "━" {
            kept.pop();
            continue;
        }
        last.content = trimmed.into();
        break;
    }
    if kept.is_empty() {
        kept.push(Span::raw(" "));
    }
    kept.push(Span::raw(mark));
    kept.extend(tag_span);
    Line::from(kept)
}

/// The bottom border: the longest caveat candidate that fits `width`, with the note
/// the top border could not keep right-aligned beside it when both fit. The caveat
/// outranks the note (it qualifies the numbers themselves); with no candidate fitting,
/// the shortest is drawn and the border cuts it.
pub(super) fn fit_bottom(
    candidates: &[Line<'static>],
    note: Option<&str>,
    width: usize,
) -> (Option<Line<'static>>, Option<Line<'static>>) {
    let note = note.map(|n| {
        Line::styled(format!(" {n} "), Style::default().fg(Color::DarkGray)).right_aligned()
    });
    let note_w = note.as_ref().map(|n| n.width() + 1);
    if let (Some(n), Some(nw)) = (&note, note_w) {
        if candidates.is_empty() && nw <= width + 1 {
            return (None, Some(n.clone()));
        }
        if let Some(c) = candidates.iter().find(|c| c.width() + nw <= width) {
            return (Some(c.clone()), Some(n.clone()));
        }
    }
    let left = candidates
        .iter()
        .find(|c| c.width() <= width)
        .or(candidates.last())
        .cloned();
    (left, None)
}
