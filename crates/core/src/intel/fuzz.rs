use super::*;
use crate::fuzz::{assert_pct, Rng};

#[test]
fn fdinfo_parser_never_panics_on_either_dialect() {
    let mut rng = Rng::new(0x1915);
    let i915 = "drm-driver:\ti915\ndrm-pdev:\t0000:03:00.0\ndrm-client-id:\t7\n\
                    drm-engine-render:\t123456789 ns\ndrm-engine-video:\t5 ns\n\
                    drm-engine-capacity-video:\t2\ndrm-total-local0:\t1536 KiB\n";
    let xe = "drm-driver:\txe\ndrm-pdev:\t0000:03:00.0\ndrm-client-id:\t9\n\
                  drm-cycles-rcs:\t100\ndrm-total-cycles-rcs:\t1000\n\
                  drm-engine-capacity-ccs:\t4\ndrm-resident-vram0:\t512 MiB\n";
    for _ in 0..30_000 {
        let t = match rng.below(3) {
            0 => rng.text(80),
            1 => rng.mutate(i915),
            _ => rng.mutate(xe),
        };
        let f = parse_fdinfo(&t);
        let _ = f.kind();
        let _ = f.local_mem_bytes();
        let _ = f.sysmem_bytes();
        let _ = parse_mem_bytes(&t);
        let _ = status_grants_full_proc_scan(&t);
    }
}

#[test]
fn rate_math_and_engine_split_stay_in_range() {
    let mut rng = Rng::new(0xE16);
    for _ in 0..50_000 {
        let (a, b, c, d) = (
            rng.u64_edge(),
            rng.u64_edge(),
            rng.u64_edge(),
            rng.u64_edge(),
        );
        let cap = rng.u64_edge();
        assert_pct(engine_util_pct(a, b, c, d, cap), &(a, b, c, d, cap));
        assert_pct(cycles_util_pct(a, b, c, d, cap), &(a, b, c, d, cap));
        let _ = energy_delta_mw(a, b, c, d);
        let _ = class_capacity((!rng.chance(3)).then(|| rng.u64_edge()));
    }
    for _ in 0..5_000 {
        let n_clients = rng.below(5);
        let mut counters = || {
            let mut cls = [ClassCounter::default(); 5];
            for c in cls.iter_mut() {
                c.busy = (!rng.chance(3)).then(|| rng.u64_edge());
                c.total = (!rng.chance(3)).then(|| rng.u64_edge());
                c.capacity = (!rng.chance(2)).then(|| rng.u64_edge());
            }
            cls
        };
        let prev: HashMap<u64, [ClassCounter; 5]> =
            (0..n_clients).map(|id| (id, counters())).collect();
        let cur: HashMap<u64, [ClassCounter; 5]> =
            (0..n_clients).map(|id| (id, counters())).collect();
        let seen = [true; 5];
        for dialect in [Dialect::I915, Dialect::Xe] {
            let wm = EngineWatermark {
                ts_ms: rng.u64_edge(),
                clients: prev.clone(),
            };
            if let Some(split) = engine_split(dialect, &wm, rng.u64_edge(), &cur, &seen) {
                for e in &split {
                    assert_pct(Some(e.pct), &e.name);
                }
                if let Some(top) = busiest_engine(&split) {
                    assert_pct(Some(top.pct), &top.name);
                }
            }
        }
    }
}
