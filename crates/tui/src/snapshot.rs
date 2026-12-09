//! `gpuviewer --once` (without `--json`): an nvidia-smi-style plain-text snapshot.
//!
//! Two ticks a short gap apart (rate metrics — Intel power from energy, per-process CPU,
//! fdinfo engine util — need a previous reading), then per device: name, util, VRAM,
//! temperature, power against its limit, clocks, fan, throttle state, and the process
//! table; then one host line. Nothing is recorded: a snapshot is a peek, and recording a
//! two-tick session would litter the history with session marks every time someone runs
//! it in a `watch` loop (and fight a running TUI for the recording lock).
//!
//! The honesty rules hold in plain text too: an unavailable metric prints "—", never 0;
//! an unobservable throttle state prints "throttle n/a", never "none"; a failed process
//! probe says so instead of printing an empty table; simulated data says it is simulated.

use std::fmt::Write as _;
use std::time::Duration;

use anyhow::Result;
use gpuviewer_core::{fmt_bytes, DynamicSample, HostSample, ProcessSample, StaticInfo};

use crate::collector::{Engine, EngineConfig, FrameDevice};

/// Upper bound on the gap between the two probe ticks (the configured interval, if
/// shorter, is used instead — `--interval 200 --once` is a faster peek).
const MAX_PROBE_GAP: Duration = Duration::from_secs(1);

/// Probe and format. `mock` forces the simulated backend (as `--mock` does elsewhere).
pub fn run(mock: bool, interval: Duration) -> Result<String> {
    let mut engine = Engine::new(EngineConfig {
        force_mock: mock,
        persist: false,
        interval,
        ..Default::default()
    });
    let infos = engine.static_infos();
    let _ = engine.tick();
    std::thread::sleep(interval.min(MAX_PROBE_GAP));
    let frame = engine.tick();
    Ok(format_snapshot(
        &infos,
        &frame.devices,
        frame.host.as_ref(),
        frame.ts_ms,
        engine.mock_in_use(),
        mock,
    ))
}

const DASH: &str = "—";

fn opt<T>(v: Option<T>, f: impl FnOnce(T) -> String) -> String {
    v.map(f).unwrap_or_else(|| DASH.to_string())
}

fn pct(v: Option<f32>) -> String {
    opt(v, |p| format!("{p:.0}%"))
}

fn watts(mw: u32) -> String {
    format!("{:.0} W", mw as f64 / 1000.0)
}

/// The pure formatter (tested directly, no backend).
pub fn format_snapshot(
    infos: &[StaticInfo],
    devices: &[FrameDevice],
    host: Option<&HostSample>,
    ts_ms: u64,
    mock_in_use: bool,
    forced_mock: bool,
) -> String {
    let mut out = String::new();
    let when = {
        use chrono::{Local, TimeZone};
        Local
            .timestamp_millis_opt(ts_ms as i64)
            .single()
            .map(|t| t.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_else(|| "????-??-?? ??:??:??".into())
    };
    let _ = writeln!(
        out,
        "gpuviewer {} snapshot — {when} (two-tick probe; nothing recorded)",
        env!("CARGO_PKG_VERSION")
    );
    if mock_in_use {
        let _ = writeln!(
            out,
            "{}",
            if forced_mock {
                "SIMULATED data (--mock)"
            } else {
                "SIMULATED data — no real GPU backend initialized (run `gpuviewer doctor`)"
            }
        );
    }
    if infos.is_empty() {
        let _ = writeln!(out, "\nno GPU found — no backend reported a device");
    }
    for (i, info) in infos.iter().enumerate() {
        let fd = devices.iter().find(|d| d.id == info.id);
        device_block(&mut out, i, info, fd);
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "{}", host_line(host));
    out
}

fn device_block(out: &mut String, i: usize, info: &StaticInfo, fd: Option<&FrameDevice>) {
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "GPU{i}  {}  [{}]  via {}{}",
        info.name,
        info.id,
        info.backend,
        info.driver_version
            .as_deref()
            .map(|d| format!("  driver {d}"))
            .unwrap_or_default()
    );
    let Some(s) = fd.and_then(|d| d.sample.as_ref()) else {
        let _ = writeln!(
            out,
            "  no reading this tick (the device did not answer the probe)"
        );
        return;
    };
    let _ = writeln!(out, "  util      {} (duty-cycle)", pct(s.util_pct));
    let _ = writeln!(out, "  memory    {}", mem_text(s, info));
    if let Some(c) = &info.source_caveat {
        let _ = writeln!(out, "            ({c})");
    }
    let _ = writeln!(
        out,
        "  temp      {}",
        opt(s.temp_c, |t| format!("{t:.0}°C"))
    );
    let _ = writeln!(out, "  power     {}", power_text(s, info));
    let _ = writeln!(
        out,
        "  clocks    sm {} · mem {}",
        opt(s.sm_clock_mhz, |c| format!("{c} MHz")),
        opt(s.mem_clock_mhz, |c| format!("{c} MHz"))
    );
    let _ = writeln!(out, "  fan       {}", pct(s.fan_pct));
    let _ = writeln!(out, "  {}", throttle_text(s));
    procs_block(out, info, fd.and_then(|d| d.processes.as_deref()));
}

fn mem_text(s: &DynamicSample, info: &StaticInfo) -> String {
    match (s.mem_used_bytes, info.mem_total_bytes) {
        (Some(u), Some(t)) if t > 0 => format!(
            "{} / {} ({:.0}%)",
            fmt_bytes(u),
            fmt_bytes(t),
            u as f64 * 100.0 / t as f64
        ),
        (Some(u), _) => format!("{} / {DASH}", fmt_bytes(u)),
        (None, Some(t)) => format!("{DASH} / {}", fmt_bytes(t)),
        (None, None) => DASH.to_string(),
    }
}

fn power_text(s: &DynamicSample, info: &StaticInfo) -> String {
    // The per-tick limit outranks the startup one: it moves under a running workload.
    let limit = s.power_limit_mw.or(info.power_limit_mw);
    match (s.power_mw, limit) {
        (None, None) => DASH.to_string(),
        (p, l) => format!("{} / {} limit", opt(p, watts), opt(l, watts)),
    }
}

fn throttle_text(s: &DynamicSample) -> String {
    match &s.throttle {
        // Unobservable is not "not throttling".
        None => "throttle n/a (this source cannot observe throttling)".to_string(),
        Some(t) if t.any() => format!("THROTTLING ({})", t.labels().join(", ")),
        Some(_) => "throttle  none".to_string(),
    }
}

fn procs_block(out: &mut String, info: &StaticInfo, procs: Option<&[ProcessSample]>) {
    let Some(procs) = procs else {
        let _ = writeln!(
            out,
            "  processes unavailable this tick (the process probe failed){}",
            hint_suffix(info)
        );
        return;
    };
    if procs.is_empty() {
        let _ = writeln!(out, "  processes none{}", hint_suffix(info));
        return;
    }
    let _ = writeln!(out, "  processes ({}){}", procs.len(), hint_suffix(info));
    let _ = writeln!(
        out,
        "    {:>7}  {:<10} {:<4} {:>10} {:>5} {:>6}  name",
        "pid", "user", "type", "mem", "util", "cpu"
    );
    for p in procs {
        let name = match (&p.cmdline, &p.container) {
            (Some(c), Some(k)) => format!("{c} [{k}]"),
            (Some(c), None) => c.clone(),
            (None, Some(k)) => format!("{} [{k}]", p.name),
            (None, None) => p.name.clone(),
        };
        let _ = writeln!(
            out,
            "    {:>7}  {:<10} {:<4} {:>10} {:>5} {:>6}  {name}",
            p.pid,
            p.user.as_deref().unwrap_or(DASH),
            p.kind.label(),
            opt(p.mem_bytes, fmt_bytes),
            pct(p.util_pct),
            pct(p.cpu_pct),
        );
    }
}

fn hint_suffix(info: &StaticInfo) -> String {
    info.process_hint
        .as_deref()
        .map(|h| format!(" — {h}"))
        .unwrap_or_default()
}

fn host_line(host: Option<&HostSample>) -> String {
    match host {
        None => format!("host      cpu {DASH} · ram {DASH} (host metrics unavailable)"),
        Some(h) => {
            let ram = match (h.mem_used_bytes, h.mem_total_bytes) {
                (None, None) => DASH.to_string(),
                (u, t) => format!("{} / {}", opt(u, fmt_bytes), opt(t, fmt_bytes)),
            };
            format!("host      cpu {} · ram {ram}", pct(h.cpu_pct))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpuviewer_core::{DeviceId, ProcessKind, ThrottleReasons, Vendor};

    fn info() -> StaticInfo {
        StaticInfo {
            id: DeviceId("0000:01:00.0".into()),
            vendor: Vendor::Nvidia,
            name: "Test GPU".into(),
            backend: "nvml".into(),
            mem_total_bytes: Some(24 << 30),
            power_limit_mw: Some(450_000),
            max_sm_clock_mhz: None,
            temp_slowdown_c: None,
            driver_version: Some("555.1".into()),
            process_hint: None,
            source_caveat: None,
            pcie_max_gen: None,
            pcie_max_width: None,
        }
    }

    fn device(sample: Option<DynamicSample>, procs: Option<Vec<ProcessSample>>) -> FrameDevice {
        FrameDevice {
            id: DeviceId("0000:01:00.0".into()),
            name: "Test GPU".into(),
            mem_total_bytes: Some(24 << 30),
            sample,
            processes: procs,
        }
    }

    #[test]
    fn full_reading_prints_every_field() {
        let s = DynamicSample {
            util_pct: Some(87.0),
            mem_used_bytes: Some(12 << 30),
            power_mw: Some(312_000),
            temp_c: Some(71.0),
            fan_pct: Some(55.0),
            sm_clock_mhz: Some(2520),
            mem_clock_mhz: Some(10501),
            throttle: Some(ThrottleReasons {
                thermal: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let p = ProcessSample {
            pid: 4242,
            name: "python".into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(8 << 30),
            util_pct: Some(80.0),
            cpu_pct: None,
            cmdline: Some("python train.py".into()),
            user: Some("alice".into()),
            ..Default::default()
        };
        let text = format_snapshot(
            &[info()],
            &[device(Some(s), Some(vec![p]))],
            None,
            0,
            false,
            false,
        );
        for needle in [
            "GPU0  Test GPU",
            "util      87% (duty-cycle)",
            "12.0 GiB / 24.0 GiB (50%)",
            "71°C",
            "312 W / 450 W limit",
            "sm 2520 MHz · mem 10501 MHz",
            "THROTTLING (thermal)",
            "processes (1)",
            "alice",
            "python train.py",
            "host      cpu — · ram — (host metrics unavailable)",
        ] {
            assert!(text.contains(needle), "missing {needle:?}:\n{text}");
        }
        assert!(
            !text.contains("SIMULATED"),
            "real data is not labeled simulated"
        );
        // An absent per-process CPU reads as a dash, never as 0%.
        assert!(!text.contains(" 0%"), "None must never print as 0:\n{text}");
    }

    #[test]
    fn missing_metrics_are_dashes_and_throttle_is_na() {
        let s = DynamicSample {
            util_pct: Some(10.0),
            throttle: None,
            ..Default::default()
        };
        let text = format_snapshot(&[info()], &[device(Some(s), None)], None, 0, true, true);
        assert!(text.contains("SIMULATED data (--mock)"), "{text}");
        assert!(text.contains("temp      —"), "{text}");
        assert!(text.contains("clocks    sm — · mem —"), "{text}");
        assert!(text.contains("— / 450 W limit"), "{text}");
        assert!(text.contains("throttle n/a"), "{text}");
        assert!(
            text.contains("processes unavailable this tick"),
            "a failed probe is not an empty list:\n{text}"
        );
    }

    #[test]
    fn empty_process_list_and_lost_device_say_so() {
        let text = format_snapshot(
            &[info()],
            &[device(None, Some(vec![]))],
            None,
            0,
            false,
            false,
        );
        assert!(text.contains("no reading this tick"), "{text}");
        let s = DynamicSample::default();
        let text = format_snapshot(
            &[info()],
            &[device(Some(s), Some(vec![]))],
            Some(&HostSample {
                ts_ms: 0,
                cpu_pct: Some(23.0),
                mem_used_bytes: Some(8 << 30),
                mem_total_bytes: Some(32 << 30),
            }),
            0,
            false,
            false,
        );
        assert!(text.contains("processes none"), "{text}");
        assert!(
            text.contains("host      cpu 23% · ram 8.0 GiB / 32.0 GiB"),
            "{text}"
        );
    }
}
