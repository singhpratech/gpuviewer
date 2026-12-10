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

/// A live app with one Intel iGPU that, like the real i915 run, reports no util and no
/// VRAM (with the causes the backend observed) — `n` frames, 1 s apart, ending at now.
pub(crate) fn igpu_app(n: u64) -> App {
    use gpuviewer_core::absence::cause;
    use gpuviewer_core::{DeviceId, DynamicSample};
    let mut app = App::with(Options::default(), Settings::default());
    let now = 10_000_000u64;
    app.fixed_now = Some(now);
    app.child = ChildState::Detached;
    for k in 0..n {
        let ts = now - (n - 1 - k) * 1000;
        let mut s = DynamicSample {
            ts_ms: ts,
            sm_clock_mhz: Some(350),
            ..Default::default()
        };
        s.note_absent("util_pct", cause::NEEDS_PRIVILEGE);
        for f in ["mem_used_bytes", "pcie_gen", "pcie_width"] {
            s.note_absent(f, cause::INTEGRATED);
        }
        for f in ["power_mw", "temp_c", "fan_pct", "fan_rpm"] {
            s.note_absent(f, cause::INTEGRATED);
        }
        let _ = app.update(frame_msg(crate::wire::Frame {
            ts_ms: ts,
            devices: vec![crate::wire::WireDevice {
                id: DeviceId("0000:00:02.0".into()),
                name: "Intel UHD Graphics 620".into(),
                mem_total_bytes: None,
                sample: Some(s),
                processes: Some(Vec::new()),
                info: Some(crate::wire::DeviceInfo {
                    vendor: Some("intel".into()),
                    backend: Some("intel".into()),
                    ..Default::default()
                }),
            }],
            host: None,
            cadence_ms: Some(1000),
        }));
    }
    app
}

/// Cycle-2 grading (real i915): the hero said "Nothing recorded in this window" for a
/// device recorded for minutes that simply reports no util/VRAM; the PCIe chip said
/// "max not reported" for an on-die GPU, and its tooltip read "No the PCIe link
/// reading". The empty note now gives the observed reasons; the chip says n/a.
#[test]
fn a_gpu_that_reports_nothing_says_why_not_unrecorded() {
    use crate::app::Metric;
    use crate::view::dashboard::{hero_empty_note, live};
    let mut app = igpu_app(120);
    let d = live(&app);
    assert!(d.recorded, "two minutes of frames are in the window");
    // Util + VRAM only (the clock IS reported; hide the rest).
    for m in [Metric::Power, Metric::Temp, Metric::Clock, Metric::Fan] {
        let _ = app.update(Message::ToggleSeries(m));
    }
    let note = hero_empty_note(&app, &live(&app), false);
    assert!(!note.contains("Nothing recorded"), "{note}");
    assert!(note.contains("fdinfo"), "the util cause: {note}");
    assert!(note.contains("no VRAM"), "the VRAM cause: {note}");
    // One series shown: its reason alone.
    let _ = app.update(Message::ToggleSeries(Metric::Vram));
    let note = hero_empty_note(&app, &live(&app), false);
    assert!(note.starts_with("No utilization reading:"), "{note}");
    // The PCIe chip on an on-die GPU.
    let pcie = d.readings.iter().find(|r| r.label == "PCIe").unwrap();
    assert!(pcie.sub.contains("n/a: integrated"), "{}", pcie.sub);
    assert!(!pcie.sub.contains("max not reported"), "{}", pcie.sub);
    for r in d.readings.iter().chain(&d.details) {
        assert!(!r.why.contains("No the "), "grammar: {}", r.why);
    }
    assert!(
        pcie.why.starts_with("No PCIe link reading: integrated GPU"),
        "{}",
        pcie.why
    );
}

/// A window with no frame at all still says "Nothing recorded".
#[test]
fn an_unrecorded_window_still_says_nothing_recorded() {
    use crate::view::dashboard::{hero_empty_note, live};
    let mut app = igpu_app(3);
    // Pan an hour back, before the first frame (no db: nothing recorded there).
    let _ = app.update(Message::Chart(crate::chart::Gesture::Pan(-3_600_000)));
    let d = live(&app);
    assert!(!d.recorded);
    assert_eq!(
        hero_empty_note(&app, &d, false),
        "Nothing recorded in this window"
    );
}

/// `(x, y, w, h)` of the first text exactly `needle` on screen.
pub(crate) fn text_bounds(
    sim: &mut iced_test::Simulator<'_, Message>,
    needle: &str,
) -> Option<iced::Rectangle> {
    use iced_test::selector::Candidate;
    let n = needle.to_string();
    sim.find(move |c: Candidate<'_>| match c {
        Candidate::Text {
            content, bounds, ..
        } if content == n.as_str() => Some(bounds),
        _ => None,
    })
    .ok()
}

/// Cycle-2 grading: the end-process confirm was as wide as the window (a Fill spacer in
/// its wrapping button row defeated `max_width`), its content in the left ~520 px and
/// "Cancel" alone on a line above the signals. It is now a centred 520 px dialog with
/// Cancel on the signals' row — and still fits a 320 px window.
#[test]
fn the_end_process_confirm_is_a_centred_dialog() {
    use crate::view::procs::{confirm_width, signal_items, signal_words, CONFIRM_W};
    use gpuviewer_core::proc_signal::Sig;
    for (w, h) in [(1440.0f32, 980.0f32), (320.0, 240.0)] {
        let mut app = fresh_app();
        app.win_w = w;
        app.kill = Some(crate::app::KillAsk {
            key: crate::ledger::ProcKey {
                dev: gpuviewer_core::DeviceId("0000:01:00.0".into()),
                pid: 4242,
                first_seen_ms: 1,
            },
            pid: 4242,
            name: "python".into(),
            user: Some("alice".into()),
            start_ms: Some(1),
            sig: Sig::Term,
        });
        let mut sim = crate::snapshots::simulator((w, h), crate::view::view(&app));
        let title = text_bounds(&mut sim, "End this process?").expect("the title");
        let cancel = text_bounds(&mut sim, "Cancel").expect("Cancel");
        let dw = confirm_width(w);
        // Centred: the content starts where a centred `dw` box would (± the padding).
        let left = (w - dw) / 2.0;
        assert!(
            (title.x - left).abs() <= 24.0,
            "{w}: the dialog is centred (title at {}, box from {left})",
            title.x
        );
        if w > 1000.0 {
            assert_eq!(dw, CONFIRM_W);
            // Cancel shares the signals' row.
            let (_, sig) = signal_items()[0];
            let b = text_bounds(&mut sim, signal_words(sig).2).expect("a signal button");
            assert!(
                (b.y - cancel.y).abs() < 2.0,
                "Cancel ({}) on the signals' row ({})",
                cancel.y,
                b.y
            );
            assert!(cancel.x < b.x, "Cancel first");
        }
        assert!(
            cancel.x + cancel.width <= left + dw + 1.0,
            "inside the dialog"
        );
    }
}
