//! Collection engine shared by the TUI thread and `--json` mode.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpuviewer_core::{
    all_backends, now_ms, Confidence, DeviceId, DynamicSample, Event, EventEngine, EventKind,
    GpuBackend, HostSample, HostSampler, ProcessSample, Severity, StaticInfo,
};
use gpuviewer_history::{
    BackgroundRecorder, DataSource, HistoryStore, Recorder, SqliteStore, StoreError,
    WriteTransition, WRITER_DRAIN_GRACE,
};
use serde::Serialize;

mod lifecycle;

mod backoff;
pub use backoff::*;

mod sink;
pub use sink::*;

mod narrate;
pub use narrate::*;

/// One collection tick's output for one device.
#[derive(Serialize)]
pub struct FrameDevice {
    pub id: DeviceId,
    pub name: String,
    /// Total device memory, so JSON consumers can compute used/total without a second
    /// query. VRAM on discrete boards; a working-set budget on unified-memory devices
    /// (the spec and the per-device `source_caveat` carry that label).
    pub mem_total_bytes: Option<u64>,
    pub sample: Option<DynamicSample>,
    /// `None` when the process probe FAILED this tick — not the same as `Some(vec![])`,
    /// which asserts the device genuinely had nothing attached. Consumers must render or
    /// serialize the two differently; an empty list stands for an observed emptiness.
    pub processes: Option<Vec<ProcessSample>>,
}

/// One collection tick across all devices. Internal shape only: `--json` serializes the
/// envelope structs in `main.rs` instead (events go out as separate lines, per
/// docs/spec/ndjson-v1.md), so this deliberately does not derive `Serialize`.
pub struct Frame {
    pub ts_ms: u64,
    pub devices: Vec<FrameDevice>,
    pub events: Vec<Event>,
    /// Whole-host CPU/RAM for this tick, stamped with the frame's `ts_ms`. `None` when
    /// the host reading observed nothing at all ([`observed_host`]) — an object of nulls
    /// is not emitted as if it were a reading.
    pub host: Option<HostSample>,
}

/// The holder label of whoever holds the recording lock on `db` (its note, else plain
/// "gpuviewer" — a holder that predates the note is still some gpuviewer).
/// The recording a `--no-persist` session may replay: `explicit` (`--db`) else the
/// default file for the session's flavor — only when it exists, opens read-only, and
/// holds THIS session's kind of data. A mock session must never replay real history
/// under its "(mock data)" label (nor the reverse), so the file's data-source stamp must
/// match; an unstamped (pre-marker) file qualifies only as the default file, whose
/// name encodes its flavor.
pub fn existing_history(explicit: Option<&Path>, mock: bool) -> Option<PathBuf> {
    let path = match explicit {
        Some(p) => p.to_path_buf(),
        None => SqliteStore::default_path(mock).ok()?,
    };
    if !path.is_file() {
        return None;
    }
    let want = if mock {
        DataSource::Mock
    } else {
        DataSource::Real
    };
    match SqliteStore::open_readonly(&path).ok()?.data_source() {
        Ok(Some(s)) if s == want => Some(path),
        Ok(None) if explicit.is_none() => Some(path),
        _ => None,
    }
}

pub fn recorder_label(db: &Path) -> String {
    gpuviewer_history::store::lock_holder(db).unwrap_or_else(|| "gpuviewer".into())
}

/// The clean tray handoff, said out loud: when the lock on `db` belongs to
/// gpuviewer-tray's recorder, this session does not compete for it — it runs live-only
/// and replays the tray's recording. `None` when the holder is anyone else.
pub fn tray_handoff_note(db: &Path) -> Option<String> {
    (gpuviewer_history::store::lock_holder(db).as_deref()
        == Some(gpuviewer_history::store::TRAY_RECORDER))
    .then(|| {
        format!(
            "recording is handled by gpuviewer-tray (it holds {}) — this session runs \
             live-only and its replay reads the tray's recording",
            db.display()
        )
    })
}

/// A host reading as the frame carries it: stamped with the frame's timestamp (one
/// timestamp per collection frame), and `None` when every metric is absent — "could not
/// read the host" travels as one `null`, never as an object that looks like a reading.
pub fn observed_host(mut sample: HostSample, frame_ts_ms: u64) -> Option<HostSample> {
    if sample.cpu_pct.is_none()
        && sample.mem_used_bytes.is_none()
        && sample.mem_total_bytes.is_none()
    {
        return None;
    }
    sample.ts_ms = frame_ts_ms;
    Some(sample)
}

// `normalize_pci_id` (cross-backend dedupe key) moved to `gpuviewer-core::model` per
// design cross-platform.md §5.4, so the Windows backends' LUID↔PCI matching and this
// collector share one rule; re-exported from core and imported above.

/// How long a between-tick gap must reach before the next tick narrates a `CollectorStall`:
/// the larger of three intervals or five seconds. A blocked backend probe leaves a hole in
/// the recording, and the flight recorder must say so rather than let the gap read as the
/// GPU having gone quiet. Pure (no clock, no I/O) so the threshold is unit-tested directly.
pub fn stall_threshold(interval: Duration) -> Duration {
    (interval * 3).max(Duration::from_secs(5))
}

/// Whether an observed inter-tick `gap` is long enough to count as a stall, given the
/// configured `interval`. Factored out so the boundary (exactly `3×interval` vs. just over)
/// is testable without spinning a real tick loop.
pub fn is_stall(gap: Duration, interval: Duration) -> bool {
    gap > stall_threshold(interval)
}

/// Consecutive panicked ticks the collector survives before declaring itself dead. One
/// panicked tick is dropped-frame weather (a decoder edge case on one bad sample — the
/// same per-tick family as `NVML_ERROR_NOT_SUPPORTED` or an absent sysfs file); this many
/// in a row is a deterministic fault, and retrying forever would narrate an event per tick
/// while burning a core on a known-broken probe.
pub const MAX_CONSECUTIVE_PANICS: u32 = 3;

/// Consecutive failed dynamic probes (`refresh_dynamic` → `Err`) before a device is
/// declared LOST. Per-metric absence never reaches this counter — `NOT_SUPPORTED` and a
/// missing sysfs file are `None` INSIDE an `Ok` sample (normal weather, rendered
/// "unavailable"); an `Err` is the whole probe producing nothing, the trait's documented
/// "device fell off the bus" shape. One or two of those are still transient (a driver
/// mid-reset drops a few queries and recovers); this many in a row is the device being
/// gone, and the audit's silently-vanishing-device hole (nvtop #459 is the genre's
/// cautionary tale: a device disappearing mid-run must be narrated, not crashed on or
/// ignored) demands the recorder say so as a fact.
///
/// The threshold counts TICKS, not wall-time — deterministic and testable. At the default
/// 1s interval five misses ≈ 5s of silence, matching the 5s floor of [`stall_threshold`]:
/// the recorder's established line for "this gap is worth narrating". A failing probe
/// pins full cadence ([`device_is_idle`] treats `sample: None` as not-idle), so after the
/// first failure the remaining misses are spaced at the configured interval; only the gap
/// *into* the first failure can be backoff-stretched. The event's evidence therefore
/// reports the measured wall-time alongside the tick count rather than assuming one from
/// the other.
pub const DEVICE_LOST_AFTER_FAILED_PROBES: u32 = 5;

/// Per-device dynamic-probe health, parallel to `Engine::devices` (collection order) —
/// the state behind the `device_lost`/`device_returned` facts.
#[derive(Clone, Default)]
struct ProbeHealth {
    /// Consecutive `refresh_dynamic` failures; any success resets it.
    consecutive_failures: u32,
    /// Unix-millis of the current failing streak's first failure (valid while
    /// `consecutive_failures > 0`) — the basis of the measured-wall-time evidence.
    first_fail_ms: u64,
    /// First and last error strings of the current streak (often identical — the
    /// evidence dedupes them, but a cause that *changes* mid-streak is worth keeping).
    first_error: String,
    last_error: String,
    /// `ts_ms` of the last successful sample; `None` until the device first answers.
    last_good_ms: Option<u64>,
    /// `Some(unix ms when declared)` while the device is lost; cleared on return.
    lost_at_ms: Option<u64>,
}

/// What one guarded tick ([`Engine::tick_guarded`]) produced. `Frame` is the normal path;
/// `Panicked` means the tick body panicked and its frame is lost — the carried event
/// narrates that hole (already persisted and `--on-event`-fired where those channels
/// survived), and `fatal` tells the caller whether the panic budget is spent and the
/// loop must stop, loudly.
pub enum TickOutcome {
    Frame(Frame),
    Panicked {
        /// The `CollectorStall` fact narrating this panic.
        event: Event,
        /// One-line panic message, for [`Shared::stopped`] and the stderr trail.
        summary: String,
        /// True once [`MAX_CONSECUTIVE_PANICS`] ticks panicked consecutively: the caller
        /// must stop collecting and say so — never keep rendering as if live.
        fatal: bool,
    },
}

/// A single backend `refresh_dynamic` probe taking longer than this is worth a one-line
/// Info note ("nvidia probe took 1.2s — driver slow to respond"): NVML/sysfs calls can block
/// (PCIe-throughput queries, a sleeping GPU waking) and a slow probe foreshadows a stall.
const SLOW_PROBE: Duration = Duration::from_millis(700);

/// Rate-limit the per-device slow-probe note: at most one per this window per device, so a
/// persistently-slow driver does not flood the story feed.
const SLOW_PROBE_COOLDOWN: Duration = Duration::from_secs(300);

/// Configuration for [`Engine::new`]. Carries the knobs the collector needs that are not
/// derivable from the backend set: whether to force the mock, where (if anywhere) to persist,
/// the configured tick interval (for the stall threshold), and an optional `--on-event` sink.
pub struct EngineConfig {
    /// Use ONLY the simulated GPUs (the mock is the no-real-GPU fallback regardless).
    pub force_mock: bool,
    /// Open the SQLite store and record. Off → live-only, the monitor still runs.
    pub persist: bool,
    /// Override the history database path (else the per-OS default, mock-separated).
    pub db_path: Option<PathBuf>,
    /// The configured tick interval — the basis of the stall-gap threshold.
    pub interval: Duration,
    /// Shell command run for every emitted event (`sh -c CMD`; `cmd /C CMD` on Windows),
    /// or `None`.
    pub on_event: Option<String>,
    /// A database ANOTHER instance is recording into (this session lost its instance lock
    /// before the engine was built). Never written here — it only gives replay and the
    /// timeline something to read, read-only and lock-free, so a TUI opened next to a
    /// background recorder (`gpuviewer-tray`, a `--json` service) can still rewind.
    pub replay_db_path: Option<PathBuf>,
    /// The caller's own recording open of `db_path` (main.rs's explicit-`--db` preflight)
    /// already found the file corrupt and quarantined it. The engine's reopen then sees a
    /// fresh, healthy file and would report no reset — silently starting history over.
    /// Set, it narrates the `history_reset` fact exactly as an engine-side reset does.
    pub preflight_reset: bool,
    /// A session that does not record (`--no-persist`) still replays history already on
    /// disk: `db_path` (else the default file for its flavor), read-only and lock-free,
    /// when it exists and holds this session's kind of data ([`existing_history`]).
    /// Off by default — only the interactive TUI has a replay to offer.
    pub replay_existing: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            force_mock: false,
            persist: false,
            db_path: None,
            interval: Duration::from_millis(1000),
            on_event: None,
            replay_db_path: None,
            preflight_reset: false,
            replay_existing: false,
        }
    }
}

/// What became of the recording's partial tail at shutdown — the stop mark states it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TailState {
    /// Flushed and confirmed written.
    Written,
    /// The writer drained, but writes were failing (full disk, read-only file).
    Failed,
    /// The writer had not drained within [`WRITER_DRAIN_GRACE`].
    Unfinished,
}

pub struct Engine {
    backends: Vec<Box<dyn GpuBackend>>,
    /// (backend index, device id, static info)
    devices: Vec<(usize, DeviceId, StaticInfo)>,
    event_engine: EventEngine,
    /// The state directory whose `signals/` notes say which pids this user ended from
    /// gpuviewer (`gpuviewer_ipc::signals`); `None` for a simulation (its pids are
    /// invented, and a real note must never attach to one).
    signal_dir: Option<PathBuf>,
    /// SQLite recorder, present only when persistence opened successfully (and this
    /// session holds the instance lock). The fold runs on the tick; the writes run on the
    /// recorder's own writer thread, so a large boundary flush never stretches a tick.
    recorder: Option<BackgroundRecorder>,
    /// The database replay reads: the open store's path when recording, or — for a lock
    /// loser — the file the lock holder is recording into. `None` when neither exists.
    db_path: Option<PathBuf>,
    /// For a lock loser: the holder label of the process recording into `db_path`.
    recorded_by: Option<String>,
    /// The configured interval, for the stall threshold.
    interval: Duration,
    /// Monotonic instant the last tick finished — the basis for stall-gap detection.
    last_tick_end: Option<Instant>,
    /// Wall-clock (unix ms) of the same moment. The monotonic clock stops while the host
    /// is suspended (Linux `CLOCK_MONOTONIC`, macOS `CLOCK_UPTIME_RAW`) and the wall clock
    /// does not, so their divergence across one inter-tick gap is how a suspend is seen.
    last_tick_end_wall_ms: Option<u64>,
    /// The sleep the caller is about to take before the next tick (the adaptive backoff
    /// may stretch it to 5× the interval, capped at 10s). The stall threshold scales from
    /// THIS, not the configured interval: judging a deliberate 5s backoff sleep against
    /// the 1s interval's 5s threshold narrated a false "collection stalled" on every
    /// low-power tick.
    cadence: Duration,
    /// Unix ms the user paused collection (TUI `p`), until the next tick narrates it.
    paused_since_ms: Option<u64>,
    /// Kernel-log reader for NVIDIA Xid errors — Linux, a real NVIDIA device registered,
    /// and a readable `/dev/kmsg`; otherwise `None` (`gpuviewer doctor` explains why).
    #[cfg(target_os = "linux")]
    xid: Option<gpuviewer_core::kmsg::XidWatcher>,
    /// Per (device index, Xid code): when it was last narrated and how many repeats were
    /// folded since — a driver can log the same Xid many times a second.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    xid_last: HashMap<(usize, u32), (u64, u32)>,
    /// Last time we emitted a slow-probe note for a given device.
    last_slow_note: HashMap<DeviceId, Instant>,
    /// A pending `HistoryReset` to fold into the very first tick's events (the store reported
    /// it had to quarantine a corrupt file and start fresh — say so, once).
    pending_reset: Option<Event>,
    /// The session's `recording_started` mark, queued to ride the first tick's frame so the
    /// `--json` stream, `--on-event`, and the story feed all see it like any other event.
    /// It is ALSO inserted into the store at construction (the mark must exist even if the
    /// process dies before its first tick completes — a first probe can block for minutes);
    /// the event log's UNIQUE dedupe index collapses the first tick's re-insert.
    pending_session_start: Option<Event>,
    /// `--on-event` sink, shared with the JSON path so both modes fire it.
    sink: Option<EventSink>,
    /// Consecutive panicked ticks ([`Engine::tick_guarded`]); any clean tick resets it.
    consecutive_panics: u32,
    /// Per-device probe health (parallel to `devices`) — drives device-lost/returned.
    health: Vec<ProbeHealth>,
    /// Unix-millis the session began — the basis of the stop mark's duration evidence.
    session_start_ms: u64,
    /// Clean ticks folded this session, for the stop mark's evidence.
    frames_folded: u64,
    /// Latched once [`Engine::finish`] wrote the stop mark, so the explicit shutdown paths
    /// and `Drop` (which both call it) can never record the session's end twice.
    finished: bool,
    /// Whole-host CPU/RAM sampler, read once per tick (never recorded to SQLite).
    host: HostSampler,
}

impl Engine {
    /// Build the engine from a configuration. Device discovery and dedupe are unchanged from
    /// the live-only path; persistence is best-effort: a store that fails to open (disk full,
    /// permission) logs to stderr and the monitor continues WITHOUT a recorder — losing the
    /// recording is never worth crashing the live view.
    pub fn new(config: EngineConfig) -> Self {
        Self::with_backends(all_backends(config.force_mock), config)
    }

    /// [`Engine::new`] over an explicit backend set instead of the registry — the seam
    /// the panic-firewall tests inject a scripted panicking backend through. The registry
    /// path is exactly this with `all_backends`.
    pub(crate) fn with_backends(
        mut backends: Vec<Box<dyn GpuBackend>>,
        config: EngineConfig,
    ) -> Self {
        let mut devices = Vec::new();
        let mut event_engine = EventEngine::new();
        // Discovery + cross-backend PCI dedupe live in core (`discover_devices` — the
        // function the registry-dedupe tests drive): first backend in registry order wins.
        let (kept, skipped) = gpuviewer_core::discover_devices(&mut backends);
        for skip in skipped {
            match skip {
                gpuviewer_core::DiscoverySkip::Duplicate(name, id, first) => eprintln!(
                    "gpuviewer: {id} ({name}) duplicates a device already registered by {first}; skipping"
                ),
                gpuviewer_core::DiscoverySkip::NoInfo(name, id, e) => {
                    eprintln!("gpuviewer: skipping {id} ({name}): {e}")
                }
            }
        }
        for d in kept {
            event_engine.register_device(d.id.clone(), format!("GPU{}", devices.len()));
            event_engine.register_pcie_max(
                d.id.clone(),
                d.info.pcie_max_gen,
                d.info.pcie_max_width,
            );
            devices.push((d.backend, d.id, d.info));
        }

        let mock_in_use = backends.iter().any(|b| b.name() == "mock");

        // Open the store (best-effort) and register the discovered devices into it so a replay
        // session can label history even for a GPU later removed.
        //
        // The open is a RECORDING open claiming the data source the backends ACTUALLY are —
        // not what the flags said. main.rs preflights an explicit --db against the flags,
        // but the mock backend is also the automatic no-real-GPU fallback: that session
        // records simulated data into a database the flags called "real". Claiming here,
        // where the engine knows the truth, means a mismatched database gets ZERO writes —
        // not even the device-identity upserts below — instead of leaking rows before a
        // later check could refuse.
        let session_start_ms = now_ms();
        let mut recorder = None;
        let mut db_path = None;
        // Set when another process holds this database's recording lock: who it is.
        let mut recorded_by = None;
        let mut pending_reset = None;
        let mut pending_session_start = None;
        if config.persist {
            let source = if mock_in_use {
                DataSource::Mock
            } else {
                DataSource::Real
            };
            let opened = match &config.db_path {
                Some(p) => SqliteStore::open_recording(p, source),
                None => SqliteStore::open_default(mock_in_use),
            };
            match opened {
                Ok((store, was_reset)) => {
                    db_path = Some(store.path().to_path_buf());
                    let mut rec = Recorder::new(store);
                    for (_, id, info) in &devices {
                        let _ = rec.store_mut().register_device(
                            id,
                            &info.name,
                            info.vendor,
                            info.mem_total_bytes,
                        );
                    }
                    if was_reset || config.preflight_reset {
                        // Fold a one-shot HistoryReset into the first tick: the gap from a
                        // quarantined-and-recreated file must not masquerade as device idleness.
                        let path_note = db_path
                            .as_ref()
                            .map(|p| p.display().to_string())
                            .unwrap_or_default();
                        let anchor = devices
                            .first()
                            .map(|(_, id, _)| id.clone())
                            .unwrap_or_else(|| DeviceId("history".into()));
                        pending_reset = Some(Event {
                            ts_ms: now_ms(),
                            device: anchor,
                            kind: EventKind::HistoryReset,
                            severity: Severity::Warning,
                            confidence: Confidence::Fact,
                            title: "history file was corrupt — renamed aside and started fresh"
                                .into(),
                            evidence: format!(
                                "previous file kept at {path_note}.corrupt-<unix_seconds>; \
                                 a fresh database was created at {path_note}"
                            ),
                        });
                    }

                    // Session boundary: detect a dangling start mark BEFORE writing this
                    // session's own, then record `recording_started`. Unclean iff the
                    // newest start mark is strictly newer than every stop mark; a tie
                    // reads clean — a confidently-wrong "previous session crashed" would
                    // damage trust more than a missed one.
                    let prev_start = rec
                        .store()
                        .latest_event_ms(Some(EventKind::RecordingStarted))
                        .ok()
                        .flatten();
                    let prev_stop = rec
                        .store()
                        .latest_event_ms(Some(EventKind::RecordingStopped))
                        .ok()
                        .flatten();
                    let dangling = prev_start.filter(|s| *s > prev_stop.unwrap_or(0));
                    // Backends as the recording will actually see them: only those that
                    // registered at least one device, in collection order.
                    let mut backend_names: Vec<&'static str> = Vec::new();
                    for (bi, _, _) in &devices {
                        let n = backends[*bi].name();
                        if !backend_names.contains(&n) {
                            backend_names.push(n);
                        }
                    }
                    let backend_list = if backend_names.is_empty() {
                        "none".to_string()
                    } else {
                        backend_names.join(", ")
                    };
                    let db_name = db_path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "history.db".into());
                    let anchor = devices
                        .first()
                        .map(|(_, id, _)| id.clone())
                        .unwrap_or_else(|| DeviceId("collector".into()));
                    let start_ev = recording_started_event(
                        session_start_ms,
                        anchor,
                        config.interval,
                        &backend_list,
                        devices.len(),
                        &db_name,
                        dangling,
                    );
                    // Written synchronously, before the writer thread exists: the mark
                    // must be on disk even if the first tick never completes.
                    rec.record_events(std::slice::from_ref(&start_ev));
                    pending_session_start = Some(start_ev);
                    recorder = Some(rec.into_background());
                }
                Err(e) => {
                    // gpuviewer-tray parses this line (`already recording` + the lock
                    // path) to know its child lost the lock — keep its wording.
                    eprintln!("gpuviewer: history persistence disabled (store open failed): {e}");
                    // Someone else is recording into this very file: this session writes
                    // nothing, but replay can still read it (open_readonly takes no lock).
                    if let StoreError::Locked { path } = e {
                        if let Some(note) = tray_handoff_note(&path) {
                            eprintln!("gpuviewer: {note}");
                        }
                        recorded_by = Some(recorder_label(&path));
                        db_path = Some(path);
                    }
                }
            }
        }
        // The caller already lost the lock (main.rs's explicit---db preflight): same
        // replay-only fallback, decided before the engine was built.
        if db_path.is_none() {
            if let Some(p) = &config.replay_db_path {
                recorded_by = Some(recorder_label(p));
            }
            db_path = config.replay_db_path;
        }
        // --no-persist records nothing, but history already on disk is still history:
        // replay and the timeline read it read-only and lock-free, as a lock loser does.
        if db_path.is_none() && !config.persist && config.replay_existing {
            db_path = existing_history(config.db_path.as_deref(), mock_in_use);
        }

        let sink = config.on_event.map(EventSink::new);
        let health = vec![ProbeHealth::default(); devices.len()];
        #[cfg(target_os = "linux")]
        let xid = (!mock_in_use
            && devices
                .iter()
                .any(|(_, _, i)| i.vendor == gpuviewer_core::Vendor::Nvidia))
        .then(gpuviewer_core::kmsg::XidWatcher::open)
        .and_then(Result::ok);

        Self {
            backends,
            devices,
            event_engine,
            signal_dir: (!config.force_mock).then(gpuviewer_ipc::state_dir),
            recorder,
            db_path,
            recorded_by,
            interval: config.interval,
            last_tick_end: None,
            last_tick_end_wall_ms: None,
            cadence: config.interval,
            paused_since_ms: None,
            #[cfg(target_os = "linux")]
            xid,
            xid_last: HashMap::new(),
            last_slow_note: HashMap::new(),
            pending_reset,
            pending_session_start,
            sink,
            consecutive_panics: 0,
            health,
            session_start_ms,
            frames_folded: 0,
            finished: false,
            host: HostSampler::new(),
        }
    }

    pub fn static_infos(&self) -> Vec<StaticInfo> {
        self.devices.iter().map(|(_, _, i)| i.clone()).collect()
    }

    /// Each device's driver-interface facts (`GpuBackend::interface_notes`), in the same
    /// order as [`Self::static_infos`] — for `gpuviewer doctor`, never the tick.
    pub fn interface_notes(&mut self) -> Vec<Vec<(&'static str, String)>> {
        let Self {
            backends, devices, ..
        } = self;
        devices
            .iter()
            .map(|(bi, id, _)| {
                backends
                    .get_mut(*bi)
                    .map(|b| b.interface_notes(id))
                    .unwrap_or_default()
            })
            .collect()
    }

    /// Whether the data on screen is simulated — true when the mock backend is active
    /// (forced via `--mock` or registered as the no-real-GPU fallback; it is exclusive
    /// either way). The UI labels mock data as mock, and must never label live data so.
    pub fn mock_in_use(&self) -> bool {
        self.backends.iter().any(|b| b.name() == "mock")
    }

    /// The on-disk history path, for the UI/replay: this session's own recording, or the
    /// lock holder's file when another instance records (replay reads it read-only).
    /// `None` when there is neither (`--no-persist`, or a store that failed to open).
    pub fn db_path(&self) -> Option<PathBuf> {
        self.db_path.clone()
    }

    /// Who records into [`Self::db_path`] when it is NOT this session: the holder label
    /// of the process that holds the recording lock ("gpuviewer-tray" for the tray's
    /// recorder, else "gpuviewer"). `None` when this session records, or nobody does.
    pub fn recorded_by(&self) -> Option<String> {
        self.recorded_by.clone()
    }

    pub fn tick(&mut self) -> Frame {
        let mut frame_devices = Vec::with_capacity(self.devices.len());
        let mut events = Vec::new();

        // Self-honesty about the time BETWEEN ticks: an unrecorded hole must be narrated,
        // never left to read as the GPU having gone quiet. (A probe blocking INSIDE a tick
        // is the slow-probe note below — it never shows up in this gap.)
        let now_instant = Instant::now();
        let now_wall = now_ms();
        if let Some(paused_at) = self.paused_since_ms.take() {
            // The user paused collection — a deliberate hole, narrated as such (Info, not
            // a stall warning). The suspend/stall checks are skipped for this one gap: it
            // is already explained.
            events.push(paused_event(paused_at, now_wall, self.anchor_device()));
            // The host CPU baseline is from before the pause: differencing against it
            // would report the pause-long average as this tick's CPU%. Start over.
            self.host.reset_baseline();
        } else if let (Some(prev_end), Some(prev_wall)) =
            (self.last_tick_end, self.last_tick_end_wall_ms)
        {
            let gap = now_instant.duration_since(prev_end);
            let wall_gap_ms = now_wall.saturating_sub(prev_wall);
            let unseen_ms = wall_gap_ms.saturating_sub(gap.as_millis() as u64);
            if unseen_ms >= SUSPEND_MIN_MS {
                events.push(host_suspended_event(
                    prev_wall,
                    now_wall,
                    gap,
                    unseen_ms,
                    self.anchor_device(),
                ));
            } else if is_stall(gap, self.cadence.max(self.interval)) {
                let last_good = fmt_clock(now_wall.saturating_sub(gap.as_millis() as u64));
                let anchor = self.anchor_device();
                events.push(Event {
                    ts_ms: now_wall,
                    device: anchor,
                    kind: EventKind::CollectorStall,
                    severity: Severity::Warning,
                    confidence: Confidence::Fact,
                    title: format!(
                        "collection stalled {} — no frames were taken; the data gap is \
                         recorded, last good frame at {last_good}",
                        fmt_dur(gap)
                    ),
                    evidence: format!(
                        "inter-tick gap {} exceeds the {} stall threshold (cadence {}, \
                         interval {}); the collector was not scheduled — the process was \
                         stopped, starved of CPU, or blocked writing its output",
                        fmt_dur(gap),
                        fmt_dur(stall_threshold(self.cadence.max(self.interval))),
                        fmt_dur(self.cadence),
                        fmt_dur(self.interval),
                    ),
                });
            }
        }

        // A pending HistoryReset rides out on the first tick, before any device events.
        if let Some(reset) = self.pending_reset.take() {
            events.push(reset);
        }
        // The session's start mark rides the first tick too — already in the store (the
        // dedupe index swallows the re-insert below), but the stream, `--on-event`, and
        // the story feed only see events that travel in a frame.
        if let Some(start) = self.pending_session_start.take() {
            events.push(start);
        }

        // Signals this user sent from gpuviewer (here or from another gpuviewer process):
        // the exit they cause is narrated with them.
        if let Some(dir) = &self.signal_dir {
            for n in gpuviewer_ipc::signals::read(dir, now_wall) {
                self.event_engine
                    .note_signal(n.pid, n.start_ms, &n.sig, n.ts_ms);
            }
        }

        for (di, (bi, id, info)) in self.devices.iter().enumerate() {
            let backend = &mut self.backends[*bi];
            let probe_start = Instant::now();
            // Keep the error, not just its absence: when failures accumulate into a
            // `device_lost` fact, the evidence must carry what the driver actually said.
            let (sample, probe_err) = match backend.refresh_dynamic(id) {
                Ok(s) => (Some(s), None),
                Err(e) => (None, Some(e.to_string())),
            };
            let probe_dur = probe_start.elapsed();
            // `None` = the process probe FAILED, which is not "no processes". Collapsing
            // the two (this was `.unwrap_or_default()`) let a single failed probe narrate
            // fact-grade process exits for everything the device was holding.
            let processes = backend.refresh_processes(id).ok();

            // Device-lost / returned edges — the audit's silently-vanishing-device hole:
            // a device that stops answering (driver reset, NVML dying, eGPU unplug, xe
            // rebind) must enter the recording as a fact with both edges, never vanish
            // or freeze silently. One failed probe is weather; the streak threshold and
            // its rationale live on [`DEVICE_LOST_AFTER_FAILED_PROBES`].
            let h = &mut self.health[di];
            match &sample {
                Some(s) => {
                    if let Some(lost_at) = h.lost_at_ms.take() {
                        events.push(device_returned_event(di, id, h, lost_at, s.ts_ms));
                    }
                    h.consecutive_failures = 0;
                    h.last_good_ms = Some(s.ts_ms);
                }
                None => {
                    let err = probe_err.unwrap_or_else(|| "unknown error".into());
                    h.consecutive_failures += 1;
                    if h.consecutive_failures == 1 {
                        h.first_fail_ms = now_ms();
                        h.first_error = err.clone();
                    }
                    h.last_error = err;
                    if h.lost_at_ms.is_none()
                        && h.consecutive_failures >= DEVICE_LOST_AFTER_FAILED_PROBES
                    {
                        let at = now_ms();
                        h.lost_at_ms = Some(at);
                        events.push(device_lost_event(di, id, h, at));
                    }
                }
            }

            // A slow probe foreshadows a stall — note it (Info, rate-capped per device).
            if probe_dur > SLOW_PROBE {
                let fresh = self
                    .last_slow_note
                    .get(id)
                    .map(|t| now_instant.duration_since(*t) >= SLOW_PROBE_COOLDOWN)
                    .unwrap_or(true);
                if fresh {
                    self.last_slow_note.insert(id.clone(), now_instant);
                    events.push(Event {
                        ts_ms: now_ms(),
                        device: id.clone(),
                        kind: EventKind::CollectorStall,
                        severity: Severity::Info,
                        confidence: Confidence::Fact,
                        title: format!(
                            "{} probe took {} — driver slow to respond",
                            backend.name(),
                            fmt_dur(probe_dur)
                        ),
                        evidence: format!(
                            "refresh_dynamic for {id} took {} (> {} threshold)",
                            fmt_dur(probe_dur),
                            fmt_dur(SLOW_PROBE)
                        ),
                    });
                }
            }

            if let Some(s) = &sample {
                events.extend(self.event_engine.observe(
                    id,
                    s,
                    processes.as_deref(),
                    info.mem_total_bytes,
                    info.temp_slowdown_c,
                ));
                // Fold this frame into the persistent rollups (best-effort: a disk error
                // never reaches here — the Recorder swallows it and the live view runs on).
                // An unobservable process list records the device sample but no process
                // rows: writing an empty set would persist "nothing was running" as if
                // observed, and replay would read it back as fact.
                if let Some(rec) = &mut self.recorder {
                    rec.observe(id, s, processes.as_deref().unwrap_or(&[]));
                }
            }
            frame_devices.push(FrameDevice {
                id: id.clone(),
                name: info.name.clone(),
                mem_total_bytes: info.mem_total_bytes,
                sample,
                processes,
            });
        }

        // Driver-logged Xid errors since the last tick, attributed by PCI address.
        #[cfg(target_os = "linux")]
        {
            let records = self.xid.as_mut().map(|w| w.poll()).unwrap_or_default();
            let ids: Vec<DeviceId> = self.devices.iter().map(|(_, id, _)| id.clone()).collect();
            events.extend(self.xid_events(&ids, records, now_ms()));
        }

        // Persistence edges: the recorder never propagates a write error, so ask it
        // whether its ability to record changed and narrate each edge. Done before the
        // events are persisted below, so the degraded fact is itself in the batch — if
        // THAT write also fails, the event still reaches the live story feed and
        // `--on-event`, which is the point. The writes run on the recorder's own thread,
        // so an edge surfaces on the first tick after the write that caused it; every
        // edge queued since the last tick is narrated, oldest first.
        events.extend(self.drain_write_transitions());

        // Persist and side-channel the events derived this tick.
        if let Some(rec) = &mut self.recorder {
            rec.record_events(&events);
        }
        if let Some(sink) = &mut self.sink {
            for e in &events {
                sink.fire(e);
            }
        }

        self.last_tick_end = Some(Instant::now());
        self.last_tick_end_wall_ms = Some(now_ms());
        self.frames_folded += 1;

        let ts_ms = now_ms();
        let host = observed_host(self.host.sample(), ts_ms);
        Frame {
            ts_ms,
            devices: frame_devices,
            events,
            host,
        }
    }

    /// Test seam for the inter-tick stall-gap narration: inject the previous tick's end
    /// instant directly. `tick` measures the gap against `Instant::now()` with no clock
    /// abstraction, so without this seam the only way to drive the stall path would be a
    /// real 5s+ sleep — exactly the wall-clock flakiness the suite avoids. The injected
    /// instant is a genuine `Instant` (typically `now - gap`), so the production
    /// comparison code runs unmodified; nothing about the measurement is faked.
    #[cfg(test)]
    pub(crate) fn set_last_tick_end(&mut self, t: Instant) {
        self.last_tick_end = Some(t);
        // Keep the wall twin consistent with the injected monotonic gap, so stall tests
        // do not accidentally read as a suspend.
        let gap = Instant::now().saturating_duration_since(t).as_millis() as u64;
        self.last_tick_end_wall_ms = Some(now_ms().saturating_sub(gap));
    }

    /// Test seam for the suspend check: the previous tick's wall-clock end, set
    /// independently of the monotonic one (that divergence IS the suspend signal).
    #[cfg(test)]
    pub(crate) fn set_last_tick_end_wall(&mut self, ms: u64) {
        self.last_tick_end_wall_ms = Some(ms);
    }

    /// Tell the engine the sleep about to be taken before the next tick, so the stall
    /// threshold tracks the adaptive cadence instead of the configured interval.
    pub fn set_cadence(&mut self, cadence: Duration) {
        self.cadence = cadence;
    }

    /// The user paused collection: the next tick narrates the hole as a pause (Info)
    /// rather than a stall. Idempotent — the earliest pause instant is kept.
    pub fn note_paused(&mut self) {
        self.paused_since_ms.get_or_insert_with(now_ms);
    }

    /// Turn parsed Xid records into `xid_error` facts, attributing each to the device
    /// whose PCI address it names (an Xid for a device we do not monitor is dropped — the
    /// wire contract says every event's `device` names a frame device). Repeats of the same
    /// (device, code) within [`XID_REPEAT_WINDOW_MS`] are folded and counted into the next
    /// narration instead of flooding the feed.
    // Only the Linux kernel-log reader (and tests) call this; elsewhere it is dead code
    // by platform, not by mistake.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn xid_events(
        &mut self,
        ids: &[DeviceId],
        records: Vec<gpuviewer_core::kmsg::XidRecord>,
        at_ms: u64,
    ) -> Vec<Event> {
        let mut out = Vec::new();
        for x in records {
            let Some(di) = ids
                .iter()
                .position(|id| gpuviewer_core::kmsg::xid_matches_device(&x.pci, &id.0))
            else {
                continue;
            };
            let key = (di, x.code);
            let folded = match self.xid_last.get_mut(&key) {
                Some((last, n)) if at_ms.saturating_sub(*last) < XID_REPEAT_WINDOW_MS => {
                    *n += 1;
                    continue;
                }
                Some((_, n)) => std::mem::take(n),
                None => 0,
            };
            self.xid_last.insert(key, (at_ms, 0));
            out.push(xid_event(di, &ids[di], &x, folded, at_ms));
        }
        out
    }

    /// Test seam: feed Xid records as if the kernel log produced them this tick.
    #[cfg(test)]
    pub(crate) fn inject_xid(
        &mut self,
        records: Vec<gpuviewer_core::kmsg::XidRecord>,
        at_ms: u64,
    ) -> Vec<Event> {
        let ids: Vec<DeviceId> = self.devices.iter().map(|(_, id, _)| id.clone()).collect();
        self.xid_events(&ids, records, at_ms)
    }

    /// The `device` anchor for collector-scoped events (stall, panic, session boundary):
    /// the first registered device, or a stable placeholder when none exists. One helper
    /// so every recorder-lifecycle fact follows the same convention.
    fn anchor_device(&self) -> DeviceId {
        self.devices
            .first()
            .map(|(_, id, _)| id.clone())
            .unwrap_or_else(|| DeviceId("collector".into()))
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // The tail of the recording (and its stop mark) would otherwise be lost on a clean
        // exit — `finish` is idempotent, so paths that already called it lose nothing.
        let _ = self.finish();
    }
}

/// Why and when the collector died, for the UI. Once set, the live panes can only show
/// the last folded frame, and they must say so — stale data masquerading as live is the
/// audit's worst failure shape (the tick-panic frozen-UI hole).
#[derive(Clone)]
pub struct CollectorStop {
    /// Unix-millis instant the collector declared itself dead.
    pub at_ms: u64,
    /// One-line panic summary (the full trail is on stderr and in the event evidence).
    pub reason: String,
}

/// State shared between the collector thread and the UI.
pub struct Shared {
    pub infos: Vec<StaticInfo>,
    pub latest: Vec<Option<DynamicSample>>,
    pub processes: Vec<Vec<ProcessSample>>,
    pub history: HistoryStore,
    /// True when the data is simulated (mock backend active) — drives the footer's
    /// "(mock data)" tag, which must track the actual data source.
    pub mock: bool,
    /// The on-disk history path for the replay view — this session's recording, or the
    /// file another instance holds the recording lock on (`None` when there is neither).
    pub db_path: Option<PathBuf>,
    /// When another process holds the recording lock on `db_path`: its holder label
    /// ("gpuviewer-tray" when the tray records). The live footer names it, so a session
    /// that records nothing never looks like it is recording.
    pub recorded_by: Option<String>,
    /// The configured tick interval in millis — the footer compares the effective cadence
    /// against this to decide whether low-power backoff is active.
    pub interval_ms: u64,
    /// Current effective tick interval in millis — stretched under low-power backoff so the
    /// footer can show "low-power cadence 5s". Published via an atomic so the UI reads it
    /// without taking the (already heavily-held) Shared lock on the collector's hot path.
    pub effective_interval_ms: Arc<AtomicU64>,
    /// Collector ticks folded into this state so far, bumped once per frame (a panicked
    /// tick bumps it too — its narration event is new state). The timeline overview
    /// re-queries its cached window when this advances — and only then, keeping SQLite
    /// off the render path. Stays 0 forever in [`Collector::stationary`] sessions:
    /// a recording does not grow.
    pub tick_seq: u64,
    /// `Some` once the collector thread is dead ([`MAX_CONSECUTIVE_PANICS`] consecutive
    /// tick panics): the UI must state collection STOPPED — with time and cause — and
    /// mark every live pane stale, never current.
    pub stopped: Option<CollectorStop>,
    /// Per-device loss marker, parallel to `infos`: `Some(unix ms the device was declared
    /// lost)` while its probe is dead ([`DEVICE_LOST_AFTER_FAILED_PROBES`] consecutive
    /// failures), cleared when it answers again. Drives the per-device STALE affordances:
    /// a lost device's panes are frozen at its last good data and must say so. This is
    /// deliberately NOT [`Shared::stopped`] — the other devices are still collecting, so
    /// the footer must not claim collection stopped.
    pub lost: Vec<Option<u64>>,
    /// The latest tick's host (CPU/RAM) reading, replaced every frame: `None` when that
    /// tick could not read the host (or before the first tick, and always in
    /// [`Collector::stationary`] sessions — a recording carries no host data). Not kept
    /// across a failed read, so a frozen host value can never pass for current.
    pub host: Option<HostSample>,
    /// This session's process memory (per-pid series, observed lifetimes, device energy
    /// while each ran, the recently-exited list), folded alongside `processes` — see
    /// [`crate::proc_ledger`]. Empty in [`Collector::stationary`] sessions.
    pub ledger: crate::proc_ledger::ProcLedger,
}

pub struct Collector {
    pub shared: Arc<Mutex<Shared>>,
    pub paused: Arc<AtomicBool>,
    /// Cooperative stop flag for the collection thread ([`Collector::shutdown`]). The
    /// thread exits its loop on the next slice boundary, dropping the [`Engine`] — whose
    /// `Drop` writes the session's `recording_stopped` mark and flushes the rollup tail.
    stop: Arc<AtomicBool>,
    /// The collection thread's handle (`None` for [`Collector::stationary`] sessions),
    /// so `shutdown` can wait — boundedly — for the recording tail to land.
    handle: Option<std::thread::JoinHandle<()>>,
}

/// The collection thread sleeps its (possibly backoff-stretched, up to 10s) cadence in
/// slices of this size so a shutdown request is noticed within one slice instead of one
/// whole cadence — quitting the TUI must not hang for seconds on a sleeping collector.
const SLEEP_SLICE: Duration = Duration::from_millis(100);

/// How long [`Collector::shutdown`] waits for the collection thread to finish before
/// giving up. The thread normally reacts within one [`SLEEP_SLICE`]; the budget exists
/// for a tick blocked inside a backend probe (the stall scenario) — quit must not wedge
/// on a hung driver, and a missing stop mark is exactly what the next session's
/// unclean-start narration reports.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);

impl Collector {
    /// Spawn the background collection thread. `backoff` enables the adaptive idle cadence
    /// (`--no-backoff` disables it for users who want a fixed, predictable poll rate).
    pub fn start(mut engine: Engine, interval: Duration, backoff: bool) -> Self {
        let infos = engine.static_infos();
        let n = infos.len();
        let mock = engine.mock_in_use();
        let db_path = engine.db_path();
        let recorded_by = engine.recorded_by();
        let effective_interval_ms = Arc::new(AtomicU64::new(interval.as_millis() as u64));
        let shared = Arc::new(Mutex::new(Shared {
            infos,
            latest: vec![None; n],
            processes: vec![Vec::new(); n],
            // Live window: 30 min at 1s ticks; event log capped generously.
            history: HistoryStore::new(1800, 5000),
            mock,
            db_path,
            recorded_by,
            interval_ms: interval.as_millis() as u64,
            effective_interval_ms: Arc::clone(&effective_interval_ms),
            tick_seq: 0,
            stopped: None,
            lost: vec![None; n],
            host: None,
            // A real session asks the OS whether a process that left the GPU exited;
            // a mock's pids are simulated and must never be looked up.
            ledger: if mock {
                crate::proc_ledger::ProcLedger::new(n)
            } else {
                crate::proc_ledger::ProcLedger::new(n)
                    .with_liveness_probe(gpuviewer_core::proc_signal::still_running)
            },
        }));
        let paused = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));

        let s = Arc::clone(&shared);
        let p = Arc::clone(&paused);
        let st = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut cadence = Backoff::new(backoff, interval, n);
            loop {
                // Cooperative shutdown: returning drops `engine`, whose Drop writes the
                // `recording_stopped` mark and flushes the recording tail.
                if st.load(Ordering::Relaxed) {
                    return;
                }
                let effective = if !p.load(Ordering::Relaxed) {
                    // The guarded tick runs BEFORE the Shared lock is taken (as tick()
                    // always did), so even a panic that somehow escaped the firewall
                    // could never poison the mutex under the UI.
                    match engine.tick_guarded() {
                        TickOutcome::Frame(frame) => {
                            // Classify before the lock — Backoff carries its own delta
                            // baseline, so the idle decision never touches (or contends
                            // on) Shared.
                            let effective = cadence.observe(&frame);
                            engine.set_cadence(effective);
                            let mut sh = s.lock().unwrap();
                            for (i, fd) in frame.devices.iter().enumerate() {
                                if let Some(sample) = &fd.sample {
                                    sh.history.push_sample(&fd.id, sample.clone());
                                    sh.latest[i] = Some(sample.clone());
                                    // The process list only updates alongside a good
                                    // probe: a failed refresh_dynamic almost certainly
                                    // took the process probe down with it (same dead
                                    // device), and replacing the table with that empty
                                    // result would render "no processes" as if current —
                                    // the same lie as a frozen chart. The kept list is
                                    // the device's last good data, which the per-device
                                    // stale affordances label once the device is lost.
                                    //
                                    // The `if let` extends that guard to the narrower
                                    // case the outer check misses: refresh_dynamic
                                    // succeeding while refresh_processes alone fails.
                                    // Same lie, same rule — keep the last good list.
                                    if let Some(procs) = &fd.processes {
                                        sh.processes[i] = procs.clone();
                                        sh.ledger.observe(i, sample, procs);
                                    }
                                }
                            }
                            // Device-lost edges ride in the frame's own events; fold
                            // them into the per-device markers the UI renders from.
                            for e in &frame.events {
                                let mark = match e.kind {
                                    EventKind::DeviceLost => Some(Some(e.ts_ms)),
                                    EventKind::DeviceReturned => Some(None),
                                    _ => None,
                                };
                                if let Some(mark) = mark {
                                    if let Some(i) =
                                        sh.infos.iter().position(|inf| inf.id == e.device)
                                    {
                                        sh.lost[i] = mark;
                                    }
                                }
                            }
                            sh.host = frame.host;
                            sh.history.push_events(frame.events);
                            // Publish the tick AFTER its data is folded in, so a reader
                            // seeing the new seq always sees the new frame too.
                            sh.tick_seq += 1;
                            effective
                        }
                        TickOutcome::Panicked {
                            event,
                            summary,
                            fatal,
                        } => {
                            let mut sh = s.lock().unwrap();
                            sh.history.push_events([event]);
                            sh.tick_seq += 1;
                            if fatal {
                                // Dead, and saying so: `stopped` drives the UI's stop
                                // banner and stale tags, the Critical fact above sits in
                                // the story feed and the store, and ending the thread
                                // drops the Engine — whose Drop flushes the recording
                                // tail, so history is complete up to the stop.
                                sh.stopped = Some(CollectorStop {
                                    at_ms: now_ms(),
                                    reason: summary,
                                });
                                return;
                            }
                            // A panicked tick observed nothing — same cadence rule as a
                            // paused one, which also keeps a faulting collector watched
                            // at the full configured rate rather than backed off.
                            cadence.skip()
                        }
                    }
                } else {
                    engine.note_paused();
                    let skip = cadence.skip();
                    engine.set_cadence(skip);
                    skip
                };
                effective_interval_ms.store(effective.as_millis() as u64, Ordering::Relaxed);
                // Sleep the cadence in slices so shutdown is noticed promptly (see
                // [`SLEEP_SLICE`]); the effective cadence itself is unchanged.
                let deadline = Instant::now() + effective;
                loop {
                    if st.load(Ordering::Relaxed) {
                        return;
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    std::thread::sleep((deadline - now).min(SLEEP_SLICE));
                }
            }
        });

        Self {
            shared,
            paused,
            stop,
            handle: Some(handle),
        }
    }

    /// Ask the collection thread to stop and wait — boundedly — for it to finish, so a
    /// clean quit ends with the `recording_stopped` mark and the rollup tail on disk.
    /// The wait is capped at [`SHUTDOWN_GRACE`]: a tick wedged inside a hung backend
    /// probe must not wedge quit with it (the thread still drops the engine — and writes
    /// the mark — whenever the probe finally returns; if the process dies first, the next
    /// session narrates the missing stop mark, which is the honest record of what
    /// happened). A no-op for [`Collector::stationary`] sessions, which have no thread.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let Some(handle) = self.handle.take() else {
            return;
        };
        let deadline = Instant::now() + SHUTDOWN_GRACE;
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if handle.is_finished() {
            // Joining a finished thread cannot block; a panicked collector already
            // narrated itself (panic firewall), so the result carries nothing new.
            let _ = handle.join();
        } else {
            eprintln!(
                "gpuviewer: the collector did not stop within {}s (a backend probe is \
                 likely blocked); exiting without the recording's stop mark — the next \
                 session will report it",
                SHUTDOWN_GRACE.as_secs()
            );
        }
    }

    /// A collector with NO engine and NO background thread, for the file viewer
    /// (`gpuviewer view`): the recording is the only data source, so nothing ticks,
    /// nothing records, and no backend is probed — an exported incident replays on a
    /// machine with no GPU at all. `Shared` stays at its empty initial state; the replay
    /// view reads the store at `db_path` directly.
    pub fn stationary(infos: Vec<StaticInfo>, db_path: Option<PathBuf>) -> Self {
        let n = infos.len();
        Self {
            shared: Arc::new(Mutex::new(Shared {
                infos,
                latest: vec![None; n],
                processes: vec![Vec::new(); n],
                history: HistoryStore::new(1800, 5000),
                // A recording's provenance is unstated — never label it mock (or live).
                mock: false,
                db_path,
                recorded_by: None,
                interval_ms: 1000,
                effective_interval_ms: Arc::new(AtomicU64::new(1000)),
                tick_seq: 0,
                stopped: None,
                lost: vec![None; n],
                host: None,
                ledger: crate::proc_ledger::ProcLedger::new(n),
            })),
            paused: Arc::new(AtomicBool::new(false)),
            stop: Arc::new(AtomicBool::new(false)),
            handle: None,
        }
    }
}

/// A collector with NO background thread, for UI tests: `Collector::start` ticks the mock
/// once at spawn, which would race assertions that mutate `Shared` directly. Tests own the
/// entire `Shared` state instead and drive draws/keys by hand.
#[cfg(test)]
pub(crate) fn test_collector(db_path: Option<PathBuf>) -> Collector {
    let engine = Engine::new(EngineConfig {
        force_mock: true,
        ..Default::default()
    });
    let collector = Collector::stationary(engine.static_infos(), db_path);
    // The infos ARE mock devices; the footer tests assert the "(mock data)" label.
    collector.shared.lock().unwrap().mock = true;
    collector
}

#[cfg(test)]
mod tests;

/// Break-it scale harness: 16 simulated GPUs × 5,000 processes each, with 1% of the
/// processes churning every tick, driven through the real `Engine` (event derivation +
/// SQLite recording) and the process ledger the TUI's collector thread folds. The clock is
/// synthetic (1 s per tick, ticks taken back-to-back) so the ledger's 10-minute windows
/// reach steady state in seconds of wall time.
#[cfg(test)]
pub(crate) mod scale;
