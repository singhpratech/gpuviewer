//! Host (whole-machine) CPU and RAM sampling — the CPU side a GPU stall is read against.
//!
//! Deliberately trait-free: there is exactly one host, so there is no registry, no vendor
//! split and no dedupe. The collector owns one [`HostSampler`] and samples it once per
//! tick, stamping the frame's timestamp.
//!
//! Linux reads `/proc/stat` (CPU, delta-based) and `/proc/meminfo` (RAM) under a root-dir
//! parameter, like the sysfs backends, so the readers run against fixture trees. Other
//! OSes report every metric `None` ("could not read it here") — no new dependencies are
//! taken for them; every consumer already renders `None` as unavailable, never as zero.

use crate::model::{now_ms, HostSample};

/// Cumulative whole-host CPU time from the aggregate `cpu` line of `/proc/stat`, in
/// USER_HZ ticks. Only the ratio of two deltas is ever used, so the unit cancels out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTimes {
    /// Every tick spent doing something (all states except idle and iowait).
    pub busy: u64,
    /// All ticks: busy + idle + iowait.
    pub total: u64,
}

/// Parse the aggregate `cpu` line: `cpu user nice system idle iowait irq softirq steal
/// guest guest_nice`. `guest`/`guest_nice` are ALREADY included in `user`/`nice` by the
/// kernel, so they are not added again (that double count is the classic bug). iowait is
/// idle time — a CPU waiting on disk is not busy. Kernels older than 2.6.11 print fewer
/// columns; anything short of the first four (user..idle) is not a reading → `None`.
#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_stat_cpu(proc_stat: &str) -> Option<CpuTimes> {
    let line = proc_stat
        .lines()
        .find(|l| l.split_whitespace().next() == Some("cpu"))?;
    let vals: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8) // user nice system idle iowait irq softirq steal
        .map(|v| v.parse().ok())
        .collect::<Option<Vec<u64>>>()?;
    if vals.len() < 4 {
        return None;
    }
    let get = |i: usize| vals.get(i).copied().unwrap_or(0);
    let idle = get(3).checked_add(get(4))?;
    let busy = [0, 1, 2, 5, 6, 7]
        .iter()
        .try_fold(0u64, |acc, &i| acc.checked_add(get(i)))?;
    Some(CpuTimes {
        busy,
        total: busy.checked_add(idle)?,
    })
}

/// Whole-host CPU busy % between two readings, 0..100 across ALL cores. A counter that
/// went backwards (impossible short of a reboot under us) or an empty interval → `None`.
#[cfg(any(target_os = "linux", test))]
pub fn cpu_pct_between(prev: CpuTimes, cur: CpuTimes) -> Option<f32> {
    let total = cur.total.checked_sub(prev.total)?;
    let busy = cur.busy.checked_sub(prev.busy)?;
    if total == 0 {
        return None;
    }
    Some(((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

/// `(MemTotal, MemAvailable)` in BYTES from `/proc/meminfo` (whose values are kB =
/// KiB). MemAvailable — the kernel's own estimate of what can be allocated without
/// swapping — is the honest "free" (MemFree ignores reclaimable page cache); a kernel
/// without it (< 3.14) leaves it `None` rather than substituting MemFree.
#[cfg(any(target_os = "linux", test))]
pub fn parse_meminfo(meminfo: &str) -> (Option<u64>, Option<u64>) {
    let field = |key: &str| {
        meminfo.lines().find_map(|l| {
            let rest = l.strip_prefix(key)?.strip_prefix(':')?;
            let kb: u64 = rest.trim().strip_suffix("kB")?.trim().parse().ok()?;
            kb.checked_mul(1024)
        })
    };
    (field("MemTotal"), field("MemAvailable"))
}

/// Stateful host sampler. Whole-host CPU% needs two cumulative readings to difference,
/// so the sampler keeps the previous one between calls.
#[derive(Debug)]
pub struct HostSampler {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    root: std::path::PathBuf,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    prev_cpu: Option<CpuTimes>,
}

impl Default for HostSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl HostSampler {
    /// The live machine (`/proc` on Linux).
    pub fn new() -> Self {
        Self::with_root("/")
    }

    /// Fixture entry point: reads `{root}/proc/stat` and `{root}/proc/meminfo`.
    pub fn with_root(root: impl Into<std::path::PathBuf>) -> Self {
        Self {
            root: root.into(),
            prev_cpu: None,
        }
    }

    /// Forget the previous CPU reading, so the next sample's CPU% is `None` (a fresh
    /// baseline) instead of an average over an interval nobody observed as one. The
    /// collector calls this after a user pause: without it, the first post-pause frame
    /// reported the whole pause's average CPU% as "now".
    pub fn reset_baseline(&mut self) {
        self.prev_cpu = None;
    }

    /// One host reading. Metrics the platform cannot report (or that need a previous
    /// reading that does not exist yet — CPU% on the first call) are `None`.
    pub fn sample(&mut self) -> HostSample {
        #[cfg(target_os = "linux")]
        {
            let cur = std::fs::read_to_string(self.root.join("proc/stat"))
                .ok()
                .as_deref()
                .and_then(parse_proc_stat_cpu);
            // An unreadable tick drops the baseline: the next delta would otherwise
            // span the gap and average over time we never observed as one interval.
            let cpu_pct = match (self.prev_cpu, cur) {
                (Some(p), Some(c)) => cpu_pct_between(p, c),
                _ => None,
            };
            self.prev_cpu = cur;
            let (total, avail) = std::fs::read_to_string(self.root.join("proc/meminfo"))
                .map(|m| parse_meminfo(&m))
                .unwrap_or((None, None));
            HostSample {
                ts_ms: now_ms(),
                cpu_pct,
                mem_used_bytes: total.zip(avail).and_then(|(t, a)| t.checked_sub(a)),
                mem_total_bytes: total,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            HostSample {
                ts_ms: now_ms(),
                cpu_pct: None,
                mem_used_bytes: None,
                mem_total_bytes: None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_line_excludes_iowait_from_busy_and_never_double_counts_guest() {
        // user 100, nice 10, system 50, idle 800, iowait 40, irq 0, softirq 5, steal 0,
        // guest 30 (already inside user), guest_nice 0.
        let s = "cpu  100 10 50 800 40 0 5 0 30 0\ncpu0 1 1 1 1 1 1 1 1 1 1\n";
        let t = parse_proc_stat_cpu(s).unwrap();
        assert_eq!(t.busy, 165);
        assert_eq!(t.total, 1005);
        // The per-core `cpu0` line is never mistaken for the aggregate.
        assert_eq!(parse_proc_stat_cpu("cpu0 1 2 3 4\n"), None);
        // Old kernels: only user..idle — still a reading.
        assert_eq!(
            parse_proc_stat_cpu("cpu 1 2 3 4\n"),
            Some(CpuTimes { busy: 6, total: 10 })
        );
        assert_eq!(parse_proc_stat_cpu("cpu 1 2 3\n"), None, "too short");
        assert_eq!(parse_proc_stat_cpu("cpu 1 x 3 4\n"), None, "garbage");
        assert_eq!(parse_proc_stat_cpu(""), None);
    }

    #[test]
    fn cpu_pct_is_a_delta_ratio_and_refuses_backwards_counters() {
        let a = CpuTimes {
            busy: 100,
            total: 1000,
        };
        let b = CpuTimes {
            busy: 175,
            total: 1100,
        };
        assert_eq!(cpu_pct_between(a, b), Some(75.0));
        assert_eq!(cpu_pct_between(a, a), None, "no elapsed ticks");
        assert_eq!(cpu_pct_between(b, a), None, "counter went backwards");
    }

    #[test]
    fn meminfo_is_kib_scaled_and_never_substitutes_memfree() {
        let m = "MemTotal:       32768000 kB\nMemFree:         1000000 kB\nMemAvailable:   16384000 kB\n";
        assert_eq!(
            parse_meminfo(m),
            (Some(32_768_000 * 1024), Some(16_384_000 * 1024))
        );
        // Pre-3.14 kernel: no MemAvailable — None, not MemFree.
        let old = "MemTotal:       32768000 kB\nMemFree:         1000000 kB\n";
        assert_eq!(parse_meminfo(old), (Some(32_768_000 * 1024), None));
        // MemTotalX: a prefix match is not the key.
        assert_eq!(parse_meminfo("MemTotalX: 5 kB\n"), (None, None));
        assert_eq!(parse_meminfo("MemTotal: lots\n"), (None, None));
    }

    #[cfg(target_os = "linux")]
    fn host_tree(tag: &str, stat: &str, meminfo: Option<&str>) -> std::path::PathBuf {
        let root =
            std::env::temp_dir().join(format!("gpuviewer-host-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("proc")).unwrap();
        std::fs::write(root.join("proc/stat"), stat).unwrap();
        if let Some(m) = meminfo {
            std::fs::write(root.join("proc/meminfo"), m).unwrap();
        }
        root
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fixture_sampler_first_cpu_is_none_then_a_delta() {
        let root = host_tree(
            "delta",
            "cpu  100 0 100 800 0 0 0 0 0 0\n",
            Some("MemTotal: 1000 kB\nMemAvailable: 250 kB\n"),
        );
        let mut h = HostSampler::with_root(&root);
        let first = h.sample();
        assert!(first.ts_ms > 0);
        assert_eq!(first.cpu_pct, None, "one reading has nothing to difference");
        assert_eq!(first.mem_total_bytes, Some(1_024_000));
        assert_eq!(first.mem_used_bytes, Some(768_000), "total − available");

        // +50 busy over +200 total = 25%.
        std::fs::write(root.join("proc/stat"), "cpu  125 0 125 950 0 0 0 0 0 0\n").unwrap();
        assert_eq!(h.sample().cpu_pct, Some(25.0));

        // An unreadable tick drops the baseline: the following tick starts over.
        std::fs::remove_file(root.join("proc/stat")).unwrap();
        assert_eq!(h.sample().cpu_pct, None);
        std::fs::write(root.join("proc/stat"), "cpu  200 0 200 1000 0 0 0 0 0 0\n").unwrap();
        assert_eq!(h.sample().cpu_pct, None, "baseline was dropped");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// After a pause the caller resets the baseline: the next CPU% is None, never the
    /// pause-long average passed off as the present.
    #[cfg(target_os = "linux")]
    #[test]
    fn reset_baseline_makes_the_next_cpu_reading_none() {
        let root = host_tree("reset", "cpu  100 0 100 800 0 0 0 0 0 0\n", None);
        let mut h = HostSampler::with_root(&root);
        assert_eq!(h.sample().cpu_pct, None);
        std::fs::write(root.join("proc/stat"), "cpu  125 0 125 950 0 0 0 0 0 0\n").unwrap();
        assert_eq!(h.sample().cpu_pct, Some(25.0));
        h.reset_baseline();
        std::fs::write(root.join("proc/stat"), "cpu  900 0 900 960 0 0 0 0 0 0\n").unwrap();
        assert_eq!(h.sample().cpu_pct, None, "a fresh baseline after the reset");
        std::fs::write(root.join("proc/stat"), "cpu  950 0 950 1060 0 0 0 0 0 0\n").unwrap();
        assert_eq!(h.sample().cpu_pct, Some(50.0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fixture_sampler_missing_meminfo_is_none_not_zero() {
        let root = host_tree("nomem", "cpu  1 2 3 4\n", None);
        let s = HostSampler::with_root(&root).sample();
        assert_eq!((s.mem_used_bytes, s.mem_total_bytes), (None, None));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_sampler_never_fabricates_a_first_cpu_reading() {
        let mut h = HostSampler::new();
        let s = h.sample();
        assert!(s.ts_ms > 0, "the sample is timestamped");
        assert_eq!(s.cpu_pct, None, "no previous reading yet");
        #[cfg(target_os = "linux")]
        {
            let total = s
                .mem_total_bytes
                .expect("/proc/meminfo is readable on Linux");
            assert!(s.mem_used_bytes.is_some_and(|u| u <= total));
        }
        #[cfg(not(target_os = "linux"))]
        assert_eq!((s.mem_used_bytes, s.mem_total_bytes), (None, None));
    }
}

/// Break-it: randomized `/proc/stat` and `/proc/meminfo` inputs. Never panic; host CPU%
/// is `None` or a finite 0..=100 for ANY pair of readings (counter resets, wraps, edges).
#[cfg(test)]
mod fuzz {
    use super::*;
    use crate::fuzz::{assert_pct, Rng};

    #[test]
    fn host_parsers_never_panic_and_cpu_pct_stays_in_range() {
        let mut rng = Rng::new(0x4057);
        let real = "cpu  4705 356 584 3699 23 23 0 0 0 0\ncpu0 1 2 3 4\nbtime 1700000000\n";
        let mem = "MemTotal:       32768000 kB\nMemFree: 1 kB\nMemAvailable:   16000000 kB\n";
        for _ in 0..20_000 {
            let t = match rng.below(3) {
                0 => rng.text(60),
                1 => rng.mutate(real),
                _ => rng.mutate(mem),
            };
            let _ = parse_proc_stat_cpu(&t);
            let _ = parse_meminfo(&t);
            let a = CpuTimes {
                busy: rng.u64_edge(),
                total: rng.u64_edge(),
            };
            let b = CpuTimes {
                busy: rng.u64_edge(),
                total: rng.u64_edge(),
            };
            assert_pct(cpu_pct_between(a, b), &(a, b));
        }
    }
}
