//! The background writer: SQLite writes off the collection thread.
//!
//! WHY: the collector folds a frame in microseconds, but a 10 s boundary at 16 GPUs ×
//! 5,000 processes completes 80,000 process rows, and writing them took 0.6–4.4 s
//! synchronously (tmpfs vs. disk) — every boundary tick overran the 1 s interval, so the
//! live view froze and the collector narrated its own write as a stall. The fold stays on
//! the caller's thread (it is cheap and it owns the bucket clock); the completed rows
//! travel over a BOUNDED queue to one dedicated writer thread that owns the connection.
//!
//! Backpressure policy (the queue never blocks the producer):
//! - Pending per-process rows are capped ([`WriterLimits::max_pending_process_rows`]).
//!   A new process batch that would exceed the cap sheds the OLDEST pending process
//!   batches first — the 10 s per-process detail is the most voluminous and least
//!   essential tier (device rollups and events tell the story; the process rows refine
//!   it), and the newest detail is the most likely to be asked about.
//! - Pending writes of any kind are capped too ([`WriterLimits::max_pending_writes`]) —
//!   a wedged disk must not grow memory without bound. Past it, the oldest process batch
//!   goes first, else the oldest write of any kind.
//! - Shedding is never silent: the first drop of an episode is a
//!   [`WriteTransition::Behind`] edge and the drained queue a [`WriteTransition::CaughtUp`]
//!   edge with the episode's totals; the collector narrates both as `recording_degraded`
//!   facts. Store write FAILURES keep their own `Degraded`/`Recovered` edges, exactly as
//!   the synchronous [`crate::Recorder`] reports them.
//!
//! Shutdown: [`BackgroundRecorder::sync`] waits (bounded) until everything queued so far
//! is written — the session stop mark is composed only after the tail is known to be on
//! disk (or known not to be). Drop closes the queue and waits, again bounded, for the
//! writer to drain it.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpuviewer_core::{DeviceId, DynamicSample, Event, ProcessSample};

use crate::{Fold, SqliteStore, WriteHealth, WriteOp, WriteTransition};

/// Queue bounds for a [`BackgroundRecorder`].
#[derive(Clone, Copy, Debug)]
pub struct WriterLimits {
    /// Most per-process rows allowed to wait for the writer. Default: two full 10 s
    /// boundaries at the scale ceiling the harness pins (16 GPUs × 5,000 processes) —
    /// one being written plus one queued behind it — so a writer that keeps pace never
    /// sheds, and one that cannot holds at most this many rows (~50 MB) in memory.
    pub max_pending_process_rows: usize,
    /// Most writes of any kind allowed to wait. A device emits ~2 sample writes per 10 s
    /// plus its events, so the default holds over an hour of a wedged disk at 16 GPUs.
    pub max_pending_writes: usize,
}

impl Default for WriterLimits {
    fn default() -> Self {
        Self {
            max_pending_process_rows: 2 * 16 * 5_000,
            max_pending_writes: 16_384,
        }
    }
}

/// How long [`BackgroundRecorder`]'s Drop waits for the writer to drain before detaching
/// it. A hung disk must not hang exit forever; a missing tail is then what the stop mark
/// (composed after [`BackgroundRecorder::sync`]) already admitted.
pub const WRITER_DRAIN_GRACE: Duration = Duration::from_secs(30);

/// Drop's wait once a [`BackgroundRecorder::sync`] has already timed out: the writer is
/// hung or far behind, and waiting out [`WRITER_DRAIN_GRACE`] again (finish, then Drop)
/// stacked a hung disk into a minute-plus exit — longer than any supervisor (the tray
/// kills its child after 5 s on unix) will wait. The stop mark already said "writer
/// still busy".
pub const WRITER_DRAIN_AFTER_TIMEOUT: Duration = Duration::from_secs(1);

/// Queue counters, for diagnostics and the scale harness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriterStats {
    pub pending_writes: usize,
    pub pending_process_rows: usize,
    /// Totals shed over the recorder's whole life (not just the current episode).
    pub dropped_process_rows: u64,
    pub dropped_writes: u64,
}

type Call = Box<dyn FnOnce(&mut SqliteStore) + Send>;

enum Item {
    Op(WriteOp),
    /// Run on the writer thread against the store, in queue order. Not a write: its
    /// outcome never moves the write-health edges.
    Call(Call),
}

impl Item {
    fn process_rows(&self) -> usize {
        match self {
            Item::Op(WriteOp::Processes(rows)) => rows.len(),
            _ => 0,
        }
    }
}

struct State {
    queue: VecDeque<Item>,
    pending_process_rows: usize,
    /// The writer has popped an item and is applying it.
    writing: bool,
    closed: bool,
    health: WriteHealth,
    /// Open shedding episode: (process rows, other writes) dropped so far.
    episode: Option<(u64, u64)>,
    /// Shed items awaiting deallocation. Freeing 80,000 rows (four strings each) is
    /// real work; the producer only moves them here and the WRITER frees them, so
    /// shedding stays O(pointers) on the collection thread.
    graveyard: Vec<Item>,
    stats: WriterStats,
    limits: WriterLimits,
}

impl State {
    fn remove(&mut self, i: usize) -> Option<Item> {
        let item = self.queue.remove(i)?;
        self.pending_process_rows -= item.process_rows();
        Some(item)
    }

    /// Make room for `incoming` (its process-row count) under both bounds, shedding
    /// oldest-first. Returns (process rows, other writes) dropped.
    fn shed_for(&mut self, incoming_rows: usize) -> (u64, u64) {
        let is_proc = |it: &Item| matches!(it, Item::Op(WriteOp::Processes(_)));
        let (mut rows, mut writes) = (0u64, 0u64);
        while self.pending_process_rows + incoming_rows > self.limits.max_pending_process_rows {
            let Some(i) = self.queue.iter().position(is_proc) else {
                break;
            };
            if let Some(it) = self.remove(i) {
                rows += it.process_rows() as u64;
                self.graveyard.push(it);
            }
        }
        while self.queue.len() >= self.limits.max_pending_writes.max(1) {
            // Never shed a Call: a caller is waiting on it.
            let i = self
                .queue
                .iter()
                .position(is_proc)
                .or_else(|| self.queue.iter().position(|it| matches!(it, Item::Op(_))));
            let Some(i) = i else { break };
            let Some(it) = self.remove(i) else { break };
            match &it {
                Item::Op(WriteOp::Processes(_)) => rows += it.process_rows() as u64,
                _ => writes += 1,
            }
            self.graveyard.push(it);
        }
        (rows, writes)
    }

    fn note_shed(&mut self, rows: u64, writes: u64) {
        if rows == 0 && writes == 0 {
            return;
        }
        self.stats.dropped_process_rows += rows;
        self.stats.dropped_writes += writes;
        match &mut self.episode {
            Some((r, w)) => {
                *r += rows;
                *w += writes;
            }
            None => {
                self.episode = Some((rows, writes));
                self.health.pending.push_back(WriteTransition::Behind {
                    dropped_process_rows: rows,
                    dropped_writes: writes,
                });
            }
        }
    }
}

struct Shared {
    state: Mutex<State>,
    /// Signalled when work is queued (or the queue closes).
    work: Condvar,
    /// Signalled when the writer goes idle with an empty queue.
    idle: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The writer catches panics around every write, so poisoning is not expected;
        // if it ever happens the queue state is still consistent (no invariant spans an
        // unlock), so keep going rather than take the collector down with it.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A [`crate::Recorder`] whose store writes run on a dedicated thread. The fold (bucket
/// accumulation) stays on the caller's thread; completed buckets, events and prunes are
/// queued — never blocking, see the module docs for the backpressure policy — to the
/// writer, which owns the SQLite connection (and with it the instance lock) until the
/// recorder drops.
pub struct BackgroundRecorder {
    fold: Fold,
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
    path: PathBuf,
    /// The last [`Self::sync`] timed out with the writer still busy.
    gave_up: std::sync::atomic::AtomicBool,
}

impl BackgroundRecorder {
    pub(crate) fn spawn(
        store: SqliteStore,
        fold: Fold,
        health: WriteHealth,
        limits: WriterLimits,
    ) -> Self {
        let path = store.path().to_path_buf();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                pending_process_rows: 0,
                writing: false,
                closed: false,
                health,
                episode: None,
                graveyard: Vec::new(),
                stats: WriterStats::default(),
                limits,
            }),
            work: Condvar::new(),
            idle: Condvar::new(),
        });
        let s = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("gpuviewer-history-writer".into())
            .spawn(move || writer_loop(&s, store))
            .ok();
        if handle.is_none() {
            // No thread, no writer: every write would queue forever. Say so through the
            // same edge a failing disk uses, so the collector narrates it.
            let mut st = shared.lock();
            st.health
                .note_failure("could not start the history writer thread".into());
            st.closed = true;
        }
        Self {
            fold,
            shared,
            handle,
            path,
            gave_up: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn push(&self, item: Item) {
        let mut st = self.shared.lock();
        if st.closed {
            // Only reachable when the writer thread never started (spawn failure): the
            // write is lost, and the Degraded edge already says so.
            if matches!(item, Item::Op(_)) {
                st.health
                    .note_failure("history writer is not running".into());
            }
            return;
        }
        let rows = item.process_rows();
        let (shed_rows, shed_writes) = st.shed_for(rows);
        st.note_shed(shed_rows, shed_writes);
        st.pending_process_rows += rows;
        st.queue.push_back(item);
        drop(st);
        self.shared.work.notify_one();
    }

    fn push_ops(&self, ops: Vec<WriteOp>) {
        for op in ops {
            self.push(Item::Op(op));
        }
    }

    /// The database file this recorder writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fold one frame for `dev`; any bucket it completed is queued for the writer.
    pub fn observe(&mut self, dev: &DeviceId, s: &DynamicSample, procs: &[ProcessSample]) {
        let ops = self.fold.observe(dev, s, procs);
        self.push_ops(ops);
    }

    /// Queue derived events for the event log. An empty slice queues nothing (nothing to
    /// write is not a write — see [`crate::Recorder::record_events`]).
    pub fn record_events(&mut self, events: &[Event]) {
        if events.is_empty() {
            return;
        }
        self.push(Item::Op(WriteOp::Events(events.to_vec())));
    }

    /// Queue every device's partial buckets (the shutdown tail). Pair with
    /// [`Self::sync`] to know it landed.
    pub fn flush(&mut self) {
        let ops = self.fold.flush();
        self.push_ops(ops);
    }

    /// Take the next pending persistence edge (oldest first) — write failures/recoveries
    /// and the writer's shedding episodes. Never blocks on a write in progress.
    pub fn take_write_transition(&mut self) -> Option<WriteTransition> {
        self.shared.lock().health.pending.pop_front()
    }

    /// True while store writes are failing (shedding alone is not failing: what reaches
    /// the writer is still written).
    pub fn is_degraded(&self) -> bool {
        self.shared.lock().health.failing
    }

    /// Replace the queue bounds; they apply from the next queued write (nothing already
    /// queued is shed by the change itself).
    pub fn set_limits(&self, limits: WriterLimits) {
        self.shared.lock().limits = limits;
    }

    /// Queue counters right now.
    pub fn stats(&self) -> WriterStats {
        let st = self.shared.lock();
        WriterStats {
            pending_writes: st.queue.len(),
            pending_process_rows: st.pending_process_rows,
            ..st.stats
        }
    }

    /// Wait until everything queued so far has been written (or failed), at most
    /// `timeout`. `true` = drained; `false` = the writer is still busy (a slow or hung
    /// disk) — the caller must not claim the queued writes landed.
    pub fn sync(&self, timeout: Duration) -> bool {
        use std::sync::atomic::Ordering;
        let deadline = Instant::now() + timeout;
        let mut st = self.shared.lock();
        while !st.queue.is_empty() || st.writing {
            if st.closed && self.handle.is_none() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                self.gave_up.store(true, Ordering::SeqCst);
                return false;
            }
            st = match self.shared.idle.wait_timeout(st, deadline - now) {
                Ok((g, _)) => g,
                Err(e) => e.into_inner().0,
            };
        }
        self.gave_up.store(false, Ordering::SeqCst);
        true
    }

    /// Run `f` on the writer thread against the store, after every write queued before
    /// it, without waiting for it. Tests use this to stall the writer or to flip the
    /// connection read-only (a full-disk stand-in).
    pub fn run_on_writer(&self, f: impl FnOnce(&mut SqliteStore) + Send + 'static) {
        self.push(Item::Call(Box::new(f)));
    }

    /// Run `f` on the writer thread and wait for its result. `None` when the writer is
    /// gone (it never started, or `f` panicked).
    pub fn with_store<R: Send + 'static>(
        &self,
        f: impl FnOnce(&mut SqliteStore) -> R + Send + 'static,
    ) -> Option<R> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        self.run_on_writer(move |s| {
            let _ = tx.send(f(s));
        });
        rx.recv().ok()
    }
}

impl Drop for BackgroundRecorder {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.work.notify_all();
        let grace = if self.gave_up.load(std::sync::atomic::Ordering::SeqCst) {
            WRITER_DRAIN_AFTER_TIMEOUT
        } else {
            WRITER_DRAIN_GRACE
        };
        let drained = self.sync(grace);
        if let Some(h) = self.handle.take() {
            if drained {
                // Drained and closed: the writer is returning (dropping the store and
                // releasing the instance lock), so this join is short.
                let _ = h.join();
            } else {
                eprintln!(
                    "gpuviewer: the history writer did not finish within {}s; exiting \
                     without waiting for it (queued writes may be lost)",
                    grace.as_secs()
                );
            }
        }
    }
}

fn writer_loop(shared: &Shared, mut store: SqliteStore) {
    loop {
        let mut dead = Vec::new();
        let item = {
            let mut st = shared.lock();
            loop {
                // Take the shed items to free them OUTSIDE the lock (below).
                if !st.graveyard.is_empty() {
                    dead.append(&mut st.graveyard);
                }
                if let Some(it) = st.queue.pop_front() {
                    st.pending_process_rows -= it.process_rows();
                    st.writing = true;
                    break it;
                }
                st.writing = false;
                if let Some((rows, writes)) = st.episode.take() {
                    st.health.pending.push_back(WriteTransition::CaughtUp {
                        dropped_process_rows: rows,
                        dropped_writes: writes,
                    });
                }
                shared.idle.notify_all();
                if st.closed {
                    return;
                }
                st = match shared.work.wait(st) {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
            }
        };
        match item {
            Item::Op(op) => {
                // A panic inside a write (a rusqlite/SQLite edge) must not kill the writer
                // — the queue would then grow until shed, forever. It counts as a failed
                // write and the edge narrates it.
                let r = std::panic::catch_unwind(AssertUnwindSafe(|| op.apply(&mut store)));
                let mut st = shared.lock();
                match r {
                    Ok(r) => st.health.note(&r),
                    Err(_) => st
                        .health
                        .note_failure("the history writer panicked during a write".into()),
                }
            }
            Item::Call(f) => {
                let _ = std::panic::catch_unwind(AssertUnwindSafe(|| f(&mut store)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{dev, event_at, full_sample, Scratch};
    use crate::{Recorder, Tier};
    use gpuviewer_core::{EventKind, ProcessKind};
    use std::sync::mpsc;

    fn procs(base: u32, n: u32) -> Vec<ProcessSample> {
        (base..base + n)
            .map(|pid| ProcessSample {
                pid,
                name: format!("p{pid}"),
                kind: ProcessKind::Compute,
                mem_bytes: Some(1 << 20),
                util_pct: Some(10.0),
                cpu_pct: None,
                container: None,
                cmdline: Some(format!("train.py --rank {pid}")),
                user: None,
                start_ms: None,
                ppid: None,
                host_mem_bytes: None,
                enc_pct: None,
                dec_pct: None,
                mem_bw_util_pct: None,
                gpu_sysmem_bytes: None,
                absence: None,
            })
            .collect()
    }

    fn background(scratch: &Scratch, limits: WriterLimits) -> BackgroundRecorder {
        let (store, _) = SqliteStore::open(&scratch.path).unwrap();
        Recorder::new(store).into_background_with(limits)
    }

    /// Hold the writer thread inside a queued call until the returned sender is dropped;
    /// returns once the writer is provably parked there.
    fn stall(rec: &BackgroundRecorder) -> mpsc::Sender<()> {
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (parked_tx, parked_rx) = mpsc::channel::<()>();
        rec.run_on_writer(move |_| {
            let _ = parked_tx.send(());
            let _ = release_rx.recv();
        });
        parked_rx.recv().unwrap();
        release_tx
    }

    /// Same frames through the synchronous and the background recorder land the same
    /// rows: the background writer only moves WHERE the writes run, never what they are.
    #[test]
    fn background_writes_match_the_synchronous_recorder() {
        let (a, b) = (Scratch::new(), Scratch::new());
        let (store, _) = SqliteStore::open(&a.path).unwrap();
        let mut sync = Recorder::new(store);
        let mut bg = background(&b, WriterLimits::default());
        let d = dev("gpu0");
        for i in 0..95u64 {
            let s = full_sample(1_000 + i * 1_000, (i % 100) as f32, i << 20, None);
            let p = procs((i / 20) as u32, 3);
            sync.observe(&d, &s, &p);
            bg.observe(&d, &s, &p);
        }
        let ev = [event_at(&d, 5_000, EventKind::ThrottleStart, "t")];
        sync.record_events(&ev);
        bg.record_events(&ev);
        sync.flush();
        bg.flush();
        assert!(bg.sync(Duration::from_secs(10)));
        drop((sync, bg));

        let (ra, rb) = (
            SqliteStore::open_readonly(&a.path).unwrap(),
            SqliteStore::open_readonly(&b.path).unwrap(),
        );
        for tier in [Tier::TenSec, Tier::OneMin] {
            let sa = ra.samples_between(&d, 0, u64::MAX, tier).unwrap();
            assert!(!sa.is_empty());
            assert_eq!(sa, rb.samples_between(&d, 0, u64::MAX, tier).unwrap());
        }
        for pid in 0..8 {
            assert_eq!(
                ra.process_buckets(&d, pid, 0, u64::MAX).unwrap(),
                rb.process_buckets(&d, pid, 0, u64::MAX).unwrap(),
                "pid {pid}"
            );
        }
        let titles = |r: &SqliteStore| -> Vec<(u64, String)> {
            r.events_between(0, u64::MAX)
                .unwrap()
                .into_iter()
                .map(|e| (e.ts_ms, e.title))
                .collect()
        };
        assert_eq!(titles(&ra), titles(&rb));
        assert_eq!(titles(&ra).len(), 1);
    }

    /// The tentpole: a writer that cannot keep up never blocks the producer. With the
    /// writer stalled, the producer keeps folding boundary after boundary in bounded
    /// time; the queue sheds the OLDEST process batches (device rollups and events are
    /// kept), says so once (`Behind`), and closes the episode with totals (`CaughtUp`)
    /// when the writer drains.
    #[test]
    fn a_stalled_writer_sheds_oldest_process_rows_and_never_blocks() {
        let scratch = Scratch::new();
        let mut rec = background(
            &scratch,
            WriterLimits {
                max_pending_process_rows: 25,
                max_pending_writes: 1_000,
            },
        );
        let d = dev("gpu0");
        let release = stall(&rec);
        let started = Instant::now();
        // 7 frames, one per 10s bucket: 6 completed buckets of 10 processes each (pids
        // differ per bucket so the survivors are identifiable), plus an event each.
        for b in 0..7u64 {
            let ts = 1_000 + b * 10_000;
            let p = procs(b as u32 * 100, 10);
            rec.observe(&d, &full_sample(ts, 50.0, 1 << 30, None), &p);
            rec.record_events(&[event_at(&d, ts, EventKind::ThrottleStart, &format!("e{b}"))]);
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "the producer must never wait on a stalled writer"
        );
        let st = rec.stats();
        assert!(st.pending_process_rows <= 25, "{st:?}");
        assert_eq!(st.dropped_process_rows, 40, "4 oldest batches shed: {st:?}");
        assert_eq!(
            st.dropped_writes, 0,
            "rollups and events are never shed first"
        );
        assert_eq!(
            rec.take_write_transition(),
            Some(WriteTransition::Behind {
                dropped_process_rows: 10,
                dropped_writes: 0
            }),
            "the first shed opens the episode — once"
        );
        assert_eq!(rec.take_write_transition(), None);

        drop(release);
        assert!(rec.sync(Duration::from_secs(10)));
        assert_eq!(
            rec.take_write_transition(),
            Some(WriteTransition::CaughtUp {
                dropped_process_rows: 40,
                dropped_writes: 0
            })
        );
        assert!(!rec.is_degraded(), "shedding is not a failing disk");
        drop(rec);

        let r = SqliteStore::open_readonly(&scratch.path).unwrap();
        // The NEWEST two completed buckets (pids 400.., 500..) survived; the oldest four
        // (0.., 100.., 200.., 300..) were shed.
        for (base, kept) in [(0, false), (300, false), (400, true), (500, true)] {
            assert_eq!(
                !r.process_buckets(&d, base, 0, u64::MAX).unwrap().is_empty(),
                kept,
                "pid {base}"
            );
        }
        assert_eq!(
            r.samples_between(&d, 0, u64::MAX, Tier::TenSec)
                .unwrap()
                .len(),
            6,
            "every device rollup was kept"
        );
        assert_eq!(r.events_between(0, u64::MAX).unwrap().len(), 7);
    }

    /// Past the total-writes bound (a wedged disk), the oldest write of any kind goes —
    /// memory stays bounded — and the shed is counted.
    #[test]
    fn the_total_queue_bound_holds_when_only_small_writes_are_queued() {
        let scratch = Scratch::new();
        let mut rec = background(
            &scratch,
            WriterLimits {
                max_pending_process_rows: 1_000,
                max_pending_writes: 5,
            },
        );
        let d = dev("gpu0");
        let release = stall(&rec);
        for i in 0..20u64 {
            rec.record_events(&[event_at(&d, i, EventKind::ThrottleStart, &format!("e{i}"))]);
        }
        let st = rec.stats();
        assert!(st.pending_writes <= 5, "{st:?}");
        assert_eq!(st.dropped_writes, 15);
        drop(release);
        assert!(rec.sync(Duration::from_secs(10)));
        drop(rec);
        let r = SqliteStore::open_readonly(&scratch.path).unwrap();
        let titles: Vec<String> = r
            .events_between(0, u64::MAX)
            .unwrap()
            .into_iter()
            .map(|e| e.title)
            .collect();
        assert_eq!(titles, ["e15", "e16", "e17", "e18", "e19"], "newest kept");
    }

    /// Write FAILURES travel the same edges as the synchronous recorder's — degraded on
    /// the first, recovered on the next success — now from the writer thread.
    #[test]
    fn write_failures_on_the_writer_thread_surface_as_edges() {
        let scratch = Scratch::new();
        let mut rec = background(&scratch, WriterLimits::default());
        let d = dev("gpu0");
        rec.with_store(|s| s.set_query_only(true).unwrap()).unwrap();
        rec.record_events(&[event_at(&d, 1, EventKind::ThrottleStart, "lost")]);
        assert!(rec.sync(Duration::from_secs(10)));
        assert!(rec.is_degraded());
        assert!(matches!(
            rec.take_write_transition(),
            Some(WriteTransition::Degraded { .. })
        ));
        rec.with_store(|s| s.set_query_only(false).unwrap())
            .unwrap();
        rec.record_events(&[event_at(&d, 2, EventKind::ThrottleStart, "kept")]);
        assert!(rec.sync(Duration::from_secs(10)));
        assert_eq!(
            rec.take_write_transition(),
            Some(WriteTransition::Recovered { lost: 1 })
        );
    }

    /// Drop drains the queue before releasing the store: the tail and the stop mark a
    /// caller queued last are on disk once the recorder is gone, and the instance lock
    /// is free for the next recorder.
    #[test]
    fn drop_drains_the_queue_and_releases_the_lock() {
        let scratch = Scratch::new();
        let mut rec = background(&scratch, WriterLimits::default());
        let d = dev("gpu0");
        rec.observe(&d, &full_sample(1_000, 50.0, 1, None), &procs(0, 2));
        rec.flush();
        rec.record_events(&[event_at(&d, 2_000, EventKind::RecordingStopped, "stop")]);
        drop(rec);
        let r = SqliteStore::open_readonly(&scratch.path).unwrap();
        assert_eq!(
            r.samples_between(&d, 0, u64::MAX, Tier::TenSec)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(r.process_buckets(&d, 1, 0, u64::MAX).unwrap().len(), 1);
        assert_eq!(r.events_between(0, u64::MAX).unwrap().len(), 1);
        drop(r);
        assert!(
            SqliteStore::open(&scratch.path).is_ok(),
            "the writer released the instance lock when it exited"
        );
    }

    /// `sync` is bounded: a hung writer makes it return `false` (the caller must not
    /// claim the queue landed), never hang.
    #[test]
    fn sync_gives_up_on_a_hung_writer() {
        let scratch = Scratch::new();
        let mut rec = background(&scratch, WriterLimits::default());
        let release = stall(&rec);
        rec.record_events(&[event_at(&dev("gpu0"), 1, EventKind::ThrottleStart, "x")]);
        assert!(!rec.sync(Duration::from_millis(50)));
        drop(release);
        assert!(rec.sync(Duration::from_secs(10)));
    }

    /// Exit on a hung disk is bounded ONCE: after a `sync` has timed out, Drop waits only
    /// [`WRITER_DRAIN_AFTER_TIMEOUT`], not a second full [`WRITER_DRAIN_GRACE`] (finish +
    /// Drop stacked into a minute-plus exit, past any supervisor's patience).
    #[test]
    fn drop_after_a_timed_out_sync_does_not_wait_the_full_grace_again() {
        let scratch = Scratch::new();
        let mut rec = background(&scratch, WriterLimits::default());
        let release = stall(&rec);
        rec.record_events(&[event_at(&dev("gpu0"), 1, EventKind::ThrottleStart, "x")]);
        assert!(!rec.sync(Duration::from_millis(50)));
        let t = Instant::now();
        drop(rec);
        assert!(
            t.elapsed() < WRITER_DRAIN_AFTER_TIMEOUT + Duration::from_secs(5),
            "Drop waited {:?} on a writer that already missed its grace",
            t.elapsed()
        );
        drop(release);
    }
}
