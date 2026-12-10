//! NDJSON v1 conformance suite — this test IS the conformance suite that
//! docs/spec/ndjson-v1.md references. It runs the real built binary (not the library)
//! against the mock backend, so what it asserts is exactly what a `gpuviewer --json`
//! consumer sees on the wire. If the spec and this file ever disagree, one of them is
//! wrong and the release is blocked until they agree again.

use std::process::Command;

use serde_json::Value;

#[path = "common/schema.rs"]
mod schema;

/// Every event `kind` documented in docs/spec/ndjson-v1.md — all emitted today.
/// A kind on the wire that is not in this list is a spec violation, not a new feature.
const DOCUMENTED_KINDS: &[&str] = &[
    "throttle_start",
    "throttle_end",
    "process_attached",
    "process_exited",
    "vram_pressure",
    "idle_gap",
    "collector_stall",
    "history_reset",
    "hang_suspected",
    "cpu_spillover",
    "device_lost",
    "device_returned",
    "recording_started",
    "recording_stopped",
    "recording_degraded",
    "host_suspended",
    "power_limit_changed",
    "pcie_link_degraded",
    "ecc_error",
    "xid_error",
];

const DOCUMENTED_SEVERITIES: &[&str] = &["info", "warning", "critical"];
const DOCUMENTED_PROCESS_KINDS: &[&str] = &["compute", "graphics", "both", "unknown"];

/// Run `gpuviewer --json --once --mock` and return stdout split into lines.
/// Every per-OS data-dir root (XDG_DATA_HOME on Linux, HOME on macOS, LOCALAPPDATA/
/// USERPROFILE on Windows) points at a scratch dir on the child process only: persistence
/// is on by default, and a conformance test must never write into the user's real data
/// dir on ANY OS. The variables the local OS ignores are inert — resolution is env-based
/// per OS, which is exactly what makes this redirection possible.
fn run_once() -> Vec<String> {
    // Unique per call: tests run in parallel, and two runs sharing one data dir would
    // contend for the recording's instance lock (the loser runs live-only, without the
    // session marks this suite asserts) and delete each other's scratch dir.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("gpuviewer-ndjson-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch data dir");
    let out = Command::new(env!("CARGO_BIN_EXE_gpuviewer"))
        .args(["--json", "--once", "--mock"])
        .env("XDG_DATA_HOME", &dir)
        .env("HOME", &dir)
        .env("LOCALAPPDATA", &dir)
        .env("USERPROFILE", &dir)
        // ...and the config file's roots, so a developer's config.toml cannot steer it.
        .env("XDG_CONFIG_HOME", &dir)
        .env("APPDATA", &dir)
        .output()
        .expect("failed to spawn the gpuviewer binary");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "--json --once --mock must exit 0, got {:?}; stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("stdout must be UTF-8")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The additive `info` object (spec "Device info object"): static facts, every key
/// present, `vendor`/`backend` strings, the rest typed-or-null — never a default stand-in.
fn assert_device_info(dev: &Value) {
    let info = dev["info"]
        .as_object()
        .unwrap_or_else(|| panic!("registered devices carry an info object: {dev}"));
    assert!(
        ["nvidia", "amd", "intel", "apple", "unknown"]
            .contains(&info["vendor"].as_str().unwrap_or("")),
        "info.vendor must be a vendor token: {info:?}"
    );
    assert!(info["backend"].is_string(), "info.backend: {info:?}");
    for key in [
        "power_limit_mw",
        "max_sm_clock_mhz",
        "pcie_max_gen",
        "pcie_max_width",
    ] {
        assert!(
            info.contains_key(key),
            "info.{key} must be present: {info:?}"
        );
        assert!(
            info[key].is_null() || info[key].is_u64(),
            "info.{key} must be an integer or null: {info:?}"
        );
    }
    assert!(
        info["temp_slowdown_c"].is_null() || info["temp_slowdown_c"].is_number(),
        "info.temp_slowdown_c: {info:?}"
    );
    for key in ["driver_version", "process_hint", "source_caveat"] {
        assert!(
            info.contains_key(key),
            "info.{key} must be present: {info:?}"
        );
        assert!(
            info[key].is_null() || info[key].is_string(),
            "info.{key} must be a string or null: {info:?}"
        );
    }
    // The mock Intel board has no slowdown temperature: absent stays null, never 0.
    if info["vendor"] == "intel" {
        assert!(info["temp_slowdown_c"].is_null(), "{info:?}");
    }
}

fn assert_frame_device(dev: &Value) {
    assert!(dev["id"].is_string(), "device id must be a string: {dev}");
    assert!(
        dev["name"].is_string(),
        "device name must be a string: {dev}"
    );
    // The mock always answers, so a null sample here means the envelope dropped it.
    let sample = dev["sample"]
        .as_object()
        .unwrap_or_else(|| panic!("mock device sample must be an object: {dev}"));
    assert!(
        sample["util_pct"].is_number(),
        "mock util_pct must be a number (the mock always provides it): {sample:?}"
    );
    // util_engine is additive-nullable: the key must be present (null on sources whose
    // utilization is device-wide, like the mock).
    assert!(
        sample.contains_key("util_engine"),
        "util_engine key must be present (null is fine): {sample:?}"
    );
    // The v0.2 additive sample fields: always present, null where unexposed.
    for key in [
        "power_limit_mw",
        "pcie_gen",
        "pcie_width",
        "ecc_uncorrected",
    ] {
        assert!(
            sample.contains_key(key),
            "sample field {key:?} must be present (null is fine): {sample:?}"
        );
        let v = &sample[key];
        assert!(
            v.is_null() || v.is_u64(),
            "{key} must be a non-negative integer or null: {v}"
        );
    }
    // The v0.3 additive sample fields: always present, null where unexposed (the mock
    // fills each on at least one device and leaves it null on another).
    for key in ["energy_mj", "pstate", "fan_rpm", "voltage_mv"] {
        assert!(
            sample.contains_key(key),
            "sample field {key:?} must be present (null is fine): {sample:?}"
        );
        let v = &sample[key];
        assert!(
            v.is_null() || v.is_u64(),
            "{key} must be a non-negative integer or null: {v}"
        );
    }
    if let Some(p) = sample["pstate"].as_u64() {
        assert!(p <= 15, "pstate is P0..P15: {p}");
    }
    for key in ["mem_bw_util_pct", "temp_junction_c", "temp_mem_c"] {
        assert!(
            sample.contains_key(key),
            "sample field {key:?} must be present (null is fine): {sample:?}"
        );
        let v = &sample[key];
        assert!(
            v.is_null() || v.is_number(),
            "{key} must be a number or null: {v}"
        );
    }
    assert!(
        sample.contains_key("engines"),
        "engines key must be present (null is fine): {sample:?}"
    );
    assert_engines(&sample["engines"]);
    // GeForce has no ECC: the mock NVIDIA board must say "absent", never 0.
    if dev["name"].as_str().is_some_and(|n| n.contains("4090")) {
        assert!(
            sample["ecc_uncorrected"].is_null(),
            "no-ECC part must serialize ecc_uncorrected as null, never 0: {sample:?}"
        );
    }
    // throttle is nullable in the model (null = source cannot observe — a blind spot,
    // not "not throttling"), but the mock OBSERVES throttling by design, so here it
    // must be the five-boolean object the spec table describes.
    let throttle = sample["throttle"]
        .as_object()
        .unwrap_or_else(|| panic!("mock throttle must be an observed object: {sample:?}"));
    for key in ["thermal", "power_cap", "hw_slowdown", "sync_boost", "other"] {
        assert!(
            throttle.get(key).is_some_and(Value::is_boolean),
            "throttle.{key} must be a boolean when throttle is observed: {throttle:?}"
        );
    }
    assert_device_info(dev);
    // Nullable per spec: null = probe failed (unknown), [] = observed empty. The mock
    // always observes, so this run must produce a real array — but the field being
    // ABSENT would also satisfy `.as_array()` returning None, so assert non-null first
    // to keep the two failure modes distinguishable.
    assert!(
        !dev["processes"].is_null(),
        "mock backend observes its process list, so it must not serialize as null: {dev}"
    );
    let procs = dev["processes"]
        .as_array()
        .unwrap_or_else(|| panic!("processes must be an array: {dev}"));
    assert!(!procs.is_empty(), "mock devices always have processes");
    for p in procs {
        assert!(p["pid"].is_u64(), "pid must be an unsigned integer: {p}");
        assert!(p["name"].is_string(), "process name must be a string: {p}");
        let kind = p["kind"]
            .as_str()
            .unwrap_or_else(|| panic!("process kind must be a string: {p}"));
        assert!(
            DOCUMENTED_PROCESS_KINDS.contains(&kind),
            "undocumented process kind {kind:?}"
        );
        // Additive v1 fields: the keys must be present (null when unknown), or old
        // consumers checking `"cpu_pct" in proc` would see the field flicker.
        for key in [
            "mem_bytes",
            "util_pct",
            "cpu_pct",
            "container",
            "cmdline",
            "user",
            "start_ms",
            "ppid",
            "host_mem_bytes",
            "enc_pct",
            "dec_pct",
            "mem_bw_util_pct",
        ] {
            assert!(
                p.get(key).is_some(),
                "process field {key:?} must be present (null is fine): {p}"
            );
        }
        assert!(
            p["user"].is_null() || p["user"].is_string(),
            "user must be a string or null: {p}"
        );
        assert!(
            p["start_ms"].is_null() || p["start_ms"].is_u64(),
            "start_ms must be a non-negative integer or null: {p}"
        );
    }
}

/// `engines` is null (no per-engine view — never `[]` standing in for unknown) or an
/// array of `{"name": string, "pct": number}`.
fn assert_engines(v: &Value) {
    if v.is_null() {
        return;
    }
    let arr = v
        .as_array()
        .unwrap_or_else(|| panic!("engines must be an array or null: {v}"));
    for e in arr {
        assert!(e["name"].is_string(), "engine name must be a string: {e}");
        assert!(e["pct"].is_number(), "engine pct must be a number: {e}");
    }
}

/// The frame's `host` key is always present: `null` (host unreadable) or the host
/// object with all four keys, its metrics nullable and its `ts_ms` the frame's own.
fn assert_frame_host(frame: &Value) {
    let obj = frame
        .as_object()
        .unwrap_or_else(|| panic!("frame must be an object: {frame}"));
    assert!(
        obj.contains_key("host"),
        "frame must carry the host key (null is fine): {frame}"
    );
    let host = &frame["host"];
    if host.is_null() {
        return;
    }
    let h = host
        .as_object()
        .unwrap_or_else(|| panic!("host must be an object or null: {host}"));
    assert_eq!(
        h.get("ts_ms"),
        frame.get("ts_ms"),
        "host ts_ms is the frame's timestamp: {frame}"
    );
    for key in ["mem_used_bytes", "mem_total_bytes"] {
        assert!(h.contains_key(key), "host.{key} must be present: {host}");
        assert!(
            h[key].is_null() || h[key].is_u64(),
            "host.{key} must be a non-negative integer or null: {host}"
        );
    }
    assert!(
        h.contains_key("cpu_pct"),
        "host.cpu_pct must be present: {host}"
    );
    if let Some(c) = h["cpu_pct"].as_f64() {
        assert!((0.0..=100.0).contains(&c), "host cpu_pct is 0..100: {c}");
    } else {
        assert!(
            h["cpu_pct"].is_null(),
            "host cpu_pct must be a number or null"
        );
    }
    assert!(
        h["cpu_pct"].is_number()
            || h["mem_used_bytes"].is_number()
            || h["mem_total_bytes"].is_number(),
        "a host object that observed nothing must be null instead: {host}"
    );
}

/// The v0.3 additive fields at the serde level, where every shape can be produced (the
/// mock fills none of them): absent metrics serialize as JSON null (never 0, never `[]`
/// for unknown engines), present ones in the spec'd types, and lines recorded before the
/// fields existed still deserialize with every new field `None`.
#[test]
fn v03_additive_fields_serialize_per_spec_and_old_lines_still_parse() {
    use gpuviewer_core::{DynamicSample, EngineUtil, HostSample, ProcessSample};

    let blind = DynamicSample {
        ts_ms: 1,
        ..Default::default()
    };
    let v = serde_json::to_value(&blind).unwrap();
    for key in [
        "mem_bw_util_pct",
        "energy_mj",
        "pstate",
        "fan_rpm",
        "temp_junction_c",
        "temp_mem_c",
        "voltage_mv",
        "engines",
    ] {
        assert!(
            v.get(key).is_some_and(Value::is_null),
            "absent {key} must serialize as null: {v}"
        );
    }

    let full = DynamicSample {
        ts_ms: 1,
        mem_bw_util_pct: Some(41.0),
        energy_mj: Some(912_345_678),
        pstate: Some(2),
        fan_rpm: Some(1450),
        temp_junction_c: Some(88.0),
        temp_mem_c: Some(76.0),
        voltage_mv: Some(1050),
        engines: Some(vec![
            EngineUtil {
                name: "render".into(),
                pct: 63.0,
            },
            EngineUtil {
                name: "video".into(),
                pct: 0.0,
            },
        ]),
        ..Default::default()
    };
    let v = serde_json::to_value(&full).unwrap();
    assert_eq!(v["energy_mj"], 912_345_678u64);
    assert_eq!(v["pstate"], 2);
    assert_eq!(v["fan_rpm"], 1450);
    assert_eq!(v["voltage_mv"], 1050);
    assert!(v["mem_bw_util_pct"].is_number() && v["temp_junction_c"].is_number());
    assert_eq!(v["engines"][0]["name"], "render");
    assert_engines(&v["engines"]);
    let back: DynamicSample = serde_json::from_value(v).unwrap();
    assert_eq!(back, full, "round-trips losslessly");

    let p = ProcessSample {
        pid: 9,
        name: "python".into(),
        user: Some("alice".into()),
        start_ms: Some(1_779_999_000_000),
        ..Default::default()
    };
    let v = serde_json::to_value(&p).unwrap();
    assert_eq!(v["user"], "alice");
    assert_eq!(v["start_ms"], 1_779_999_000_000u64);
    assert_eq!(v["kind"], "unknown", "the default kind asserts nothing");
    let v = serde_json::to_value(ProcessSample::default()).unwrap();
    assert!(v["user"].is_null() && v["start_ms"].is_null());
    // 0.3.0 additive process fields: present as keys, null when unknown — never 0.
    for k in [
        "ppid",
        "host_mem_bytes",
        "enc_pct",
        "dec_pct",
        "mem_bw_util_pct",
    ] {
        assert!(v.get(k).is_some_and(Value::is_null), "{k}: {v}");
    }
    let old: ProcessSample = serde_json::from_str(
        r#"{"pid":1,"name":"x","kind":"compute","mem_bytes":null,"util_pct":null}"#,
    )
    .expect("a pre-0.3 process object still parses");
    assert_eq!(
        (
            old.ppid,
            old.host_mem_bytes,
            old.enc_pct,
            old.mem_bw_util_pct
        ),
        (None, None, None, None)
    );

    let h = HostSample {
        ts_ms: 7,
        cpu_pct: Some(23.5),
        mem_used_bytes: None,
        mem_total_bytes: Some(64 << 30),
    };
    let v = serde_json::to_value(&h).unwrap();
    assert!(
        v["mem_used_bytes"].is_null(),
        "absent host metric is null: {v}"
    );
    assert_frame_host(&serde_json::json!({"ts_ms": 7, "host": v}));
    assert_frame_host(&serde_json::json!({"ts_ms": 7, "host": null}));

    // Pre-0.3 lines (none of the new keys) still deserialize, every new field None.
    let old_sample = r#"{"ts_ms":1,"util_pct":5.0,"mem_used_bytes":null,"power_mw":null,
        "temp_c":null,"fan_pct":null,"sm_clock_mhz":null,"mem_clock_mhz":null,
        "encoder_pct":null,"decoder_pct":null,"throttle":null,"power_limit_mw":null,
        "pcie_gen":null,"pcie_width":null,"ecc_uncorrected":null}"#;
    let s: DynamicSample = serde_json::from_str(old_sample).expect("pre-0.3 sample parses");
    assert_eq!(
        s,
        DynamicSample {
            ts_ms: 1,
            util_pct: Some(5.0),
            ..Default::default()
        }
    );
    let old_proc = r#"{"pid":1,"name":"x","kind":"compute","mem_bytes":null,
        "util_pct":null,"cpu_pct":null,"container":null,"cmdline":null}"#;
    let p: ProcessSample = serde_json::from_str(old_proc).expect("pre-0.3 process parses");
    assert_eq!((p.user, p.start_ms), (None, None));
}

fn assert_event_line(v: &Value) {
    assert_eq!(v["v"], 1, "event line must carry v:1: {v}");
    for key in [
        "ts_ms",
        "device",
        "kind",
        "severity",
        "confidence",
        "title",
        "evidence",
    ] {
        assert!(
            v.get(key).is_some() && !v[key].is_null(),
            "event field {key:?} is required and non-null: {v}"
        );
    }
    assert!(v["ts_ms"].as_u64().unwrap_or(0) > 0, "event ts_ms > 0: {v}");
    assert!(
        v["device"].is_string(),
        "event device must be a string: {v}"
    );
    assert!(v["title"].is_string() && v["evidence"].is_string());

    let kind = v["kind"].as_str().expect("event kind must be a string");
    assert!(
        DOCUMENTED_KINDS.contains(&kind),
        "event kind {kind:?} is not documented in docs/spec/ndjson-v1.md"
    );
    let severity = v["severity"].as_str().expect("severity must be a string");
    assert!(
        DOCUMENTED_SEVERITIES.contains(&severity),
        "undocumented severity {severity:?}"
    );
    let confidence = v["confidence"]
        .as_str()
        .expect("confidence must be a string");
    assert!(
        confidence == "fact" || confidence == "likely",
        "confidence must be \"fact\" or \"likely\", got {confidence:?}"
    );
    // The honesty contract on the wire: an inference must read as hedged.
    if confidence == "likely" {
        let title = v["title"].as_str().unwrap_or_default();
        assert!(
            title.contains("likely"),
            "a \"likely\" event must hedge in its title: {title:?}"
        );
    }
}

/// The §5.4 wire contract for unobservable throttle, pinned at the serde level (the mock
/// always observes, so the binary run above cannot produce the null): a sample whose
/// source cannot observe throttling serializes `"throttle": null` — never an all-false
/// object — and a line missing the field (recorded before the change) deserializes to
/// `None`. Same for the additive `util_engine`.
#[test]
fn unobservable_throttle_serializes_as_null_and_roundtrips() {
    let sample = gpuviewer_core::DynamicSample {
        ts_ms: 1,
        util_pct: Some(97.0),
        util_engine: Some("3D".into()),
        mem_used_bytes: None,
        power_mw: None,
        temp_c: None,
        fan_pct: None,
        sm_clock_mhz: None,
        mem_clock_mhz: None,
        encoder_pct: None,
        decoder_pct: None,
        throttle: None,
        power_limit_mw: None,
        pcie_gen: None,
        pcie_width: None,
        ecc_uncorrected: None,
        mem_bw_util_pct: None,
        energy_mj: None,
        pstate: None,
        fan_rpm: None,
        temp_junction_c: None,
        temp_mem_c: None,
        voltage_mv: None,
        engines: None,
        ..Default::default()
    };
    let v = serde_json::to_value(&sample).expect("sample serializes");
    assert!(
        v.get("throttle").is_some_and(Value::is_null),
        "unobservable throttle must be a JSON null, not an all-false object: {v}"
    );
    assert_eq!(v["util_engine"], "3D");

    // An observed-quiet sample is the five-boolean object — the two states must be
    // distinguishable on the wire.
    let observed = gpuviewer_core::DynamicSample {
        throttle: Some(gpuviewer_core::ThrottleReasons::default()),
        ..sample.clone()
    };
    let v = serde_json::to_value(&observed).expect("sample serializes");
    assert!(
        v["throttle"].is_object(),
        "observed quiet is an object: {v}"
    );

    // Pre-change lines (no throttle/util_engine keys at all) still deserialize: both
    // default to None per the model's serde(default).
    let old_line = r#"{"ts_ms":1,"util_pct":null,"mem_used_bytes":null,"power_mw":null,
        "temp_c":null,"fan_pct":null,"sm_clock_mhz":null,"mem_clock_mhz":null,
        "encoder_pct":null,"decoder_pct":null}"#;
    let s: gpuviewer_core::DynamicSample =
        serde_json::from_str(old_line).expect("pre-change sample lines must deserialize");
    assert_eq!(s.throttle, None);
    assert_eq!(s.util_engine, None);
}

#[test]
fn json_once_emits_one_conformant_frame_then_only_events() {
    let lines = run_once();
    assert!(
        !lines.is_empty(),
        "--json --once must print at least 1 line"
    );

    let parsed: Vec<Value> = lines
        .iter()
        .map(|l| {
            serde_json::from_str(l)
                .unwrap_or_else(|e| panic!("every stdout line must be JSON ({e}): {l}"))
        })
        .collect();

    // The machine-checkable half of the contract: every line validates against
    // docs/spec/ndjson-v1.schema.json (the schema's automated consumer).
    let schema = schema::Schema::load();
    for (i, v) in parsed.iter().enumerate() {
        if let Err(errs) = schema.validate(v) {
            panic!("line {i} violates ndjson-v1.schema.json: {errs:#?}\n{v}");
        }
    }

    // Line 0 is the frame line for the tick.
    let frame = &parsed[0];
    assert_eq!(frame["v"], 1, "frame line must carry v:1");
    assert_eq!(frame["type"], "frame", "line 0 must be the frame line");
    assert!(
        frame["ts_ms"].as_u64().unwrap_or(0) > 0,
        "frame ts_ms must be a positive integer"
    );
    assert!(
        frame.get("events").is_none(),
        "events were removed from the frame line in v1 — they are separate lines"
    );
    let devices = frame["devices"]
        .as_array()
        .expect("frame devices must be an array");
    assert_eq!(
        devices.len(),
        3,
        "the mock backend registers exactly 3 GPUs (NVIDIA, AMD, Intel)"
    );
    // The 0.3 fields carry real values on the wire, not just null keys: the simulated
    // NVIDIA board reports its energy counter and P-state, the Intel one its engines.
    let nvidia = &devices[0]["sample"];
    assert!(nvidia["energy_mj"].is_u64(), "mock energy_mj: {nvidia}");
    assert!(nvidia["pstate"].is_u64(), "mock pstate: {nvidia}");
    let intel = &devices[2]["sample"];
    let engines = intel["engines"]
        .as_array()
        .unwrap_or_else(|| panic!("mock Intel engines must be an array: {intel}"));
    assert!(!engines.is_empty());
    assert!(
        intel["util_engine"].is_string(),
        "the headline names its engine"
    );
    for dev in devices {
        assert_frame_device(dev);
    }
    assert_frame_host(frame);

    // Everything after the frame is this tick's events (often zero device-derived ones
    // on a single tick: the first observation suppresses the attach-flood by design).
    for v in &parsed[1..] {
        assert_eq!(
            v["type"], "event",
            "with --once, every line after the frame must be an event: {v}"
        );
        assert_event_line(v);
    }

    // Session-boundary marks: a --once run is a complete recording session (persistence
    // is on, pointed at the scratch dir), so its start mark rides the first tick's
    // events and its stop mark is the stream's FINAL line — the spec's documented
    // emission choice for `recording_stopped` while stdout is still open.
    let kinds: Vec<&str> = parsed[1..]
        .iter()
        .filter_map(|v| v["kind"].as_str())
        .collect();
    assert!(
        kinds.contains(&"recording_started"),
        "the session's start mark must be on the stream: {kinds:?}"
    );
    assert_eq!(
        parsed.last().unwrap()["kind"],
        "recording_stopped",
        "the stop mark must be the stream's final line on a --once run: {kinds:?}"
    );
}

/// The validator is not vacuous: it rejects the shapes the honesty rules forbid (a
/// stand-in string for an unknown number, a missing required key, an undocumented kind).
#[test]
fn schema_validator_rejects_contract_violations() {
    let schema = schema::Schema::load();
    let lines = run_once();
    let frame: Value = serde_json::from_str(&lines[0]).unwrap();
    assert!(schema.validate(&frame).is_ok());

    let mut bad = frame.clone();
    bad["devices"][0]["sample"]["util_pct"] = Value::String("n/a".into());
    assert!(schema.validate(&bad).is_err(), "a string util must fail");

    let mut bad = frame.clone();
    bad.as_object_mut().unwrap().remove("cadence_ms");
    assert!(schema.validate(&bad).is_err(), "cadence_ms is required");

    // `unmonitored` (additive 0.3): always present — `[]` under --mock, where nothing
    // failed — and each entry needs all three keys with their types.
    assert_eq!(frame["unmonitored"], Value::Array(vec![]), "{frame}");
    let mut bad = frame.clone();
    bad.as_object_mut().unwrap().remove("unmonitored");
    assert!(schema.validate(&bad).is_err(), "unmonitored is required");
    let mut good = frame.clone();
    good["unmonitored"] = serde_json::json!([
        {"backend": "nvidia", "reason": "NVML counts 1 NVIDIA GPU but could not open it", "backend_failed": true}
    ]);
    assert!(schema.validate(&good).is_ok());
    let parsed: gpuviewer_core::wire::Frame = serde_json::from_value(good.clone()).unwrap();
    assert_eq!(parsed.unmonitored[0].backend, "nvidia");
    let mut bad = good.clone();
    bad["unmonitored"][0]
        .as_object_mut()
        .unwrap()
        .remove("reason");
    assert!(schema.validate(&bad).is_err(), "an entry needs its reason");
    let mut bad = good;
    bad["unmonitored"][0]["backend_failed"] = Value::String("yes".into());
    assert!(
        schema.validate(&bad).is_err(),
        "backend_failed is a boolean"
    );

    let mut bad = frame.clone();
    bad["v"] = Value::from(2);
    assert!(schema.validate(&bad).is_err(), "v must be 1");

    let ev = lines[1..]
        .iter()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .next()
        .expect("a --once run emits at least the session marks");
    let mut bad = ev.clone();
    bad["kind"] = Value::String("made_up_kind".into());
    assert!(
        schema.validate(&bad).is_err(),
        "undocumented kind must fail"
    );
}

/// The 0.3.0 additive sample fields: every key present on a real frame (null when
/// unobserved — never 0, never `[]`), every shape the backends can produce validates
/// against ndjson-v1.schema.json when spliced into a real frame, the observed-cause map
/// travels as `{field: code}`, pre-0.3.0 lines still parse, and the spec documents every
/// field and every cause code this build can emit.
#[test]
fn v031_additive_fields_validate_and_are_documented() {
    use gpuviewer_core::absence::cause;
    use gpuviewer_core::{DynamicSample, MigInstance, MigState, NvLinkState, RemappedRows};

    const NEW: [&str; 19] = [
        "ecc_corrected",
        "retired_pages",
        "retired_pages_pending",
        "remapped_rows",
        "bar1_used_bytes",
        "bar1_total_bytes",
        "gtt_used_bytes",
        "gtt_total_bytes",
        "graphics_clock_mhz",
        "video_clock_mhz",
        "pcie_tx_kb_s",
        "pcie_rx_kb_s",
        "media_pct",
        "rc6_pct",
        "mig",
        "nvlink",
        "absence",
        // Re-documented in 0.3.0 (AMD fills them now): still present on every sample.
        "pcie_gen",
        "ecc_uncorrected",
    ];

    // On the wire: every key on every mock device.
    let lines = run_once();
    let frame: Value = serde_json::from_str(&lines[0]).unwrap();
    for d in frame["devices"].as_array().unwrap() {
        for k in NEW {
            assert!(d["sample"].get(k).is_some(), "{k} missing: {}", d["sample"]);
        }
    }
    // The simulated boards fill what their real counterparts would.
    let nv = &frame["devices"][0]["sample"];
    assert!(nv["bar1_total_bytes"].is_u64() && nv["video_clock_mhz"].is_u64());
    assert_eq!(
        nv["absence"]["pcie_tx_kb_s"], "opt_in",
        "opt-in is off by default"
    );
    let amd = &frame["devices"][1]["sample"];
    assert!(amd["gtt_used_bytes"].is_u64() && amd["media_pct"].is_number());
    assert!(
        amd["encoder_pct"].is_null(),
        "never a fabricated enc/dec split"
    );
    assert_eq!(amd["absence"]["encoder_pct"], "combined_in_media");
    let intel = &frame["devices"][2]["sample"];
    let rc6 = intel["rc6_pct"].as_f64().expect("intel rc6");
    assert!((0.0..=100.0).contains(&rc6));

    // Blind sample: every new key null.
    let blind = serde_json::to_value(DynamicSample::default()).unwrap();
    for k in NEW {
        assert!(blind[k].is_null(), "absent {k} must be null: {blind}");
    }

    // Full shapes, spliced into the real frame and validated against the schema.
    let mut full = DynamicSample {
        ts_ms: 1,
        ecc_corrected: Some(17),
        retired_pages: Some(2),
        retired_pages_pending: Some(false),
        remapped_rows: Some(RemappedRows {
            correctable: 3,
            uncorrectable: 1,
            pending: true,
            failed: false,
        }),
        bar1_used_bytes: Some(42 << 20),
        bar1_total_bytes: Some(256 << 20),
        gtt_used_bytes: Some(1 << 30),
        gtt_total_bytes: Some(16 << 30),
        graphics_clock_mhz: Some(1500),
        video_clock_mhz: Some(1305),
        pcie_tx_kb_s: Some(1200),
        pcie_rx_kb_s: Some(98_000),
        media_pct: Some(23.0),
        rc6_pct: Some(99.5),
        mig: Some(MigState {
            enabled: true,
            pending_enabled: Some(false),
            instances: Some(vec![MigInstance {
                index: 0,
                name: Some("MIG 1g.10gb".into()),
                mem_used_bytes: Some(13 << 20),
                mem_total_bytes: None,
            }]),
        }),
        nvlink: Some(vec![
            NvLinkState {
                link: 0,
                active: true,
            },
            NvLinkState {
                link: 1,
                active: false,
            },
        ]),
        ..Default::default()
    };
    full.note_absent("util_pct", cause::MIG_ENABLED);
    let v = serde_json::to_value(&full).unwrap();
    assert_eq!(v["absence"]["util_pct"], "mig_enabled");
    assert_eq!(v["remapped_rows"]["pending"], true);
    assert_eq!(v["mig"]["instances"][0]["mem_total_bytes"], Value::Null);
    assert_eq!(v["nvlink"][1]["active"], false);
    let schema = schema::Schema::load();
    for sample in [v.clone(), blind] {
        let mut f = frame.clone();
        f["devices"][0]["sample"] = sample;
        if let Err(errs) = schema.validate(&f) {
            panic!("0.3.0 sample violates the schema: {errs:#?}");
        }
    }
    // A shape the schema must REFUSE (rc6 over 100) proves the new property is checked.
    let mut f = frame.clone();
    f["devices"][0]["sample"]["rc6_pct"] = serde_json::json!(150.0);
    assert!(
        schema.validate(&f).is_err(),
        "rc6_pct > 100 must not validate"
    );
    let back: DynamicSample = serde_json::from_value(v).unwrap();
    assert_eq!(back, full, "round-trips losslessly");

    // A 0.3.0 sample line (none of the new keys) still parses, all None.
    let old: DynamicSample = serde_json::from_str(r#"{"ts_ms":5,"util_pct":12.0}"#).unwrap();
    assert_eq!((old.mig, old.nvlink, old.absence), (None, None, None));
    assert_eq!((old.ecc_corrected, old.rc6_pct), (None, None));

    // Spec and schema document every field and every cause code.
    let spec = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/spec/ndjson-v1.md"
    ))
    .unwrap();
    for k in NEW {
        assert!(spec.contains(&format!("`{k}`")), "spec must document {k}");
    }
    for code in cause::ALL {
        assert!(
            spec.contains(&format!("`{code}`")),
            "spec must list cause {code}"
        );
    }
}

/// Cycle-2 grading (metrics coverage): the once-read NVIDIA/AMD limits, the encoder
/// statistics, the clocks-event counters, an iGPU process's system-RAM GPU memory and
/// the per-process absence causes are on the wire — documented in the spec, validated
/// by the schema, and a shape the schema must refuse is refused.
#[test]
fn v031_limits_encoder_clocks_event_and_process_causes_are_on_the_wire() {
    let lines = run_once();
    let frame: Value = serde_json::from_str(&lines[0]).unwrap();
    let nv = &frame["devices"][0];
    // The mock NVIDIA board's limits, as its real counterpart reports them.
    let l = &nv["info"]["limits"];
    assert_eq!(l["temp_target_c"], 83.0);
    assert_eq!(l["power_limit_min_mw"], 150_000);
    assert_eq!(l["persistence_mode"], false);
    assert_eq!(l["compute_mode"], "default");
    assert!(l["temp_crit_c"].is_null(), "amdgpu-only threshold: {l}");
    // AMD: crit and emergency under their own names, never the slowdown knee.
    let al = &frame["devices"][1]["info"]["limits"];
    assert_eq!(al["temp_crit_c"], 100.0);
    assert_eq!(al["temp_shutdown_c"], 105.0);
    // Encoder: 0 sessions is a reading; no fps/latency to average.
    let s = &nv["sample"];
    assert_eq!(s["encoder_sessions"], 0);
    assert!(s["encoder_fps"].is_null() && s["encoder_latency_us"].is_null());
    assert!(s["clocks_event"]["sw_power_cap_pct"].is_number(), "{s}");
    // Every process carries the key; null where the source has no system-RAM region.
    for d in frame["devices"].as_array().unwrap() {
        for p in d["processes"].as_array().unwrap() {
            assert!(p.get("gpu_sysmem_bytes").is_some(), "{p}");
        }
    }

    let schema = schema::Schema::load();
    let mut f = frame.clone();
    f["devices"][0]["sample"]["clocks_event"]["sw_power_cap_pct"] = serde_json::json!(140.0);
    assert!(
        schema.validate(&f).is_err(),
        "a share over 100 must not validate"
    );
    let mut f = frame.clone();
    f["devices"][0]["info"]["limits"]["persistence_mode"] = serde_json::json!("yes");
    assert!(schema.validate(&f).is_err(), "persistence is a bool");
    let mut f = frame.clone();
    f["devices"][2]["processes"][0]["gpu_sysmem_bytes"] = serde_json::json!(402_653_184u64);
    f["devices"][2]["processes"][0]["absence"] = serde_json::json!({"mem_bytes": "integrated"});
    if let Err(errs) = schema.validate(&f) {
        panic!("an iGPU process line violates the schema: {errs:#?}");
    }

    let spec = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/spec/ndjson-v1.md"
    ))
    .unwrap();
    for k in [
        "limits",
        "encoder_sessions",
        "encoder_fps",
        "encoder_latency_us",
        "clocks_event",
        "gpu_sysmem_bytes",
        "temp_target_c",
        "temp_shutdown_c",
        "temp_crit_c",
        "persistence_mode",
        "compute_mode",
    ] {
        assert!(spec.contains(&format!("`{k}`")), "spec must document {k}");
    }
}

/// Cycle-3 grading (metrics coverage): the NVML readings readable without root (JPEG /
/// OFA engines, thermal margin, FB reserved memory, PCIe replay counter, NvFBC stats,
/// per-process memory-controller share), Intel's requested clock and frequency table,
/// and the limiters in the driver's own terms are on the wire — documented in the spec,
/// validated by the schema, and a shape the schema must refuse is refused.
#[test]
fn v032_nvml_extras_intel_frequencies_and_limiter_names_are_on_the_wire() {
    let lines = run_once();
    let frame: Value = serde_json::from_str(&lines[0]).unwrap();
    let nv = &frame["devices"][0]["sample"];
    assert!(nv["mem_reserved_bytes"].is_u64(), "{nv}");
    assert!(nv["temp_margin_c"].is_number(), "{nv}");
    assert_eq!(nv["pcie_replay_count"], 0);
    // 0 capture sessions is a reading; nothing to average.
    assert_eq!(nv["fbc_sessions"], 0);
    assert!(
        nv["fbc_fps"].is_null() && nv["fbc_latency_us"].is_null(),
        "{nv}"
    );
    let names: Vec<&str> = nv["engines"]
        .as_array()
        .expect("NVIDIA JPEG/OFA engines")
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["JPEG", "OFA"]);
    assert!(nv["throttle_detail"].is_array(), "{nv}");
    // Intel (the mock Arc): the request beside the measured clock, and the table.
    let intel = &frame["devices"][2];
    assert!(intel["sample"]["requested_clock_mhz"].is_u64(), "{intel}");
    let l = &intel["info"]["limits"];
    assert_eq!(l["clock_floor_mhz"], 300);
    assert_eq!(l["clock_max_cap_mhz"], 2400);
    // AMD names no finer limiter: null, not [].
    assert!(frame["devices"][1]["sample"]["throttle_detail"].is_null());
    // Every process carries the key.
    for d in frame["devices"].as_array().unwrap() {
        for p in d["processes"].as_array().unwrap() {
            assert!(p.get("mem_bw_util_pct").is_some(), "{p}");
        }
    }

    let schema = schema::Schema::load();
    let mut f = frame.clone();
    f["devices"][0]["sample"]["throttle_detail"] = serde_json::json!("SW power cap");
    assert!(schema.validate(&f).is_err(), "throttle_detail is an array");
    let mut f = frame.clone();
    f["devices"][0]["sample"]["pcie_replay_count"] = serde_json::json!(-1);
    assert!(schema.validate(&f).is_err(), "a count is never negative");
    let mut f = frame.clone();
    f["devices"][0]["processes"][0]["mem_bw_util_pct"] = serde_json::json!(140.0);
    assert!(
        schema.validate(&f).is_err(),
        "a share over 100 must not validate"
    );
    let mut f = frame.clone();
    f["devices"][0]["sample"]["temp_margin_c"] = serde_json::json!(-4.0);
    f["devices"][0]["sample"]["fbc_sessions"] = serde_json::json!(1);
    f["devices"][0]["sample"]["fbc_fps"] = serde_json::json!(30);
    if let Err(errs) = schema.validate(&f) {
        panic!("a GPU past its slowdown threshold, capturing, violates the schema: {errs:#?}");
    }

    let spec = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/spec/ndjson-v1.md"
    ))
    .unwrap();
    for k in [
        "throttle_detail",
        "mem_reserved_bytes",
        "temp_margin_c",
        "pcie_replay_count",
        "fbc_sessions",
        "requested_clock_mhz",
        "mem_bw_util_pct",
        "clock_floor_mhz",
        "clock_efficient_mhz",
        "clock_min_cap_mhz",
        "clock_max_cap_mhz",
        "clock_boost_mhz",
    ] {
        assert!(spec.contains(&format!("`{k}`")), "spec must document {k}");
    }
}
