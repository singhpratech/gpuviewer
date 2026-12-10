//! The terminal app's (`gpuviewer`'s) key map — ONE table, shared so it cannot drift:
//! the TUI's `?` overlay renders it, and the window app's keyboard-parity test derives
//! the TUI's keys from it (every one must be bound in the window app or named
//! terminal-only with a reason). A key added here without a window-app answer fails
//! that test, not a review.
//!
//! Exactly the keys the TUI's handlers implement (a planned key that never landed must
//! not be advertised; the TUI's `help_lists_every_bound_key` pins the list).

/// One titled group of `(keys, action)` rows.
pub struct Section {
    pub title: &'static str,
    pub rows: &'static [(&'static str, &'static str)],
}

/// The whole TUI key map, by mode.
pub const SECTIONS: &[Section] = &[
    Section {
        title: "Live",
        rows: &[
            ("q / Esc", "quit (Esc closes panels first)"),
            ("←→ a/d [ ]", "switch GPU"),
            ("0-9", "jump to GPU N (the tab chip)"),
            ("Tab ⇧Tab", "focus processes ⇄ story ⇄ info (▸)"),
            ("↑↓", "move in the focused pane"),
            ("o", "multi-GPU overview"),
            ("i", "device info panel (↑↓ scrolls it)"),
            ("p", "pause / resume collection"),
            ("w / s", "select a story event (any focus)"),
            ("Enter", "story: replay there; procs: detail"),
            ("e", "event detail + raw evidence"),
            ("r", "replay at the newest recording"),
            ("t", "timeline overview"),
            ("c", "chart style (braille / solid)"),
            ("v", "cycle chart panels"),
            ("F2 / C", "setup: columns & chart panels"),
            ("+ / -", "chart window narrower / wider"),
            ("f", "story filter: all/warnings+/facts"),
        ],
    },
    Section {
        title: "Overview (o)",
        rows: &[
            ("↑↓ w/s j/k", "select a GPU"),
            ("Enter", "open it on the dashboard"),
            ("o / Esc", "close (never quits)"),
            ("0-9", "jump to GPU N"),
        ],
    },
    Section {
        title: "Replay (10s rollups, 48h retention)",
        rows: &[
            ("Esc / r", "back to live (inert in `view`)"),
            ("←→ a/d", "scrub 10s"),
            ("PgUp/PgDn A/D", "scrub 5m"),
            ("Home/End g/G", "oldest / newest recorded"),
            ("[ ] 0-9", "switch GPU"),
            ("Tab ⇧Tab", "focus processes ⇄ story (▸)"),
            ("↑↓ w/s", "focused pane / story; Enter acts"),
            ("e", "event detail + raw evidence"),
            ("t", "timeline overview"),
            ("i / v", "info panel / chart panels"),
            ("F2 / C", "setup: columns & chart panels"),
            ("c / f", "chart style / story filter"),
            ("q", "quit"),
        ],
    },
    Section {
        title: "Timeline",
        rows: &[
            ("t / Esc", "back (live; replay in `view`)"),
            ("+ / -", "zoom in / out (1h … 7d)"),
            ("←→ a/d", "cursor one column"),
            ("PgUp/PgDn A/D", "cursor ten columns"),
            ("Home/End g/G", "window edges"),
            ("Enter", "drill into replay at the cursor"),
            ("Tab [ ] 0-9", "switch GPU (⇧Tab back; no panes)"),
            ("q", "quit"),
        ],
    },
    Section {
        title: "Processes (live & replay)",
        rows: &[
            ("↑↓ j/k", "select a process row (↑↓: focused)"),
            ("S", "cycle sort (11 columns, see title)"),
            ("R", "reverse sort (unknown stays last)"),
            ("T", "process tree by parent pid (live)"),
            ("K", "end YOUR selected/marked (confirm)"),
            ("K then m", "more: HUP USR1 USR2 STOP CONT"),
            ("m", "mark/unmark for one K (Esc clears)"),
            ("/", "filter; Enter keeps, Esc clears"),
            ("Space", "process detail (Esc closes)"),
            ("Enter (detail)", "replay from when it was first seen"),
            ("e (detail)", "its environment (yours; redacted)"),
            ("x", "processes that left the GPU (live)"),
            ("u", "all-GPUs combined list"),
            ("z", "table full width (every column)"),
        ],
    },
    Section {
        title: "Setup (F2 / C)",
        rows: &[
            ("↑↓ j/k", "move the cursor"),
            ("Space Enter", "show / hide (name always shows)"),
            ("[ ]", "move the row up / down"),
            ("Esc F2 C q", "close; saves to config.toml"),
        ],
    },
    Section {
        title: "Overlays & mouse",
        rows: &[
            ("? / Esc", "close this help (↑↓ scroll)"),
            ("Ctrl-C", "quit from anywhere"),
            ("click a tab", "select that GPU"),
            ("click a row", "select that event / process"),
            ("wheel", "scroll story / process list"),
            ("click strips", "move the timeline cursor"),
        ],
    },
];
