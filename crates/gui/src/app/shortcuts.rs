//! The shortcut table the `?` list renders (the same keys `on_key` handles — TUI parity),
//! and the small key helpers the handlers and tests share.

use super::*;

/// Every keyboard shortcut, as the `?` overlay lists them — keys first. Kept beside the
/// handlers ([`App::on_key`], [`shortcut`]) so the list cannot drift from what is bound.
pub const SHORTCUTS: &[(&str, &str)] = &[
    (
        "0 – 9  ·  [ ]",
        "select a GPU by its index · previous / next GPU",
    ),
    ("← →", "previous / next GPU (Live) · step 10 s (Replay)"),
    (
        "Shift+← →",
        "pan the chart earlier / later (also the timeline)",
    ),
    ("Tab", "focus processes ↔ events"),
    ("↑ ↓", "select in the focused pane"),
    (
        "j k  ·  w s",
        "select a process · select an event (any focus)",
    ),
    ("Enter", "open the process record / rewind to the event"),
    ("K", "end the selected process (y = SIGTERM, K = SIGKILL)"),
    (
        "+ −  ·  Ctrl+0",
        "zoom the chart · reset (also: wheel, drag, double-click)",
    ),
    ("t · r · o", "timeline · replay · all-GPUs overview"),
    ("Ctrl+1 · 2 · 3 · 4", "Live · Timeline · Replay · Report"),
    ("Ctrl+,  (Cmd+, on macOS)", "Settings"),
    ("Esc", "close / back / clear the filter"),
    ("?", "this list"),
    (
        "F1  ·  click the logo",
        "About gpuviewer: version, author, license, credits",
    ),
];

/// The next selection when moving `down` (or up) through `keys` from `cur`: the first
/// row when nothing (or something no longer listed) was selected, clamped at the ends.
pub fn step_sel<K: Clone + PartialEq>(keys: &[K], cur: Option<&K>, down: bool) -> Option<K> {
    if keys.is_empty() {
        return cur.cloned();
    }
    let i = cur.and_then(|c| keys.iter().position(|k| k == c));
    let next = match i {
        None => 0,
        Some(i) if down => (i + 1).min(keys.len() - 1),
        Some(i) => i.saturating_sub(1),
    };
    Some(keys[next].clone())
}

/// A notice's first letter in upper case (the toasts read as sentences).
pub(super) fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// A key press → its message: Ctrl+, (Cmd+, on macOS) is Settings; everything else goes
/// to [`App::on_key`].
pub(crate) fn shortcut(key: Key, modifiers: keyboard::Modifiers) -> Message {
    match &key {
        Key::Character(c) if modifiers.command() && c.as_str() == "," => {
            Message::Nav(Screen::Settings)
        }
        _ => Message::KeyWith(key, modifiers),
    }
}
