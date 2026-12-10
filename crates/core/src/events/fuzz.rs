use super::*;
use crate::fuzz::Rng;
use crate::model::ThrottleReasons;

#[test]
fn durations_at_the_u64_edge_never_wrap_to_zero() {
    assert_eq!(fmt_dur_ms(3_900), "4s");
    let huge = fmt_dur_ms(u64::MAX);
    assert_ne!(huge, "0s");
    assert!(huge.ends_with('s') && huge.contains('m'), "{huge}");
}

fn opt<T>(rng: &mut Rng, f: impl FnOnce(&mut Rng) -> T) -> Option<T> {
    if rng.chance(4) {
        None
    } else {
        Some(f(rng))
    }
}

#[test]
fn event_engine_survives_hostile_streams_and_clock_jumps() {
    let mut rng = Rng::new(0xE7E);
    let devs: Vec<DeviceId> = (0..3).map(|i| DeviceId(format!("fuzz:{i}"))).collect();
    let mut eng = EventEngine::new();
    for (i, d) in devs.iter().enumerate() {
        eng.register_device(d.clone(), format!("GPU{i}"));
        eng.register_pcie_max(d.clone(), Some(4), Some(16));
    }
    let mut ts: u64 = 1_700_000_000_000;
    for step in 0..40_000u64 {
        ts = match rng.below(20) {
            0 => ts.saturating_sub(rng.below(7_200_000)), // clock stepped back
            1 => ts.saturating_add(rng.below(400 * 86_400_000)), // forward by up to a year
            2 => *rng.pick(&[0, 1, u64::MAX, u64::MAX - 1_000]),
            _ => ts.saturating_add(rng.below(2_000)),
        };
        let d = rng.pick(&devs).clone();
        let s = DynamicSample {
            ts_ms: ts,
            util_pct: opt(&mut rng, |rng| rng.f32_any()),
            mem_used_bytes: opt(&mut rng, |rng| rng.u64_edge()),
            power_mw: opt(&mut rng, |rng| rng.next() as u32),
            temp_c: opt(&mut rng, |rng| rng.f32_any()),
            throttle: opt(&mut rng, |rng| ThrottleReasons {
                thermal: rng.chance(2),
                power_cap: rng.chance(3),
                hw_slowdown: rng.chance(5),
                sync_boost: false,
                other: rng.chance(7),
            }),
            power_limit_mw: opt(&mut rng, |rng| rng.next() as u32),
            pcie_gen: opt(&mut rng, |rng| rng.below(6) as u32),
            pcie_width: opt(&mut rng, |rng| rng.below(17) as u32),
            ecc_uncorrected: opt(&mut rng, |rng| rng.u64_edge()),
            ..Default::default()
        };
        let procs: Vec<ProcessSample> = (0..rng.below(6))
            .map(|_| ProcessSample {
                pid: rng.below(8) as u32,
                name: rng.text(6),
                mem_bytes: opt(&mut rng, |rng| rng.u64_edge()),
                util_pct: opt(&mut rng, |rng| rng.f32_any()),
                cpu_pct: opt(&mut rng, |rng| rng.f32_any()),
                ..Default::default()
            })
            .collect();
        let listed = (!rng.chance(10)).then_some(procs.as_slice());
        let mem_total = opt(&mut rng, |rng| rng.u64_edge());
        let slowdown = opt(&mut rng, |rng| rng.f32_any());
        for e in eng.observe(&d, &s, listed, mem_total, slowdown) {
            assert_eq!(e.device, d, "step {step}");
            assert!(!e.title.is_empty(), "step {step}: {e:?}");
        }
    }
}
