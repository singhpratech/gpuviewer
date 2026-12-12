//! `gpuviewer report`: the plain-text and `--json` digest of recorded history.

use super::*;

pub(super) fn run_report(args: ReportArgs) -> Result<()> {
    let now = now_ms();
    let from = match &args.since {
        Some(s) => parse_spec(s, now).ok_or_else(|| {
            anyhow::anyhow!("--since: cannot parse {s:?} (try 12h, 45m, 7d, HH:MM)")
        })?,
        None => now.saturating_sub(24 * 3600 * 1000),
    };
    let to = match &args.until {
        Some(s) => parse_spec(s, now).ok_or_else(|| {
            anyhow::anyhow!("--until: cannot parse {s:?} (try 12h, 45m, 7d, HH:MM)")
        })?,
        None => now,
    };
    // An inverted or empty window is a typo, never a question with the answer "no recorded
    // history" — saying that about a window that cannot hold any would be a confident lie
    // (export refuses the same way).
    if to <= from {
        bail!(
            "empty window: --until ({}) is not after --since ({})",
            fmt_clock(to),
            fmt_clock(from)
        );
    }

    // Resolve the database path. --db wins; else the per-OS default, with --mock selecting the
    // separate mock file (same rule the writer uses, so report reads what the run recorded).
    let path = match &args.db {
        Some(p) => p.clone(),
        None => default_history_path(args.mock)?,
    };
    if !path.exists() {
        // A friendly, actionable error — not a panic. Exit 1 distinguishes "no file" from
        // "empty store" (exit 0), which a script may want to branch on.
        bail!(
            "no history database at {} — run gpuviewer first to record, or pass --db <path>{}",
            path.display(),
            if args.mock {
                ""
            } else {
                " (use --mock for the simulated run's history)"
            }
        );
    }

    let store = SqliteStore::open_readonly(&path)
        .map_err(|e| anyhow::anyhow!("cannot open {} read-only: {e}", path.display()))?;

    let report = if args.json {
        // serde escapes every control character in a string (`\u001b`).
        build_report_json(&store, from, to)?
    } else {
        // Titles and device names come from the file — a shared `.gpvr` is untrusted, and
        // an ESC in it must never reach the reader's terminal.
        gpuviewer_core::printable_text(&build_report(&store, from, to)?).into_owned()
    };
    emit(&report);
    Ok(())
}

/// One device's window summary in `report --json`. Field meanings match the text
/// digest's line; every number is nullable for the same reason the NDJSON stream's are.
#[derive(Serialize)]
pub(super) struct ReportDevice {
    pub(super) id: DeviceId,
    pub(super) name: String,
    /// False when the window holds no rollups for this device (it was absent, or nothing
    /// was recording) — the numbers below are then all null, never zeros.
    pub(super) has_samples: bool,
    pub(super) util_avg_pct: Option<f32>,
    pub(super) util_max_pct: Option<f32>,
    pub(super) temp_max_c: Option<f32>,
    /// Peak memory used over the window, bytes: the max of every bucket's MAX (a peak,
    /// never a peak of averages — that understated a short spike).
    pub(super) mem_max_bytes: Option<u64>,
    /// Rollup buckets in which at least one frame observed throttling. `null` when NO
    /// bucket in the window could observe the throttle bitmask at all (WDDM, Apple, a
    /// NOT_SUPPORTED NVML board, pre-v3 rows): "never observable" is not "0 throttled".
    pub(super) throttle_buckets: Option<u64>,
    /// Rollup buckets in which the throttle state was readable — the denominator for
    /// `throttle_buckets`. 0 means throttling was unobservable for the whole window.
    pub(super) throttle_observed_buckets: u64,
    /// Width of the buckets the counts above are in, seconds: 60 (the 1m tier, preferred
    /// for a window summary) or 10 (when only 10s rows cover the window). `null` without
    /// samples. A consumer comparing against a 10s timeline needs this — 3 one-minute
    /// buckets are not 3 ten-second ones.
    pub(super) bucket_s: Option<u64>,
    /// Schema v5's vendor health and memory readings over the window (each `null` when
    /// never recorded in it — an older recording, or a source without the reading).
    /// The ECC values are the driver's cumulative counters: `_first` is the earliest
    /// recorded value in the window, `_max` the highest, so a rise is a fact.
    pub(super) ecc_uncorrected_first: Option<u64>,
    pub(super) ecc_uncorrected_max: Option<u64>,
    pub(super) ecc_corrected_first: Option<u64>,
    pub(super) ecc_corrected_max: Option<u64>,
    pub(super) retired_pages_max: Option<u64>,
    pub(super) remapped_rows_max: Option<u64>,
    pub(super) bar1_used_max_bytes: Option<u64>,
    pub(super) gtt_used_max_bytes: Option<u64>,
}

/// The window's v5 vendor readings: first/max of the cumulative ECC counters and the
/// peaks of the rest, over chronological rollups. `None` wherever nothing was recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct HealthSummary {
    pub(super) ecc_uncorr: Option<(u64, u64)>,
    pub(super) ecc_corr: Option<(u64, u64)>,
    pub(super) retired_pages: Option<u64>,
    pub(super) remapped_rows: Option<u64>,
    pub(super) bar1_peak: Option<u64>,
    pub(super) gtt_peak: Option<u64>,
}

pub(super) fn health_summary(rows: &[gpuviewer_history::SampleRollup]) -> HealthSummary {
    let first_max = |f: fn(&gpuviewer_history::SampleExtras) -> Option<u64>| {
        let first = rows.iter().find_map(|r| f(&r.extra))?;
        Some((first, rows.iter().filter_map(|r| f(&r.extra)).max()?))
    };
    let peak = |f: fn(&gpuviewer_history::SampleExtras) -> Option<u64>| {
        rows.iter().filter_map(|r| f(&r.extra)).max()
    };
    HealthSummary {
        ecc_uncorr: first_max(|x| x.ecc_uncorr_max),
        ecc_corr: first_max(|x| x.ecc_corr_max),
        retired_pages: peak(|x| x.retired_pages_max),
        remapped_rows: peak(|x| x.remapped_rows_max),
        bar1_peak: peak(|x| x.bar1_used_max),
        gtt_peak: peak(|x| x.gtt_used_max),
    }
}

impl HealthSummary {
    /// The text digest's tail: only the readings that were recorded, so a source without
    /// them adds nothing (an absent ECC counter is not "0 errors").
    pub(super) fn text(&self) -> String {
        let counter = |label: &str, v: Option<(u64, u64)>| {
            v.map(|(first, max)| {
                if max > first {
                    format!(", {label} {first}→{max} (+{})", max - first)
                } else {
                    format!(", {label} {max}")
                }
            })
            .unwrap_or_default()
        };
        let mut out = counter("ECC uncorr.", self.ecc_uncorr);
        out.push_str(&counter("ECC corr.", self.ecc_corr));
        if let Some(n) = self.retired_pages {
            out.push_str(&format!(", retired pages {n}"));
        }
        if let Some(n) = self.remapped_rows {
            let ecc = self.ecc_uncorr.is_some() || self.ecc_corr.is_some();
            out.push_str(&format!(
                ", remapped rows {}",
                gpuviewer_core::readings::recorded_remap(n, ecc)
            ));
        }
        if let Some(b) = self.bar1_peak {
            out.push_str(&format!(", BAR1 peak {}", fmt_mem(Some(b))));
        }
        if let Some(b) = self.gtt_peak {
            out.push_str(&format!(", GTT peak {}", fmt_mem(Some(b))));
        }
        out
    }
}

/// `(throttled buckets, observable buckets)` over a window's rollups. A bucket is
/// observable if any of its frames read the throttle bitmask; a bucket with throttling
/// recorded counts as observed even without the v3 tally (an asserted bit is a fact). The
/// throttled count is `None` when nothing in the window was observable — reporting `0`
/// there would turn a blind spot into an observed all-clear.
pub(super) fn throttle_summary(rows: &[gpuviewer_history::SampleRollup]) -> (Option<u64>, u64) {
    let observed = rows
        .iter()
        .filter(|r| r.throttle_observed_n > 0 || r.throttle_n > 0)
        .count() as u64;
    let throttled = rows.iter().filter(|r| r.throttle_n > 0).count() as u64;
    ((observed > 0).then_some(throttled), observed)
}

#[derive(Serialize)]
pub(super) struct ReportJson<'a> {
    pub(super) v: u8,
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) from_ms: u64,
    pub(super) to_ms: u64,
    pub(super) devices: Vec<ReportDevice>,
    /// The window's events, oldest first, in the NDJSON event shape (minus the envelope).
    pub(super) events: &'a [Event],
}

/// `report --json`: the digest as ONE JSON object (`"type":"report"`, `"v":1`) for
/// scripts and dashboards — the text digest's numbers without the scraping.
pub(super) fn build_report_json(store: &SqliteStore, from: u64, to: u64) -> Result<String> {
    let devices = store
        .devices()
        .map_err(|e| anyhow::anyhow!("reading devices: {e}"))?;
    let events = store
        .events_between(from, to)
        .map_err(|e| anyhow::anyhow!("reading events: {e}"))?;
    let mut out_devices = Vec::with_capacity(devices.len());
    for d in &devices {
        let mut tier = Tier::OneMin;
        let mut rows = store
            .samples_between(&d.device_id, from, to, tier)
            .unwrap_or_default();
        if rows.is_empty() {
            tier = Tier::TenSec;
            rows = store
                .samples_between(&d.device_id, from, to, tier)
                .unwrap_or_default();
        }
        let health = health_summary(&rows);
        out_devices.push(ReportDevice {
            ecc_uncorrected_first: health.ecc_uncorr.map(|v| v.0),
            ecc_uncorrected_max: health.ecc_uncorr.map(|v| v.1),
            ecc_corrected_first: health.ecc_corr.map(|v| v.0),
            ecc_corrected_max: health.ecc_corr.map(|v| v.1),
            retired_pages_max: health.retired_pages,
            remapped_rows_max: health.remapped_rows,
            bar1_used_max_bytes: health.bar1_peak,
            gtt_used_max_bytes: health.gtt_peak,
            bucket_s: (!rows.is_empty()).then_some(tier.width_ms() / 1000),
            id: d.device_id.clone(),
            name: d.name.clone(),
            has_samples: !rows.is_empty(),
            util_avg_pct: util_mean(&rows),
            util_max_pct: rows.iter().filter_map(|r| r.util_max).fold(None, fmax),
            temp_max_c: rows.iter().filter_map(|r| r.temp_max_c).fold(None, fmax),
            mem_max_bytes: mem_peak(&rows),
            throttle_buckets: throttle_summary(&rows).0,
            throttle_observed_buckets: throttle_summary(&rows).1,
        });
    }
    let mut s = serde_json::to_string(&ReportJson {
        v: 1,
        kind: "report",
        from_ms: from,
        to_ms: to,
        devices: out_devices,
        events: &events,
    })?;
    s.push('\n');
    Ok(s)
}

/// Build the digest text from an already-open store. Split from `run_report` so it can be
/// tested against a store seeded inline (no process spawn, no real history file).
pub(super) fn build_report(store: &SqliteStore, from: u64, to: u64) -> Result<String> {
    let devices = store
        .devices()
        .map_err(|e| anyhow::anyhow!("reading devices: {e}"))?;
    let events = store
        .events_between(from, to)
        .map_err(|e| anyhow::anyhow!("reading events: {e}"))?;

    // Empty store: say exactly that and let the caller exit 0.
    let no_samples = devices.iter().all(|d| {
        store
            .samples_between(&d.device_id, from, to, Tier::OneMin)
            .map(|v| v.is_empty())
            .unwrap_or(true)
            && store
                .samples_between(&d.device_id, from, to, Tier::TenSec)
                .map(|v| v.is_empty())
                .unwrap_or(true)
    });
    if (devices.is_empty() || no_samples) && events.is_empty() {
        return Ok(format!(
            "gpuviewer report — {} .. {}: no recorded history in this window\n",
            fmt_clock(from),
            fmt_clock(to),
        ));
    }

    let (facts, inferences) = events
        .iter()
        .fold((0u32, 0u32), |(f, l), e| match e.confidence {
            Confidence::Fact => (f + 1, l),
            Confidence::Likely => (f, l + 1),
        });

    let mut out = String::new();
    out.push_str(&format!(
        "gpuviewer report — {} .. {} ({} events: {} facts, {} inferences)\n",
        fmt_clock(from),
        fmt_clock(to),
        events.len(),
        facts,
        inferences,
    ));

    // Per-device summary line. Prefer the 1m tier (the long tail) for the window summary;
    // a wholly-within-48h window may only have 10s rows, so fall back to those.
    out.push('\n');
    let label = device_labels(&devices);
    for d in &devices {
        let mut rows = store
            .samples_between(&d.device_id, from, to, Tier::OneMin)
            .unwrap_or_default();
        if rows.is_empty() {
            rows = store
                .samples_between(&d.device_id, from, to, Tier::TenSec)
                .unwrap_or_default();
        }
        // Every field from the file is flattened to one line HERE, per field: a shared
        // `.gpvr` whose device name holds a '\n' must not split its summary line or
        // forge a line of its own (the final `printable_text` pass keeps '\n' as layout).
        let name = gpuviewer_core::printable(&d.name);
        let short = label
            .get(&d.device_id)
            .cloned()
            .unwrap_or_else(|| name.to_string());
        if rows.is_empty() {
            out.push_str(&format!("{short} ({name}): no samples in window\n"));
            continue;
        }
        let util_avg = util_mean(&rows);
        let util_max = rows.iter().filter_map(|r| r.util_max).fold(None, fmax);
        let temp_max = rows.iter().filter_map(|r| r.temp_max_c).fold(None, fmax);
        let mem_max = mem_peak(&rows);
        // `throttle_n` counts throttled raw samples WITHIN one bucket; summing it across
        // rows would report sample counts under a "buckets" label (5x off at 1Hz/10s).
        // Count buckets that saw any throttling, which is what the label promises — and
        // only over buckets that could see throttling at all.
        let throttle = match throttle_summary(&rows) {
            (Some(n), observed) if observed == rows.len() as u64 => {
                format!("throttle buckets {n}")
            }
            (Some(n), observed) => format!("throttle buckets {n} of {observed} observable"),
            (None, _) => "throttle not observable on this source".to_string(),
        };

        out.push_str(&format!(
            "{short} ({name}): util avg {} / max {}, temp max {}, mem max {}, {throttle}{}\n",
            fmt_pct(util_avg),
            fmt_pct(util_max),
            fmt_temp(temp_max),
            fmt_mem(mem_max),
            health_summary(&rows).text(),
        ));
    }

    // Chronological event list.
    out.push('\n');
    if events.is_empty() {
        out.push_str("(no events in window)\n");
    } else {
        for e in &events {
            let sev = match e.severity {
                Severity::Critical => "CRIT",
                Severity::Warning => "WARN",
                Severity::Info => "INFO",
            };
            let conf = match e.confidence {
                Confidence::Fact => "[fact]  ",
                Confidence::Likely => "[likely]",
            };
            // The stored title already begins with the device's short name (the event engine
            // narrates "GPU0 began throttling …"), so we do NOT prefix the label again — that
            // would read "GPU0 GPU0 …". A title that does not name a device (e.g. a collector
            // stall) carries its own context. The title is flattened per field: a '\n' in
            // it would otherwise start a forged event line indistinguishable from a real one.
            out.push_str(&format!(
                "{}  {sev}  {conf}  {}\n",
                fmt_clock_full(e.ts_ms),
                gpuviewer_core::printable(&e.title),
            ));
        }
    }

    // Footer: the retention windows so the reader knows how far back the data can reach.
    out.push('\n');
    out.push_str(&format!(
        "retention: 10s detail kept {}, 1m detail kept {}, events kept {}\n",
        fmt_retain(RETAIN_10S_MS),
        fmt_retain(RETAIN_1M_MS),
        fmt_retain(RETAIN_EVENTS_MS),
    ));
    Ok(out)
}

/// Stable GPU0/GPU1/... short labels in device-id order, matching the live UI's naming.
pub(super) fn device_labels(
    devices: &[gpuviewer_history::DeviceRow],
) -> std::collections::HashMap<DeviceId, String> {
    devices
        .iter()
        .enumerate()
        .map(|(i, d)| (d.device_id.clone(), format!("GPU{i}")))
        .collect()
}

/// The window's mean utilization: each bucket's average weighted by its frame count `n`.
/// An unweighted mean of bucket averages lets a 1-frame partial bucket (a session's
/// first or last seconds) count as much as a full one — on a real session it printed 42%
/// against a true 55.7%. A bucket with `n == 0` (never written) weighs nothing.
pub(super) fn util_mean(rows: &[gpuviewer_history::SampleRollup]) -> Option<f32> {
    let (mut sum, mut n) = (0.0f64, 0u64);
    for r in rows {
        if let Some(avg) = r.util_avg.filter(|v| v.is_finite()) {
            sum += avg as f64 * r.n as f64;
            n += r.n as u64;
        }
    }
    (n > 0).then(|| (sum / n as f64) as f32)
}

/// Peak memory used over the window: the max of the buckets' maxima, falling back to a
/// bucket's average only where its max was never recorded.
pub(super) fn mem_peak(rows: &[gpuviewer_history::SampleRollup]) -> Option<u64> {
    rows.iter().filter_map(|r| r.mem_max.or(r.mem_avg)).max()
}

/// `Option`-aware float max for `fold`.
pub(super) fn fmax(acc: Option<f32>, v: f32) -> Option<f32> {
    Some(acc.map_or(v, |a| a.max(v)))
}

pub(super) fn fmt_pct(v: Option<f32>) -> String {
    v.map(|p| format!("{p:.0}%"))
        .unwrap_or_else(|| "n/a".into())
}

pub(super) fn fmt_temp(v: Option<f32>) -> String {
    v.map(|t| format!("{t:.0}\u{00b0}C"))
        .unwrap_or_else(|| "n/a".into())
}

pub(super) fn fmt_mem(v: Option<u64>) -> String {
    v.map(gpuviewer_core::fmt_bytes)
        .unwrap_or_else(|| "n/a".into())
}

/// Retention window as a coarse human string (only ever 48h / 30d here).
pub(super) fn fmt_retain(ms: u64) -> String {
    let hours = ms / (3600 * 1000);
    if hours >= 24 && hours.is_multiple_of(24) {
        format!("{}d", hours / 24)
    } else {
        format!("{hours}h")
    }
}

/// Date + time of day for the window endpoints in the header (a multi-day report needs the
/// date, not just HH:MM).
pub(super) fn fmt_clock(ms: u64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "????-??-?? ??:??".into())
}

/// HH:MM:SS for an event row.
pub(super) fn fmt_clock_full(ms: u64) -> String {
    use chrono::{Local, TimeZone};
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| "--:--:--".into())
}
