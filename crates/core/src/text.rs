//! Making untrusted strings safe to print on a terminal.
//!
//! Device names, event titles and process names reach plain-text output from sources the
//! user does not control: a shared `.gpvr` (made to be passed around), NVML's process
//! name, `/proc/<pid>/comm` of another local user's process. An ESC in any of them would
//! let that source drive the reader's terminal (retitle it, clear it, rewrite earlier
//! lines, or worse on terminals that honor OSC 52 clipboard writes). Every plain-text
//! writer (`report`, the human `--once` snapshot, `doctor`) passes its output through
//! here; the TUI is covered by ratatui dropping control characters, JSON by serde's
//! escaping.

use std::borrow::Cow;

/// Whether `c` must never reach a terminal: every C0/C1 control (ESC, BEL, CR, backspace,
/// …, DEL, U+0080–U+009F incl. the 8-bit CSI U+009B) and the Unicode bidi overrides and
/// isolates, which reorder what a reader sees without changing the bytes.
fn unsafe_char(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// `s` with every terminal-unsafe character (see [`unsafe_char`]) replaced by `�`
/// (U+FFFD) — line breaks and tabs included, so a single field can never break the line
/// it sits in. Borrowed when nothing needed replacing.
pub fn printable(s: &str) -> Cow<'_, str> {
    if !s.chars().any(unsafe_char) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        s.chars()
            .map(|c| if unsafe_char(c) { '\u{FFFD}' } else { c })
            .collect(),
    )
}

/// [`printable`] for a whole multi-line text: `\n` and `\t` are the writer's own layout
/// and stay; every other unsafe character becomes `�`.
pub fn printable_text(s: &str) -> Cow<'_, str> {
    let bad = |c: char| c != '\n' && c != '\t' && unsafe_char(c);
    if !s.chars().any(bad) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        s.chars()
            .map(|c| if bad(c) { '\u{FFFD}' } else { c })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_controls_never_survive() {
        let hostile = "GPU0 \u{1b}]0;PWNED\u{7}\u{1b}[2J\u{9b}31m\r\u{8}\u{7f}\u{202e}cba";
        for out in [printable(hostile), printable_text(hostile)] {
            assert!(!out.chars().any(unsafe_char), "{out:?}");
            assert!(out.contains("PWNED"), "the text itself stays readable");
        }
        assert_eq!(printable("a\nb\tc"), "a\u{FFFD}b\u{FFFD}c");
        assert_eq!(printable_text("a\nb\tc"), "a\nb\tc");
        assert!(matches!(printable("RTX 4090 · 52°C"), Cow::Borrowed(_)));
    }

    #[test]
    fn fuzz_never_emits_a_control() {
        let mut rng = crate::fuzz::Rng::new(0x7E47);
        for _ in 0..20_000 {
            let t = rng.text(64);
            assert!(!printable(&t).chars().any(unsafe_char));
            assert!(!printable_text(&t)
                .chars()
                .any(|c| c != '\n' && c != '\t' && unsafe_char(c)));
        }
    }
}
