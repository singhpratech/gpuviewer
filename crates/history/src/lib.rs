//! gpuviewer-history — the flight recorder's storage.
//!
//! Two layers:
//! - RAM ring buffers ([`DeviceHistory`]/[`HistoryStore`]) for the live window + an event log.
//! - SQLite ([`store`]) for the persistent, replayable tail: 10s/1m downsampled rollups +
//!   an append-only event log, with retention pruning. The [`Recorder`] is the bridge — it
//!   folds the raw 1 Hz stream into bucket aggregates and flushes completed buckets to the
//!   store. **Raw 1 Hz samples NEVER reach SQLite** (CLAUDE.md decision; netdata's dbengine
//!   lesson): only the per-bucket min/avg/max do. The live collector records through a
//!   [`BackgroundRecorder`] — the same fold, with the writes on a dedicated thread behind a
//!   bounded, never-blocking queue (`writer.rs` documents the backpressure policy).

// No FFI of its own: unsafe is forbidden outside tests (which set env vars).
#![cfg_attr(not(test), forbid(unsafe_code))]
#![deny(clippy::undocumented_unsafe_blocks)]
// Edition 2021 lets an `unsafe fn` body skip `unsafe {}` blocks; every unsafe operation
// must sit in its own block with a SAFETY comment (docs/architecture.md "Unsafe").
#![deny(unsafe_op_in_unsafe_fn)]

use std::collections::{HashMap, VecDeque};

use gpuviewer_core::{DeviceId, DynamicSample, Event, ProcessKind, ProcessSample};

mod decode;
pub mod store;
mod writer;

pub use writer::{BackgroundRecorder, WriterLimits, WriterStats, WRITER_DRAIN_GRACE};

pub use store::{
    DataSource, DeviceRow, ExportCounts, ProcessRollup, SampleExtras, SampleRollup, SqliteStore,
    StoreError, Tier, MAX_RETENTION_DIVISOR, RETAIN_10S_MS, RETAIN_1M_MS, RETAIN_EVENTS_MS,
    RETENTION_DIVISOR_ENV, SCHEMA_VERSION,
};

/// `v.clamp(lo, hi)` that cannot panic. `u64::clamp` asserts `lo <= hi`, and a replay or
/// timeline window can legitimately invert: a db whose earliest bucket lies after "now"
/// (the clock stepped back, or a hostile `.gpvr`) puts the window start past its end. An
/// inverted span is treated as the span between the two bounds, whichever order they
/// arrive in — the UI then shows an empty or tiny window instead of aborting.
pub fn clamp_ms(v: u64, lo: u64, hi: u64) -> u64 {
    v.clamp(lo.min(hi), lo.max(hi))
}

/// Fixed-capacity ring of samples for one device's live window.
pub struct DeviceHistory {
    samples: VecDeque<DynamicSample>,
    cap: usize,
}

impl DeviceHistory {
    pub fn new(cap: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(cap),
            cap,
        }
    }

    pub fn push(&mut self, s: DynamicSample) {
        if self.samples.len() == self.cap {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    pub fn latest(&self) -> Option<&DynamicSample> {
        self.samples.back()
    }

    pub fn iter(&self) -> impl Iterator<Item = &DynamicSample> {
        self.samples.iter()
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The ring's fixed capacity in samples. A full ring (`len() == capacity()`) has
    /// started evicting, so its oldest sample marks how far back the RAM window reaches —
    /// anything older must come from the rollups, or be shown as not held.
    pub fn capacity(&self) -> usize {
        self.cap
    }
}

/// All devices' rings + the event log.
pub struct HistoryStore {
    per_device: HashMap<DeviceId, DeviceHistory>,
    events: Vec<Event>,
    sample_cap: usize,
    event_cap: usize,
}

impl HistoryStore {
    pub fn new(sample_cap: usize, event_cap: usize) -> Self {
        Self {
            per_device: HashMap::new(),
            events: Vec::new(),
            sample_cap,
            event_cap,
        }
    }

    pub fn push_sample(&mut self, dev: &DeviceId, s: DynamicSample) {
        self.per_device
            .entry(dev.clone())
            .or_insert_with(|| DeviceHistory::new(self.sample_cap))
            .push(s);
    }

    pub fn push_events(&mut self, evs: impl IntoIterator<Item = Event>) {
        self.events.extend(evs);
        if self.events.len() > self.event_cap {
            let drop = self.events.len() - self.event_cap;
            self.events.drain(..drop);
        }
    }

    pub fn device(&self, dev: &DeviceId) -> Option<&DeviceHistory> {
        self.per_device.get(dev)
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }
}

// ===========================================================================================
// Recorder — folds the raw 1 Hz stream into 10s/1m bucket rollups and flushes to SQLite.
// ===========================================================================================

/// Auto-prune cadence: prune once per ~360 completed 10s buckets (~1h of wall time). Pruning
/// is a few `DELETE`s; doing it hourly keeps the database bounded without churning every tick.
const PRUNE_EVERY_FLUSHES: u64 = 360;

/// A frame whose wall timestamp lands more than this far BEFORE the bucket being
/// accumulated means the wall clock was stepped back (NTP correcting a fast RTC, a manual
/// `date -s`). The open buckets are closed and the frame starts fresh ones at its own
/// time. Folding it in instead stamped everything observed after the step with the
/// pre-step (future) bucket time — a 2h correction folded 2h of samples into ONE 10s row
/// while the real two hours rendered as a hole. Steps smaller than one 10s bucket keep
/// folding: that misattribution is inside the rollup's own resolution.
const CLOCK_STEP_BACK_TOLERANCE_MS: u64 = Tier::TenSec.width_ms();

/// Running aggregate of one metric over the raw frames in a bucket. Only frames where the
/// metric was present contribute; an all-absent metric stays `None` and is written as SQL
/// `NULL` (never `0`, which would read as a real measurement on the replay chart).
#[derive(Clone, Copy, Default)]
struct Agg {
    min: Option<f64>,
    max: Option<f64>,
    sum: f64,
    /// Count of *present* values (not bucket frames) — the denominator for `avg`.
    n: u32,
}

impl Agg {
    fn push(&mut self, v: Option<f64>) {
        let Some(v) = v else { return };
        self.min = Some(self.min.map_or(v, |m| m.min(v)));
        self.max = Some(self.max.map_or(v, |m| m.max(v)));
        self.sum += v;
        self.n += 1;
    }

    fn avg(&self) -> Option<f64> {
        (self.n > 0).then(|| self.sum / self.n as f64)
    }
}

/// One device's accumulator for a single tier's current bucket. Holds the bucket key plus the
/// per-metric aggregates and throttle counters; flushed and reset when a frame crosses into
/// the next bucket.
#[derive(Default)]
struct SampleAccum {
    /// `None` until the first frame; otherwise the bucket key these aggregates belong to.
    bucket_ms: Option<u64>,
    /// Raw frames folded so far.
    n: u32,
    util: Agg,
    mem: Agg,
    power: Agg,
    temp: Agg,
    fan: Agg,
    sm_clock: Agg,
    throttle_n: u32,
    throttle_thermal_n: u32,
    throttle_power_n: u32,
    throttle_hw_n: u32,
    throttle_observed_n: u32,
    /// Schema v5's maxima (`store::SampleExtras`), folded with [`max_opt`].
    extra: store::SampleExtras,
}

/// The larger of a running max and a new reading; `None` only while neither was seen.
fn max_opt(cur: Option<u64>, v: Option<u64>) -> Option<u64> {
    match (cur, v) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    }
}

impl SampleAccum {
    fn fold(&mut self, s: &DynamicSample) {
        self.n += 1;
        self.util.push(s.util_pct.map(|v| v as f64));
        self.mem.push(s.mem_used_bytes.map(|v| v as f64));
        self.power.push(s.power_mw.map(|v| v as f64));
        self.temp.push(s.temp_c.map(|v| v as f64));
        self.fan.push(s.fan_pct.map(|v| v as f64));
        self.sm_clock.push(s.sm_clock_mhz.map(|v| v as f64));
        let x = &mut self.extra;
        x.ecc_uncorr_max = max_opt(x.ecc_uncorr_max, s.ecc_uncorrected);
        x.ecc_corr_max = max_opt(x.ecc_corr_max, s.ecc_corrected);
        x.retired_pages_max = max_opt(x.retired_pages_max, s.retired_pages);
        x.remapped_rows_max = max_opt(
            x.remapped_rows_max,
            s.remapped_rows
                .map(|r| u64::from(r.correctable) + u64::from(r.uncorrectable)),
        );
        x.bar1_used_max = max_opt(x.bar1_used_max, s.bar1_used_bytes);
        x.gtt_used_max = max_opt(x.gtt_used_max, s.gtt_used_bytes);
        // `throttle: None` (source cannot observe — §5.4) increments nothing: the
        // counters are counts of *observed-active* frames, so an unobservable source
        // recording all day still reports zero — a gap, not an asserted "never
        // throttled" tally.
        // ...and this counter is how a reader tells that gap FROM a zero. Without it the
        // distinction the comment above draws exists only at write time.
        self.throttle_observed_n += s.throttle.is_some() as u32;
        if let Some(t) = s.throttle {
            let (any, thermal, power_cap, hw) = store::throttle_flags(&t);
            self.throttle_n += any as u32;
            self.throttle_thermal_n += thermal as u32;
            self.throttle_power_n += power_cap as u32;
            self.throttle_hw_n += hw as u32;
        }
    }

    fn to_rollup(&self, device_id: &DeviceId) -> Option<SampleRollup> {
        let bucket_ms = self.bucket_ms?;
        Some(SampleRollup {
            device_id: device_id.clone(),
            bucket_ms,
            n: self.n,
            util_min: self.util.min.map(|v| v as f32),
            util_avg: self.util.avg().map(|v| v as f32),
            util_max: self.util.max.map(|v| v as f32),
            mem_avg: self.mem.avg().map(|v| v as u64),
            mem_max: self.mem.max.map(|v| v as u64),
            power_avg_mw: self.power.avg().map(|v| v as u32),
            power_max_mw: self.power.max.map(|v| v as u32),
            temp_avg_c: self.temp.avg().map(|v| v as f32),
            temp_max_c: self.temp.max.map(|v| v as f32),
            fan_max_pct: self.fan.max.map(|v| v as f32),
            sm_clock_min: self.sm_clock.min.map(|v| v as u32),
            sm_clock_avg: self.sm_clock.avg().map(|v| v as u32),
            sm_clock_max: self.sm_clock.max.map(|v| v as u32),
            throttle_n: self.throttle_n,
            throttle_thermal_n: self.throttle_thermal_n,
            throttle_power_n: self.throttle_power_n,
            throttle_hw_n: self.throttle_hw_n,
            throttle_observed_n: self.throttle_observed_n,
            extra: self.extra,
        })
    }

    fn reset(&mut self, bucket_ms: u64) {
        *self = SampleAccum::default();
        self.bucket_ms = Some(bucket_ms);
    }
}

/// One process's accumulator within a 10s bucket: peak memory, running means for util/cpu,
/// and the last-seen identity (a name/container can change across a process's life — keep the
/// most recent for the bucket's label). Built from the first frame, so `kind`/`name` always
/// reflect a real observation (no `ProcessKind` default to invent).
struct ProcAccum {
    name: String,
    kind: ProcessKind,
    mem_max: Option<u64>,
    util: Agg,
    cpu: Agg,
    container: Option<String>,
    /// Last observed command line; a blind read (`None`) keeps the previous one — the
    /// process did not lose its arguments, we just could not read them that tick.
    cmdline: Option<String>,
}

impl ProcAccum {
    fn new(p: &ProcessSample) -> Self {
        let mut a = Self {
            name: p.name.clone(),
            kind: p.kind,
            mem_max: None,
            util: Agg::default(),
            cpu: Agg::default(),
            container: None,
            cmdline: None,
        };
        a.fold(p);
        a
    }

    fn fold(&mut self, p: &ProcessSample) {
        // `clone_from`, not `= clone()`: the labels rarely change, and reusing the
        // existing allocation keeps this per-process, per-tick fold allocation-free
        // (80,000 processes × 3 strings a tick at the scale ceiling).
        self.name.clone_from(&p.name);
        self.kind = p.kind;
        if let Some(m) = p.mem_bytes {
            self.mem_max = Some(self.mem_max.map_or(m, |cur| cur.max(m)));
        }
        self.util.push(p.util_pct.map(|v| v as f64));
        self.cpu.push(p.cpu_pct.map(|v| v as f64));
        self.container.clone_from(&p.container);
        if p.cmdline.is_some() {
            self.cmdline.clone_from(&p.cmdline);
        }
    }

    fn into_rollup(self, device_id: &DeviceId, bucket_ms: u64, pid: u32) -> ProcessRollup {
        ProcessRollup {
            device_id: device_id.clone(),
            bucket_ms,
            pid,
            name: self.name,
            kind: self.kind,
            mem_max: self.mem_max,
            util_avg: self.util.avg().map(|v| v as f32),
            cpu_avg: self.cpu.avg().map(|v| v as f32),
            container: self.container,
            cmdline: self.cmdline,
        }
    }
}

/// The 10s process bucket for one device: its key plus per-pid accumulators.
#[derive(Default)]
struct ProcBucket {
    bucket_ms: Option<u64>,
    procs: HashMap<u32, ProcAccum>,
}

/// Per-device state inside the [`Recorder`]: a 10s and a 1m sample accumulator plus the 10s
/// process bucket. The 1m tier keeps no per-process detail (the long tail is device-level).
#[derive(Default)]
struct DevRecord {
    s10: SampleAccum,
    s1m: SampleAccum,
    p10: ProcBucket,
}

/// One write the folding produced, in the order it must reach the store. The synchronous
/// [`Recorder`] applies each as it is produced; the [`BackgroundRecorder`] queues them to
/// its writer thread. Same ops, same order, either way — the fold is shared code.
pub(crate) enum WriteOp {
    Samples(Tier, Vec<SampleRollup>),
    Processes(Vec<ProcessRollup>),
    Events(Vec<Event>),
    /// Retention prune against this "now" (already bounded — see [`Fold::prune_now`]),
    /// windows divided by the soak knob's divisor (1 = the shipped windows).
    Prune(u64, u64),
}

impl WriteOp {
    pub(crate) fn apply(&self, store: &mut SqliteStore) -> Result<(), StoreError> {
        match self {
            WriteOp::Samples(tier, rows) => store.insert_sample_rollups(*tier, rows),
            WriteOp::Processes(rows) => store.insert_process_rollups(rows),
            WriteOp::Events(evs) => store.insert_events(evs),
            WriteOp::Prune(now, divisor) => store.prune_scaled(*now, *divisor),
        }
    }
}

/// The bucket-folding half of recording: per-device accumulators, the prune cadence and
/// the clock anchor. Pure in-memory work — it never touches the store; it returns the
/// writes a frame completed.
#[derive(Default)]
pub(crate) struct Fold {
    devices: HashMap<DeviceId, DevRecord>,
    /// Completed-bucket flushes since the last prune.
    flushes_since_prune: u64,
    /// The first frame's wall ts and the monotonic instant it was folded — the bound on
    /// how far "now" may have advanced for a retention cutoff (see [`Fold::prune_now`]).
    clock_anchor: Option<(u64, std::time::Instant)>,
    /// The [`RETENTION_DIVISOR_ENV`] soak knob (0 and 1 = the shipped retention).
    retention_divisor: u64,
}

impl Fold {
    /// Completed 10s buckets between prunes: [`PRUNE_EVERY_FLUSHES`] (~hourly), divided
    /// like the retention windows when the soak knob is set, never below one.
    fn prune_every(&self) -> u64 {
        (PRUNE_EVERY_FLUSHES / self.retention_divisor.max(1)).max(1)
    }

    /// Fold one frame for `dev` into both tiers. When `s.ts_ms` falls into a later bucket than
    /// the one currently accumulating, the completed bucket's rows are returned first, then
    /// the new frame starts the next bucket. The 10s process bucket closes on the same 10s
    /// boundary.
    pub(crate) fn observe(
        &mut self,
        dev: &DeviceId,
        s: &DynamicSample,
        procs: &[ProcessSample],
    ) -> Vec<WriteOp> {
        self.clock_anchor
            .get_or_insert_with(|| (s.ts_ms, std::time::Instant::now()));
        let b10 = s.ts_ms - s.ts_ms % Tier::TenSec.width_ms();
        let b1m = s.ts_ms - s.ts_ms % Tier::OneMin.width_ms();

        let mut ops = Vec::new();
        let mut crossed_10s = false;
        {
            let rec = self.devices.entry(dev.clone()).or_default();
            // Wall clock stepped back past the open bucket: close every open bucket and
            // restart at this frame's own time (see CLOCK_STEP_BACK_TOLERANCE_MS). The
            // store MERGES a re-opened bucket's rows, so samples already written for those
            // earlier buckets are kept, not overwritten.
            let stepped_back = rec
                .s10
                .bucket_ms
                .is_some_and(|b| s.ts_ms.saturating_add(CLOCK_STEP_BACK_TOLERANCE_MS) < b);

            if rec.s10.bucket_ms.is_some_and(|b| b10 > b || stepped_back) {
                if let Some(r) = rec.s10.to_rollup(dev) {
                    ops.push(WriteOp::Samples(Tier::TenSec, vec![r]));
                }
                rec.s10.reset(b10);
                crossed_10s = true;
            } else if rec.s10.bucket_ms.is_none() {
                rec.s10.bucket_ms = Some(b10);
            }
            rec.s10.fold(s);

            if rec.s1m.bucket_ms.is_some_and(|b| b1m > b || stepped_back) {
                if let Some(r) = rec.s1m.to_rollup(dev) {
                    ops.push(WriteOp::Samples(Tier::OneMin, vec![r]));
                }
                rec.s1m.reset(b1m);
            } else if rec.s1m.bucket_ms.is_none() {
                rec.s1m.bucket_ms = Some(b1m);
            }
            rec.s1m.fold(s);

            // Process bucket aligns with the 10s tier.
            if rec.p10.bucket_ms.is_some_and(|b| b10 > b || stepped_back) {
                let bucket = rec.p10.bucket_ms.unwrap_or(b10);
                // Move the accumulators out instead of cloning them: at 16 GPUs × 5,000
                // processes this runs 80,000 times on the boundary tick. The next bucket
                // starts at the same capacity — the population rarely changes much, and
                // regrowing a 5,000-entry map by doubling would rehash it a dozen times.
                let cap = rec.p10.procs.len();
                let rows: Vec<ProcessRollup> =
                    std::mem::replace(&mut rec.p10.procs, HashMap::with_capacity(cap))
                        .into_iter()
                        .map(|(pid, pa)| pa.into_rollup(dev, bucket, pid))
                        .collect();
                // A bucket with no processes writes nothing — and nothing is not a success.
                if !rows.is_empty() {
                    ops.push(WriteOp::Processes(rows));
                }
                rec.p10.bucket_ms = Some(b10);
            } else if rec.p10.bucket_ms.is_none() {
                rec.p10.bucket_ms = Some(b10);
            }
            for p in procs {
                match rec.p10.procs.get_mut(&p.pid) {
                    Some(acc) => acc.fold(p),
                    None => {
                        rec.p10.procs.insert(p.pid, ProcAccum::new(p));
                    }
                }
            }
        }

        if crossed_10s {
            self.flushes_since_prune += 1;
            if self.flushes_since_prune >= self.prune_every() {
                self.flushes_since_prune = 0;
                ops.push(WriteOp::Prune(
                    self.prune_now(s.ts_ms),
                    self.retention_divisor.max(1),
                ));
            }
        }
        ops
    }

    /// The "now" a retention prune cuts against: this frame's wall ts, but never further
    /// than the monotonic clock has advanced since the first frame.
    ///
    /// WHY: retention deletes history, so the clock it trusts must not be one bad
    /// reading. The cutoff used to be the NEWEST ts ever seen — sticky — so one frame
    /// from a clock running fast (an RTC a year ahead at boot, before NTP corrected it)
    /// made every later hourly prune delete everything older than "a year from now − 48h":
    /// the whole 10s tier, the whole 1m tier and every event, including all PRIOR
    /// sessions' history. Taking the current frame's ts fixes the stuck-in-the-future
    /// case; bounding it by monotonic progress keeps a transient forward step from
    /// pruning in the window before it is corrected. The bound only ever makes a prune
    /// keep MORE (monotonic time also stops across suspend), never delete more.
    fn prune_now(&self, frame_ts_ms: u64) -> u64 {
        match self.clock_anchor {
            Some((first_ts, at)) => {
                let advanced = u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX);
                frame_ts_ms.min(first_ts.saturating_add(advanced))
            }
            None => frame_ts_ms,
        }
    }

    /// Every device's partial buckets as writes (the shutdown tail), leaving the
    /// accumulators empty so a later `observe` starts clean buckets.
    pub(crate) fn flush(&mut self) -> Vec<WriteOp> {
        let mut tens: Vec<SampleRollup> = Vec::new();
        let mut mins: Vec<SampleRollup> = Vec::new();
        let mut procs: Vec<ProcessRollup> = Vec::new();
        for (dev, rec) in &mut self.devices {
            if let Some(r) = rec.s10.to_rollup(dev) {
                if r.n > 0 {
                    tens.push(r);
                }
            }
            if let Some(r) = rec.s1m.to_rollup(dev) {
                if r.n > 0 {
                    mins.push(r);
                }
            }
            if let Some(bucket) = rec.p10.bucket_ms {
                for (pid, pa) in std::mem::take(&mut rec.p10.procs) {
                    procs.push(pa.into_rollup(dev, bucket, pid));
                }
            }
            rec.s10 = SampleAccum::default();
            rec.s1m = SampleAccum::default();
            rec.p10 = ProcBucket::default();
        }
        // Empty batches are skipped, not counted as successful writes (see
        // `Recorder::record_events`).
        let mut ops = Vec::new();
        if !tens.is_empty() {
            ops.push(WriteOp::Samples(Tier::TenSec, tens));
        }
        if !mins.is_empty() {
            ops.push(WriteOp::Samples(Tier::OneMin, mins));
        }
        if !procs.is_empty() {
            ops.push(WriteOp::Processes(procs));
        }
        ops
    }
}

/// The outcome bookkeeping of store writes, collapsed into EDGES the collector narrates.
/// Errors are never propagated (a full disk must not kill the live view), but they are
/// never forgotten either.
#[derive(Default)]
pub(crate) struct WriteHealth {
    pub(crate) failing: bool,
    /// Failed writes in the current failing streak.
    fails_in_streak: u64,
    pub(crate) pending: VecDeque<WriteTransition>,
}

impl WriteHealth {
    /// Record the outcome of one store write, collapsing a run of them into edges.
    pub(crate) fn note<T>(&mut self, r: &Result<T, StoreError>) {
        match r {
            Ok(_) => {
                if self.failing {
                    self.failing = false;
                    self.pending.push_back(WriteTransition::Recovered {
                        lost: self.fails_in_streak,
                    });
                    self.fails_in_streak = 0;
                }
            }
            Err(e) => self.note_failure(e.to_string()),
        }
    }

    pub(crate) fn note_failure(&mut self, error: String) {
        self.fails_in_streak += 1;
        if !self.failing {
            self.failing = true;
            self.pending.push_back(WriteTransition::Degraded { error });
        }
    }
}

/// Folds the live 1 Hz stream into persistent rollups and writes them SYNCHRONOUSLY on the
/// caller's thread. Feed it every frame via [`Recorder::observe`]; it accumulates into both
/// tiers' current buckets and, when a frame's timestamp crosses a bucket boundary, flushes
/// the just-completed bucket's rows to the [`SqliteStore`]. Call [`Recorder::flush`] on
/// shutdown to persist the partial tail.
///
/// The live collector does NOT write through this one: it hands the store to a
/// [`BackgroundRecorder`] ([`Recorder::into_background`] — same fold, writes on a
/// dedicated thread) so a large boundary flush can never stretch a collection tick. This
/// synchronous form is for seeding (`demo`), tests and tools, where the caller wants each
/// write done when the call returns.
///
/// Cadence invariant (CLAUDE.md): the raw per-tick samples are never written to SQLite — only
/// the per-bucket aggregates this struct computes. The store sees at most one row per device
/// per 10s and one per 60s.
pub struct Recorder {
    store: SqliteStore,
    fold: Fold,
    health: WriteHealth,
}

/// An edge in the recorder's ability to persist, drained by the collector and narrated as
/// a fact. Only EDGES are reported: a full disk fails on every single write, and a
/// per-write event would bury the story it is trying to tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteTransition {
    /// Writes just started failing. Carries the first error of this streak.
    Degraded { error: String },
    /// Writes just started succeeding again, after `lost` failed writes.
    Recovered { lost: u64 },
    /// The background writer fell behind and its bounded queue shed pending writes —
    /// oldest per-process rows first — so collection never blocks on the disk. Reported
    /// once, at the start of a shedding episode, with what that first shed dropped.
    Behind {
        dropped_process_rows: u64,
        dropped_writes: u64,
    },
    /// The background writer drained its queue after a shedding episode. Carries the
    /// whole episode's totals (everything shed after the `Behind` edge included).
    CaughtUp {
        dropped_process_rows: u64,
        dropped_writes: u64,
    },
}

impl Recorder {
    pub fn new(store: SqliteStore) -> Self {
        let divisor =
            store::retention_divisor_from(std::env::var(RETENTION_DIVISOR_ENV).ok().as_deref());
        if divisor > 1 {
            eprintln!(
                "gpuviewer: TEST KNOB {RETENTION_DIVISOR_ENV}={divisor} is set: every \
                 retention window is {divisor}x shorter and older history is DELETED; \
                 unset it for a real recording"
            );
        }
        Self::with_retention_divisor(store, divisor)
    }

    /// [`Self::new`] with an explicit retention divisor instead of the environment's
    /// [`RETENTION_DIVISOR_ENV`] (tests; 1 = the shipped windows).
    pub fn with_retention_divisor(store: SqliteStore, divisor: u64) -> Self {
        Self {
            store,
            fold: Fold {
                retention_divisor: divisor.clamp(1, MAX_RETENTION_DIVISOR),
                ..Fold::default()
            },
            health: WriteHealth::default(),
        }
    }

    fn apply(&mut self, ops: Vec<WriteOp>) {
        for op in ops {
            // A persistence failure must not crash the collector: the live view keeps
            // working even if the disk is full. Drop the rows and move on — but RECORD
            // that it happened, so the collector can narrate it. Dropping data silently
            // is the failure the flight-recorder promise cannot survive.
            let r = op.apply(&mut self.store);
            self.health.note(&r);
        }
    }

    /// Take the next pending persistence edge, if any (oldest first). The collector
    /// drains these once per tick and narrates each; nothing else observes them.
    pub fn take_write_transition(&mut self) -> Option<WriteTransition> {
        self.health.pending.pop_front()
    }

    /// True while writes are failing — for a caller that wants the state rather than the
    /// edge (the session stop mark checks it so a clean-shutdown claim stays honest).
    pub fn is_degraded(&self) -> bool {
        self.health.failing
    }

    /// Borrow the underlying store (for reads/`register_device`/replay queries).
    pub fn store(&self) -> &SqliteStore {
        &self.store
    }

    /// Mutable access to the store (the collector registers devices through here).
    pub fn store_mut(&mut self) -> &mut SqliteStore {
        &mut self.store
    }

    /// Fold one frame for `dev` into both tiers, writing any bucket it completed.
    pub fn observe(&mut self, dev: &DeviceId, s: &DynamicSample, procs: &[ProcessSample]) {
        let ops = self.fold.observe(dev, s, procs);
        self.apply(ops);
    }

    /// Append derived events to the store. Pass-through to [`SqliteStore::insert_events`].
    pub fn record_events(&mut self, events: &[Event]) {
        // Nothing to write is not a write. The collector calls this every tick, usually
        // with no events; counting that no-op as a SUCCESS declared "recording resumed —
        // history writes are succeeding again" one tick after every failed rollup flush
        // on a full disk, a false fact that then flapped degraded/resumed all session.
        if events.is_empty() {
            return;
        }
        self.apply(vec![WriteOp::Events(events.to_vec())]);
    }

    /// Force-write every device's partial buckets (call on shutdown so the last, incomplete
    /// 10s/1m window is not lost). Leaves accumulators empty so a subsequent `observe` starts
    /// clean buckets.
    pub fn flush(&mut self) {
        let ops = self.fold.flush();
        self.apply(ops);
    }

    /// Hand the store to a dedicated writer thread and keep folding on the caller's —
    /// see [`BackgroundRecorder`]. Open accumulators and any undrained transition carry
    /// over.
    pub fn into_background(self) -> BackgroundRecorder {
        self.into_background_with(WriterLimits::default())
    }

    /// [`Recorder::into_background`] with explicit queue bounds (tests shrink them to
    /// drive the shedding path without 80,000-row frames).
    pub fn into_background_with(self, limits: WriterLimits) -> BackgroundRecorder {
        BackgroundRecorder::spawn(self.store, self.fold, self.health, limits)
    }
}

#[cfg(test)]
mod retention_tests;
#[cfg(test)]
mod tests;
