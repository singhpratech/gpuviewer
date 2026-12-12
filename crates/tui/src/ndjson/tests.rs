use super::*;
use gpuviewer_core::{ProcessKind, ProcessSample, ThrottleReasons, Vendor};

/// Bytes a value serializes to, without holding the text.
fn json_len(v: &impl Serialize) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len();
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut c = Count(0);
    serde_json::to_writer(&mut c, v).unwrap();
    c.0
}

/// The largest process row the capture path can produce: every string at its byte cap
/// in the characters that serialize LONGEST (a `"` escapes to two bytes, an astral char is
/// four) — produced by the real capture functions, not typed in — and every numeric
/// column at its longest, or absent with the longest cause code where that is longer.
/// (The one name not produced by `redact_process_name` — the Windows WDDM exe basename,
/// at most `MAX_PATH` = 260 UTF-16 units, so ≤ 780 bytes, no `"` — is shorter still.)
fn worst_process() -> ProcessSample {
    use gpuviewer_core::redact::{cap_text, parse_cmdline, redact_process_name, LABEL_MAX_BYTES};
    // 80 quotes + astral chars: 720 bytes raw (the byte cap) and 240 chars (the char
    // cap) at once — the mix that maximizes the JSON length (800 bytes + the ellipsis).
    let worst_text = format!("{}{}", "\"".repeat(80), "\u{1F680}".repeat(400));
    // User and container labels are captured only on Linux (`proc_meta`, a linux-only
    // module) and cut there with `cap_text(.., LABEL_MAX_BYTES)`; the same cut builds the
    // worst-case strings on every OS, and on Linux the real capture must agree with it.
    let quotes = "\"".repeat(300);
    let user = cap_text(&quotes, usize::MAX, LABEL_MAX_BYTES);
    let container = cap_text(&format!("lxc:{quotes}"), usize::MAX, LABEL_MAX_BYTES);
    #[cfg(target_os = "linux")]
    {
        use gpuviewer_core::proc_meta::{parse_cgroup, parse_passwd};
        let real_user = parse_passwd(&format!("{quotes}:x:7:7::/:/bin/sh\n")).remove(&7);
        assert_eq!(real_user.as_deref(), Some(user.as_str()));
        let real_container = parse_cgroup(&format!("0::/lxc.payload.{quotes}\n"));
        assert_eq!(real_container.as_deref(), Some(container.as_str()));
    }
    let mut p = ProcessSample {
        pid: u32::MAX,
        name: redact_process_name(&worst_text),
        kind: ProcessKind::Both,
        mem_bytes: Some(u64::MAX),
        util_pct: Some(33.333_332),
        cpu_pct: Some(6_399.999_5),
        container: Some(container),
        cmdline: parse_cmdline(worst_text.as_bytes()),
        user: Some(user),
        start_ms: Some(u64::MAX),
        ppid: Some(u32::MAX),
        host_mem_bytes: Some(u64::MAX),
        enc_pct: Some(33.333_332),
        dec_pct: Some(33.333_332),
        mem_bw_util_pct: Some(33.333_332),
        gpu_sysmem_bytes: Some(u64::MAX),
        absence: None,
    };
    for s in [&p.name, p.cmdline.as_ref().unwrap()] {
        assert_eq!(json_len(s), 2 + 160 + 640 + "…".len(), "at the cap: {s}");
    }
    // A numeric column absent with its cause can be longer than the number: take
    // whichever is longer, column by column.
    let cause = gpuviewer_core::absence::cause::ALL
        .iter()
        .max_by_key(|c| c.len())
        .unwrap();
    type Clear = fn(&mut ProcessSample);
    let columns: [(&str, Clear); 10] = [
        ("mem_bytes", |p| p.mem_bytes = None),
        ("util_pct", |p| p.util_pct = None),
        ("cpu_pct", |p| p.cpu_pct = None),
        ("start_ms", |p| p.start_ms = None),
        ("ppid", |p| p.ppid = None),
        ("host_mem_bytes", |p| p.host_mem_bytes = None),
        ("enc_pct", |p| p.enc_pct = None),
        ("dec_pct", |p| p.dec_pct = None),
        ("mem_bw_util_pct", |p| p.mem_bw_util_pct = None),
        ("gpu_sysmem_bytes", |p| p.gpu_sysmem_bytes = None),
    ];
    for (field, clear) in columns {
        let mut q = p.clone();
        clear(&mut q);
        q.note_absent(field, cause);
        if json_len(&q) > json_len(&p) {
            p = q;
        }
    }
    p
}

/// Checklist cycle 3 (4.2): the tray's line cap was checked against an ASCII-only
/// fixture (~42 MB) while command lines were capped in chars only — a CJK or Latin-1
/// command line made the documented-scale frame ~68 MiB, over the old 64 MiB cap, and
/// the tray discarded EVERY frame (stale tray, a tray-fed GUI that never paints). Here
/// the LARGEST documented-scale frame (16 GPUs × 5,000 copies of the worst process row
/// the capture path can produce) is serialized through the real `--json` structs and
/// must fit `NDJSON_MAX_LINE_BYTES` with at least 25% to spare.
#[test]
fn the_largest_documented_scale_frame_fits_the_line_cap() {
    let info = StaticInfo {
        id: DeviceId("0000:ff:1f.7".into()),
        vendor: Vendor::Nvidia,
        name: "NVIDIA H100 80GB HBM3".into(),
        backend: "nvml".into(),
        mem_total_bytes: Some(u64::MAX),
        power_limit_mw: Some(u32::MAX),
        max_sm_clock_mhz: Some(u32::MAX),
        temp_slowdown_c: Some(95.0),
        driver_version: Some("595.45.04".into()),
        process_hint: Some("x".repeat(200)),
        source_caveat: Some("x".repeat(200)),
        pcie_max_gen: Some(5),
        pcie_max_width: Some(16),
        limits: Default::default(),
    };
    let wire_info = WireInfo::of(&info);
    let worst = worst_process();
    let per_process = json_len(&worst);
    let dev = FrameDevice {
        id: info.id.clone(),
        name: info.name.clone(),
        mem_total_bytes: Some(u64::MAX),
        sample: Some(gpuviewer_core::DynamicSample {
            ts_ms: u64::MAX,
            util_pct: Some(33.333_332),
            mem_used_bytes: Some(u64::MAX),
            power_mw: Some(u32::MAX),
            temp_c: Some(33.333_332),
            throttle: Some(ThrottleReasons::default()),
            ..Default::default()
        }),
        processes: Some(vec![worst; 5_000]),
    };
    // Sixteen devices: the same device serialized sixteen times is the same bytes as
    // sixteen distinct ones, without holding 80,000 rows in memory.
    let frame = FrameLine {
        v: 1,
        kind: "frame",
        ts_ms: u64::MAX,
        devices: (0..16)
            .map(|_| WireDevice {
                dev: &dev,
                info: Some(&wire_info),
            })
            .collect(),
        host: None,
        cadence_ms: u64::MAX,
        unmonitored: &[],
    };
    let total = json_len(&frame);
    let cap = gpuviewer_ipc::NDJSON_MAX_LINE_BYTES;
    eprintln!(
        "largest documented-scale frame: {total} bytes ({per_process} per process); \
         cap {cap} bytes"
    );
    assert!(total > 16 * 5_000 * per_process, "every row was serialized");
    assert!(
        total + total / 4 < cap,
        "the largest 16 x 5,000 frame ({total} bytes) must fit the line cap ({cap}) \
         with 25% to spare"
    );
}
