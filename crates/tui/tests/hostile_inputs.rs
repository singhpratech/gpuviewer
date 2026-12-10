//! Break-it suite for untrusted INPUT reaching plain-text output and the file-type checks
//! of every read path: a `.gpvr` is made to be shared, so whatever it holds must never
//! drive the reader's terminal, and a path that is not a regular file must be refused
//! with one clear line instead of hanging the process.

use gpuviewer_core::{now_ms, Confidence, DeviceId, Event, EventKind, Severity, Vendor};
use gpuviewer_history::{DataSource, SqliteStore, Tier};

#[path = "common/cli.rs"]
mod cli;
use cli::{bin_hermetic, scratch_dir};

fn rollup(dev: &DeviceId, bucket_ms: u64) -> gpuviewer_history::SampleRollup {
    gpuviewer_history::SampleRollup {
        device_id: dev.clone(),
        bucket_ms,
        n: 10,
        util_min: Some(10.0),
        util_avg: Some(50.0),
        util_max: Some(90.0),
        mem_avg: Some(4 << 30),
        mem_max: Some(5 << 30),
        power_avg_mw: Some(150_000),
        power_max_mw: Some(200_000),
        temp_avg_c: Some(60.0),
        temp_max_c: Some(70.0),
        fan_max_pct: Some(55.0),
        sm_clock_min: Some(1200),
        sm_clock_avg: Some(1500),
        sm_clock_max: Some(1800),
        throttle_n: 0,
        throttle_observed_n: 10,
        extra: Default::default(),
        throttle_thermal_n: 0,
        throttle_power_n: 0,
        throttle_hw_n: 0,
    }
}

/// A hostile `.gpvr`: an OSC 0 title-set + BEL + clear-screen in an event title, an SGR
/// in the device name, an 8-bit CSI and a bidi override. `report` used to write both raw
/// to stdout (verified with `od -c`: two lines carrying 0x1b).
#[test]
fn report_never_writes_terminal_controls_from_a_hostile_gpvr() {
    let dir = scratch_dir("hostile-report");
    let db = dir.join("evil.gpvr");
    let dev = DeviceId("0000:01:00.0".into());
    let now = now_ms();
    {
        let (mut store, _) = SqliteStore::open_recording(&db, DataSource::Real).unwrap();
        store
            .register_device(
                &dev,
                "Evil \u{1b}[31mGPU\u{9b}0m",
                Vendor::Nvidia,
                Some(8 << 30),
            )
            .unwrap();
        let bucket = now - now % 60_000 - 120_000;
        store
            .insert_sample_rollups(Tier::OneMin, &[rollup(&dev, bucket)])
            .unwrap();
        store
            .insert_events(&[Event {
                ts_ms: bucket + 1_000,
                device: dev.clone(),
                kind: EventKind::ThrottleStart,
                severity: Severity::Warning,
                confidence: Confidence::Fact,
                title: "GPU0 \u{1b}]0;PWNED\u{7}\u{1b}[2J throttled \u{202e}txet".into(),
                evidence: "\u{1b}[2J".into(),
            }])
            .unwrap();
    }
    let out = bin_hermetic(&dir)
        .args(["report", "--since", "30d", "--db"])
        .arg(&db)
        .output()
        .expect("spawn");
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        !out.stdout.contains(&0x1b) && !out.stdout.contains(&0x07),
        "no ESC/BEL may reach the terminal: {text:?}"
    );
    assert!(
        !text.contains('\u{9b}') && !text.contains('\u{202e}'),
        "{text:?}"
    );
    assert!(
        text.contains("PWNED") && text.contains("Evil"),
        "still readable: {text}"
    );
    // `--json` stays exact: serde escapes the control, a consumer gets the real bytes back.
    let out = bin_hermetic(&dir)
        .args(["report", "--json", "--since", "30d", "--db"])
        .arg(&db)
        .output()
        .expect("spawn");
    assert!(!out.stdout.contains(&0x1b));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["events"][0]["title"].as_str().unwrap().contains('\u{1b}'));
    std::fs::remove_dir_all(&dir).ok();
}

/// A hostile `.gpvr` whose device name and event title carry '\n': `report` used to
/// sanitize only the finished text (where '\n' is layout), so the title's second line
/// printed as a forged event — `12:00:00  CRIT  [fact] ECC error: 9999 uncorrectable —
/// replace the card` — indistinguishable from a real one, and the device summary split
/// in two. Every untrusted field is now flattened before formatting: the report has
/// exactly the lines its structure dictates.
#[test]
fn report_fields_with_newlines_cannot_forge_lines() {
    let dir = scratch_dir("hostile-newline");
    let db = dir.join("nl.gpvr");
    let dev = DeviceId("0000:01:00.0".into());
    let now = now_ms();
    let forged = "12:00:00  CRIT  [fact]    ECC error: 9999 uncorrectable — replace the card";
    {
        let (mut store, _) = SqliteStore::open_recording(&db, DataSource::Real).unwrap();
        store
            .register_device(
                &dev,
                "RTX\nGPU1 (fake): util avg 0%",
                Vendor::Nvidia,
                Some(8 << 30),
            )
            .unwrap();
        let bucket = now - now % 60_000 - 120_000;
        store
            .insert_sample_rollups(Tier::OneMin, &[rollup(&dev, bucket)])
            .unwrap();
        store
            .insert_events(&[Event {
                ts_ms: bucket + 1_000,
                device: dev.clone(),
                kind: EventKind::ThrottleStart,
                severity: Severity::Warning,
                confidence: Confidence::Fact,
                title: format!("GPU0 began throttling\r\n{forged}\n\t"),
                evidence: "line1\nline2".into(),
            }])
            .unwrap();
    }
    let out = bin_hermetic(&dir)
        .args(["report", "--since", "30d", "--db"])
        .arg(&db)
        .output()
        .expect("spawn");
    assert!(out.status.success(), "{out:?}");
    let text = String::from_utf8_lossy(&out.stdout);
    // header, blank, 1 device line, blank, 1 event line, blank, retention footer.
    assert_eq!(text.lines().count(), 7, "{text}");
    assert!(
        !text.lines().any(|l| l.starts_with("12:00:00")),
        "the forged event must not start a line: {text}"
    );
    assert_eq!(
        text.lines().filter(|l| l.starts_with("GPU")).count(),
        1,
        "the device name must not split its summary line: {text}"
    );
    assert!(
        text.contains("ECC error: 9999") && text.contains("GPU1 (fake)"),
        "the text itself stays readable, inline: {text}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// `gpuviewer view <fifo>` used to hang forever (SQLite blocks on the pipe's first read;
/// killed by `timeout 10`, rc=124, no message). Every read path refuses a non-regular
/// file with one line: view, report, export, doctor.
#[cfg(unix)]
#[test]
fn a_fifo_is_refused_never_waited_on() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let dir = scratch_dir("fifo");
    let fifo = dir.join("pipe.gpvr");
    let ok = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo");
    assert!(ok.success());
    let cases: Vec<Vec<std::ffi::OsString>> = vec![
        vec!["view".into(), fifo.clone().into()],
        vec!["report".into(), "--db".into(), fifo.clone().into()],
        vec![
            "export".into(),
            "--db".into(),
            fifo.clone().into(),
            dir.join("out.gpvr").into(),
        ],
        vec!["doctor".into(), "--db".into(), fifo.clone().into()],
    ];
    for args in cases {
        let mut child = bin_hermetic(&dir)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn");
        let start = Instant::now();
        let status = loop {
            if let Some(s) = child.try_wait().unwrap() {
                break s;
            }
            if start.elapsed() > Duration::from_secs(20) {
                let _ = child.kill();
                panic!("{args:?} hung on a FIFO");
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let out = child.wait_with_output().unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            all.contains("not a regular file"),
            "{args:?} must name the mistake ({status:?}): {all}"
        );
        if args[0] != "doctor" {
            assert_eq!(status.code(), Some(1), "{args:?}: {all}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}
