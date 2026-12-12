//! The documented-scale frame (16 GPUs x 5,000 processes) the tray must fold and forward:
//! a test fixture shared by the supervisor tests and the status fold test below. The
//! status fold itself lives in `gpuviewer_ipc::status` (a library crate, so the cargo-fuzz
//! `ndjson_frame` target calls it directly); this test stays here because it checks the
//! frame against the tray's own line cap (`supervisor::MAX_LINE_BYTES`).

use crate::status::{parse_line, Kind, Status, Throttle};

/// A frame at the documented scale (16 GPUs × 5,000 processes, every process with a
/// full 240-char ASCII command line, a container and a user): what the tray must fold
/// and forward. Shared with the supervisor and broadcast tests.
pub(crate) fn documented_scale_frame(gpus: usize, procs: usize, ts_ms: u64) -> String {
    let cmd: String = "python train.py --config configs/llama-70b.yaml --data /mnt/datasets/x "
        .chars()
        .cycle()
        .take(240)
        .collect();
    documented_scale_frame_with(gpus, procs, ts_ms, &cmd)
}

/// The same frame with every command line at core's cap in a 3-byte script — what a
/// CJK command line or a Latin-1 path (each invalid byte decodes to U+FFFD) captures as:
/// 240 chars + the ellipsis = 723 bytes, three times the ASCII fixture's. Checklist
/// cycle 3 (4.2): this frame is ~82 MB (79 MiB), and the old 64 MiB cap dropped every one.
pub(crate) fn documented_scale_frame_multibyte(
    gpus: usize,
    procs: usize,
    ts_ms: u64,
    fill: char,
) -> String {
    assert_eq!(fill.len_utf8(), 3, "a 3-byte char");
    let cmd = format!("{}…", fill.to_string().repeat(240));
    documented_scale_frame_with(gpus, procs, ts_ms, &cmd)
}

fn documented_scale_frame_with(gpus: usize, procs: usize, ts_ms: u64, cmd: &str) -> String {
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
                r#"{{"pid":{pid},"name":"python3","kind":"compute","mem_bytes":16777216,"util_pct":1.0,"cpu_pct":12.5,"container":"docker:1a2b3c4d5e6f","cmdline":"{cmd}","user":"researcher","start_ms":1796873502657,"ppid":4400,"host_mem_bytes":1524210073,"enc_pct":0.0,"dec_pct":0.0,"mem_bw_util_pct":12.5,"gpu_sysmem_bytes":null}}"#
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

/// Checklist cycle 3 (4.2): the line cap was only ever checked against the ASCII
/// fixture. A documented-scale frame whose command lines are CJK, or U+FFFD from a
/// non-UTF-8 path, carries three times the command-line bytes (~82 MB, over the old
/// 64 MiB cap): it must still fit with room to spare and fold.
#[test]
#[cfg_attr(miri, ignore = "an 82 MB frame is hours under the interpreter")]
fn a_multibyte_documented_scale_frame_fits_the_line_cap_and_folds() {
    let cap = crate::supervisor::MAX_LINE_BYTES;
    for fill in ['訓', '\u{FFFD}'] {
        let line = documented_scale_frame_multibyte(16, 5_000, 9, fill);
        assert!(
            line.len() > 64 << 20,
            "{} bytes: past the old cap",
            line.len()
        );
        assert!(
            line.len() + line.len() / 2 < cap,
            "a {}-byte multibyte frame must fit the {cap}-byte cap with 50% to spare",
            line.len()
        );
        let parsed = parse_line(&line).expect("an object");
        let mut s = Status::default();
        assert_eq!(s.apply_parsed(Some(&parsed)), Kind::Frame);
        assert_eq!(s.gpus.len(), 16);
        eprintln!("multibyte ({fill:?}) frame: {} bytes", line.len());
    }
}
