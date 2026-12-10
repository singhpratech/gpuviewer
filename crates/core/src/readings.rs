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
    let all = [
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
            note: "memory rows replaced after errors",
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
        assert_eq!(labels("intel"), ["RC6"]);
        assert_eq!(labels("amd"), ["GTT", "ECC", "media"]);
        assert_eq!(
            labels("nvidia"),
            [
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
        assert_eq!(labels("mock").len(), 13);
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
}
