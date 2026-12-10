//! Cycle-3 grading regressions for the GUI (row 2): honest timeline/report empty states
//! on a GPU that was recorded but reports nothing, and the layout/interaction fixes that
//! came from real screenshots.

use gpuviewer_core::DeviceId;
use gpuviewer_history::SampleRollup;

use crate::app::Screen;
use crate::polish_tests::igpu_app;
use crate::snapshots::{has_text, simulator, SNAP_SIZE};
use crate::view;

/// A 10 s rollup in which the GPU reported nothing but its clock (the real i915 case:
/// 24 rows in an hour, util and VRAM all NULL).
pub(crate) fn null_row(dev: &DeviceId, bucket_ms: u64) -> SampleRollup {
    SampleRollup {
        device_id: dev.clone(),
        bucket_ms,
        n: 10,
        util_min: None,
        util_avg: None,
        util_max: None,
        mem_avg: None,
        mem_max: None,
        power_avg_mw: None,
        power_max_mw: None,
        temp_avg_c: None,
        temp_max_c: None,
        fan_max_pct: None,
        sm_clock_min: Some(350),
        sm_clock_avg: Some(350),
        sm_clock_max: Some(350),
        throttle_n: 0,
        throttle_thermal_n: 0,
        throttle_power_n: 0,
        throttle_hw_n: 0,
        throttle_observed_n: 0,
        extra: Default::default(),
    }
}

/// The timeline strip said "Nothing recorded for this GPU in this window" over 24 rows
/// of the real i915 iGPU (the strip unhatched = recorded). Rows without util/VRAM are
/// "recorded, but reported nothing", with the live backend's observed cause.
#[test]
fn a_recorded_strip_without_readings_is_not_called_unrecorded() {
    let app = igpu_app(30);
    let dev = app.model.devices[0].id.clone();
    assert_eq!(
        view::timeline::strip_note(&app, &dev, &[]),
        "Nothing recorded for this GPU in this window"
    );
    let rows: Vec<SampleRollup> = (0..24).map(|k| null_row(&dev, k * 10_000)).collect();
    let note = view::timeline::strip_note(&app, &dev, &rows);
    assert!(!note.contains("Nothing recorded"), "{note}");
    assert!(
        note.starts_with("Recorded, but this GPU reported no utilization or memory use"),
        "{note}"
    );
    assert!(note.contains("No utilization reading:"), "{note}");
    assert!(note.contains("fdinfo"), "the observed util cause: {note}");
    assert!(note.contains("No memory use reading:"), "{note}");
    // A GPU recorded earlier but not present now: no invented cause.
    let gone = DeviceId("0000:09:00.0".into());
    let note = view::timeline::strip_note(&app, &gone, &[null_row(&gone, 0)]);
    assert_eq!(
        note,
        "Recorded, but this GPU reported no utilization or memory use here"
    );
}

/// The report card of such a GPU says the same instead of a column of bare "—".
#[test]
fn a_report_card_without_readings_says_recorded_but_unreported() {
    let mut app = igpu_app(3);
    let r = r#"{"v":1,"type":"report","from_ms":1,"to_ms":2,"devices":[
        {"id":"0000:00:02.0","name":"Intel UHD Graphics 620","has_samples":true,
         "util_avg_pct":null,"util_max_pct":null,"temp_max_c":null,"mem_max_bytes":null,
         "throttle_buckets":null},
        {"id":"0000:01:00.0","name":"Busy GPU","has_samples":true,
         "util_avg_pct":50.0,"util_max_pct":90.0,"temp_max_c":60.0,"mem_max_bytes":1024,
         "throttle_buckets":0}],"events":[]}"#;
    let rep = crate::wire::parse_report(&r.replace('\n', "")).unwrap();
    app.report.result = Some(Ok(rep));
    app.report.loaded_ms = app.now();
    app.screen = Screen::Report;
    let mut sim = simulator(SNAP_SIZE, view::view(&app));
    let n = crate::polish_tests::texts(&mut sim)
        .iter()
        .filter(|(c, _)| c == view::report::REPORTED_NOTHING)
        .count();
    assert_eq!(n, 1, "only the GPU that reported nothing carries the note");
    assert!(!has_text(&mut sim, "Nothing recorded for this GPU"));
}
