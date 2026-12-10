//! The macOS backend's any-OS parse + maths layer (`gpuviewer_core::apple::parse`): the
//! IOReport `channel|`/`state|` line formats, voltage-states hex, PerformanceStatistics
//! `stat|` lines, and the Tier B/C combination. Every utilization out is `None` or a
//! finite 0..=100. Input sections are separated by NUL bytes.
#![no_main]
use gpuviewer_core::apple::parse::*;
use gpuviewer_fuzz::pct_ok;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let mut parts = text.split('\0');
    let (chans, states, hex, stats) = (
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
        parts.next().unwrap_or(""),
    );
    for c in parse_channels(chans) {
        assert_eq!(ChannelDesc::from_line(&c.to_line()).as_ref(), Some(&c));
        let _ = (is_gpu_energy_channel(&c), is_gpu_perf_states_channel(&c));
        let _ = energy_unit(&c.unit);
    }
    let raw: Vec<(String, i64)> = parse_states(states)
        .into_iter()
        .map(|(n, v)| (n, v as i64))
        .collect();
    let dvfs = parse_hex(hex)
        .map(|b| parse_voltage_states(&b))
        .unwrap_or_default();
    let energy: Vec<EnergyReading> = raw
        .iter()
        .map(|(u, d)| EnergyReading {
            unit: u.clone(),
            delta: *d,
        })
        .collect();
    let dt = data.len() as u64;
    let c = tier_c_reading(&energy, &[raw.clone(), raw], &dvfs, dt);
    pct_ok(c.residency_util_pct, "residency util");
    let b = perf_stats_from_pairs(&parse_perf_stat_lines(stats));
    pct_ok(b.device_util_pct, "device util");
    pct_ok(b.renderer_util_pct, "renderer util");
    pct_ok(b.tiler_util_pct, "tiler util");
    let combined = combine(Some(&b), Some(&c));
    pct_ok(combined.util_pct, "combined util");
    for e in combined.engines.unwrap_or_default() {
        pct_ok(Some(e.pct), "engine");
    }
    let _ = cf_copy_len(dt as isize - 64);
});
