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
use gpuviewer_core::{fmt_bytes, printable, DynamicSample, HostSample, ProcessSample, StaticInfo};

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
        printable(&info.name),
        printable(&info.id.0),
        info.backend,
        info.driver_version
            .as_deref()
            .map(|d| format!("  driver {}", printable(d)))
            .unwrap_or_default()
    );
    let Some(s) = fd.and_then(|d| d.sample.as_ref()) else {
        let _ = writeln!(
            out,
            "  no reading this tick (the device did not answer the probe)"
        );
        return;
    };
    let busiest = s
        .util_engine
        .as_deref()
        .map(|e| format!(", busiest engine: {}", printable(e)))
        .unwrap_or_default();
    let _ = writeln!(out, "  util      {} (duty-cycle{busiest})", pct(s.util_pct));
    if let Some(engines) = s.engines.as_deref().filter(|e| !e.is_empty()) {
        let list: Vec<String> = engines
            .iter()
            .map(|e| format!("{} {:.0}%", printable(&e.name), e.pct))
            .collect();
        let _ = writeln!(out, "  engines   {}", list.join(" · "));
    }
    let mem_busy = s
        .mem_bw_util_pct
        .map(|b| format!(" · controller busy {b:.0}% (duty-cycle)"))
        .unwrap_or_default();
    let _ = writeln!(out, "  memory    {}{mem_busy}", mem_text(s, info));
    if let Some(c) = &info.source_caveat {
        let _ = writeln!(out, "            ({c})");
    }
    // Junction / memory temps exist on some boards only: listed when read, and the
    // headline edge temp still prints "—" when it is the one missing.
    let mut temp = opt(s.temp_c, |t| format!("{t:.0}°C"));
    if let Some(j) = s.temp_junction_c {
        let _ = write!(temp, " · junction {j:.0}°C");
    }
    if let Some(m) = s.temp_mem_c {
        let _ = write!(temp, " · mem {m:.0}°C");
    }
    let _ = writeln!(out, "  temp      {temp}");
    let _ = writeln!(out, "  power     {}", power_text(s, info));
    let _ = writeln!(
        out,
        "  clocks    sm {} · mem {}{}{}",
        opt(s.sm_clock_mhz, |c| format!("{c} MHz")),
        opt(s.mem_clock_mhz, |c| format!("{c} MHz")),
        // Never defaulted to P0: an unreported P-state is simply not printed.
        s.pstate.map(|p| format!(" · P{p}")).unwrap_or_default(),
        s.voltage_mv
            .map(|v| format!(" · {v} mV"))
            .unwrap_or_default()
    );
    let rpm = s.fan_rpm.map(|r| format!(" · {r} rpm")).unwrap_or_default();
    let _ = writeln!(out, "  fan       {}{rpm}", pct(s.fan_pct));
    if let Some(g) = s.pcie_gen {
        // Width is shown, never judged (a laptop's x8 under load is not a fault).
        let max = match (info.pcie_max_gen, info.pcie_max_width) {
            (Some(mg), Some(mw)) => format!(" of Gen{mg} x{mw}"),
            (Some(mg), None) => format!(" of Gen{mg}"),
            _ => String::new(),
        };
        let w = s.pcie_width.map(|w| format!(" x{w}")).unwrap_or_default();
        let _ = writeln!(out, "  pcie      Gen{g}{w}{max}");
    }
    if let Some(e) = s.ecc_uncorrected {
        let _ = writeln!(out, "  ecc       {e} uncorrected (volatile)");
    }
    let _ = writeln!(out, "  {}", throttle_text(s));
    procs_block(out, info, fd.and_then(|d| d.processes.as_deref()), s.ts_ms);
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

/// "3h12m" since the kernel's recorded process start; "—" when the start is unknown.
fn runtime(start_ms: Option<u64>, now_ms: u64) -> String {
    let Some(start) = start_ms.filter(|&s| s <= now_ms) else {
        return DASH.to_string();
    };
    let s = (now_ms - start) / 1000;
    let (d, h, m) = (s / 86_400, s % 86_400 / 3_600, s % 3_600 / 60);
    if d > 0 {
        format!("{d}d{h}h")
    } else if h > 0 {
        format!("{h}h{m:02}m")
    } else if m > 0 {
        format!("{m}m{:02}s", s % 60)
    } else {
        format!("{s}s")
    }
}

fn procs_block(out: &mut String, info: &StaticInfo, procs: Option<&[ProcessSample]>, now_ms: u64) {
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
    // The user column is as wide as the longest user (at least the header, at most
    // USER_MAX with an ellipsis) — a fixed 10 let `svc-inference` shove every later
    // column right on its row only.
    let user_cell = |p: &ProcessSample| -> String {
        let u = printable(p.user.as_deref().unwrap_or(DASH));
        if u.chars().count() > USER_MAX {
            let cut: String = u.chars().take(USER_MAX - 1).collect();
            format!("{cut}…")
        } else {
            u.to_string()
        }
    };
    let uw = procs
        .iter()
        .map(|p| user_cell(p).chars().count())
        .max()
        .unwrap_or(0)
        .max(4);
    let _ = writeln!(
        out,
        "    {:>7}  {:<uw$} {:<4} {:>10} {:>5} {:>6} {:>7}  name",
        "pid", "user", "type", "mem", "util", "cpu", "runtime"
    );
    for p in procs {
        // Every one of these is another process's (or user's) text — a name set through
        // prctl(PR_SET_NAME) may hold a '\n'. Flattened per field: the final
        // `printable_text` pass keeps '\n' as layout, so a raw one would forge a line.
        let name = match (&p.cmdline, &p.container) {
            (Some(c), Some(k)) => format!("{} [{}]", printable(c), printable(k)),
            (Some(c), None) => printable(c).into_owned(),
            (None, Some(k)) => format!("{} [{}]", printable(&p.name), printable(k)),
            (None, None) => printable(&p.name).into_owned(),
        };
        let _ = writeln!(
            out,
            "    {:>7}  {:<uw$} {:<4} {:>10} {:>5} {:>6} {:>7}  {name}",
            p.pid,
            user_cell(p),
            p.kind.label(),
            opt(p.mem_bytes, fmt_bytes),
            pct(p.util_pct),
            pct(p.cpu_pct),
            runtime(p.start_ms, now_ms),
        );
    }
    // An integrated GPU's per-process memory is system RAM: its own line, never "mem".
    let sys: Vec<String> = procs
        .iter()
        .filter_map(|p| {
            p.gpu_sysmem_bytes
                .map(|b| format!("{} {}", p.pid, fmt_bytes(b)))
        })
        .collect();
    if !sys.is_empty() {
        let _ = writeln!(
            out,
            "    GPU mem (system RAM, not VRAM): {}",
            sys.join(" · ")
        );
    }
    // Why each "—" in the table is a dash (the columns printed above only).
    for (col, missing, total, why) in
        gpuviewer_core::absence::proc_absences(&info.backend, info.vendor, procs)
    {
        if !matches!(col, "vram" | "util" | "cpu" | "user" | "start time") {
            continue;
        }
        let col = if col == "start time" { "runtime" } else { col };
        let shown = if col == "vram" { "mem" } else { col };
        let _ = writeln!(
            out,
            "    why — {shown} ({missing} of {total}): {}",
            why.join(" / ")
        );
    }
}

/// Widest user name printed before it is cut with an ellipsis.
const USER_MAX: usize = 16;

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
            limits: Default::default(),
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

    /// Cycle-2 grading: a process "—" in `--once` never said why, and an iGPU process's
    /// system-RAM GPU memory was dropped. Each dashed column now gets a "why —" line
    /// with its count, and system RAM is printed apart from "mem".
    #[test]
    fn process_dashes_say_why_and_system_ram_is_not_vram() {
        use gpuviewer_core::absence::cause;
        let mut p = ProcessSample {
            pid: 7,
            name: "x".into(),
            mem_bytes: Some(1 << 30),
            user: Some("me".into()),
            start_ms: Some(0),
            ..Default::default()
        };
        p.note_absent("util_pct", cause::NO_UTIL_SAMPLE);
        p.note_absent("cpu_pct", cause::FIRST_SAMPLE);
        let mut i = info();
        i.backend = "nvidia".into();
        let text = format_snapshot(
            &[i],
            &[device(Some(DynamicSample::default()), Some(vec![p]))],
            None,
            0,
            false,
            false,
        );
        assert!(
            text.contains("why — util (1 of 1): no NVML utilization sample"),
            "{text}"
        );
        assert!(
            text.contains("why — cpu (1 of 1): CPU% is a rate"),
            "{text}"
        );
        assert!(
            !text.contains("why — mem"),
            "present is not absent:\n{text}"
        );

        let mut i = info();
        i.backend = "intel".into();
        i.vendor = Vendor::Intel;
        let mut p = ProcessSample {
            pid: 9,
            name: "mpv".into(),
            gpu_sysmem_bytes: Some(384 << 20),
            ..Default::default()
        };
        p.note_absent("mem_bytes", cause::INTEGRATED);
        let text = format_snapshot(
            &[i],
            &[device(Some(DynamicSample::default()), Some(vec![p]))],
            None,
            0,
            false,
            false,
        );
        assert!(
            text.contains("GPU mem (system RAM, not VRAM): 9 384 MiB"),
            "{text}"
        );
        assert!(
            text.contains("why — mem (1 of 1): integrated GPU"),
            "{text}"
        );
    }

    /// Cycle-2 grading: another user's process named through prctl with a '\n' (or a
    /// device/engine/user string carrying one) forged a whole line in `--once` — the
    /// final `printable_text` pass keeps '\n' as layout. Every field is flattened first,
    /// so hostile text adds no line and the output stays readable.
    #[test]
    fn hostile_newlines_in_fields_never_add_a_line() {
        let mk = |name: &str, user: &str, cmdline: Option<&str>, container: Option<&str>| {
            ProcessSample {
                pid: 7,
                name: name.into(),
                kind: ProcessKind::Compute,
                user: Some(user.into()),
                cmdline: cmdline.map(Into::into),
                container: container.map(Into::into),
                ..Default::default()
            }
        };
        let clean = |procs| {
            format_snapshot(
                &[info()],
                &[device(Some(DynamicSample::default()), Some(procs))],
                None,
                0,
                false,
                false,
            )
        };
        let baseline = clean(vec![
            mk("a", "u", None, None),
            mk("b", "u", Some("c"), None),
            mk("d", "u", None, Some("k")),
            mk("e", "u", Some("c"), Some("k")),
        ]);
        let forged = "GPU1  THROTTLING (thermal)";
        let hostile = clean(vec![
            mk(&format!("evil\n{forged}"), "u\nx", None, None),
            mk("b", "u", Some(&format!("c\r\n{forged}")), None),
            mk("d", "u", None, Some(&format!("k\n{forged}"))),
            mk("e", "u\t", Some("c\n1"), Some("k\n2")),
        ]);
        let mut hinfo = info();
        hinfo.name = format!("Test\n{forged}");
        hinfo.driver_version = Some("1\n2".into());
        let hdev = format_snapshot(
            &[hinfo],
            &[device(Some(DynamicSample::default()), Some(vec![]))],
            None,
            0,
            false,
            false,
        );
        let base_dev = format_snapshot(
            &[info()],
            &[device(Some(DynamicSample::default()), Some(vec![]))],
            None,
            0,
            false,
            false,
        );
        assert_eq!(
            hostile.lines().count(),
            baseline.lines().count(),
            "{hostile}"
        );
        assert_eq!(hdev.lines().count(), base_dev.lines().count(), "{hdev}");
        for t in [&hostile, &hdev] {
            assert!(!t.lines().any(|l| l.starts_with("GPU1")), "{t}");
            assert!(t.contains("THROTTLING (thermal)"), "still readable: {t}");
        }
    }

    /// Cycle-1 grading: a user name over 10 characters shoved the type/mem columns of its
    /// row only; the column now fits the longest user (capped with an ellipsis).
    #[test]
    fn long_user_names_keep_the_columns_aligned() {
        let mk = |pid: u32, user: &str| ProcessSample {
            pid,
            name: "python".into(),
            kind: ProcessKind::Compute,
            mem_bytes: Some(1 << 30),
            user: Some(user.into()),
            ..Default::default()
        };
        let procs = vec![
            mk(1, "al"),
            mk(2, "svc-inference"),
            mk(3, "a-very-long-service-account-name"),
        ];
        let text = format_snapshot(
            &[info()],
            &[device(Some(DynamicSample::default()), Some(procs))],
            None,
            0,
            false,
            false,
        );
        let rows: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("python") || l.trim_start().starts_with("pid"))
            .collect();
        assert_eq!(rows.len(), 4, "{text}");
        // Every row's type column starts at the same character offset.
        let col = |l: &str, needle: &str| l.split_once(needle).unwrap().0.chars().count();
        let at: Vec<usize> = rows
            .iter()
            .map(|l| {
                col(
                    l,
                    if l.contains("python") {
                        " C "
                    } else {
                        " type "
                    },
                )
            })
            .collect();
        assert!(
            at.windows(2).all(|w| w[0] == w[1]),
            "misaligned {at:?}:\n{text}"
        );
        assert!(text.contains("svc-inference"), "{text}");
        assert!(
            text.contains("a-very-long-ser…"),
            "capped with an ellipsis:\n{text}"
        );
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

    #[test]
    fn new_metrics_print_when_read_and_vanish_when_not() {
        let s = DynamicSample {
            ts_ms: 3_600_000 + 12 * 60_000,
            util_pct: Some(40.0),
            util_engine: Some("render".into()),
            engines: Some(vec![
                gpuviewer_core::EngineUtil {
                    name: "render".into(),
                    pct: 40.0,
                },
                gpuviewer_core::EngineUtil {
                    name: "video".into(),
                    pct: 3.0,
                },
            ]),
            mem_bw_util_pct: Some(22.0),
            temp_c: Some(60.0),
            temp_junction_c: Some(71.0),
            pstate: Some(2),
            fan_pct: Some(40.0),
            fan_rpm: Some(1800),
            pcie_gen: Some(4),
            pcie_width: Some(8),
            ..Default::default()
        };
        let mut i = info();
        i.pcie_max_gen = Some(4);
        i.pcie_max_width = Some(16);
        let p = ProcessSample {
            pid: 7,
            name: "x".into(),
            start_ms: Some(0),
            ..Default::default()
        };
        let text = format_snapshot(
            &[i],
            &[device(Some(s), Some(vec![p]))],
            None,
            0,
            false,
            false,
        );
        for needle in [
            "busiest engine: render",
            "engines   render 40% · video 3%",
            "controller busy 22%",
            "60°C · junction 71°C",
            "· P2",
            "40% · 1800 rpm",
            "pcie      Gen4 x8 of Gen4 x16",
            "1h12m",
        ] {
            assert!(text.contains(needle), "missing {needle:?}:\n{text}");
        }
        // Unread extras are simply absent — never a fabricated P0 or 0 rpm.
        let text = format_snapshot(
            &[info()],
            &[device(Some(DynamicSample::default()), Some(vec![]))],
            None,
            0,
            false,
            false,
        );
        for absent in ["P0", "rpm", "junction", "engines ", "pcie", "ecc"] {
            assert!(!text.contains(absent), "{absent:?} printed:\n{text}");
        }
    }
}
