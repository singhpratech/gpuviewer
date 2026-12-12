use super::*;
use crate::fuzz::{assert_pct, Rng};

/// A gpu_metrics blob for (format, content) whose header claims `claimed` bytes and
/// whose actual length is `len`, filled with random bytes (or the 0xFF sentinel).
fn blob(rng: &mut Rng, format: u8, content: u8, claimed: u16, len: usize) -> Vec<u8> {
    let fill = rng.below(3);
    let mut b: Vec<u8> = (0..len.max(4))
        .map(|_| match fill {
            0 => 0xFF,
            1 => 0,
            _ => rng.next() as u8,
        })
        .collect();
    b[..2].copy_from_slice(&claimed.to_le_bytes());
    b[2] = format;
    b[3] = content;
    b.truncate(len);
    b
}

#[test]
fn gpu_metrics_decoders_never_panic_on_any_revision_or_size() {
    let mut rng = Rng::new(0xA3D);
    for _ in 0..40_000 {
        let format = *rng.pick(&[0u8, 1, 2, 3, 4, 255]);
        let content = rng.below(12) as u8;
        // The layout's real size when known, else anything: exact, short, long, lying.
        let real = throttle_layout(format, content).map_or(120, |l| l.size);
        let claimed = match rng.below(4) {
            0 => real as u16,
            1 => rng.next() as u16,
            2 => (real as u16).saturating_sub(rng.below(8) as u16),
            _ => RESIDENCY_PREFIX_LEN as u16,
        };
        let len = match rng.below(4) {
            0 => real,
            1 => rng.below(real as u64 + 1) as usize,
            2 => real + rng.below(4096) as usize,
            _ => claimed as usize,
        };
        let a = blob(&mut rng, format, content, claimed, len);
        let _ = decode_gpu_metrics_throttle(&a);
        let b = blob(&mut rng, format, content, claimed, len);
        let _ = decode_gpu_metrics_throttle_delta(&a, &b);
        let _ = residency_snapshot(&a);
    }
    // Pure garbage of every length, including 0..4 (shorter than the header).
    for n in 0..600 {
        let g = rng.bytes(n);
        let _ = decode_gpu_metrics_throttle(&g);
        let _ = decode_gpu_metrics_throttle_delta(&g, &rng.bytes(n));
    }
}

#[test]
fn fdinfo_and_sysfs_text_parsers_never_panic() {
    let mut rng = Rng::new(0xFD1);
    let real = "pos:\t0\nflags:\t02100002\ndrm-driver:\tamdgpu\ndrm-pdev:\t0000:03:00.0\n\
                    drm-client-id:\t42\ndrm-memory-vram:\t6815744 KiB\n\
                    drm-resident-vram:\t512 MiB\ndrm-engine-gfx:\t1500000000 ns\n\
                    drm-engine-compute:\t99 ns\ndrm-engine-dec:\t5 ns\n";
    let dpm = "0: 500Mhz\n1: 1138Mhz *\n2: 2890Mhz\n";
    for _ in 0..30_000 {
        let t = match rng.below(3) {
            0 => rng.text(80),
            1 => rng.mutate(real),
            _ => rng.mutate(dpm),
        };
        let f = parse_fdinfo(&t);
        let _ = f.vram_bytes();
        let _ = dpm_current_mhz(&t);
        let _ = dpm_max_mhz(&t);
        let _ = parse_drm_size_bytes(&t);
        let _ = amdgpu_ids_name(&t, &rng.text(4), &rng.text(2));
        let _ = status_grants_full_proc_scan(&t);
    }
}

#[test]
fn rate_and_range_math_stays_in_range() {
    let mut rng = Rng::new(0x5A7E);
    for _ in 0..50_000 {
        let (pn, pt, cn, ct) = (
            rng.u64_edge(),
            rng.u64_edge(),
            rng.u64_edge(),
            rng.u64_edge(),
        );
        assert_pct(engine_util_pct(pn, pt, cn, ct), &(pn, pt, cn, ct));
        let mut prev: EngineNs = Default::default();
        let mut cur: EngineNs = Default::default();
        for i in 0..ENGINES.len() {
            prev[i] = (!rng.chance(3)).then(|| rng.u64_edge());
            cur[i] = (!rng.chance(3)).then(|| rng.u64_edge());
        }
        assert_pct(busiest_engine_util_pct(&prev, pt, &cur, ct), &(prev, cur));
        let (rpm, max) = (rng.f32_any(), rng.f32_any());
        assert_pct(fan_pct_of_max(rpm, max), &(rpm, max));
        let v = rng.f32_any();
        assert_pct(pct_reading(v), &v);
        let _ = uw_to_mw(rng.u64_edge());
        let _ = kib_to_bytes(rng.u64_edge());
    }
}
