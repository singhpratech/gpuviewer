//! The legend and details readings: each value with its context, and every "—" with
//! the reason it is absent (`why_absent_in`, the cause observed this tick).

use super::*;

/// Why a live reading is "—", from `gpuviewer_core::absence` (shared with `doctor` and
/// the TUI info panel), naming the metric (`key` is the absence table's name for it):
/// the cause the backend OBSERVED this tick when the sample carries one (an Intel GT
/// asleep in RC6, a needed privilege, an opt-in left off), else the source's structural
/// reason — never a cause the source could not know.
pub(crate) fn na_why(
    backend: Option<&str>,
    metric: &str,
    key: &str,
    caveat: Option<&str>,
    sample: Option<&DynamicSample>,
) -> String {
    let backend = backend.unwrap_or("");
    // "No PCIe link reading", never "No the PCIe link reading".
    let metric = metric.strip_prefix("the ").unwrap_or(metric);
    let reason = match sample {
        Some(s) => gpuviewer_core::absence::why_absent_in(backend, key, s),
        None => gpuviewer_core::absence::why_absent(backend, key),
    };
    let mut s = format!("No {metric} reading: {reason}.");
    if let Some(c) = caveat {
        s.push(' ');
        s.push_str(c);
    }
    s
}

/// Why a RECORDED reading is empty — the replay hero, its legend's "—" and the Timeline
/// strips all say this one text. A recording keeps neither the backend nor the absence
/// cause, so the reason comes from the same GPU's live backend when it is connected now:
/// the cause it observes on its latest sample, else its structural one (an i915 iGPU:
/// "integrated GPU: no VRAM", util behind fdinfo privileges). When that GPU reports the
/// reading NOW, its present cause cannot explain the past, and when it is not connected
/// there is no one to ask — both say so instead of guessing a driver limitation.
pub(crate) fn recorded_why(
    app: &App,
    dev: &gpuviewer_core::DeviceId,
    metric: &str,
    key: &str,
) -> String {
    let Some(d) = app.model.devices.iter().find(|d| d.id == *dev) else {
        return format!(
            "No {metric} reading was recorded for this GPU here. The recording does not keep \
             why, and the GPU is not connected now to ask."
        );
    };
    if d.latest().is_some_and(|s| reports(s, key)) {
        return format!(
            "No {metric} reading was recorded here. This GPU reports it now; the recording \
             does not keep why it was missing then."
        );
    }
    na_why(
        d.info.backend.as_deref(),
        metric,
        key,
        d.info.source_caveat.as_deref(),
        d.latest(),
    )
}

/// The hero metric's `(name in a reason, absence-table key)` — the pairs the live
/// readings pass to [`na_why`].
pub(crate) fn recorded_metric(m: Metric) -> (&'static str, &'static str) {
    match m {
        Metric::Util => ("utilization", "util"),
        Metric::Vram => ("memory use", "vram used"),
        Metric::Power => ("board power", "power"),
        Metric::Temp => ("temperature", "temp"),
        Metric::Clock => ("shader clock", "sm clock"),
        Metric::Fan => ("fan", "fan"),
    }
}

/// Whether `s` carries the reading the absence table calls `key` (the hero's six).
fn reports(s: &DynamicSample, key: &str) -> bool {
    match key {
        "util" => s.util_pct.is_some(),
        "vram used" => s.mem_used_bytes.is_some(),
        "power" => s.power_mw.is_some(),
        "temp" => s.temp_c.is_some(),
        "sm clock" => s.sm_clock_mhz.is_some(),
        "fan" => s.fan_pct.is_some(),
        _ => false,
    }
}

/// The backend observed that this GPU is integrated (no PCIe link of its own).
pub(crate) fn integrated(s: &DynamicSample) -> bool {
    s.absence_cause("pcie_gen") == Some(gpuviewer_core::absence::cause::INTEGRATED)
}

/// The vendor readings for a live device, from the same rows the TUI's info panel draws
/// (`gpuviewer_core::readings`): the common ones always (a "—" says why, with the cause
/// observed this tick), the rare-hardware ones (MIG, NVLink, page retirement, row
/// remapping) only once the board reports them.
pub(super) fn vendor_readings(
    d: &Device,
    s: &DynamicSample,
    has: bool,
    units: Units,
    pal: Pal,
) -> Vec<Reading> {
    let caveat = d.info.source_caveat.as_deref();
    let backend = d.info.backend.as_deref();
    let bytes = |b| units.bytes(b);
    let mut out = Vec::new();
    let scope = gpuviewer_core::readings::scope_backend(backend.unwrap_or(""), d.info.vendor());
    for r in gpuviewer_core::readings::vendor_rows(scope, s, &bytes) {
        let value = r.value.filter(|_| has);
        if r.rare && value.is_none() {
            continue;
        }
        out.push(Reading {
            metric: None,
            label: r.label,
            value,
            sub: if d.is_lost() {
                format!("LOST · frozen · {}", r.note)
            } else {
                r.note.into()
            },
            color: pal.muted,
            why: na_why(backend, r.label, r.key, caveat, Some(s)),
            area: false,
            hot: false,
        });
    }
    out
}

/// The once-read limits and thresholds (power-limit range, target / shutdown / critical
/// temperatures, top clocks, persistence / compute mode) as detail chips — the same rows
/// the TUI info panel and `doctor` print (`gpuviewer_core::readings::limit_rows`), each
/// "—" with its reason (`why_static_absent_in`). Static: no "frozen" tag needed.
pub(super) fn limit_readings(d: &Device, pal: Pal) -> Vec<Reading> {
    let backend = d.info.backend.as_deref().unwrap_or("");
    let scope = gpuviewer_core::readings::scope_backend(backend, d.info.vendor());
    gpuviewer_core::readings::limit_rows(scope, &d.info.limits)
        .into_iter()
        .map(|r| Reading {
            metric: None,
            label: r.label,
            why: format!(
                "No {} reading: {}.",
                r.key,
                gpuviewer_core::absence::why_static_absent_in(backend, r.key, &d.info.limits)
            ),
            value: r.value,
            sub: r.note.into(),
            color: pal.muted,
            area: false,
            hot: false,
        })
        .collect()
}

/// The replay chips for what schema v5 keeps per bucket (the ECC counters, retired pages,
/// remapped rows, BAR1/GTT peaks) — only the ones the bucket actually holds: a pre-v5
/// recording or a source without them adds no chip (never a zero for "not recorded").
pub(super) fn recorded_readings(
    row: Option<&SampleRollup>,
    units: Units,
    pal: Pal,
) -> Vec<Reading> {
    let Some(x) = row.map(|r| r.extra) else {
        return Vec::new();
    };
    let chip = |label: &'static str, value: String, sub: &str| Reading {
        metric: None,
        label,
        value: Some(value),
        sub: sub.into(),
        color: pal.muted,
        why: String::new(),
        area: false,
        hot: false,
    };
    let mut out = Vec::new();
    if x.ecc_uncorr_max.is_some() || x.ecc_corr_max.is_some() {
        let n = |v: Option<u64>| v.map_or_else(|| NA.to_string(), |n| n.to_string());
        out.push(chip(
            "ECC",
            format!(
                "uncorr {} · corr {}",
                n(x.ecc_uncorr_max),
                n(x.ecc_corr_max)
            ),
            "since driver load · 10s max",
        ));
    }
    if let Some(n) = x.retired_pages_max {
        out.push(chip("Retired pages", n.to_string(), "10s max"));
    }
    if let Some(n) = x.remapped_rows_max {
        let ecc = x.ecc_uncorr_max.is_some() || x.ecc_corr_max.is_some();
        // A board without ECC (GeForce) answers the remapper with zeros: the count is
        // real, but not a memory-health check — the same caveat as the live note.
        let sub = if ecc {
            "10s max"
        } else {
            "10s max · no ECC counter"
        };
        out.push(chip("Remapped rows", n.to_string(), sub));
    }
    if let Some(b) = x.bar1_used_max {
        out.push(chip(
            "BAR1",
            units.bytes(b),
            "peak in the bucket · not VRAM",
        ));
    }
    if let Some(b) = x.gtt_used_max {
        out.push(chip("GTT", units.bytes(b), "peak in the bucket · not VRAM"));
    }
    out
}

/// A temperature number without its unit ("91"), in the user's unit.
pub(super) fn bare_temp(units: Units, c: f32) -> String {
    format!("{:.0}", units.temp_value(c as f64))
}

/// Events on the axis: everything but process attach/exit (those crowd the lane; the
/// drawer lists them).
pub(super) fn markers_of<'e>(evs: impl Iterator<Item = &'e Event>, pal: Pal) -> Vec<Marker> {
    evs.filter(|e| {
        !matches!(
            e.kind,
            EventKind::ProcessAttached | EventKind::ProcessExited
        )
    })
    .map(|e| Marker {
        t: e.ts_ms,
        color: sev_color(e.severity, pal),
        label: e.title.clone(),
    })
    .collect()
}

// ------------------------------------------------------------------------------------
// Tracks (shared by live and replay)
// ------------------------------------------------------------------------------------

/// The legend chips for a live device: each reading's value now, and its context.
pub(super) fn live_readings(
    d: &Device,
    s: &DynamicSample,
    has: bool,
    units: Units,
    pal: Pal,
) -> Vec<Reading> {
    let caveat = d.info.source_caveat.as_deref();
    let backend = d.info.backend.as_deref();
    let slope = d.vram_slope_per_min();
    let mut v = vec![
        Reading {
            metric: Some(Metric::Util),
            label: "Util",
            value: s.util_pct.filter(|_| has).map(fmt::pct),
            sub: match &s.util_engine {
                Some(e) => format!("busiest engine: {e} · duty cycle"),
                None => "duty cycle".into(),
            },
            color: pal.util,
            why: na_why(backend, "utilization", "util", caveat, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Vram),
            label: "VRAM",
            value: s.mem_used_bytes.filter(|_| has).map(|b| units.bytes(b)),
            sub: {
                let total = d
                    .mem_total
                    .map(|t| {
                        format!(
                            "of {} {}",
                            fmt::trim_num(units.gib_value(t)),
                            units.big_unit()
                        )
                    })
                    .unwrap_or_else(|| "total not reported".into());
                match slope {
                    Some(sl) if sl.abs() >= 1024.0 * 1024.0 => format!(
                        "{total} · {}{}/min",
                        if sl >= 0.0 { "+" } else { "−" },
                        units.bytes(sl.abs() as u64)
                    ),
                    _ => total,
                }
            },
            color: pal.vram,
            why: na_why(backend, "memory use", "vram used", caveat, Some(s)),
            area: true,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Power),
            label: "Power",
            value: s.power_mw.filter(|_| has).map(fmt::watts),
            sub: match (s.power_limit_mw, d.info.power_limit_mw) {
                (Some(l), _) => format!("limit {}", fmt::trim_num(l as f64 / 1000.0)),
                (None, Some(l)) => format!("limit {} at startup", fmt::watts(l)),
                _ => "limit not reported".into(),
            },
            color: pal.amber,
            why: na_why(backend, "board power", "power", caveat, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Temp),
            label: "Temp",
            value: s.temp_c.filter(|_| has).map(|c| units.temp(c)),
            sub: {
                let mut v = Vec::new();
                if let Some(j) = s.temp_junction_c {
                    v.push(format!("jct {}", bare_temp(units, j)));
                }
                if let Some(mt) = s.temp_mem_c {
                    v.push(format!("mem {}", bare_temp(units, mt)));
                }
                match (d.info.temp_slowdown_c, d.info.limits.temp_crit_c) {
                    (Some(sd), _) => v.push(format!("slowdown {}", bare_temp(units, sd))),
                    // amdgpu has no slowdown knee: its critical threshold, named as such.
                    (None, Some(c)) => v.push(format!("critical {}", bare_temp(units, c))),
                    (None, None) if v.is_empty() => v.push("slowdown not reported".into()),
                    (None, None) => {}
                }
                v.join(" · ")
            },
            color: pal.red_text,
            why: na_why(backend, "temperature", "temp", caveat, Some(s)),
            area: false,
            hot: matches!((s.temp_c, d.info.temp_slowdown_c), (Some(c), Some(sd)) if c >= sd - 5.0),
        },
        Reading {
            metric: Some(Metric::Clock),
            label: "SM clock",
            value: s.sm_clock_mhz.filter(|_| has).map(|c| c.to_string()),
            sub: {
                let mut v = vec!["MHz".to_string()];
                if let (Some(was), Some(_)) = (d.clock_before_throttle, d.throttle_since) {
                    v.push(format!("was {was}"));
                }
                if let Some(p) = s.pstate {
                    v.push(format!("P{p}"));
                }
                v.join(" · ")
            },
            color: pal.purple,
            why: na_why(backend, "shader clock", "sm clock", caveat, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Fan),
            label: "Fan",
            value: match (s.fan_rpm, s.fan_pct) {
                (Some(r), _) => Some(format!("{r} rpm")),
                (None, Some(p)) => Some(fmt::pct(p)),
                _ => None,
            }
            .filter(|_| has),
            sub: match (s.fan_rpm, s.fan_pct) {
                (Some(_), Some(p)) => fmt::pct(p),
                (None, Some(_)) => "commanded duty".into(),
                _ => String::new(),
            },
            color: pal.cyan,
            why: na_why(backend, "fan", "fan", None, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: None,
            label: "PCIe",
            value: s.pcie_gen.filter(|_| has).map(|gn| {
                format!(
                    "Gen{gn}{}",
                    s.pcie_width.map(|w| format!(" x{w}")).unwrap_or_default()
                )
            }),
            sub: match (d.info.pcie_max_gen, d.info.pcie_max_width) {
                // An on-die GPU has no link of its own: nothing to report a max for.
                _ if integrated(s) => "n/a: integrated (on-die, no link)".into(),
                (Some(gm), Some(wm)) => format!("max Gen{gm} x{wm} · width not judged"),
                (Some(gm), None) => format!("max Gen{gm} · width not judged"),
                _ => "max not reported · width not judged".into(),
            },
            color: pal.muted,
            why: na_why(backend, "PCIe link", "pcie gen", caveat, Some(s)),
            area: false,
            hot: false,
        },
    ];
    if d.is_lost() {
        for r in &mut v {
            r.sub = format!("LOST · frozen · {}", r.sub);
        }
    }
    v
}

// ------------------------------------------------------------------------------------
// Replay
// ------------------------------------------------------------------------------------
