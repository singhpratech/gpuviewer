//! Host CPU% (`/proc/stat`) and RAM (`/proc/meminfo`): CPU% between two snapshots is
//! `None` or a finite 0..=100. Input: `prev \0 cur`.
#![no_main]
use gpuviewer_core::host::{cpu_pct_between, parse_meminfo, parse_proc_stat_cpu};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let (a, b) = text.split_once('\0').unwrap_or((&text, &text));
    if let (Some(p), Some(c)) = (parse_proc_stat_cpu(a), parse_proc_stat_cpu(b)) {
        gpuviewer_fuzz::pct_ok(cpu_pct_between(p, c), "host cpu");
    }
    let _ = parse_meminfo(&text);
});
