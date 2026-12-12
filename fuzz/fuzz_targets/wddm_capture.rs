//! `doctor --capture` files read back (`gpuviewer_core::wddm::capture`): the `pdh|` and
//! `adapter|`/`perf|` line formats a Windows hardware report attaches, which the any-OS
//! tests then replay through the real aggregation. A capture is untrusted text from
//! someone else's machine: never a panic, malformed lines are skipped, and the snapshot
//! keeps only what passed the live read's gates.
#![no_main]

use libfuzzer_sys::fuzz_target;

use gpuviewer_core::wddm::capture::{parse_adapters_text, parse_pdh_lines, snapshot_from_pdh_text};
use gpuviewer_core::wddm::pdh::STREAM_PATHS;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let items = parse_pdh_lines(&text);
    assert!(items.iter().all(|i| i.stream < STREAM_PATHS.len()));
    let snap = snapshot_from_pdh_text(&text);
    let kept = snap.engine_util.len()
        + snap.proc_dedicated.len()
        + snap.proc_shared.len()
        + snap.adapter_dedicated.len()
        + snap.adapter_shared.len();
    assert!(kept <= items.len(), "the snapshot invented {kept} > {} items", items.len());
    let adapters = parse_adapters_text(&text);
    std::hint::black_box(adapters.len());
});
