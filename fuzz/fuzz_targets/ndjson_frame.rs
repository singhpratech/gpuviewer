//! NDJSON v1 lines as BOTH consumers decode them: the GUI's typed decoder
//! (`gpuviewer_core::wire`: frames, events, `report --json`) and the tray's loose fold
//! (`gpuviewer_ipc::status`: status, lock-refusal parsing, tooltip/icon rendering).
#![no_main]

use libfuzzer_sys::fuzz_target;

use gpuviewer_core::wire;
use gpuviewer_ipc::status;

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
