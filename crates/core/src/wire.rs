//! The NDJSON v1 contract (docs/spec/ndjson-v1.md) as a typed consumer reads it — the
//! desktop GUI's decoder. It lives in core (a library, beside the model it decodes into)
//! so the cargo-fuzz `ndjson_frame` target calls the same code the window runs.
//!
//! The GUI never links the collector: it runs `gpuviewer --json` as a child and folds
//! these lines, exactly like the tray. Deserialization reuses the core model types
//! (`DynamicSample`, `ProcessSample`, `HostSample`, `Event`) — they are the types the
//! stream is serialized FROM — with the compatibility promise applied on top:
//! unknown fields are ignored (serde's default), unknown `"type"` values and lines whose
//! `"v"` is not 1 are skipped, and an event whose `kind` this build does not know is
//! skipped rather than failing the stream (rule c).

use crate::{DeviceId, DynamicSample, Event, HostSample, ProcessSample, Vendor};
use serde::Deserialize;

/// One frame line: every device sampled in one collection tick.
#[derive(Clone, Debug, Deserialize)]
pub struct Frame {
    pub ts_ms: u64,
    pub devices: Vec<WireDevice>,
    /// `null` (or absent, from a pre-0.3 binary) = the host could not be read.
    #[serde(default)]
    pub host: Option<HostSample>,
    /// The collector's announced sleep before the next frame (adaptive backoff), ms.
    /// `None` from a binary that predates the field.
    #[serde(default)]
    pub cadence_ms: Option<u64>,
    /// Backends that failed and boards that could not be opened this session (additive,
    /// 0.3): present but not monitored, with the observed cause. Empty from a binary that
    /// predates the field — which then says nothing, never "every GPU is shown".
    #[serde(default)]
    pub unmonitored: Vec<crate::Unmonitored>,
}

/// A frame's device object.
#[derive(Clone, Debug, Deserialize)]
pub struct WireDevice {
    pub id: DeviceId,
    pub name: String,
    #[serde(default)]
    pub mem_total_bytes: Option<u64>,
    /// `None` = the device did not answer this tick (the gap must stay a gap).
    #[serde(default)]
    pub sample: Option<DynamicSample>,
    /// `None` = the process probe FAILED (unknown list); `Some([])` = observed empty.
    #[serde(default)]
    pub processes: Option<Vec<ProcessSample>>,
    /// Static facts (additive, 0.3+). Absent from older binaries: everything it would
    /// say is then unknown, and rendered as such.
    #[serde(default)]
    pub info: Option<DeviceInfo>,
}

/// The device `info` object. Every field optional: `None` = not exposed (or an older
/// binary that does not send it) — never a default value standing in for a reading.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct DeviceInfo {
    /// Kept as the raw token so an unknown future vendor does not fail the frame.
    #[serde(default)]
    pub vendor: Option<String>,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub driver_version: Option<String>,
    #[serde(default)]
    pub power_limit_mw: Option<u32>,
    #[serde(default)]
    pub max_sm_clock_mhz: Option<u32>,
    #[serde(default)]
    pub temp_slowdown_c: Option<f32>,
    #[serde(default)]
    pub pcie_max_gen: Option<u32>,
    #[serde(default)]
    pub pcie_max_width: Option<u32>,
    /// Power-limit range, temperature thresholds, top clocks, persistence/compute mode
    /// (additive, 0.3) — all `None` from an older binary.
    #[serde(default)]
    pub limits: crate::DeviceLimits,
    #[serde(default)]
    pub process_hint: Option<String>,
    #[serde(default)]
    pub source_caveat: Option<String>,
}

impl DeviceInfo {
    fn make_printable(&mut self) {
        for s in [
            &mut self.vendor,
            &mut self.backend,
            &mut self.driver_version,
            &mut self.process_hint,
            &mut self.source_caveat,
        ] {
            crate::make_printable_opt(s);
        }
    }

    pub fn vendor(&self) -> Vendor {
        match self.vendor.as_deref() {
            Some("nvidia") => Vendor::Nvidia,
            Some("amd") => Vendor::Amd,
            Some("intel") => Vendor::Intel,
            Some("apple") => Vendor::Apple,
            _ => Vendor::Unknown,
        }
    }
}

/// One routed stdout line.
#[derive(Clone, Debug)]
pub enum Line {
    Frame(Box<Frame>),
    Event(Box<Event>),
    /// A line this build does not speak (another `v`, an unknown `type` or event `kind`),
    /// or not JSON at all. Skipped per the compatibility promise.
    Ignored,
}

/// The routing keys of a line, everything else skipped.
#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    v: Option<u64>,
    #[serde(default, rename = "type")]
    ty: Option<String>,
}

/// Route and decode one NDJSON line. Never panics, never errors: anything that is not a
/// v1 frame or a known v1 event is [`Line::Ignored`].
pub fn parse_line(line: &str) -> Line {
    let line = line.trim();
    // Fast path: one cheap routing pass (every other key skipped by the tokenizer,
    // nothing materialized), then a direct typed decode. At the documented scale a frame
    // is ~42 MB, and building a `Value` tree first and converting it (`from_value`)
    // doubled the decode on the window's update path. Anything the fast path refuses
    // (a duplicated key, a wrong-typed `v`) takes the original `Value` route below, so
    // the fast path never rejects a line the loose route would accept.
    if let Ok(env) = serde_json::from_str::<Envelope>(line) {
        if env.v != Some(1) {
            return Line::Ignored;
        }
        match env.ty.as_deref() {
            Some("frame") => {
                if let Ok(f) = serde_json::from_str::<Frame>(line) {
                    return Line::Frame(Box::new(f)).printable();
                }
            }
            Some("event") => {
                if let Ok(e) = serde_json::from_str::<Event>(line) {
                    return Line::Event(Box::new(e)).printable();
                }
            }
            _ => return Line::Ignored,
        }
    }
    parse_via_value(line).printable()
}

impl Line {
    /// Every display string cleaned at the load boundary ([`crate::printable`]):
    /// a process name another local user set with `prctl` (`"py\nGPU1 …"`), or a bidi
    /// override in a device name, must not forge or reorder text inside a row.
    fn printable(mut self) -> Self {
        match &mut self {
            Line::Frame(f) => {
                for d in &mut f.devices {
                    crate::make_printable(&mut d.name);
                    if let Some(info) = &mut d.info {
                        info.make_printable();
                    }
                    for p in d.processes.iter_mut().flatten() {
                        p.make_printable();
                    }
                }
                for u in &mut f.unmonitored {
                    crate::make_printable(&mut u.backend);
                    crate::make_printable(&mut u.reason);
                }
            }
            Line::Event(e) => e.make_printable(),
            Line::Ignored => {}
        }
        self
    }
}

/// The loose route: a `Value` tree first, then the typed decode.
fn parse_via_value(line: &str) -> Line {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return Line::Ignored;
    };
    if v.get("v").and_then(serde_json::Value::as_u64) != Some(1) {
        return Line::Ignored;
    }
    match v.get("type").and_then(serde_json::Value::as_str) {
        Some("frame") => serde_json::from_value::<Frame>(v)
            .map(|f| Line::Frame(Box::new(f)))
            .unwrap_or(Line::Ignored),
        // The envelope keys (`v`, `type`) are unknown fields to `Event`: ignored.
        Some("event") => serde_json::from_value::<Event>(v)
            .map(|e| Line::Event(Box::new(e)))
            .unwrap_or(Line::Ignored),
        _ => Line::Ignored,
    }
}

/// `gpuviewer report --json` (one `"type":"report"` object).
#[derive(Clone, Debug, Deserialize)]
pub struct Report {
    pub from_ms: u64,
    pub to_ms: u64,
    pub devices: Vec<ReportDevice>,
    /// Decoded tolerantly: unknown kinds are dropped, not fatal.
    #[serde(default, deserialize_with = "tolerant_events")]
    pub events: Vec<Event>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ReportDevice {
    pub name: String,
    #[serde(default)]
    pub has_samples: bool,
    #[serde(default)]
    pub util_avg_pct: Option<f32>,
    #[serde(default)]
    pub util_max_pct: Option<f32>,
    #[serde(default)]
    pub temp_max_c: Option<f32>,
    #[serde(default)]
    pub mem_max_bytes: Option<u64>,
    /// `None` when throttling was never observable in the window (the report emits
    /// `null`) — rendered as "not observable", never as 0.
    #[serde(default)]
    pub throttle_buckets: Option<u64>,
    /// Width of the counted buckets, seconds (60 or 10); `None` from an older binary.
    #[serde(default)]
    pub bucket_s: Option<u64>,
}

fn tolerant_events<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Event>, D::Error> {
    let raw = Vec::<serde_json::Value>::deserialize(d)?;
    Ok(raw
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

/// Parse the report subcommand's stdout.
pub fn parse_report(stdout: &str) -> Result<Report, String> {
    let line = stdout
        .lines()
        .find(|l| !l.trim().is_empty())
        .ok_or("report printed nothing")?;
    let v: serde_json::Value =
        serde_json::from_str(line).map_err(|e| format!("report is not JSON: {e}"))?;
    if v.get("type").and_then(serde_json::Value::as_str) != Some("report") {
        return Err("not a report object".into());
    }
    let mut r: Report = serde_json::from_value(v).map_err(|e| format!("report shape: {e}"))?;
    for d in &mut r.devices {
        crate::make_printable(&mut d.name);
    }
    for e in &mut r.events {
        e.make_printable();
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Confidence, EventKind};

    const FRAME: &str = r#"{"v":1,"type":"frame","ts_ms":1780000000000,"devices":[
      {"id":"0000:01:00.0","name":"GeForce RTX 4090","mem_total_bytes":25769803776,
       "sample":{"ts_ms":1780000000000,"util_pct":97.2,"util_engine":null,
         "mem_used_bytes":21354232313,"power_mw":400176,"temp_c":74.1,"fan_pct":62.0,
         "sm_clock_mhz":2447,"mem_clock_mhz":10500,"encoder_pct":0.0,"decoder_pct":null,
         "throttle":{"thermal":true,"power_cap":false,"hw_slowdown":false,"sync_boost":false,"other":false},
         "power_limit_mw":450000,"pcie_gen":4,"pcie_width":16,"brand_new_field":7},
       "processes":[{"pid":4521,"name":"python","kind":"compute","mem_bytes":null,
         "util_pct":96.0,"cpu_pct":null,"container":null,"cmdline":"python train.py",
         "user":"alice","start_ms":1779999000000}],
       "info":{"vendor":"nvidia","backend":"nvidia","driver_version":"580","power_limit_mw":450000,
         "max_sm_clock_mhz":3105,"temp_slowdown_c":87.0,"pcie_max_gen":4,"pcie_max_width":16,
         "process_hint":null,"source_caveat":null}},
      {"id":"0000:00:02.0","name":"Intel","mem_total_bytes":null,"sample":null,"processes":null}
    ],"host":{"ts_ms":1780000000000,"cpu_pct":null,"mem_used_bytes":5,"mem_total_bytes":10}}"#;

    #[test]
    fn frame_decodes_with_nulls_kept_as_none() {
        let Line::Frame(f) = parse_line(&FRAME.replace('\n', "")) else {
            panic!("frame expected")
        };
        assert_eq!(f.devices.len(), 2);
        let d = &f.devices[0];
        let s = d.sample.as_ref().unwrap();
        assert_eq!(s.util_pct, Some(97.2));
        assert_eq!(s.decoder_pct, None, "null stays None, never 0");
        assert!(s.throttle.unwrap().thermal);
        let p = &d.processes.as_ref().unwrap()[0];
        assert_eq!(p.mem_bytes, None);
        assert_eq!(p.user.as_deref(), Some("alice"));
        let info = d.info.as_ref().unwrap();
        assert_eq!(info.vendor(), Vendor::Nvidia);
        assert_eq!(info.temp_slowdown_c, Some(87.0));
        // The failed probe and the silent device stay distinguishable from empties.
        let i = &f.devices[1];
        assert!(i.sample.is_none() && i.processes.is_none() && i.info.is_none());
        assert_eq!(f.host.as_ref().unwrap().cpu_pct, None);
    }

    #[test]
    fn events_decode_and_unknown_shapes_are_skipped() {
        let ev = r#"{"v":1,"type":"event","ts_ms":5,"device":"0000:01:00.0","kind":"idle_gap",
            "severity":"info","confidence":"likely","title":"GPU0 idle — likely a stall","evidence":"x"}"#;
        let Line::Event(e) = parse_line(&ev.replace('\n', "")) else {
            panic!("event expected")
        };
        assert_eq!(e.kind, EventKind::IdleGap);
        assert_eq!(e.confidence, Confidence::Likely);
        // Rule (c): unknown kind / type / version are skipped, never fatal.
        let unknown_kind = ev.replace("idle_gap", "quantum_flux");
        assert!(matches!(parse_line(&unknown_kind), Line::Ignored));
        assert!(matches!(
            parse_line(r#"{"v":1,"type":"heartbeat"}"#),
            Line::Ignored
        ));
        assert!(matches!(
            parse_line(&FRAME.replace("\"v\":1", "\"v\":2")),
            Line::Ignored
        ));
        assert!(matches!(parse_line("not json"), Line::Ignored));
        assert!(matches!(parse_line(""), Line::Ignored));
    }

    #[test]
    fn pre_info_binaries_still_decode() {
        // A 0.2 frame: no host, no info, no 0.3 sample fields.
        let old = r#"{"v":1,"type":"frame","ts_ms":1,"devices":[{"id":"a","name":"n",
            "mem_total_bytes":null,"sample":{"ts_ms":1,"util_pct":null,"mem_used_bytes":null,
            "power_mw":null,"temp_c":null,"fan_pct":null,"sm_clock_mhz":null,"mem_clock_mhz":null,
            "encoder_pct":null,"decoder_pct":null},"processes":[]}]}"#;
        let Line::Frame(f) = parse_line(&old.replace('\n', "")) else {
            panic!("old frame must decode")
        };
        assert!(f.host.is_none());
        assert!(f.devices[0].info.is_none());
        assert_eq!(f.devices[0].sample.as_ref().unwrap().throttle, None);
        assert_eq!(f.devices[0].processes.as_deref(), Some(&[][..]));
    }

    #[test]
    fn report_parses_and_drops_unknown_event_kinds() {
        let r = r#"{"v":1,"type":"report","from_ms":1,"to_ms":2,"devices":[{"id":"a","name":"GPU",
            "has_samples":true,"util_avg_pct":50.0,"util_max_pct":99.0,"temp_max_c":null,
            "mem_max_bytes":10,"throttle_buckets":3}],"events":[
            {"ts_ms":1,"device":"a","kind":"throttle_start","severity":"warning","confidence":"fact","title":"t","evidence":"e"},
            {"ts_ms":1,"device":"a","kind":"from_the_future","severity":"info","confidence":"fact","title":"t","evidence":"e"}]}"#;
        let rep = parse_report(&r.replace('\n', "")).unwrap();
        assert_eq!(rep.devices[0].temp_max_c, None);
        assert_eq!(rep.devices[0].throttle_buckets, Some(3));
        assert_eq!(rep.events.len(), 1);
        assert!(parse_report("").is_err());
        assert!(parse_report(r#"{"type":"frame"}"#).is_err());
    }

    /// Break-it: mutated/garbage stdout lines through the router (stamps at the u64
    /// edges, wrong types, truncation). Never panics, and the fast path agrees with the
    /// loose route. The GUI's `live` tests feed the same mutations into its live model.
    #[test]
    fn hostile_lines_never_panic_the_router() {
        let base = FRAME.replace('\n', "");
        let tokens = [
            "null",
            "-1",
            "0",
            "18446744073709551615",
            "1e400",
            "\"日本🙂\"",
            "{}",
            "[]",
            "true",
            "\"",
            ",",
            "}",
            ":",
        ];
        let mut x: u64 = 0x91E;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..if cfg!(miri) { 100 } else { 20_000 } {
            let mut t: Vec<char> = base.chars().collect();
            for _ in 0..=(next() % 4) {
                let at = (next() as usize) % t.len().max(1);
                match next() % 4 {
                    0 if !t.is_empty() => {
                        t.remove(at);
                    }
                    1 => t.truncate(at),
                    _ => {
                        for (k, c) in tokens[(next() as usize) % tokens.len()].chars().enumerate() {
                            t.insert(at.min(t.len()) + k, c);
                        }
                    }
                }
            }
            let line: String = t.into_iter().collect();
            // Differential: whatever the loose `Value` route decodes, the fast path
            // decodes identically (it may additionally accept an out-of-range number
            // in a key nobody reads).
            let (fast, loose) = (parse_line(&line), parse_via_value(line.trim()).printable());
            if !matches!(loose, Line::Ignored) {
                assert_eq!(format!("{fast:?}"), format!("{loose:?}"), "{line:?}");
            }
        }
    }
}
