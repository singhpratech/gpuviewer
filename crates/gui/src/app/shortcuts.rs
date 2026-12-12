//! The shortcut table the `?` list renders (the same keys `on_key` handles — TUI parity),
//! and the small key helpers the handlers and tests share.

use super::*;

/// The `K` entry in this OS's terms: the confirm's answers (`Sig::from_key`) and, off
/// Windows, where the other signals are.
#[cfg(not(windows))]
pub const K_ENTRY: (&str, &str) = (
    "K",
    "end the selected process (i = SIGINT, y = SIGTERM, K = SIGKILL; right-click: more signals)",
);
#[cfg(windows)]
pub const K_ENTRY: (&str, &str) = (
    "K",
    "end the selected process (y or K = TerminateProcess; Windows has no graceful stop)",
);

/// The TUI keys the window app does not bind, each with the reason. The parity test
/// derives every TUI key from the TUI's own key map (`gpuviewer_ipc::tui_keys`) and
/// checks each is bound in [`SHORTCUTS`] or named here.
pub const TUI_ONLY: &[(&str, &str)] = &[
    (
        "T",
        "parent/child tree: the GUI's table is flat (sort by any column instead)",
    ),
    (
        "m",
        "multi-select for one K: the GUI acts on one process at a time",
    ),
    (
        "!",
        "send a signal (HUP, USR1, USR2, STOP, CONT): the GUI offers them on a process's right-click menu",
    ),
    (
        "c · v",
        "chart style / panel set: the GUI's chart chips choose the series",
    ),
    (
        "F2 · C",
        "column setup: the GUI's process table has fixed columns that fit its width",
    ),
    (
        "z",
        "full-width table: the GUI table keeps every column, stacking over the events when narrow",
    ),
    (
        "Ctrl-C",
        "quit from anywhere: in the GUI, q or the window's close button",
    ),
];

/// Every keyboard shortcut, as the `?` overlay lists them — keys first. Kept beside the
/// handlers ([`App::on_key`], [`shortcut`]) so the list cannot drift from what is bound.
pub const SHORTCUTS: &[(&str, &str)] = &[
    (
        "0 – 9  ·  [ ]",
        "select a GPU by its index · previous / next GPU",
    ),
    (
        "← →  ·  a d",
        "previous / next GPU (Live) · step 10 s (Replay) · move the cursor (Timeline)",
    ),
    (
        "PgUp PgDn  ·  A D",
        "step 5 min (Replay) · move the cursor ten steps (Timeline)",
    ),
    (
        "Home End  ·  g G",
        "oldest / newest recorded (Replay) · window edges (Timeline)",
    ),
    (
        "Shift+← →",
        "pan the chart earlier / later (also the timeline)",
    ),
    ("Tab  ·  ⇧Tab", "focus processes ↔ events"),
    ("↑ ↓", "select in the focused pane"),
    (
        "j k  ·  w s",
        "select a process · select an event (any focus)",
    ),
    (
        "Enter",
        "open the process record / rewind to the event · replay at the cursor (Timeline)",
    ),
    ("Space", "open the selected process's record"),
    (
        "Enter (record)",
        "rewind to when the process was first seen",
    ),
    (
        "e (record)",
        "the process's environment (yours, running; secrets shown as ***)",
    ),
    ("/", "filter the processes (Esc clears)"),
    ("S  ·  R", "sort by the next column · reverse the order"),
    ("x  ·  u", "exited processes · every GPU's processes (Live)"),
    ("f", "event filter: all → warnings → facts"),
    ("e  ·  i", "the selected event in full · the GPU's facts"),
    ("p", "hold the live chart where it is · follow now"),
    K_ENTRY,
    (
        "+ −  ·  Ctrl+0",
        "zoom the chart (Live keeps following now) · reset (also: Ctrl+wheel, drag, \
         double-click)",
    ),
    (
        "t · r · o",
        "timeline · replay (r again: back to live) · all-GPUs overview",
    ),
    ("Ctrl+1 · 2 · 3 · 4", "Live · Timeline · Replay · Report"),
    ("Ctrl+,  (Cmd+, on macOS)", "Settings"),
    ("Esc", "close / back / clear the filter"),
    ("q", "close the window, like its close button"),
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

/// A raw keyboard event → its message (the `keyboard::listen` filter). Only presses act.
pub(crate) fn key_message(e: keyboard::Event) -> Option<Message> {
    match e {
        keyboard::Event::KeyPressed {
            key,
            modified_key,
            modifiers,
            ..
        } => Some(shortcut(typed_key(key, modified_key, modifiers), modifiers)),
        _ => None,
    }
}

/// The key a binding matches. iced (via winit's `key_without_modifiers`) reports `key`
/// WITHOUT Shift: Shift+/ arrives as `/`, Shift+S as `s`. Characters are therefore
/// matched on `modified_key` — the symbol the user typed (`?`, `S`, `K`, `R`) — while
/// Ctrl/Cmd shortcuts keep the plain key (Ctrl+1, Ctrl+,) and named keys (arrows, Enter,
/// Esc) never change.
pub(crate) fn typed_key(key: Key, modified_key: Key, modifiers: keyboard::Modifiers) -> Key {
    if modifiers.command() {
        return key;
    }
    match (&key, modified_key) {
        (Key::Character(_), typed @ Key::Character(_)) => typed,
        _ => key,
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
