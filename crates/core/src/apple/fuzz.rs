use super::parse::*;
use crate::fuzz::{assert_pct, Rng};

#[test]
fn ioreport_text_parsers_never_panic() {
    let mut rng = Rng::new(0x10E);
    let real = "channel|Energy Model|GPU Energy|GPU Energy|mJ\n\
                    state|OFF|100\nstate|P1|50\nstat|Device Utilization %|42\n\
                    00 00 00 00 00 00 00 00 # off row\n";
    for _ in 0..30_000 {
        let t = if rng.chance(2) {
            rng.text(80)
        } else {
            rng.mutate(real)
        };
        let _ = parse_channels(&t);
        let _ = parse_states(&t);
        let _ = parse_hex(&t);
        let pairs = parse_perf_stat_lines(&t);
        let p = perf_stats_from_pairs(&pairs);
        assert_pct(p.device_util_pct, &t);
        let _ = energy_unit(&t);
        let _ = parse_voltage_states(&rng.bytes(200));
    }
}

#[test]
fn tier_b_and_c_maths_stay_in_range() {
    let mut rng = Rng::new(0x7135);
    let keys = [
        "Device Utilization %",
        "Renderer Utilization %",
        "Tiler Utilization %",
        "In use system memory",
        "Alloc system memory",
    ];
    for _ in 0..30_000 {
        let pairs: Vec<(String, f64)> = (0..rng.below(6))
            .map(|_| (rng.pick(&keys).to_string(), rng.f64_any()))
            .collect();
        let p = perf_stats_from_pairs(&pairs);
        assert_pct(p.device_util_pct, &pairs);
        assert_pct(p.renderer_util_pct, &pairs);
        assert_pct(p.tiler_util_pct, &pairs);
        for b in [p.in_use_system_memory_bytes, p.alloc_system_memory_bytes] {
            assert_ne!(
                b,
                Some(u64::MAX),
                "a saturated cast is not a reading: {pairs:?}"
            );
        }
        let names = ["OFF", "DOWN", "IDLE", "P1", "P2", "P3", "P15"];
        let dies: Vec<Vec<(String, i64)>> = (0..rng.below(3))
            .map(|_| {
                (0..rng.below(6))
                    .map(|_| (rng.pick(&names).to_string(), rng.next() as i64))
                    .collect()
            })
            .collect();
        let energy: Vec<EnergyReading> = (0..rng.below(3))
            .map(|_| EnergyReading {
                unit: rng.pick(&["mJ", "uJ", "nJ", "J", ""]).to_string(),
                delta: rng.next() as i64,
            })
            .collect();
        let dvfs: Vec<u32> = (0..rng.below(6)).map(|_| rng.next() as u32).collect();
        let c = tier_c_reading(&energy, &dies, &dvfs, rng.u64_edge());
        assert_pct(c.residency_util_pct, &dies);
        let comb = combine(Some(&p), Some(&c));
        assert_pct(comb.util_pct, &(pairs, dies));
        let _ = power_mw_from_energy(rng.u64_edge(), EnergyUnit::Nanojoules, rng.u64_edge());
    }
}
