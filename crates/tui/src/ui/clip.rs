//! Fitting one line of text to the columns it has. Ratatui clips a line at its area's
//! edge mid-character-run, so a status line ending "… ollama (pid 7777)" at 80 columns
//! read "ollama (pid 777" — a WRONG number with no sign anything was cut (checklist
//! 1.5/5.3). Every single-line text whose length depends on data goes through here:
//! cuts fall between whole words, a cut is marked "…", and a word is never split where
//! that would leave part of a number on screen.
//!
//! Three shapes: [`fit_str`] / [`fit_spans`] cut one string (styled spans) from its end;
//! [`pick`] takes the first of several pre-worded forms that fits (long → short, each a
//! complete sentence on its own); [`fit_parts`] builds a title from parts in priority
//! order, shortening the least important first, then dropping it (marked "…").

use ratatui::style::Style;
use ratatui::text::{Line, Span};

/// The cut marker.
pub(crate) const ELLIPSIS: &str = "…";

/// Display width of `s` in terminal columns.
pub(crate) fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// The longest prefix of `s` that fits `cols` columns (no word rule — see [`cut_word`]).
fn cut_cols(s: &str, cols: usize) -> &str {
    let mut w = 0;
    let mut buf = [0u8; 4];
    for (i, c) in s.char_indices() {
        let cw = width(c.encode_utf8(&mut buf));
        if w + cw > cols {
            return &s[..i];
        }
        w += cw;
    }
    s
}

/// Separators a cut line must not end on (they promise something after them).
fn trim_dangling(s: &str) -> &str {
    let mut t = s.trim_end();
    loop {
        let before = t;
        for sep in [
            "·", "—", "–", "-", ":", ",", ";", "(", "[", "/", "→", "=", "@",
        ] {
            if let Some(rest) = t.strip_suffix(sep) {
                t = rest.trim_end();
            }
        }
        if t == before {
            return t;
        }
    }
}

/// A unit word that belongs to the number before it ("~6 min", "420 MiB"): a cut must
/// not separate them — "full in ~6…" reads as a count of something unsaid.
fn is_unit(word: &str) -> bool {
    let w = word.trim_end_matches([')', ',', ';', '.', ':']);
    const UNITS: [&str; 22] = [
        "s", "ms", "min", "h", "d", "B", "KiB", "MiB", "GiB", "TiB", "kB", "MB", "GB", "W", "mW",
        "Wh", "MHz", "GHz", "°C", "%", "rpm", "x",
    ];
    UNITS.contains(&w) || w.starts_with("MiB/") || w.starts_with("GiB/") || w.starts_with("KiB/")
}

/// The longest prefix of `s` within `cols` columns that ends between whole words — and
/// not between a number and its unit. When even the first word does not fit, a
/// character cut — but never of a word holding a number: "ollama (pid 777" says 777.
fn cut_word(s: &str, cols: usize) -> &str {
    let part = cut_cols(s, cols);
    if part.len() == s.len() {
        return s;
    }
    let mut end = if s[part.len()..].starts_with(' ') {
        part.len()
    } else {
        match part.rfind(' ') {
            Some(i) => i,
            // One word wider than the room: a character cut, unless the word holds a
            // number — then all of it goes ("86°" of "86°C" is a number without its
            // unit, "777" of "7777" a different number).
            None if part.chars().any(|c| c.is_ascii_digit()) => return "",
            None => return part,
        }
    };
    // A number whose unit is the next word goes with it.
    loop {
        let kept = s[..end].trim_end();
        let next = s[end..].split_whitespace().next().unwrap_or("");
        let last_start = kept.rfind(' ').map_or(0, |i| i + 1);
        let last = &kept[last_start..];
        if last.chars().any(|c| c.is_ascii_digit()) && is_unit(next) && last_start > 0 {
            end = last_start - 1;
            continue;
        }
        return &s[..end];
    }
}

/// `s` within `cols` columns: whole, or cut between whole words and marked "…".
pub(crate) fn fit_str(s: &str, cols: usize) -> String {
    if width(s) <= cols {
        return s.to_string();
    }
    let Some(room) = cols.checked_sub(width(ELLIPSIS)) else {
        return String::new();
    };
    let kept = trim_dangling(cut_word(s, room));
    if kept.is_empty() {
        return ELLIPSIS.to_string();
    }
    format!("{kept}{ELLIPSIS}")
}

/// A name or command line within `cols` columns: cut at any character (an identifier,
/// not a sentence — "python train.p…" says more than "python…"), marked "…", and never
/// ending on part of a number ("--batch 10…" for 1024 drops the "10").
pub(crate) fn fit_name(s: &str, cols: usize) -> String {
    if width(s) <= cols {
        return s.to_string();
    }
    let Some(room) = cols.checked_sub(width(ELLIPSIS)) else {
        return String::new();
    };
    let part = cut_cols(s, room);
    let part = if s[part.len()..].starts_with(|c: char| c.is_ascii_digit()) {
        part.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
    } else {
        part
    };
    format!("{}{ELLIPSIS}", part.trim_end())
}

/// [`fit_str`] over styled spans: the cut keeps each kept span's style, and the "…"
/// takes the style of the span it cut (`mark_style` when the cut fell between spans).
/// A word that runs across a span boundary ("(pid " + "7777)") is one word.
pub(crate) fn fit_spans(
    spans: Vec<Span<'static>>,
    cols: usize,
    mark_style: Style,
) -> Line<'static> {
    let total: usize = spans.iter().map(Span::width).sum();
    if total <= cols {
        return Line::from(spans);
    }
    let room = cols.saturating_sub(width(ELLIPSIS));
    // Cut the concatenation, then map the kept byte length back onto the spans.
    let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
    let kept_len = trim_dangling(cut_word(&text, room)).len();
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut at = 0;
    let mut last_style = mark_style;
    for s in spans {
        if at >= kept_len {
            break;
        }
        let len = s.content.len();
        let take = (kept_len - at).min(len);
        last_style = s.style;
        if take == len {
            out.push(s);
        } else {
            out.push(Span::styled(s.content[..take].to_string(), s.style));
        }
        at += len;
    }
    if cols >= width(ELLIPSIS) {
        out.push(Span::styled(ELLIPSIS, last_style));
    }
    Line::from(out)
}

/// The first of `forms` (longest/most complete first) that fits `cols`; the last one
/// cut by [`fit_str`] when none does.
pub(crate) fn pick(forms: &[String], cols: usize) -> String {
    forms
        .iter()
        .find(|f| width(f) <= cols)
        .cloned()
        .unwrap_or_else(|| forms.last().map(|f| fit_str(f, cols)).unwrap_or_default())
}

/// One part of a [`fit_parts`] title: its wordings, full first (a single-wording part is
/// never dropped short of the final cut). A part whose last wording is empty may be
/// dropped entirely.
#[derive(Clone, Debug)]
pub(crate) struct Part(pub(crate) Vec<String>);

impl Part {
    /// A part with `forms` (full first) that may finally be dropped.
    pub(crate) fn droppable(forms: impl IntoIterator<Item = String>) -> Self {
        let mut v: Vec<String> = forms.into_iter().collect();
        v.push(String::new());
        Part(v)
    }
}

/// A title from `parts` — PRIORITY order, most important first, joined by `sep` — within
/// `cols` columns. When the whole does not fit, the least important part takes its next
/// shorter wording, then the next least important, and so on; only when every part is
/// at its shortest wording do droppable parts go, least important first, and the title
/// then ends in "…" so the loss is visible. A title still too wide is cut by [`fit_str`].
pub(crate) fn fit_parts(parts: &[Part], sep: &str, cols: usize) -> String {
    let mut at: Vec<usize> = vec![0; parts.len()];
    let build = |at: &[usize]| -> (String, bool) {
        let mut dropped = false;
        let mut words: Vec<&str> = Vec::new();
        for (p, &i) in parts.iter().zip(at) {
            let w = p.0[i].as_str();
            if w.is_empty() {
                dropped = true;
            } else {
                words.push(w);
            }
        }
        let mut s = words.join(sep);
        if dropped {
            s.push_str(ELLIPSIS);
        }
        (s, dropped)
    };
    // Phase 1: shorten (never to empty), least important first, one step at a time.
    // Phase 2: drop the droppable ones, least important first.
    loop {
        let (s, _) = build(&at);
        if width(&s) <= cols {
            return s;
        }
        let shorten = (0..parts.len()).rev().find(|&p| {
            let next = at[p] + 1;
            next < parts[p].0.len() && !parts[p].0[next].is_empty()
        });
        let step = shorten.or_else(|| {
            (0..parts.len()).rev().find(|&p| {
                let next = at[p] + 1;
                next < parts[p].0.len() && parts[p].0[next].is_empty()
            })
        });
        match step {
            Some(p) => at[p] += 1,
            None => return fit_str(&s, cols),
        }
    }
}

/// `s` word-wrapped into lines of at most `cols` columns (a word longer than a line is
/// cut by [`fit_str`]) — for prose that must be read whole, like an empty feed's
/// explanation.
pub(crate) fn wrap_words(s: &str, cols: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut line = String::new();
    for word in s.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if width(&candidate) <= cols {
            line = candidate;
            continue;
        }
        if !line.is_empty() {
            out.push(std::mem::take(&mut line));
        }
        line = if width(word) <= cols {
            word.to_string()
        } else {
            fit_str(word, cols)
        };
    }
    if !line.is_empty() {
        out.push(line);
    }
    out
}

/// Whether `text` ends in a cut number: a digit run directly at the end with a "…"
/// after it, or the visible text ending in digits where the full text continued them.
/// Test helper for the "never mid-number" rule.
#[cfg(test)]
pub(crate) fn cuts_a_number(shown: &str, full: &str) -> bool {
    let shown = shown
        .trim_end()
        .trim_end_matches(ELLIPSIS)
        .trim_end_matches('│');
    let shown = shown.trim_end();
    // Every maximal digit run on screen must appear as a WHOLE run in the full text.
    let runs = |s: &str| -> Vec<String> {
        s.split(|c: char| !c.is_ascii_digit())
            .filter(|r| !r.is_empty())
            .map(str::to_string)
            .collect()
    };
    let full_runs = runs(full);
    // The LAST run on screen is the one a cut can shorten.
    match runs(shown).last() {
        Some(last) if shown.ends_with(last.as_str()) => !full_runs.contains(last),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_str_cuts_between_words_and_marks_it() {
        let s = "cursor 10:53:17 · nearest 10:53:05 · ollama (pid 7777) attached";
        for cols in 0..=s.chars().count() + 2 {
            let got = fit_str(s, cols);
            assert!(width(&got) <= cols, "{cols}: {got:?}");
            if got != s {
                assert!(got.is_empty() || got.ends_with(ELLIPSIS), "{cols}: {got:?}");
            }
            assert!(
                !got.contains("pid 777…") && !got.contains("(pid 7…"),
                "{got:?}"
            );
            assert!(!cuts_a_number(&got, s), "{cols}: {got:?}");
            let body = got.trim_end_matches(ELLIPSIS);
            assert!(s.starts_with(body), "{cols}: a prefix, {got:?}");
            assert!(
                !body.ends_with(' ') && !body.ends_with('·'),
                "{cols}: {got:?}"
            );
        }
        assert_eq!(fit_str("ollama (pid 7777)", 16), "ollama (pid…");
        assert_eq!(
            fit_str("1789MHz", 5),
            "…",
            "a lone number is never shown cut"
        );
        assert_eq!(fit_str("abcdefgh", 5), "abcd…");
        // A number keeps its unit, or both go.
        assert_eq!(
            fit_str("likely full in ~6 min (largest holder)", 20),
            "likely full in…"
        );
        assert_eq!(fit_str("vram 420 MiB used", 12), "vram…");
    }

    #[test]
    fn fit_name_cuts_anywhere_but_inside_a_number() {
        assert_eq!(fit_name("python train.py", 20), "python train.py");
        assert_eq!(fit_name("python train.py --cfg big", 14), "python train.…");
        assert_eq!(fit_name("run --batch 1024", 15), "run --batch…");
        assert_eq!(fit_name("llama-7b", 5), "llam…");
        for cols in 0..30 {
            let got = fit_name("worker --rank 12345 --port 29500", cols);
            assert!(width(&got) <= cols, "{cols}: {got}");
            assert!(
                !cuts_a_number(&got, "worker --rank 12345 --port 29500"),
                "{cols}: {got}"
            );
        }
    }

    #[test]
    fn fit_spans_keeps_styles_and_word_rule() {
        let red = Style::default().fg(ratatui::style::Color::Red);
        let spans = vec![
            Span::raw("12:00:00 "),
            Span::styled("ollama (pid ", red),
            Span::styled("7777) attached", red),
        ];
        let full = "12:00:00 ollama (pid 7777) attached";
        for cols in 0..40 {
            let l = fit_spans(spans.clone(), cols, Style::default());
            let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            assert!(l.width() <= cols.max(1), "{cols}: {t:?}");
            assert!(!cuts_a_number(&t, full), "{cols}: {t:?}");
        }
        let l = fit_spans(spans, 24, Style::default());
        let t: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(t, "12:00:00 ollama (pid…");
        assert_eq!(
            l.spans.last().unwrap().style,
            red,
            "the mark takes the cut span's style"
        );
    }

    #[test]
    fn fit_parts_shortens_least_important_first_then_drops() {
        let parts = [
            Part(vec!["procs".to_string()]),
            Part::droppable(["filter \"xorg\"".to_string(), "/xorg".to_string()]),
            Part::droppable(["all GPUs".to_string()]),
            Part::droppable([
                "+9 cols hidden (z widens)".to_string(),
                "+9 cols".to_string(),
            ]),
        ];
        assert_eq!(
            fit_parts(&parts, " · ", 200),
            "procs · filter \"xorg\" · all GPUs · +9 cols hidden (z widens)"
        );
        assert_eq!(
            fit_parts(&parts, " · ", 42),
            "procs · filter \"xorg\" · all GPUs · +9 cols"
        );
        assert_eq!(fit_parts(&parts, " · ", 30), "procs · /xorg · all GPUs…");
        assert_eq!(fit_parts(&parts, " · ", 14), "procs · /xorg…");
    }

    #[test]
    fn wrap_words_never_exceeds_and_keeps_every_word() {
        let s = "no events yet — throttling, VRAM pressure, process starts/exits and stalls";
        for cols in 13..60 {
            let lines = wrap_words(s, cols);
            assert!(lines.iter().all(|l| width(l) <= cols), "{cols}: {lines:?}");
            assert_eq!(lines.join(" "), s, "{cols}");
        }
    }

    #[test]
    fn cuts_a_number_detects_partial_runs() {
        assert!(cuts_a_number("ollama (pid 777", "ollama (pid 7777)"));
        assert!(!cuts_a_number("ollama (pid…", "ollama (pid 7777)"));
        assert!(!cuts_a_number("ollama (pid 7777)", "ollama (pid 7777)"));
    }
}
