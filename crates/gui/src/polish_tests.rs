//! Cycle-2 grading regressions for the GUI (row 2): history that loads with the first
//! frame, honest empty states on a GPU that reports nothing, dialog geometry, the live
//! feed agreeing with the chart's event count, gestures on every chart, and the layout
//! giving the freed room back to the hero.

use crate::app::{App, ChildState, Message, Screen};
use crate::cli::Options;
use crate::settings::Settings;
use crate::snapshots::{fixture, last_frame};

/// An app over the fixture's recording that has received NO frames yet.
fn fresh_app() -> App {
    let f = fixture();
    let opts = Options {
        mock: true,
        db: Some(f.db.clone()),
        ..Default::default()
    };
    let mut app = App::with(opts, Settings::default());
    app.fixed_now = Some(f.t_end + 400);
    app.child = ChildState::Detached;
    app
}

fn frame_msg(fr: crate::wire::Frame) -> Message {
    Message::Feed(crate::procs::Feed::Line(crate::wire::Line::Frame(
        Box::new(fr),
    )))
}

/// Cycle-2 grading: for ~10 s after launch recorded history was hatched "not recorded":
/// the periodic poll ran before the first frame (no devices → no load) and retried only
/// 10 s later. The first frame must load the recording behind the window.
#[test]
fn the_first_frame_loads_the_recorded_history() {
    let mut app = fresh_app();
    // The heartbeat before any frame: the poll runs and finds no device.
    let _ = app.update(Message::Heartbeat);
    assert!(app.range_cache.dev.is_none());
    let _ = app.update(frame_msg(last_frame()));
    assert_eq!(app.screen, Screen::Live);
    let dev = app.model.devices[0].id.clone();
    assert_eq!(app.range_cache.dev.as_ref(), Some(&dev), "loaded at once");
    assert!(
        !app.range_cache.rows.is_empty(),
        "the 15m window reaches into the recording"
    );
    let d = crate::view::dashboard::live(&app);
    let hatched: u64 = d.holes.iter().map(|(a, b)| b - a).sum();
    assert!(
        hatched < (d.t1 - d.t0) / 4,
        "recorded time is not hatched: {hatched} ms of {}",
        d.t1 - d.t0
    );
}

/// Until the recording is read, time before the live buffer is unknown — it is not
/// hatched as "not recorded", and the source note says history is loading.
#[test]
fn unread_history_is_loading_not_unrecorded() {
    let mut app = fresh_app();
    let _ = app.update(frame_msg(last_frame()));
    // Forget the load, as on a device whose rows were not read yet.
    app.range_cache = Default::default();
    let d = crate::view::dashboard::live(&app);
    assert!(
        d.holes
            .iter()
            .all(|&(a, _)| a >= app.model.devices[0].series[0].ts_ms),
        "no hatching before the live buffer while loading: {:?}",
        d.holes
    );
    assert!(
        d.source_note.contains("loading history"),
        "{}",
        d.source_note
    );
}
