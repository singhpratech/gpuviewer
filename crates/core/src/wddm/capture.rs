//! `gpuviewer doctor --capture` on Windows ([`crate::os_capture`]): what DXGI, D3DKMT and
//! PDH answered on THIS machine, as two line-format fixture files — before this a Windows
//! reporter could paste `doctor` output but hand back nothing the tests could replay.
//!
//! - `wddm/adapters.txt` — one `adapter|…` line per DXGI hardware adapter (the fields of
//!   [`AdapterInfo`]) and one `perf|…` line with its D3DKMT `ADAPTERPERFDATA` answer.
//! - `wddm/pdh.txt` — one `pdh|<stream>|<counter>|<instance>|<cstatus>|<value>` line per
//!   PDH item of one collection of the five GPU streams, RAW: instance names
//!   [`parse_instance`] refuses and untrusted per-item statuses are kept, because an
//!   unfamiliar driver's naming is the finding. [`snapshot_from_pdh_text`] reads the file
//!   back into the [`PdhSnapshot`] the backends aggregate, applying the live gates.
//!
//! Pids in instance names are renumbered from 1000 in ascending order (the Linux capture's
//! rule): the shape survives, no real pid does. Writers and readers are pure and tested on
//! every OS; only [`live_files`] touches Windows.

use std::collections::BTreeMap;

use super::adapters::{AdapterInfo, PerfData};
use super::pdh::{
    item_value_is_trustworthy, parse_instance, PdhSnapshot, RawPdhItem, STREAM_PATHS,
};

pub const ADAPTERS_FILE: &str = "wddm/adapters.txt";
pub const PDH_FILE: &str = "wddm/pdh.txt";

/// Where renumbered pids start (the Linux capture's `FIRST_PID`).
const FIRST_PID: u32 = 1000;

/// A field as one line can hold it: `|` would shift the fields and a control character
/// would split the line, so both become `?`.
fn field(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() || c == '|' { '?' } else { c })
        .collect()
}

/// The `pid_<n>` value of an instance name, if it has one.
fn pid_of(instance: &str) -> Option<u32> {
    let mut toks = instance.split('_');
    while let Some(t) = toks.next() {
        if t == "pid" {
            return toks.next()?.parse().ok();
        }
    }
    None
}

/// `instance` with its `pid_<n>` value replaced through `map`.
fn renumber(instance: &str, map: &BTreeMap<u32, u32>) -> String {
    let toks: Vec<&str> = instance.split('_').collect();
    let mut out: Vec<String> = Vec::with_capacity(toks.len());
    let mut i = 0;
    while i < toks.len() {
        out.push(toks[i].to_string());
        if toks[i] == "pid" {
            if let Some(next) = toks.get(i + 1) {
                let new = next
                    .parse::<u32>()
                    .ok()
                    .and_then(|p| map.get(&p))
                    .map_or_else(|| next.to_string(), u32::to_string);
                out.push(new);
                i += 1;
            }
        }
        i += 1;
    }
    out.join("_")
}

/// The PDH fixture text for one collection's raw items.
pub fn pdh_text(header: &str, items: &[RawPdhItem]) -> String {
    let mut pids: Vec<u32> = items.iter().filter_map(|i| pid_of(&i.instance)).collect();
    pids.sort_unstable();
    pids.dedup();
    let map: BTreeMap<u32, u32> = pids
        .iter()
        .enumerate()
        .map(|(n, &p)| (p, FIRST_PID + n as u32))
        .collect();
    let mut out = format!(
        "# {header}\n# PDH GPU counters, one collection (pids renumbered from {FIRST_PID})\n\
         # pdh|<stream>|<counter>|<instance>|<cstatus>|<value>\n"
    );
    if items.is_empty() {
        out.push_str(
            "# absent: no PDH GPU counter answered (no WDDM 2.0 GPU, or PDH did not open)\n",
        );
    }
    for it in items {
        let counter = STREAM_PATHS.get(it.stream).copied().unwrap_or("?");
        out.push_str(&format!(
            "pdh|{}|{counter}|{}|0x{:08x}|{}\n",
            it.stream,
            field(&renumber(&it.instance, &map)),
            it.cstatus,
            it.value
        ));
    }
    out
}

/// Every `pdh|` line of a capture, back as raw items (malformed lines skipped).
pub fn parse_pdh_lines(text: &str) -> Vec<RawPdhItem> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.trim_end().strip_prefix("pdh|")?.splitn(5, '|');
            let stream: usize = f.next()?.parse().ok()?;
            let _counter = f.next()?;
            let instance = f.next()?.to_string();
            let cstatus = u32::from_str_radix(f.next()?.strip_prefix("0x")?, 16).ok()?;
            let value: f64 = f.next()?.parse().ok()?;
            (stream < STREAM_PATHS.len()).then_some(RawPdhItem {
                stream,
                instance,
                cstatus,
                value,
            })
        })
        .collect()
}

/// A capture read back as the snapshot the backends aggregate, with the live read's
/// gates: an untrusted status or an unparseable instance is skipped, as it is live.
pub fn snapshot_from_pdh_text(text: &str) -> PdhSnapshot {
    let mut snap = PdhSnapshot::default();
    for it in parse_pdh_lines(text) {
        if !item_value_is_trustworthy(it.cstatus) {
            continue;
        }
        let Some(parsed) = parse_instance(&it.instance) else {
            continue;
        };
        let out = match it.stream {
            0 => &mut snap.engine_util,
            1 => &mut snap.proc_dedicated,
            2 => &mut snap.proc_shared,
            3 => &mut snap.adapter_dedicated,
            _ => &mut snap.adapter_shared,
        };
        out.push((parsed, it.value));
    }
    snap
}

/// The adapters fixture text: each adapter and its D3DKMT performance answer.
pub fn adapters_text(header: &str, adapters: &[(AdapterInfo, Option<PerfData>)]) -> String {
    let mut out = format!(
        "# {header}\n# DXGI hardware adapters + D3DKMT ADAPTERPERFDATA\n\
         # adapter|<ordinal>|<vendor>|<device>|<luid_high>|<luid_low>|<dedicated>|<shared>|<bdf>|<name>\n\
         # perf|<ordinal>|<temp_deci_c>|<fan_rpm>|<mem_hz>|<max_fan_rpm> (or perf|<ordinal>|absent)\n"
    );
    if adapters.is_empty() {
        out.push_str("# absent: DXGI enumerated no hardware adapter\n");
    }
    for (a, perf) in adapters {
        out.push_str(&format!(
            "adapter|{}|0x{:04x}|0x{:04x}|{}|0x{:08x}|{}|{}|{}|{}\n",
            a.ordinal,
            a.vendor_id,
            a.device_id,
            a.luid_high,
            a.luid_low,
            a.dedicated_video_bytes,
            a.shared_system_bytes,
            a.pci_bdf.as_deref().map_or_else(|| "-".to_string(), field),
            field(&a.name)
        ));
        match perf {
            Some(p) => out.push_str(&format!(
                "perf|{}|{}|{}|{}|{}\n",
                a.ordinal,
                p.temperature_deci_c,
                p.fan_rpm,
                p.memory_frequency_hz,
                p.max_fan_rpm
                    .map_or_else(|| "-".to_string(), |r| r.to_string())
            )),
            None => out.push_str(&format!("perf|{}|absent\n", a.ordinal)),
        }
    }
    out
}

/// The `adapter|` and `perf|` lines back, keyed by ordinal (malformed lines skipped).
pub fn parse_adapters_text(text: &str) -> Vec<(AdapterInfo, Option<PerfData>)> {
    let hex = |s: &str| u32::from_str_radix(s.strip_prefix("0x")?, 16).ok();
    let mut out: Vec<(AdapterInfo, Option<PerfData>)> = Vec::new();
    for l in text.lines().map(str::trim_end) {
        if let Some(rest) = l.strip_prefix("adapter|") {
            let f: Vec<&str> = rest.splitn(9, '|').collect();
            let [ord, ven, dev, hi, lo, ded, sh, bdf, name] = f[..] else {
                continue;
            };
            let a = (|| {
                Some(AdapterInfo {
                    ordinal: ord.parse().ok()?,
                    name: name.to_string(),
                    vendor_id: hex(ven)?,
                    device_id: hex(dev)?,
                    luid_high: hi.parse().ok()?,
                    luid_low: hex(lo)?,
                    dedicated_video_bytes: ded.parse().ok()?,
                    shared_system_bytes: sh.parse().ok()?,
                    pci_bdf: (bdf != "-").then(|| bdf.to_string()),
                })
            })();
            if let Some(a) = a {
                out.push((a, None));
            }
        } else if let Some(rest) = l.strip_prefix("perf|") {
            let f: Vec<&str> = rest.split('|').collect();
            let Some(ord) = f.first().and_then(|o| o.parse::<u32>().ok()) else {
                continue;
            };
            let perf = match f[1..] {
                [t, fan, mem, max] => (|| {
                    Some(PerfData {
                        temperature_deci_c: t.parse().ok()?,
                        fan_rpm: fan.parse().ok()?,
                        memory_frequency_hz: mem.parse().ok()?,
                        max_fan_rpm: if max == "-" {
                            None
                        } else {
                            Some(max.parse().ok()?)
                        },
                    })
                })(),
                _ => None,
            };
            if let Some(slot) = out.iter_mut().find(|(a, _)| a.ordinal == ord) {
                slot.1 = perf;
            }
        }
    }
    out
}

/// This machine's answers: DXGI adapters with their D3DKMT performance data, and one PDH
/// collection (two samples a second apart — utilization is a rate).
#[cfg(target_os = "windows")]
pub fn live_files() -> Vec<crate::os_capture::CaptureFile> {
    use crate::os_capture::CaptureFile;
    let header = format!(
        "captured by gpuviewer {} doctor --capture",
        env!("CARGO_PKG_VERSION")
    );
    let adapters: Vec<(AdapterInfo, Option<PerfData>)> = super::adapters::enumerate()
        .into_iter()
        .map(|a| {
            let p = super::adapters::perf_data(a.luid_high, a.luid_low);
            (a, p)
        })
        .collect();
    let items = super::pdh::capture_items(std::time::Duration::from_secs(1));
    vec![
        CaptureFile {
            path: ADAPTERS_FILE.into(),
            contents: adapters_text(&header, &adapters),
        },
        CaptureFile {
            path: PDH_FILE.into(),
            contents: pdh_text(&header, &items),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wddm::pdh::{InstanceLuid, PDH_CSTATUS_INVALID_DATA, PDH_OK};

    fn item(stream: usize, instance: &str, cstatus: u32, value: f64) -> RawPdhItem {
        RawPdhItem {
            stream,
            instance: instance.into(),
            cstatus,
            value,
        }
    }

    /// Grading cycle 3, row 8: a Windows reporter could hand back no PDH data. The
    /// capture writes every raw item and reads back into the snapshot the backends
    /// aggregate — through the same gates as the live read — with every pid renumbered.
    #[test]
    fn pdh_capture_round_trips_with_pids_renumbered_and_live_gates() {
        let items = vec![
            item(
                0,
                "pid_4242_luid_0x00000000_0x0000C739_phys_0_eng_3_engtype_3D",
                PDH_OK,
                37.5,
            ),
            item(
                0,
                "pid_77_luid_0x00000000_0x0000C739_phys_0_eng_1_engtype_VideoDecode",
                PDH_OK,
                0.0,
            ),
            // Untrusted status and an unknown naming: kept raw, skipped on read-back.
            item(
                0,
                "pid_77_luid_0x00000000_0x0000C739_phys_0_eng_2_engtype_Copy",
                PDH_CSTATUS_INVALID_DATA,
                99.0,
            ),
            item(
                1,
                "pid_4242_luid_0x00000000_0x0000C739_phys_0",
                PDH_OK,
                1.5e9,
            ),
            item(3, "luid_0x00000000_0x0000C739_phys_0", PDH_OK, 2.0e9),
            item(4, "a_driver_we_have_never_seen", PDH_OK, 5.0),
        ];
        let text = pdh_text("h", &items);
        assert!(
            !text.contains("4242") && !text.contains("pid_77_"),
            "{text}"
        );
        assert!(
            text.contains("pid_1000_") && text.contains("pid_1001_"),
            "{text}"
        );
        assert!(
            text.contains("a_driver_we_have_never_seen"),
            "raw names are kept"
        );
        let back = parse_pdh_lines(&text);
        assert_eq!(back.len(), items.len());
        assert_eq!(back[2].cstatus, PDH_CSTATUS_INVALID_DATA);
        let snap = snapshot_from_pdh_text(&text);
        assert_eq!(
            snap.engine_util.len(),
            2,
            "the untrusted Copy item is skipped"
        );
        assert_eq!(
            snap.engine_util[0].0.pid,
            Some(1001),
            "4242 → second-lowest"
        );
        assert_eq!(snap.engine_util[0].0.engtype.as_deref(), Some("3D"));
        assert_eq!(snap.engine_util[0].1, 37.5);
        assert_eq!(snap.engine_util[1].0.pid, Some(1000), "77 → lowest");
        assert_eq!(snap.proc_dedicated[0].1, 1.5e9);
        assert_eq!(
            snap.adapter_dedicated[0].0.luid,
            Some(InstanceLuid(0, 0xC739))
        );
        assert!(snap.adapter_shared.is_empty(), "unparseable name skipped");
        // Nothing answered: the file says so and reads back empty.
        let none = pdh_text("h", &[]);
        assert!(none.contains("# absent: "));
        assert_eq!(snapshot_from_pdh_text(&none), PdhSnapshot::default());
    }

    #[test]
    fn adapters_capture_round_trips_and_cannot_be_split_by_a_name() {
        let a = AdapterInfo {
            ordinal: 0,
            name: "NVIDIA GeForce RTX 4090 Laptop GPU".into(),
            vendor_id: 0x10de,
            device_id: 0x2757,
            luid_high: 0,
            luid_low: 0xC739,
            dedicated_video_bytes: 16 << 30,
            shared_system_bytes: 8 << 30,
            pci_bdf: Some("0000:01:00.0".into()),
        };
        let b = AdapterInfo {
            ordinal: 1,
            name: "Intel(R) Iris(R) Xe Graphics".into(),
            vendor_id: 0x8086,
            device_id: 0xa7a0,
            luid_high: -1,
            luid_low: 0x1_0000,
            dedicated_video_bytes: 128 << 20,
            shared_system_bytes: 8 << 30,
            pci_bdf: None,
        };
        let perf = PerfData {
            temperature_deci_c: 451,
            fan_rpm: 0,
            memory_frequency_hz: 8_001_000_000,
            max_fan_rpm: None,
        };
        let adapters = vec![(a.clone(), Some(perf)), (b.clone(), None)];
        let text = adapters_text("h", &adapters);
        assert_eq!(parse_adapters_text(&text), adapters);
        let hostile = AdapterInfo {
            name: "Evil|GPU\nadapter|9".into(),
            ..b
        };
        let t = adapters_text("h", &[(hostile, None)]);
        let back = parse_adapters_text(&t);
        assert_eq!(back.len(), 1, "{t}");
        assert_eq!(back[0].0.name, "Evil?GPU?adapter?9");
        assert!(adapters_text("h", &[]).contains("# absent: "));
    }

    /// A capture is untrusted input once it is a fixture: mutated files never panic, and
    /// whatever reads back is in range (a stream index past the five is refused).
    #[test]
    fn capture_readers_never_panic_on_mutated_files() {
        let mut rng = crate::fuzz::Rng::new(0x9d4);
        let pdh = pdh_text(
            "h",
            &[
                item(0, "pid_9_luid_0x0_0x1_phys_0_eng_0_engtype_3D", PDH_OK, 3.0),
                item(3, "luid_0x0_0x1_phys_0", PDH_OK, 7.0),
            ],
        );
        let ad = "adapter|0|0x10de|0x2757|0|0x0000c739|1|2|-|GPU\nperf|0|451|0|8|-\n";
        // Few iterations under Miri (ci.yml runs `wddm::` there; interpreted, 20k would
        // take most of an hour), the full loop natively.
        let iters = if cfg!(miri) { 200 } else { 20_000 };
        for _ in 0..iters {
            let t = match rng.below(3) {
                0 => rng.mutate(&pdh),
                1 => rng.mutate(ad),
                _ => rng.text(160),
            };
            for it in parse_pdh_lines(&t) {
                assert!(it.stream < STREAM_PATHS.len());
            }
            let _ = snapshot_from_pdh_text(&t);
            let _ = parse_adapters_text(&t);
        }
    }
}
