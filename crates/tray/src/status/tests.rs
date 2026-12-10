use super::*;

/// Seeded-fuzz iterations: the full run natively, a slice under Miri (an
/// interpreter ~1000x slower), where the point is UB in the parse, not volume.
const MIRI_SCALED_ITERS: u32 = if cfg!(miri) { 200 } else { 20_000 };

const GIB: u64 = 1 << 30;

fn frame(devices: &str) -> String {
    format!(r#"{{"v":1,"type":"frame","ts_ms":1000000,"devices":[{devices}],"host":null}}"#)
}

fn running() -> Status {
    let mut s = Status::default();
    s.child_spawned(false);
    s
}

const FULL: &str = r#"{"id":"0000:01:00.0","name":"RTX 4090","mem_total_bytes":25769803776,
    "sample":{"ts_ms":1000000,"util_pct":97.2,"mem_used_bytes":21474836480,"temp_c":74.1,
    "throttle":{"thermal":true,"power_cap":false,"hw_slowdown":false,"sync_boost":false,"other":false}},
    "processes":[]}"#;

#[test]
fn a_full_sample_renders_every_number() {
    let mut s = running();
    s.apply_line(&frame(FULL).replace('\n', ""));
    assert_eq!(s.gpus.len(), 1);
    assert_eq!(
        gpu_line(0, &s.gpus[0]),
        "GPU0 RTX 4090: util 97% · VRAM 20.0/24.0 GiB · 74°C · throttling (thermal)"
    );
}

/// The honesty rule: an unobserved metric is "—", never 0, and an unobservable
/// throttle state is never narrated as quiet.
#[test]
fn null_metrics_render_dashes_never_zero() {
    let mut s = running();
    s.apply_line(&frame(
        r#"{"id":"0000:02:00.0","name":"Arc A770","mem_total_bytes":null,
           "sample":{"ts_ms":1,"util_pct":null,"mem_used_bytes":null,"temp_c":null,
           "throttle":null},"processes":null}"#,
    ));
    let line = gpu_line(0, &s.gpus[0]);
    assert_eq!(line, "GPU0 Arc A770: util — · VRAM — · —");
    assert_eq!(s.gpus[0].throttle, Throttle::Unknown);
    assert!(!line.contains("throttl"), "a blind spot claims nothing");
}

#[test]
fn partial_memory_says_which_half_is_missing() {
    assert_eq!(fmt_mem(Some(2 * GIB), None), "2.0 GiB/—");
    assert_eq!(fmt_mem(None, Some(8 * GIB)), "—/8.0 GiB");
    assert_eq!(fmt_mem(None, None), "—");
    assert_eq!(fmt_pct(Some(0.0)), "0%", "a real zero stays a zero");
    assert_eq!(fmt_temp(None), "—");
}

#[test]
fn a_device_without_a_sample_is_flagged_not_zeroed() {
    let mut s = running();
    s.apply_line(&frame(
        r#"{"id":"0000:01:00.0","name":"RTX","mem_total_bytes":1073741824,"sample":null,"processes":null}"#,
    ));
    assert_eq!(
        gpu_line(0, &s.gpus[0]),
        "GPU0 RTX: util — · VRAM —/1.0 GiB · — · no answer this tick"
    );
}

#[test]
fn device_lost_persists_across_frames_until_returned() {
    let mut s = running();
    let dev = r#"{"id":"0000:01:00.0","name":"RTX","mem_total_bytes":null,"sample":null,"processes":null}"#;
    s.apply_line(&frame(dev));
    s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"0000:01:00.0","kind":"device_lost","severity":"critical","confidence":"fact","title":"t","evidence":"e"}"#);
    s.apply_line(&frame(dev));
    assert!(s.gpus[0].lost);
    assert!(gpu_line(0, &s.gpus[0]).ends_with("LOST (not answering)"));
    assert_eq!(icon_state(&s, 1_000_000), IconState::Lost);
    s.apply_line(r#"{"v":1,"type":"event","ts_ms":2,"device":"0000:01:00.0","kind":"device_returned","severity":"info","confidence":"fact","title":"t","evidence":"e"}"#);
    assert!(!s.gpus[0].lost);
}

#[test]
fn recording_state_follows_the_session_marks() {
    let mut s = running();
    s.apply_line(&frame(FULL).replace('\n', ""));
    s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"x","kind":"recording_started","severity":"info","confidence":"fact","title":"t","evidence":"e"}"#);
    s.apply_line(&frame(FULL).replace('\n', ""));
    assert_eq!(s.recording, Recording::On);
    assert_eq!(headline(&s), "gpuviewer — recording");
    s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"x","kind":"recording_degraded","severity":"critical","confidence":"fact","title":"recording degraded — history writes are failing","evidence":"e"}"#);
    assert_eq!(
        headline(&s),
        "gpuviewer — recording degraded — history writes are failing"
    );
    s.apply_line(r#"{"v":1,"type":"event","ts_ms":1,"device":"x","kind":"recording_degraded","severity":"warning","confidence":"fact","title":"recording resumed — 3 write(s) were lost","evidence":"e"}"#);
    assert_eq!(s.recording, Recording::On);
}

/// The lock loser: two frames and no `recording_started` — the tooltip must say it is
/// NOT recording, and why, rather than implying history is being kept.
#[test]
fn a_second_frame_without_a_start_mark_means_not_recording() {
    let mut s = running();
    s.push_stderr(
        "gpuviewer: history persistence disabled (store open failed): another gpuviewer \
         instance is already recording to /x/history.db (instance lock /x/history.db.lock \
         is held) — close it, or use --db elsewhere / --no-persist",
    );
    s.apply_line(&frame(FULL).replace('\n', ""));
    assert_eq!(s.recording, Recording::Starting);
    s.apply_line(&frame(FULL).replace('\n', ""));
    assert_eq!(
        headline(&s),
        "gpuviewer — not recording — another gpuviewer is recording (it holds the history \
         file) — taking over when it exits"
    );
    assert_eq!(
        s.locked_out,
        Some(LockedOut::At(PathBuf::from("/x/history.db.lock")))
    );
    assert_eq!(
        not_recording_reason(&[
            "gpuviewer: history persistence disabled (store open failed): disk full".into()
        ]),
        "history unavailable: disk full"
    );
    assert_eq!(
        not_recording_reason(&[]),
        "the collector did not open a recording"
    );
}

/// Round-1 regression: a lock that cannot be taken for permission/IO reasons
/// (`StoreError::LockIo`, e.g. a root-owned `<db>.lock`) also contains "instance
/// lock", and was reported as a nonexistent competing recorder — and retried every
/// 60s. It is its own reason, and it is NOT contention.
#[test]
fn a_lock_io_failure_is_not_another_recorder() {
    let line = "gpuviewer: history persistence disabled (store open failed): cannot \
                acquire the instance lock /x/history.db.lock: Permission denied (os error 13)";
    assert_eq!(locked_out_by(line), None);
    let mut s = running();
    s.push_stderr(line);
    s.apply_line(&frame(FULL).replace('\n', ""));
    s.apply_line(&frame(FULL).replace('\n', ""));
    assert_eq!(s.locked_out, None, "never takes the lock-retry path");
    let h = headline(&s);
    assert!(!h.contains("another gpuviewer"), "{h}");
    assert_eq!(
        h,
        "gpuviewer — not recording — cannot use the history lock file (permission/IO): \
         Permission denied (os error 13)"
    );
    // A lock path with spaces still parses for the real contention message.
    assert_eq!(
        locked_out_by(
            "… is already recording to /a b/h.db (instance lock /a b/h.db.lock is held) — x"
        ),
        Some(LockedOut::At(PathBuf::from("/a b/h.db.lock")))
    );
    assert_eq!(
        locked_out_by("another gpuviewer instance is already recording"),
        Some(LockedOut::Unknown)
    );
    // The reason line may arrive after the second frame (separate reader threads):
    // the stated reason is refined, never stuck on the generic one.
    let mut s = running();
    s.apply_line(&frame(FULL).replace('\n', ""));
    s.apply_line(&frame(FULL).replace('\n', ""));
    assert_eq!(
        s.recording,
        Recording::Off("the collector did not open a recording".into())
    );
    s.push_stderr("x is already recording to /h.db (instance lock /h.db.lock is held) — y");
    assert!(matches!(&s.recording, Recording::Off(w) if w.starts_with("another gpuviewer")));
}

/// Break-it regression: a db path that itself contains the message's own markers
/// ("(instance lock ", " is held)") was split at the wrong place, so the tray probed
/// a lock file that does not exist — "absent = free" — and restarted its child every
/// LOCK_PROBE (a full collector start per second) while the real lock stayed held.
/// The lock path is the db path + ".lock", and the parser must use that.
#[test]
fn a_hostile_db_path_still_names_the_real_lock() {
    for db in [
        "/x/a (instance lock b/h.db",
        "/x/odd is held) dir/h.db",
        "/x/(instance lock /y.lock is held) — z/h.db",
        "/home/ü 'q' \"dq\" %s/h.db",
    ] {
        let line = format!(
            "gpuviewer: history persistence disabled (store open failed): another \
             gpuviewer instance is already recording to {db} (instance lock {db}.lock is \
             held) — close it, or use --db elsewhere / --no-persist"
        );
        assert_eq!(
            locked_out_by(&line),
            Some(LockedOut::At(PathBuf::from(format!("{db}.lock")))),
            "{line}"
        );
    }
}

/// Round-1 regression: staleness was a fixed 30s, so a healthy child at a 60s cadence
/// read "not current" half the time. It now scales with the observed cadence.
#[test]
fn staleness_scales_with_the_childs_cadence() {
    let at = |ts: u64| format!(r#"{{"v":1,"type":"frame","ts_ms":{ts},"devices":[],"host":null}}"#);
    let mut s = running();
    s.apply_line(&at(1_000_000));
    s.apply_line(&at(1_060_000)); // a 60s cadence
    assert_eq!(s.cadence_ms, Some(60_000));
    assert_eq!(s.stale_after_ms(), 180_000);
    assert!(
        !s.stale(1_060_000 + 45_000),
        "45s into a 60s cadence is current"
    );
    assert!(!s.stale(1_060_000 + 90_000));
    assert!(s.stale(1_060_000 + 180_000));
    // Fast cadences keep the 30s floor (the child may silently back off to 10s).
    assert_eq!(stale_after_ms(1_000), 30_000);
    assert_eq!(stale_after_ms(100), 30_000);
    // Before two frames, the configured --interval is the prior.
    let mut s = running();
    s.interval_hint_ms = Some(60_000);
    s.apply_line(&at(1_000_000));
    assert!(!s.stale(1_000_000 + 45_000));
    // A wall clock stepped backwards teaches nothing.
    s.apply_line(&at(999_000));
    assert_eq!(s.cadence_ms, None);
}

#[test]
fn paused_children_are_labeled_paused_not_off() {
    let mut s = Status::default();
    s.child_spawned(true);
    s.apply_line(&frame(FULL).replace('\n', ""));
    s.apply_line(&frame(FULL).replace('\n', ""));
    assert_eq!(
        headline(&s),
        "gpuviewer — recording paused (live view only)"
    );
}

#[test]
fn unknown_versions_types_and_garbage_are_ignored() {
    let mut s = running();
    s.apply_line("not json");
    s.apply_line(r#"{"v":2,"type":"frame","ts_ms":1,"devices":[]}"#);
    s.apply_line(r#"{"v":1,"type":"heartbeat"}"#);
    s.apply_line(r#"{"v":1,"type":"event","kind":"some_future_kind"}"#);
    assert_eq!(s.frames, 0);
    assert_eq!(s.recording, Recording::Starting);
}

#[test]
fn mock_sessions_say_so() {
    let mut s = running();
    s.apply_line(&frame(
        r#"{"id":"mock:0000:01:00.0","name":"Sim","mem_total_bytes":null,"sample":null,"processes":null}"#,
    ));
    assert!(headline(&s).ends_with(" · mock data"));
}

#[test]
fn stale_frames_are_called_out_and_turn_the_icon_red() {
    let mut s = running();
    s.apply_line(&frame(FULL).replace('\n', ""));
    let now = 1_000_000 + s.stale_after_ms() + 5_000;
    assert!(body_lines(&s, now)
        .iter()
        .any(|l| l == "no reading for 35s — the numbers above are not current"));
    assert_eq!(icon_state(&s, now), IconState::Lost);
    assert!(!body_lines(&s, 1_000_500)
        .iter()
        .any(|l| l.contains("no reading")));
}

#[test]
fn icon_state_ranks_lost_over_throttling_over_busy() {
    let mut s = running();
    let gpu = |util: Option<f64>, throttle: Throttle| GpuStatus {
        id: "0000:01:00.0".into(),
        name: "G".into(),
        answered: true,
        lost: false,
        util_pct: util,
        mem_used_bytes: None,
        mem_total_bytes: None,
        temp_c: None,
        throttle,
    };
    s.last_frame_ms = Some(0);
    s.gpus = vec![gpu(Some(1.0), Throttle::Quiet)];
    assert_eq!(icon_state(&s, 0), IconState::Idle);
    s.gpus = vec![gpu(Some(60.0), Throttle::Unknown)];
    assert_eq!(icon_state(&s, 0), IconState::Busy);
    s.gpus
        .push(gpu(Some(0.0), Throttle::Active(vec!["power cap".into()])));
    assert_eq!(icon_state(&s, 0), IconState::Throttling);
    s.gpus[0].lost = true;
    assert_eq!(icon_state(&s, 0), IconState::Lost);
    s.gpus = vec![gpu(None, Throttle::Unknown)];
    assert_eq!(
        icon_state(&s, 0),
        IconState::Unknown,
        "no utilization reading is not idle"
    );
    s.collector = Collector::Failed("x".into());
    assert_eq!(icon_state(&s, 0), IconState::Lost);
}

#[test]
fn long_gpu_lists_are_capped_with_plus_n_more() {
    let mut s = running();
    let dev = |i: usize| {
        format!(
            r#"{{"id":"0000:{i:02}:00.0","name":"G{i}","mem_total_bytes":null,"sample":null,"processes":null}}"#
        )
    };
    let devs: Vec<String> = (0..MAX_GPU_LINES + 3).map(dev).collect();
    s.apply_line(&frame(&devs.join(",")));
    let body = body_lines(&s, 1_000_000);
    assert_eq!(
        body.iter().filter(|l| l.starts_with("GPU")).count(),
        MAX_GPU_LINES
    );
    assert_eq!(body.last().unwrap(), "+3 more");
}

/// Windows' 127-char tooltip: whole GPU lines drop, and the drop is counted.
#[test]
fn a_capped_tooltip_drops_whole_lines_and_counts_them() {
    let mut s = running();
    let devs: Vec<String> = (0..4)
        .map(|i| format!(r#"{{"id":"0000:0{i}:00.0","name":"NVIDIA GeForce RTX 4090","mem_total_bytes":25769803776,"sample":{{"ts_ms":1,"util_pct":50.0,"mem_used_bytes":1073741824,"temp_c":60.0,"throttle":null}},"processes":[]}}"#))
        .collect();
    s.apply_line(&frame(&devs.join(",")));
    let full = tooltip_text(&s, 1_000_000, None);
    assert_eq!(full.lines().count(), 5);
    let capped = tooltip_text(&s, 1_000_000, Some(127));
    assert!(capped.chars().count() <= 127, "{capped}");
    let shown = capped.lines().filter(|l| l.starts_with("GPU")).count();
    assert!(shown < 4);
    assert!(
        capped.ends_with(&format!("+{} more", 4 - shown)),
        "{capped}"
    );
}

#[test]
fn truncate_is_char_safe() {
    assert_eq!(truncate("héllo wörld", 6), "héllo…");
    assert_eq!(truncate("short", 10), "short");
}

/// Break-it: the child's stdout is folded line by line. Mutated/garbage/hostile lines
/// (wrong types, NaN-ish numbers, stamps at the u64 edges, multibyte names) must never
/// panic the tray, and the tooltip stays within its cap. Frames stamped 0 then
/// u64::MAX taught a ~u64::MAX cadence and `3 × cadence` overflowed.
#[test]
fn hostile_ndjson_never_panics_the_tray() {
    let mut s = running();
    s.apply_line(&frame(FULL).replace('\n', "").replace("1000000", "0"));
    s.apply_line(
        &frame(FULL)
            .replace('\n', "")
            .replace("1000000", &u64::MAX.to_string()),
    );
    let _ = s.stale_after_ms();
    let _ = s.stale(0);
    let _ = s.stale(u64::MAX);
    assert_eq!(stale_after_ms(u64::MAX), u64::MAX);

    let base = frame(FULL).replace('\n', "");
    let event = r#"{"v":1,"type":"event","ts_ms":5,"device":"0000:01:00.0","kind":"recording_degraded","severity":"critical","confidence":"fact","title":"t","evidence":"e"}"#;
    let tokens = [
        "null",
        "-1",
        "1e400",
        "\"日本🙂\"",
        "{}",
        "[]",
        "true",
        "18446744073709551616",
        "\"",
        ",",
        ":",
        "}",
        "{",
        "\\u0000",
    ];
    let mut reference = s.clone();
    let mut x: u64 = 0x7A5;
    let mut next = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    for _ in 0..MIRI_SCALED_ITERS {
        let src = if next() % 2 == 0 { &base } else { event };
        let mut line: Vec<char> = src.chars().collect();
        for _ in 0..=(next() % 4) {
            if line.is_empty() {
                break;
            }
            let i = (next() as usize) % line.len();
            match next() % 3 {
                0 => {
                    line.remove(i);
                }
                1 => line.truncate(i),
                _ => {
                    let t = tokens[(next() as usize) % tokens.len()];
                    for (k, c) in t.chars().enumerate() {
                        line.insert(i + k, c);
                    }
                }
            }
        }
        let line: String = line.into_iter().collect();
        let kind = s.apply_line(&line);
        // Differential: the process-skipping parse folds exactly like a full
        // `serde_json::Value` parse of the same line (the pre-cycle-3 path).
        // One deliberate difference: a number out of f64/u64 range inside a key the
        // tray never reads (`"x":1e400`) fails a `Value` parse but not the skip —
        // the same leniency the GUI's typed decoder has, so the line is forwarded.
        match serde_json::from_str::<Value>(&line) {
            Ok(full) => {
                assert_eq!(reference.apply_parsed(Some(&full)), kind, "{line:?}");
                assert_eq!(s, reference, "fold diverged on {line:?}");
            }
            Err(_) => reference = s.clone(),
        }
        let now = next();
        let _ = icon_state(&s, now);
        let tip = tooltip_text(&s, now, Some(127));
        assert!(tip.chars().count() <= 127, "{tip}");
    }
}

/// A frame at the documented scale (16 GPUs × 5,000 processes, every process with a
/// full 240-char command line, a container and a user): what the tray must fold and
/// forward. Shared with the supervisor and broadcast tests.
pub(crate) fn documented_scale_frame(gpus: usize, procs: usize, ts_ms: u64) -> String {
    let cmd: String = "python train.py --config configs/llama-70b.yaml --data /mnt/datasets/x "
        .chars()
        .cycle()
        .take(240)
        .collect();
    let mut out = format!(r#"{{"v":1,"type":"frame","ts_ms":{ts_ms},"devices":["#);
    for g in 0..gpus {
        if g > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            r#"{{"id":"0000:{g:02x}:00.0","name":"NVIDIA H100 80GB HBM3","mem_total_bytes":85899345920,"sample":{{"ts_ms":{ts_ms},"util_pct":97.5,"mem_used_bytes":81604378624,"temp_c":71.0,"throttle":{{"thermal":false,"power_cap":true,"hw_slowdown":false,"sync_boost":false,"other":false}}}},"info":{{"vendor":"nvidia"}},"processes":["#
        ));
        for p in 0..procs {
            if p > 0 {
                out.push(',');
            }
            let pid = 100_000 + g * procs + p;
            out.push_str(&format!(
                r#"{{"pid":{pid},"name":"python3","kind":"compute","mem_bytes":16777216,"util_pct":1.0,"cpu_pct":12.5,"container":"docker:1a2b3c4d5e6f","cmdline":"{cmd}","user":"researcher","start_ms":1796873502657,"ppid":4400,"host_mem_bytes":1524210073,"enc_pct":0.0,"dec_pct":0.0,"gpu_sysmem_bytes":null}}"#
            ));
        }
        out.push_str("]}");
    }
    out.push_str(r#"],"host":null}"#);
    out
}

/// Cycle 3: the tray folds a documented-scale frame — and does it without
/// materializing the process lists (`parse_line` keeps only the keys it reads).
#[test]
#[cfg_attr(miri, ignore = "a 42 MB frame is hours under the interpreter")]
fn a_documented_scale_frame_folds_without_its_processes() {
    let line = documented_scale_frame(16, 5_000, 7);
    assert!(
        line.len() < crate::supervisor::MAX_LINE_BYTES,
        "a {}-byte documented-scale frame must fit the line cap",
        line.len()
    );
    let t = std::time::Instant::now();
    let parsed = parse_line(&line).expect("an object");
    let took = t.elapsed();
    let devices = parsed["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 16);
    assert!(devices.iter().all(|d| d.get("processes").is_none()
        && d.get("info").is_none()
        && d["sample"]["util_pct"] == 97.5));
    let mut s = Status::default();
    assert_eq!(s.apply_parsed(Some(&parsed)), Kind::Frame);
    assert_eq!(s.frames, 1);
    assert_eq!(s.gpus.len(), 16);
    assert_eq!(s.gpus[3].util_pct, Some(97.5));
    assert_eq!(
        s.gpus[3].throttle,
        Throttle::Active(vec!["power cap".into()])
    );
    eprintln!(
        "documented-scale frame: {} bytes, tray parse {took:?}",
        line.len()
    );
}

/// The loose parse keeps a plain `Value` parse's looseness: wrong-typed `devices`
/// and non-object devices are no rows, not a lost frame; a non-object line is NotV1.
#[test]
fn the_loose_parse_tolerates_wrong_shapes_like_a_value_parse() {
    for (line, gpus, kind) in [
        (
            r#"{"v":1,"type":"frame","ts_ms":1,"devices":7}"#,
            0,
            Kind::Frame,
        ),
        (
            r#"{"v":1,"type":"frame","ts_ms":1,"devices":{"a":[1]}}"#,
            0,
            Kind::Frame,
        ),
        (
            r#"{"v":1,"type":"frame","ts_ms":1,"devices":[3,"x",null,[1],{"id":"a","processes":{"deep":[[[]]]}}]}"#,
            1,
            Kind::Frame,
        ),
        (
            r#"{"v":1,"v":2,"type":"frame","devices":[]}"#,
            0,
            Kind::NotV1,
        ),
        (r#"[1,2]"#, 0, Kind::NotV1),
        (r#""frame""#, 0, Kind::NotV1),
        (
            r#"{"v":1,"type":"frame","devices":[{"id":"a","processes":[}]}"#,
            0,
            Kind::NotV1,
        ),
    ] {
        let mut s = Status::default();
        assert_eq!(s.apply_line(line), kind, "{line}");
        assert_eq!(s.gpus.len(), gpus, "{line}");
        let mut r = Status::default();
        let full = serde_json::from_str::<Value>(line).ok();
        assert_eq!(r.apply_parsed(full.as_ref()), kind, "{line}");
        assert_eq!(s, r, "{line}");
    }
}
