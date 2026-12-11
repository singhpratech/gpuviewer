//! The vendor-specific readings beyond the dashboard's core set — BAR1, GTT, the ECC
//! family, the graphics/video clocks, PCIe traffic, combined media, RC6, MIG and NVLink —
//! formatted ONCE for both front ends: the TUI's `i` info panel and the GUI's reading
//! chips render the same rows with the same words.
//!
//! Rules (the honesty contract, applied here so neither front end can drift):
//! - a row exists only for a reading its source could ever give
//!   ([`crate::absence::applies`]): "no BAR1" on an Intel iGPU is noise, not information;
//! - an absent reading is `None` — the caller draws "—" and asks
//!   [`crate::absence::why_absent_in`] (with [`VendorRow::key`]) for the observed cause;
//!   a value is never a zero standing in for "unknown";
//! - BAR1 and GTT are their own readings, never VRAM; AMD's media figure is encode and
//!   decode COMBINED and says so; MIG is device-level only.

use crate::absence;
use crate::model::{ClocksEventTime, DeviceLimits, DynamicSample, Vendor};

/// The backend name whose rows a device gets: its own, except the mock — which
/// simulates all three vendors under one backend name — scoped to the vendor it plays,
/// so the simulated NVIDIA board shows no GTT/RC6 rows (and the Intel one no BAR1).
pub fn scope_backend(backend: &str, vendor: Vendor) -> &str {
    match (backend, vendor) {
        ("mock", Vendor::Nvidia) => "nvidia",
        ("mock", Vendor::Amd) => "amd",
        ("mock", Vendor::Intel) => "intel",
        _ => backend,
    }
}

/// The name of the sensor behind `DynamicSample::temp_c`, per source: NVML's
/// `NVML_TEMPERATURE_GPU` is the GPU CORE die sensor ("core"); amdgpu headlines the
/// "edge" channel; i915/xe report the package sensor ("package"); WDDM and Apple never
/// read a temperature (labelled plainly "GPU"). Calling NVIDIA's reading "edge" was a
/// false claim about which sensor it is.
pub fn temp_label(backend: &str, vendor: Vendor) -> &'static str {
    match scope_backend(backend, vendor) {
        "nvidia" => "core",
        "amd" => "edge",
        "intel" => "package",
        // An unknown backend (an older binary's frame without `info`): the vendor's own
        // native sensor is the only one that could have produced a reading.
        "" => match vendor {
            Vendor::Nvidia => "core",
            Vendor::Amd => "edge",
            Vendor::Intel => "package",
            _ => "GPU",
        },
        _ => "GPU",
    }
}

/// One reading row.
#[derive(Clone, Debug, PartialEq)]
pub struct VendorRow {
    /// The short label ("BAR1", "ECC").
    pub label: &'static str,
    /// The reading's name in [`crate::absence`] — what to ask `why_absent_in` when
    /// `value` is `None`.
    pub key: &'static str,
    /// The formatted reading, `None` when unread this tick.
    pub value: Option<String>,
    /// What the number is ("aperture, not VRAM"): context, never a second reading.
    pub note: &'static str,
    /// A rare-hardware reading (MIG, NVLink, page retirement, row remapping): compact
    /// views may hide it while it is absent; full views (the info panel) still list it.
    pub rare: bool,
}

/// The remapped-rows note beside a readable ECC counter.
pub const REMAP_NOTE_ECC: &str = "memory rows replaced after errors";
/// The remapped-rows note with no readable ECC counter (consumer boards): the driver's
/// own count, never presented as a memory-health check.
pub const REMAP_NOTE_NO_ECC: &str = "the driver's count; no ECC here — not a health check";

/// A recorded remapped-row count as the replay views and `report` print it: beside a
/// recorded ECC counter the bare count, else the count tagged "(no ECC counter)" — a
/// GeForce board's 0 is the driver's count, not a memory-health check (the live note,
/// [`REMAP_NOTE_NO_ECC`], says the same at length).
pub fn recorded_remap(rows: u64, ecc_recorded: bool) -> String {
    if ecc_recorded {
        rows.to_string()
    } else {
        format!("{rows} (no ECC counter)")
    }
}

/// `"9 MiB of 16 GiB"`, or the used half alone when the total is unread.
fn of_total(
    used: Option<u64>,
    total: Option<u64>,
    bytes: &dyn Fn(u64) -> String,
) -> Option<String> {
    let used = used?;
    Some(match total {
        Some(t) => format!("{} of {}", bytes(used), bytes(t)),
        None => bytes(used),
    })
}

/// KB/s as NVML reports it, shown as KB/s below 1000 and MB/s (÷1000) above.
pub fn fmt_kb_s(kb: u32) -> String {
    if kb >= 1000 {
        format!("{:.0} MB/s", f64::from(kb) / 1000.0)
    } else {
        format!("{kb} KB/s")
    }
}

/// Both halves of a pair, each "—" alone when unread; `None` when both are.
fn pair(a: Option<String>, b: Option<String>, sep: &str) -> Option<String> {
    if a.is_none() && b.is_none() {
        return None;
    }
    let d = |v: Option<String>| v.unwrap_or_else(|| "—".into());
    Some(format!("{}{sep}{}", d(a), d(b)))
}

/// NVML's encoder statistics: the session count is the reading; the fps / latency
/// averages exist only while a session runs (0 sessions → none to average, never "0 fps").
fn encoder_value(s: &DynamicSample) -> Option<String> {
    let n = s.encoder_sessions?;
    let mut v = format!("{n} session{}", if n == 1 { "" } else { "s" });
    if let Some(f) = s.encoder_fps {
        v.push_str(&format!(" · {f} fps"));
    }
    if let Some(l) = s.encoder_latency_us {
        v.push_str(&format!(" · {l} µs"));
    }
    Some(v)
}

/// NvFBC capture statistics, shaped like the encoder's: the session count is the reading,
/// the averages exist only while a session runs.
fn fbc_value(s: &DynamicSample) -> Option<String> {
    let n = s.fbc_sessions?;
    let mut v = format!("{n} session{}", if n == 1 { "" } else { "s" });
    if let Some(f) = s.fbc_fps {
        v.push_str(&format!(" · {f} fps"));
    }
    if let Some(l) = s.fbc_latency_us {
        v.push_str(&format!(" · {l} µs"));
    }
    Some(v)
}

/// The thermal margin in words: distance to the slowdown threshold, or how far PAST it.
fn margin_value(c: f32) -> String {
    if c < 0.0 {
        format!("{:.0}°C PAST slowdown", -c)
    } else {
        format!("{c:.0}°C to slowdown")
    }
}

/// The per-engine readings, "JPEG 0% · OFA 3%"; an observed empty list is "none named".
fn engines_value(s: &DynamicSample) -> Option<String> {
    let e = s.engines.as_ref()?;
    if e.is_empty() {
        return Some("none named".into());
    }
    Some(
        e.iter()
            .map(|e| format!("{} {:.0}%", crate::printable(&e.name), e.pct))
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

/// The active limiters in the source's own terms; an observed empty list is "none".
fn limiters_value(s: &DynamicSample) -> Option<String> {
    let d = s.throttle_detail.as_ref()?;
    Some(if d.is_empty() {
        "none active".into()
    } else {
        d.iter()
            .map(|n| crate::printable(n).into_owned())
            .collect::<Vec<_>>()
            .join(" · ")
    })
}

/// The clocks-event shares: each reason that held the clocks for part of the interval,
/// or "not held" when every READ counter stayed flat (unread ones are named "—").
fn clocks_event_value(c: &ClocksEventTime) -> Option<String> {
    if c.is_empty() {
        return None;
    }
    let parts = [
        ("SW power cap", c.sw_power_cap_pct),
        ("sync boost", c.sync_boost_pct),
        ("SW thermal", c.sw_thermal_pct),
        ("HW thermal", c.hw_thermal_pct),
        ("HW power brake", c.hw_power_brake_pct),
    ];
    let held: Vec<String> = parts
        .iter()
        .filter_map(|(n, v)| v.filter(|p| *p >= 0.5).map(|p| format!("{n} {p:.0}%")))
        .collect();
    Some(if held.is_empty() {
        "not held this interval".into()
    } else {
        held.join(" · ")
    })
}

/// The once-read limits and thresholds ([`crate::model::DeviceLimits`]) as rows, in
/// [`absence::STATIC_TABLE`] order minus "slowdown at" (front ends show that beside the
/// temperatures). `key` is the static metric name: ask
/// [`absence::why_static_absent_in`] for a `None` value's reason. Only facts `backend`
/// could ever report get a row.
pub fn limit_rows(backend: &str, l: &DeviceLimits) -> Vec<VendorRow> {
    let c = |v: Option<f32>| v.map(|t| format!("{t:.0}°C"));
    let w = |mw: u32| format!("{:.0} W", f64::from(mw) / 1000.0);
    let mhz = |v: Option<u32>| v.map(|m| format!("{m} MHz"));
    // Labels fit the TUI's 13-column label gutter; `key` keeps the full metric name.
    let short = |key: &'static str| match key {
        "max operating temp" => "max op temp",
        "junction critical" => "jct critical",
        "junction shutdown" => "jct shutdown",
        "default power limit" => "default limit",
        "power limit range" => "limit range",
        "max video clock" => "max video clk",
        "persistence mode" => "persistence",
        "efficient clock" => "efficient clk",
        k => k,
    };
    let row = |key: &'static str, value: Option<String>, note: &'static str| VendorRow {
        label: short(key),
        key,
        value,
        note,
        rare: false,
    };
    let range = match (l.power_limit_min_mw, l.power_limit_max_mw) {
        (None, None) => None,
        (a, b) => Some(format!(
            "{} – {}",
            a.map(w).unwrap_or_else(|| "—".into()),
            b.map(w).unwrap_or_else(|| "—".into())
        )),
    };
    let all = [
        row(
            "target temp",
            c(l.temp_target_c),
            "boost targets this temperature",
        ),
        row(
            "max operating temp",
            c(l.temp_max_op_c),
            "highest temperature for normal operation",
        ),
        row(
            "mem max temp",
            c(l.temp_mem_max_op_c),
            "memory sensor limit",
        ),
        row("critical at", c(l.temp_crit_c), "hwmon temp*_crit (edge)"),
        row(
            "shutdown at",
            c(l.temp_shutdown_c),
            "the GPU powers off at this temperature",
        ),
        row(
            "junction critical",
            c(l.temp_junction_crit_c),
            "hotspot sensor",
        ),
        row(
            "junction shutdown",
            c(l.temp_junction_shutdown_c),
            "hotspot sensor",
        ),
        row("mem critical", c(l.temp_mem_crit_c), "memory sensor"),
        row("mem shutdown", c(l.temp_mem_shutdown_c), "memory sensor"),
        row(
            "default power limit",
            l.power_limit_default_mw.map(w),
            "the board's default cap",
        ),
        row("power limit range", range, "the cap can be set within this"),
        row(
            "max mem clock",
            mhz(l.max_mem_clock_mhz),
            "hardware maximum",
        ),
        row(
            "max video clock",
            mhz(l.max_video_clock_mhz),
            "hardware maximum",
        ),
        row(
            "persistence mode",
            l.persistence_mode
                .map(|p| if p { "on" } else { "off" }.to_string()),
            "driver stays loaded with no client",
        ),
        row(
            "compute mode",
            l.compute_mode.clone(),
            "who may create contexts",
        ),
        row(
            "clock floor",
            mhz(l.clock_floor_mhz),
            "hardware minimum (RPn)",
        ),
        row(
            "efficient clock",
            mhz(l.clock_efficient_mhz),
            "the GT's efficient frequency (RP1 / RPe)",
        ),
        row(
            "min clock cap",
            mhz(l.clock_min_cap_mhz),
            "user-set floor (sysfs, not hardware)",
        ),
        row(
            "max clock cap",
            mhz(l.clock_max_cap_mhz),
            "user-set ceiling — below RP0 it caps the GPU",
        ),
        row(
            "boost clock",
            mhz(l.clock_boost_mhz),
            "requested while a client waits on the GPU",
        ),
    ];
    all.into_iter()
        .filter(|r| absence::static_applies(backend, r.key))
        .collect()
}

/// The vendor rows for `backend`'s sample `s`, in display order. `bytes` formats a byte
/// count in the caller's unit (the GUI honors its binary/decimal setting).
pub fn vendor_rows(
    backend: &str,
    s: &DynamicSample,
    bytes: &dyn Fn(u64) -> String,
) -> Vec<VendorRow> {
    // NVIDIA's row remapper answers on boards without ECC too (a GeForce RTX 4090 Laptop:
    // 0 / 0). Its count is real, but with no readable ECC counter beside it a zero is
    // not a verdict on the memory's health — the note says so wherever it is shown.
    let remap_note = if s.ecc_uncorrected.is_some() || s.ecc_corrected.is_some() {
        REMAP_NOTE_ECC
    } else {
        REMAP_NOTE_NO_ECC
    };
    let all = [
        VendorRow {
            label: "limiters",
            key: "throttle reasons",
            value: limiters_value(s),
            note: "active limiters, in the driver's own terms",
            rare: false,
        },
        VendorRow {
            label: "engines",
            key: "engines",
            value: engines_value(s),
            note: "per-engine busy (duty-cycle)",
            rare: false,
        },
        VendorRow {
            label: "requested",
            key: "requested clock",
            value: s.requested_clock_mhz.map(|m| format!("{m} MHz")),
            note: "the frequency the driver asks for; the clock is measured",
            rare: false,
        },
        VendorRow {
            label: "margin",
            key: "thermal margin",
            value: s.temp_margin_c.map(margin_value),
            note: "distance to the nearest thermal slowdown threshold",
            rare: false,
        },
        VendorRow {
            label: "reserved",
            key: "fb reserved",
            value: s.mem_reserved_bytes.map(bytes),
            note: "VRAM the driver keeps — neither used nor free",
            rare: false,
        },
        VendorRow {
            label: "PCIe replays",
            key: "pcie replays",
            value: s.pcie_replay_count.map(|n| n.to_string()),
            note: "link retransmissions since driver load; a rising count is link trouble",
            rare: false,
        },
        VendorRow {
            label: "capture",
            key: "frame capture",
            value: fbc_value(s),
            note: "NvFBC sessions · average fps / latency while one runs",
            rare: false,
        },
        VendorRow {
            label: "clocks",
            key: "graphics clock",
            value: pair(
                s.graphics_clock_mhz.map(|c| format!("gfx {c}")),
                s.video_clock_mhz.map(|c| format!("video {c} MHz")),
                " · ",
            ),
            note: "graphics / video engine",
            rare: false,
        },
        VendorRow {
            label: "PCIe traffic",
            key: "pcie throughput",
            value: pair(
                s.pcie_tx_kb_s.map(|k| format!("TX {}", fmt_kb_s(k))),
                s.pcie_rx_kb_s.map(|k| format!("RX {}", fmt_kb_s(k))),
                " · ",
            ),
            note: "20 ms device-side sample",
            rare: false,
        },
        VendorRow {
            label: "encoder",
            key: "encoder sessions",
            value: encoder_value(s),
            note: "NVENC sessions · average fps / latency while one runs",
            rare: false,
        },
        VendorRow {
            label: "clocks held",
            key: "clocks-event time",
            value: s.clocks_event.as_ref().and_then(clocks_event_value),
            note: "share of the interval each reason held the clocks down",
            rare: false,
        },
        VendorRow {
            label: "BAR1",
            key: "bar1 used",
            value: of_total(s.bar1_used_bytes, s.bar1_total_bytes, bytes),
            note: "CPU-visible aperture, not VRAM",
            rare: false,
        },
        VendorRow {
            label: "GTT",
            key: "gtt used",
            value: of_total(s.gtt_used_bytes, s.gtt_total_bytes, bytes),
            note: "system memory mapped for the GPU, not VRAM",
            rare: false,
        },
        VendorRow {
            label: "ECC",
            key: "ecc",
            value: pair(
                s.ecc_uncorrected.map(|n| format!("uncorr {n}")),
                s.ecc_corrected.map(|n| format!("corr {n}")),
                " · ",
            ),
            note: "errors since the driver loaded",
            rare: false,
        },
        VendorRow {
            label: "retired pages",
            key: "retired pages",
            value: s.retired_pages.map(|n| {
                if s.retired_pages_pending == Some(true) {
                    format!("{n} · retirement pending (driver reload)")
                } else {
                    n.to_string()
                }
            }),
            note: "framebuffer pages taken out of use",
            rare: true,
        },
        VendorRow {
            label: "remapped rows",
            key: "remapped rows",
            value: s.remapped_rows.map(|r| {
                let mut v = format!("corr {} · uncorr {}", r.correctable, r.uncorrectable);
                if r.pending {
                    v.push_str(" · remap pending (GPU reset)");
                }
                if r.failed {
                    v.push_str(" · a remap FAILED (no spare rows)");
                }
                v
            }),
            note: remap_note,
            rare: true,
        },
        VendorRow {
            label: "media",
            key: "media",
            value: s.media_pct.map(|p| format!("{p:.0}%")),
            note: "video engines, encode + decode combined",
            rare: false,
        },
        VendorRow {
            label: "RC6",
            key: "rc6",
            value: s.rc6_pct.map(|p| format!("{p:.0}% asleep")),
            note: "share of the interval the GT was power-gated",
            rare: false,
        },
        VendorRow {
            label: "MIG",
            key: "mig",
            value: s.mig.as_ref().map(|m| {
                let mut v = if m.enabled {
                    match &m.instances {
                        Some(i) => format!("on · {} instances", i.len()),
                        None => "on · instances unread".into(),
                    }
                } else {
                    "off".into()
                };
                if let Some(p) = m.pending_enabled {
                    v.push_str(if p {
                        " (on after reset)"
                    } else {
                        " (off after reset)"
                    });
                }
                v
            }),
            note: "device-level only; per-instance use needs DCGM",
            rare: true,
        },
        VendorRow {
            label: "NVLink",
            key: "nvlink",
            value: s.nvlink.as_ref().map(|links| {
                let up = links.iter().filter(|l| l.active).count();
                format!("{up} of {} links up", links.len())
            }),
            note: "link state only",
            rare: true,
        },
    ];
    all.into_iter()
        .filter(|r| {
            // Rows only the sources that fill them get: the limiter names (NVML and the
            // Intel reason files — AMD's word is bucketed, and a "—" under a decoded
            // throttle state would read as unobservable), and the engine list (WDDM
            // headlines one engine, AMD none).
            match r.key {
                "throttle reasons" => {
                    return matches!(backend, "nvidia" | "intel" | "mock");
                }
                "engines" => return matches!(backend, "nvidia" | "intel" | "apple" | "mock"),
                _ => {}
            }
            // The ECC row is scoped like its corrected half: only NVIDIA and AMD report
            // either counter (the absence table still explains "ecc" everywhere).
            let scope = if r.key == "ecc" {
                "ecc corrected"
            } else {
                r.key
            };
            absence::applies(backend, scope)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MigState, NvLinkState, RemappedRows};

    fn b(n: u64) -> String {
        crate::fmt_bytes(n)
    }

    /// Cycle-1 grading: NVML's GPU temperature was labeled "edge" (an amdgpu sensor name)
    /// in the TUI info panel and the GUI banner. Each vendor's label names its own sensor.
    #[test]
    fn temp_label_names_each_sources_own_sensor() {
        assert_eq!(temp_label("nvidia", Vendor::Nvidia), "core");
        assert_eq!(temp_label("mock", Vendor::Nvidia), "core");
        assert_eq!(temp_label("amd", Vendor::Amd), "edge");
        assert_eq!(temp_label("mock", Vendor::Amd), "edge");
        assert_eq!(temp_label("intel", Vendor::Intel), "package");
        assert_eq!(temp_label("wddm", Vendor::Nvidia), "GPU");
        assert_eq!(temp_label("apple", Vendor::Apple), "GPU");
        assert_eq!(temp_label("", Vendor::Nvidia), "core");
        assert_ne!(temp_label("nvidia", Vendor::Nvidia), "edge");
    }

    /// Each source lists only what it could ever report: an Intel iGPU shows no BAR1,
    /// MIG or NVLink row; an AMD board shows GTT and media; NVIDIA the rest.
    #[test]
    fn rows_are_scoped_to_the_source() {
        let s = DynamicSample::default();
        let labels = |backend| {
            vendor_rows(backend, &s, &b)
                .into_iter()
                .map(|r| r.label)
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("intel"), ["limiters", "engines", "requested", "RC6"]);
        assert_eq!(labels("amd"), ["GTT", "ECC", "media"]);
        assert_eq!(
            labels("nvidia"),
            [
                "limiters",
                "engines",
                "margin",
                "reserved",
                "PCIe replays",
                "capture",
                "clocks",
                "PCIe traffic",
                "encoder",
                "clocks held",
                "BAR1",
                "ECC",
                "retired pages",
                "remapped rows",
                "MIG",
                "NVLink"
            ]
        );
        // The mock simulates all three vendors under one backend name.
        assert_eq!(labels("mock").len(), 20);
    }

    /// Unread is `None` (the caller draws "—" with its reason) — never a zero; half of a
    /// pair unread is "—" in its place; the real dev-board shape formats as measured.
    #[test]
    fn values_format_and_never_invent_a_zero() {
        let none = vendor_rows("nvidia", &DynamicSample::default(), &b);
        assert!(none.iter().all(|r| r.value.is_none()), "{none:?}");
        let s = DynamicSample {
            graphics_clock_mhz: Some(1815),
            bar1_used_bytes: Some(9 << 20),
            bar1_total_bytes: Some(16 << 30),
            pcie_tx_kb_s: Some(28_400),
            pcie_rx_kb_s: Some(640),
            ecc_corrected: Some(3),
            remapped_rows: Some(RemappedRows {
                correctable: 2,
                uncorrectable: 0,
                pending: true,
                failed: false,
            }),
            mig: Some(MigState {
                enabled: true,
                pending_enabled: None,
                instances: Some(vec![Default::default(); 2]),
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
        let rows = vendor_rows("nvidia", &s, &b);
        let v = |l: &str| {
            rows.iter()
                .find(|r| r.label == l)
                .and_then(|r| r.value.clone())
        };
        assert_eq!(v("clocks").as_deref(), Some("gfx 1815 · —"));
        assert_eq!(v("BAR1").as_deref(), Some("9 MiB of 16.0 GiB"));
        assert_eq!(
            v("PCIe traffic").as_deref(),
            Some("TX 28 MB/s · RX 640 KB/s")
        );
        assert_eq!(v("ECC").as_deref(), Some("— · corr 3"));
        assert_eq!(
            v("remapped rows").as_deref(),
            Some("corr 2 · uncorr 0 · remap pending (GPU reset)")
        );
        assert_eq!(v("MIG").as_deref(), Some("on · 2 instances"));
        assert_eq!(v("NVLink").as_deref(), Some("1 of 2 links up"));
        assert_eq!(v("retired pages"), None);
        let amd = DynamicSample {
            gtt_used_bytes: Some(412 << 20),
            media_pct: Some(57.0),
            ..Default::default()
        };
        let rows = vendor_rows("amd", &amd, &b);
        assert_eq!(rows[0].value.as_deref(), Some("412 MiB"));
        assert_eq!(rows[2].value.as_deref(), Some("57%"));
    }

    /// Cycle-3 grading: NVML's JPEG/OFA engines, thermal margin, FB reserved memory, PCIe
    /// replay counter and NvFBC statistics, and Intel's requested clock and named
    /// limiters, each get a row that formats what was read — and never a zero for
    /// "unread", a "0 fps" for "no session", or a "—" for "none active".
    #[test]
    fn cycle3_readings_format_honestly() {
        use crate::EngineUtil;
        let s = DynamicSample {
            engines: Some(vec![
                EngineUtil {
                    name: "JPEG".into(),
                    pct: 0.0,
                },
                EngineUtil {
                    name: "OFA".into(),
                    pct: 12.4,
                },
            ]),
            temp_margin_c: Some(21.0),
            mem_reserved_bytes: Some(433 << 20),
            pcie_replay_count: Some(0),
            fbc_sessions: Some(0),
            throttle_detail: Some(vec!["SW power cap".into(), "display clock setting".into()]),
            ..Default::default()
        };
        let rows = vendor_rows("nvidia", &s, &b);
        let v = |k: &str| rows.iter().find(|r| r.key == k).unwrap().value.clone();
        assert_eq!(v("engines").as_deref(), Some("JPEG 0% · OFA 12%"));
        assert_eq!(v("thermal margin").as_deref(), Some("21°C to slowdown"));
        assert_eq!(v("fb reserved").as_deref(), Some("433 MiB"));
        assert_eq!(v("pcie replays").as_deref(), Some("0"));
        assert_eq!(v("frame capture").as_deref(), Some("0 sessions"));
        assert_eq!(
            v("throttle reasons").as_deref(),
            Some("SW power cap · display clock setting")
        );
        let past = DynamicSample {
            temp_margin_c: Some(-3.0),
            fbc_sessions: Some(1),
            fbc_fps: Some(30),
            throttle_detail: Some(Vec::new()),
            ..Default::default()
        };
        let rows = vendor_rows("nvidia", &past, &b);
        let v = |k: &str| rows.iter().find(|r| r.key == k).unwrap().value.clone();
        assert_eq!(v("thermal margin").as_deref(), Some("3°C PAST slowdown"));
        assert_eq!(v("frame capture").as_deref(), Some("1 session · 30 fps"));
        assert_eq!(v("throttle reasons").as_deref(), Some("none active"));
        // Intel: the request and the limiter names; neither is a row on AMD, whose
        // decoded throttle state would otherwise sit beside a misleading "—".
        let i = DynamicSample {
            requested_clock_mhz: Some(1_300),
            throttle_detail: Some(vec!["PL1 (sustained power limit)".into()]),
            ..Default::default()
        };
        let rows = vendor_rows("intel", &i, &b);
        let v = |k: &str| rows.iter().find(|r| r.key == k).unwrap().value.clone();
        assert_eq!(v("requested clock").as_deref(), Some("1300 MHz"));
        assert_eq!(
            v("throttle reasons").as_deref(),
            Some("PL1 (sustained power limit)")
        );
        assert!(!vendor_rows("amd", &i, &b)
            .iter()
            .any(|r| r.key == "throttle reasons" || r.key == "requested clock"));
    }

    /// The mock's simulated boards get their vendor's rows, not every vendor's.
    #[test]
    fn mock_devices_are_scoped_to_the_vendor_they_play() {
        assert_eq!(scope_backend("mock", Vendor::Nvidia), "nvidia");
        assert_eq!(scope_backend("mock", Vendor::Intel), "intel");
        assert_eq!(scope_backend("mock", Vendor::Unknown), "mock");
        assert_eq!(scope_backend("amd", Vendor::Nvidia), "amd");
    }

    /// Cycle-2 grading: encoder statistics and the clocks-event counters had no row.
    /// 0 sessions shows no fps/latency (nothing to average, never "0 fps"); flat
    /// counters read "not held", never a blank.
    #[test]
    fn encoder_and_clocks_event_rows_never_invent_a_zero() {
        let mut s = DynamicSample {
            encoder_sessions: Some(0),
            clocks_event: Some(ClocksEventTime {
                sw_power_cap_pct: Some(0.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let rows = vendor_rows("nvidia", &s, &b);
        let get =
            |rows: &[VendorRow], k: &str| rows.iter().find(|r| r.key == k).unwrap().value.clone();
        assert_eq!(
            get(&rows, "encoder sessions").as_deref(),
            Some("0 sessions")
        );
        assert_eq!(
            get(&rows, "clocks-event time").as_deref(),
            Some("not held this interval")
        );
        s.encoder_sessions = Some(1);
        s.encoder_fps = Some(60);
        s.encoder_latency_us = Some(900);
        s.clocks_event = Some(ClocksEventTime {
            sw_power_cap_pct: Some(25.0),
            hw_thermal_pct: Some(3.0),
            ..Default::default()
        });
        let rows = vendor_rows("nvidia", &s, &b);
        assert_eq!(
            get(&rows, "encoder sessions").as_deref(),
            Some("1 session · 60 fps · 900 µs")
        );
        assert_eq!(
            get(&rows, "clocks-event time").as_deref(),
            Some("SW power cap 25% · HW thermal 3%")
        );
        // NVIDIA-only: not a row on AMD.
        assert!(!vendor_rows("amd", &s, &b)
            .iter()
            .any(|r| r.key == "encoder sessions"));
    }

    /// Limits rows: formatted, scoped to the vendor, every key with a static reason.
    #[test]
    fn limit_rows_format_and_scope() {
        let mut info = crate::model::StaticInfo {
            id: crate::DeviceId("x".into()),
            vendor: Vendor::Nvidia,
            name: "x".into(),
            backend: "nvidia".into(),
            mem_total_bytes: None,
            power_limit_mw: None,
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            driver_version: None,
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: None,
            pcie_max_width: None,
            limits: Default::default(),
        };
        info.limits.power_limit_min_mw = Some(5_000);
        info.limits.power_limit_max_mw = Some(175_000);
        info.limits.temp_target_c = Some(87.0);
        info.limits.persistence_mode = Some(true);
        let rows = limit_rows("nvidia", &info.limits);
        let get = |k: &str| rows.iter().find(|r| r.key == k).unwrap().value.clone();
        assert_eq!(get("power limit range").as_deref(), Some("5 W – 175 W"));
        assert_eq!(get("target temp").as_deref(), Some("87°C"));
        assert_eq!(get("persistence mode").as_deref(), Some("on"));
        assert_eq!(get("shutdown at"), None);
        assert!(!rows.iter().any(|r| r.key == "critical at"), "amdgpu-only");
        for r in &rows {
            assert!(r.label.chars().count() < 14, "{} too long", r.label);
            if r.value.is_none() {
                assert!(!absence::why_static_absent_in("nvidia", r.key, &info.limits).is_empty());
            }
        }
        let amd = limit_rows("amd", &info.limits);
        assert!(amd.iter().any(|r| r.key == "junction shutdown"));
        assert!(!amd.iter().any(|r| r.key == "compute mode"));
        // Intel: the frequency table, every absent one with its own file named.
        let mut l = crate::DeviceLimits {
            clock_floor_mhz: Some(100),
            clock_efficient_mhz: Some(300),
            clock_min_cap_mhz: Some(100),
            clock_max_cap_mhz: Some(1_500),
            ..Default::default()
        };
        let intel = limit_rows("intel", &l);
        let get = |k: &str| intel.iter().find(|r| r.key == k).unwrap().value.clone();
        assert_eq!(get("clock floor").as_deref(), Some("100 MHz"));
        assert_eq!(get("efficient clock").as_deref(), Some("300 MHz"));
        assert_eq!(get("max clock cap").as_deref(), Some("1500 MHz"));
        assert_eq!(get("boost clock"), None);
        assert!(absence::why_static_absent_in("intel", "boost clock", &l).contains("xe has none"));
        assert!(!intel.iter().any(|r| r.key == "compute mode"));
        for r in &intel {
            assert!(r.label.chars().count() < 14, "{} too long", r.label);
        }
        l.clock_boost_mhz = Some(1_500);
        assert_eq!(
            limit_rows("intel", &l)
                .iter()
                .filter(|r| r.value.is_none())
                .count(),
            0
        );
    }

    /// Every row's key is a metric the absence table knows, so a "—" always has a reason.
    #[test]
    fn every_key_has_an_absence_reason() {
        for r in vendor_rows("mock", &DynamicSample::default(), &b) {
            assert!(
                absence::field_of(r.key).is_some(),
                "{} has no absence entry",
                r.key
            );
        }
    }

    /// Ship review (cycle 4, rows 3.1/3.2): the GeForce RTX 4090 Laptop's row remapper
    /// answers without ECC (0 / 0, nothing pending). The count is shown — never hidden
    /// behind a false "needs ECC" — but with no readable ECC counter its note says a zero
    /// is the driver's count, not a memory-health check; beside ECC it keeps its plain
    /// meaning. The structural absence reason no longer blames ECC either.
    #[test]
    fn remapped_rows_without_ecc_are_shown_with_an_honest_note() {
        let geforce = DynamicSample {
            remapped_rows: Some(RemappedRows::default()),
            ..Default::default()
        };
        let row = |s: &DynamicSample| {
            vendor_rows("nvidia", s, &b)
                .into_iter()
                .find(|r| r.key == "remapped rows")
                .unwrap()
        };
        let r = row(&geforce);
        assert_eq!(r.value.as_deref(), Some("corr 0 · uncorr 0"));
        assert_eq!(r.note, REMAP_NOTE_NO_ECC);
        assert!(r.note.contains("not a health check"));
        assert_eq!(recorded_remap(0, false), "0 (no ECC counter)");
        assert_eq!(recorded_remap(4, true), "4");
        let datacenter = DynamicSample {
            ecc_uncorrected: Some(0),
            ..geforce.clone()
        };
        assert_eq!(row(&datacenter).note, REMAP_NOTE_ECC);
        let why = absence::why_absent("nvidia", "remapped rows");
        assert!(!why.contains("ECC"), "{why}");
        assert!(why.contains("did not answer"), "{why}");
    }
}
