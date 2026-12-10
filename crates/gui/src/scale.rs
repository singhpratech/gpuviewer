//! The GUI at the documented scale (16 GPUs × 5,000 processes) through the REAL live
//! path: one NDJSON frame line, exactly as the tray re-broadcasts it, decoded by
//! [`crate::wire::parse_line`] and folded by [`crate::live::LiveModel::fold_frame`]
//! (which feeds the shared session ledger). Both run on the window's update path, so a
//! frame that takes longer than the interval to land freezes the window.
//!
//! The `collector::scale` harness in the TUI measures the producer; this measures the
//! consumer. `cargo test --release -p gpuviewer-gui --bin gpuviewer-gui scale_ --
//! --nocapture` prints the docs/performance.md row (`GPV_GUI_SCALE_FRAMES`, default 120).

use std::time::{Duration, Instant};

use crate::live::LiveModel;
use crate::wire::{self, Line};

const DEVICES: usize = 16;
const PROCS: usize = 5_000;

/// One frame line at `ts_ms`, shaped like the collector's (every process with a full
/// 240-char command line, a container and a user — the worst realistic case). A tenth
/// of each device's processes churn every 10 frames, so exits and new sightings are
/// folded too, not only a steady list.
fn frame_line(ts_ms: u64, frame: u64) -> String {
    let cmd: String = "python train.py --config configs/llama-70b.yaml --data /mnt/datasets/x "
        .chars()
        .cycle()
        .take(240)
        .collect();
    let churn = (frame / 10) as usize;
    let mut out =
        format!(r#"{{"v":1,"type":"frame","ts_ms":{ts_ms},"cadence_ms":1000,"devices":["#);
    for g in 0..DEVICES {
        if g > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            r#"{{"id":"0000:{g:02x}:00.0","name":"NVIDIA H100 80GB HBM3","mem_total_bytes":85899345920,"sample":{{"ts_ms":{ts_ms},"util_pct":97.5,"mem_used_bytes":81604378624,"power_mw":650000,"temp_c":71.0,"throttle":{{"thermal":false,"power_cap":true,"hw_slowdown":false,"sync_boost":false,"other":false}}}},"info":{{"vendor":"nvidia","backend":"nvidia"}},"processes":["#
        ));
        for p in 0..PROCS {
            if p > 0 {
                out.push(',');
            }
            // The first tenth of the pids are replaced every 10 frames.
            let pid = if p < PROCS / 10 {
                10_000_000 + (g * PROCS + p) * 1_000 + churn
            } else {
                1_000_000 + g * PROCS + p
            };
            out.push_str(&format!(
                r#"{{"pid":{pid},"name":"python3","kind":"compute","mem_bytes":16777216,"util_pct":1.0,"cpu_pct":12.5,"container":"docker:1a2b3c4d5e6f","cmdline":"{cmd}","user":"researcher","start_ms":1796873502657,"ppid":4400,"host_mem_bytes":1524210073,"enc_pct":0.0,"dec_pct":0.0,"gpu_sysmem_bytes":null}}"#
            ));
        }
        out.push_str("]}");
    }
    out.push_str(r#"],"host":null}"#);
    out
}

#[cfg(target_os = "linux")]
fn rss_mib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        })
        .map_or(0, |kib| kib >> 10)
}

#[cfg(not(target_os = "linux"))]
fn rss_mib() -> u64 {
    0
}

fn pct(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() - 1) as f64 * p).round() as usize]
}

/// Ignored in DEBUG builds only (an unoptimized serde decode is ~10× slower and says
/// nothing about the product), like the TUI's `scale_` harness.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "wall-clock scale bound: run in --release (CI's Linux leg does)"
)]
fn scale_gui_folds_16_gpus_x_5000_processes() {
    let frames: u64 = std::env::var("GPV_GUI_SCALE_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let t0 = 1_796_873_600_000u64;
    let mut model = LiveModel::default();
    let rss0 = rss_mib();
    let (mut decode, mut fold) = (Vec::new(), Vec::new());
    let mut bytes = 0;
    for f in 0..frames {
        let line = frame_line(t0 + f * 1_000, f);
        bytes = line.len();
        let a = Instant::now();
        let Line::Frame(frame) = wire::parse_line(&line) else {
            panic!("a documented-scale frame must decode");
        };
        let b = Instant::now();
        model.fold_frame(*frame);
        fold.push(b.elapsed());
        decode.push(b - a);
    }
    assert_eq!(model.devices.len(), DEVICES);
    assert_eq!(model.frames, frames);
    let running: usize = model
        .devices
        .iter()
        .map(|d| model.ledger.running(&d.id).count())
        .sum();
    assert_eq!(running, DEVICES * PROCS, "every process is in the ledger");
    let first = decode[0] + fold[0];
    let total: Vec<Duration> = decode.iter().zip(&fold).map(|(a, b)| *a + *b).collect();
    let mut sorted = total.clone();
    sorted.sort();
    let (mut d, mut fo) = (decode.clone(), fold.clone());
    d.sort();
    fo.sort();
    eprintln!(
        "| {DEVICES} GPUs × {PROCS} processes, {frames} frames of {:.1} MB | decode p50 {:.1?} p99 {:.1?} | fold p50 {:.1?} p99 {:.1?} | first frame {:.1?} | decode+fold max {:.1?} | RSS {rss0} → {} MiB |",
        bytes as f64 / 1e6,
        pct(&d, 0.5),
        pct(&d, 0.99),
        pct(&fo, 0.5),
        pct(&fo, 0.99),
        first,
        sorted[sorted.len() - 1],
        rss_mib(),
    );
    // The interval is 1 s: a frame must land (decode + fold) well within it, the first
    // one (every process new, every co-resident set built) included.
    assert!(
        sorted[sorted.len() - 1] < Duration::from_secs(1),
        "a frame took {:?} to decode and fold",
        sorted[sorted.len() - 1]
    );
}
