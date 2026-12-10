//! NDJSON v1 lines as BOTH consumers decode them: the GUI's typed decoder
//! (`crates/gui/src/wire.rs`: frames, events, `report --json`) and the tray's loose fold
//! (`crates/tray/src/status.rs`: status, lock-refusal parsing, tooltip/icon rendering).
//!
//! gui and tray are binary crates, so their modules are compiled in here by path. The
//! tray's `crate::broadcast::Kind` is the only cross-module item they need: the shim
//! below mirrors it (a drifted shim fails this target's build, loudly).
#![no_main]
#![allow(dead_code)]

use libfuzzer_sys::fuzz_target;

#[path = "../../crates/gui/src/wire.rs"]
mod wire;

#[path = "../../crates/tray/src/status.rs"]
mod status;

mod broadcast {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Kind {
        Frame,
        Other,
        NotV1,
    }
}

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = wire::parse_report(&text);
    let mut st = status::Status::default();
    let mut stderr = Vec::new();
    for line in text.lines() {
        let _ = wire::parse_line(line);
        let _ = st.apply_parsed(status::parse_line(line).as_ref());
        let _ = status::locked_out_by(line);
        stderr.push(line.to_string());
    }
    let _ = status::not_recording_reason(&stderr);
    for now in [0, 1_000, u64::MAX] {
        let _ = status::icon_state(&st, now);
        let _ = status::body_lines(&st, now);
        let tip = status::tooltip_text(&st, now, Some(127));
        assert!(tip.chars().count() <= 127, "tooltip over its cap");
    }
    let _ = st.stale(u64::MAX);
});
