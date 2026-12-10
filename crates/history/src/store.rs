//! The SQLite tier of the flight recorder — the wedge feature: persistent, replayable
//! history. RAM rings (see `lib.rs`) cover the live window; this layer keeps the long tail
//! so a user can scroll back to "02:14 last Tuesday" and see why a run stalled.
//!
//! Storage shape follows the CLAUDE.md decisions verbatim:
//! - **Never** the raw 1 Hz stream — only 10s and 1m downsampled rollups (`samples_10s`,
//!   `samples_1m`) plus an append-only `events` log. The `Recorder` (lib.rs) does the
//!   folding; this module is pure persistence.
//! - One timestamp per collection frame, carried as the bucket key.
//! - Nullable metric columns hold `NULL` when the source `Option` was `None`. A `0` would
//!   read as a real measurement and quietly lie on the replay chart — never do that.
//! - WAL mode so the TUI's replay view can open a second read-only connection
//!   ([`SqliteStore::open_readonly`]) while the collector keeps writing.
//! - A `meta.data_source` stamp ("real"/"mock") guards every RECORDING open
//!   ([`SqliteStore::open_recording`]): simulated sessions can never write into a real
//!   recording, nor real sessions into a mock one. Reads ignore the stamp — replaying
//!   mock history is fine (the UI labels it), only co-mingled writes are not.
//! - An exclusive **instance lock** (`<db>.lock` sidecar, kernel advisory lock) held by
//!   every write handle for its lifetime: two live gpuviewer instances folding frames into
//!   the same file would double-count every rollup bucket and insert every narrated event
//!   twice — the audit's duplicate-narration blocker. The lock loser stays usable
//!   (live-only); read-only opens never take the lock, so `report`/`view`/replay run
//!   concurrently with a recording instance.
//! - A UNIQUE index over `(ts_ms, device_id, kind, title)` on the event log with
//!   `INSERT OR IGNORE` — defense in depth behind the lock: even a pre-lock binary running
//!   alongside a new one cannot land the same narration twice.
//! - A forward-schema guard on every WRITE open: a database whose `PRAGMA user_version` is
//!   GREATER than this build's [`SCHEMA_VERSION`] was written by a newer gpuviewer and is
//!   refused with the file byte-for-byte untouched ([`StoreError::SchemaTooNew`]) — no
//!   migration, no retention pruning, no downgrade re-stamp. Read-only opens still work
//!   (refuse-to-WRITE is the contract; viewing newer history cannot corrupt it).

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use gpuviewer_core::{
    Confidence, DeviceId, Event, EventKind, ProcessKind, Severity, ThrottleReasons, Vendor,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};

/// Schema version stamped into `PRAGMA user_version` and `meta.schema_version`. Bump when
/// the table shape changes so a future migration step can branch on it.
/// v2: the event-dedupe UNIQUE index (`idx_events_dedupe`), added by
/// `SqliteStore::migrate_event_dedupe` on open with pre-existing duplicates collapsed.
///
/// The stamp is guarded in BOTH directions: older files migrate forward, but a file
/// stamped HIGHER than this constant was written by a NEWER gpuviewer, and every write
/// open refuses it with the file untouched ([`StoreError::SchemaTooNew`]) — this build
/// must never migrate, prune, or down-stamp a shape it has never seen.
///
/// v3: `throttle_observed_n` on both rollup tables (`SqliteStore::migrate_throttle_observed`).
/// v4: `processes_10s.cmdline` (`SqliteStore::migrate_process_cmdline`).
/// v5: the vendor health/memory maxima on both rollup tables ([`V5_SAMPLE_COLS`],
/// `SqliteStore::migrate_vendor_maxima`) — ECC counters, retired pages, remapped rows,
/// BAR1 and GTT use, so a replay or `report` can say after the fact what only `--json`
/// carried in 0.3.0.
pub const SCHEMA_VERSION: u32 = 5;

/// Retention windows. Public because the UI tells the user how far back history reaches
/// ("10s detail for 48h, 1m for 30 days").
pub const RETAIN_10S_MS: u64 = 48 * 60 * 60 * 1000;
pub const RETAIN_1M_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub const RETAIN_EVENTS_MS: u64 = RETAIN_1M_MS;

/// Which rollup tier a read/write targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// 10-second buckets — fine detail for the recent past (`RETAIN_10S_MS`).
    TenSec,
    /// 1-minute buckets — the long tail (`RETAIN_1M_MS`).
    OneMin,
}

impl Tier {
    /// Bucket width in millis. The `Recorder` uses these to align frames onto bucket keys.
    pub const fn width_ms(self) -> u64 {
        match self {
            Tier::TenSec => 10_000,
            Tier::OneMin => 60_000,
        }
    }

    fn samples_table(self) -> &'static str {
        match self {
            Tier::TenSec => "samples_10s",
            Tier::OneMin => "samples_1m",
        }
    }
}

/// Provenance of the rows a recording session writes: real hardware or the mock simulation.
/// Stamped into `meta.data_source` on a database's first recording open and verified on every
/// later one — the product's core asset is that the recording is trustworthy, so simulated
/// samples must never be able to land in a real history file (nor real samples in a mock
/// one), no matter where `--db` points.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataSource {
    /// Collected from real hardware backends.
    Real,
    /// Produced by the mock simulation (`--mock`, the no-GPU fallback, and `demo`).
    Mock,
}

impl DataSource {
    /// The token stored in `meta.data_source` (and printed in refusal messages).
    pub const fn as_str(self) -> &'static str {
        match self {
            DataSource::Real => "real",
            DataSource::Mock => "mock",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "real" => Some(DataSource::Real),
            "mock" => Some(DataSource::Mock),
            _ => None,
        }
    }
}

impl std::fmt::Display for DataSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A downsampled sample bucket for one device. Min/avg/max are over the raw frames that fell
/// in the bucket; every metric is `Option` because any of them can be absent on real
/// hardware, and `n` records how many raw frames the aggregate is built from.
#[derive(Clone, Debug, PartialEq)]
pub struct SampleRollup {
    pub device_id: DeviceId,
    /// Bucket start in unix millis (`ts_ms - ts_ms % width`).
    pub bucket_ms: u64,
    /// Raw frames folded into this bucket.
    pub n: u32,
    pub util_min: Option<f32>,
    pub util_avg: Option<f32>,
    pub util_max: Option<f32>,
    pub mem_avg: Option<u64>,
    pub mem_max: Option<u64>,
    pub power_avg_mw: Option<u32>,
    pub power_max_mw: Option<u32>,
    pub temp_avg_c: Option<f32>,
    pub temp_max_c: Option<f32>,
    pub fan_max_pct: Option<f32>,
    pub sm_clock_min: Option<u32>,
    pub sm_clock_avg: Option<u32>,
    pub sm_clock_max: Option<u32>,
    /// Frames in this bucket where any throttle reason was active.
    pub throttle_n: u32,
    pub throttle_thermal_n: u32,
    pub throttle_power_n: u32,
    pub throttle_hw_n: u32,
    /// Frames in this bucket where the throttle bitmask was READABLE AT ALL, whatever it
    /// said. Without this, `throttle_n == 0` is ambiguous — it means both "observed, and
    /// the GPU was not throttling" and "never observable here" (wddm/apple by design,
    /// NVML on a per-metric NOT_SUPPORTED) — and a replay reader flagging on `> 0` alone
    /// silently renders a blind spot as an observed all-clear. That is the `None` ->
    /// `Some(false)` conflation `DynamicSample::throttle` forbids, arriving through the
    /// store instead of through the backend.
    ///
    /// Rows written before schema v3 default to 0, which reads as "unknown" — correct,
    /// since those rows genuinely never recorded the distinction. `throttle_n > 0` on such
    /// a row remains a fact and still renders as throttling.
    pub throttle_observed_n: u32,
    /// Schema v5: per-bucket maxima of the vendor health and memory readings. All `None`
    /// for a bucket recorded before v5, or on a source that does not report them.
    pub extra: SampleExtras,
}

/// The v5 rollup columns: the MAXIMUM each reading took in the bucket (`None` = never
/// observed in it). The ECC/retired/remapped values are cumulative counters, so the max
/// is the bucket's last word and a rise between buckets is a fact; BAR1/GTT are the
/// bucket's peak use, the figure an allocation failure would have hit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SampleExtras {
    /// Volatile uncorrected ECC errors (NVIDIA; AMD RAS `ue`).
    pub ecc_uncorr_max: Option<u64>,
    /// Volatile corrected ECC errors (NVIDIA; AMD RAS `ce`).
    pub ecc_corr_max: Option<u64>,
    /// Retired framebuffer pages (NVIDIA, pre-Ampere page retirement).
    pub retired_pages_max: Option<u64>,
    /// Remapped rows, correctable + uncorrectable (NVIDIA Ampere+).
    pub remapped_rows_max: Option<u64>,
    /// BAR1 aperture in use, bytes (NVIDIA).
    pub bar1_used_max: Option<u64>,
    /// GTT (system memory mapped for the GPU) in use, bytes (AMD).
    pub gtt_used_max: Option<u64>,
}

/// A downsampled per-process bucket. Keyed by (device, bucket, pid); a process spanning
/// several buckets produces one row per bucket.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessRollup {
    pub device_id: DeviceId,
    pub bucket_ms: u64,
    pub pid: u32,
    pub name: String,
    pub kind: ProcessKind,
    pub mem_max: Option<u64>,
    pub util_avg: Option<f32>,
    pub cpu_avg: Option<f32>,
    pub container: Option<String>,
    /// The process's command line as captured (secret-looking argument values already
    /// redacted at capture), `None` when unreadable or recorded by a pre-v4 binary.
    /// `export` drops it by default — a `.gpvr` is made to be shared.
    pub cmdline: Option<String>,
}

/// A device's static identity as persisted in `devices`. Returned by [`SqliteStore::devices`]
/// so a replay session can label history even for a GPU no longer present.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceRow {
    pub device_id: DeviceId,
    pub name: String,
    pub vendor: Vendor,
    pub mem_total_bytes: Option<u64>,
}

/// Row counts copied by [`SqliteStore::export_to`], one per table — printed by the CLI so
/// the user can see at a glance whether the incident window actually held data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExportCounts {
    pub devices: u64,
    pub samples_10s: u64,
    pub samples_1m: u64,
    pub processes_10s: u64,
    pub events: u64,
}

/// Column lists shared by the read, write, and export-copy statements for each table, so
/// the three can never drift apart.
const SAMPLE_COLS: &str = "device_id, bucket_ms, n, util_min, util_avg, util_max, mem_avg, \
     mem_max, power_avg_mw, power_max_mw, temp_avg_c, temp_max_c, fan_max_pct, sm_clock_min, \
     sm_clock_avg, sm_clock_max, throttle_n, throttle_thermal_n, throttle_power_n, \
     throttle_hw_n, throttle_observed_n, ecc_uncorr_max, ecc_corr_max, retired_pages_max, \
     remapped_rows_max, bar1_used_max, gtt_used_max";
/// The columns schema v5 added to both rollup tables (by ADD COLUMN only — never in
/// `SCHEMA_SQL`'s original shape), in [`SAMPLE_COLS`] order. One migration adds all of
/// them, so a table has either every one or none.
const V5_SAMPLE_COLS: [&str; 6] = [
    "ecc_uncorr_max",
    "ecc_corr_max",
    "retired_pages_max",
    "remapped_rows_max",
    "bar1_used_max",
    "gtt_used_max",
];

/// Whether `schema.table` has `column` (a read-only open of an older file never migrates).
fn has_column(conn: &Connection, schema: &str, table: &str, column: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM pragma_table_info(?1, ?2) WHERE name = ?3",
        params![table, schema, column],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

/// [`SAMPLE_COLS`] as a SELECT list over `schema.table`, with every column the table
/// predates replaced by its "not recorded" value: NULL for the v5 maxima, 0 for the v3
/// `throttle_observed_n` (which is exactly how the schema spells "unknown"). A pre-v5
/// recording or `.gpvr` opened read-only must still replay and export — selecting a
/// missing column would fail the whole query.
fn sample_select_cols(conn: &Connection, schema: &str, table: &str) -> String {
    let mut cols = SAMPLE_COLS.to_string();
    if !has_column(conn, schema, table, "throttle_observed_n") {
        cols = cols.replace("throttle_hw_n, throttle_observed_n", "throttle_hw_n, 0");
    }
    if !has_column(conn, schema, table, V5_SAMPLE_COLS[0]) {
        for c in V5_SAMPLE_COLS {
            cols = cols.replace(&format!(", {c}"), ", NULL");
        }
    }
    cols
}
/// `cmdline` is last because it is the migration-added column; every INSERT names its
/// columns, so physical column order never matters.
const PROC_COLS: &str =
    "device_id, bucket_ms, pid, name, kind, mem_max, util_avg, cpu_avg, container, cmdline";

/// [`PROC_COLS`] as a SELECT list over `schema.processes_10s`, with `cmdline` replaced by
/// `NULL` when the table predates v4 (a read-only open of an old recording or `.gpvr`
/// never migrates, and selecting a missing column would fail the whole query) or when the
/// caller asked for it to be withheld (export without `--keep-cmdline`).
fn proc_select_cols(conn: &Connection, schema: &str, keep_cmdline: bool) -> String {
    let have = conn
        .query_row(
            "SELECT 1 FROM pragma_table_info('processes_10s', ?1) WHERE name = 'cmdline'",
            params![schema],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .ok()
        .flatten()
        .is_some();
    if have && keep_cmdline {
        PROC_COLS.to_string()
    } else {
        PROC_COLS.replace(", cmdline", ", NULL")
    }
}
const EVENT_COLS: &str = "ts_ms, device_id, kind, severity, confidence, title, evidence";

/// `?1,?2,…,?N` for the N columns in one of the `*_COLS` lists above.
///
/// Derived rather than written out. The shared column constants exist so read, write and
/// export cannot drift — but a hand-written VALUES clause reintroduces exactly that drift
/// one level down, and it fails at RUNTIME ("20 values for 21 columns") rather than at
/// compile time. Generating it means adding a column is a one-line change again.
/// The `ON CONFLICT … DO UPDATE` clause that MERGES a sample rollup into an existing row
/// for the same `(device_id, bucket_ms)` instead of replacing it.
///
/// WHY: two writes of one bucket always carry DISJOINT samples — the Recorder resets its
/// accumulators after every write — so the second write is more of the same bucket, never
/// a re-statement of it. `INSERT OR REPLACE` threw the first write away: every restart
/// inside a bucket (a `--json --once` cron loop, a crash-and-restart, `systemctl restart`)
/// replaced the earlier session's samples of that 10s/1m bucket with the later session's
/// partial, so the minute's row claimed to summarise the minute while holding a fraction
/// of what was recorded. Merge rules: `n` and the throttle tallies add; mins/maxes fold;
/// averages are `n`-weighted (exact when the metric was present in every sample on both
/// sides — the per-metric presence count is not stored, so a metric present on only part
/// of one side is weighted by its row's `n`, a bounded skew that beats dropping a side);
/// a side whose metric is NULL (never observed) contributes nothing to it. Every SET
/// expression reads the PRE-update row, as SQLite evaluates UPDATE.
fn sample_merge_clause() -> String {
    // SQLite's scalar min()/max() return NULL if ANY argument is NULL; fall back to
    // whichever side observed the metric.
    let fold =
        |f: &str, c: &str| format!("{c} = coalesce({f}({c}, excluded.{c}), {c}, excluded.{c})");
    let wavg = |c: &str, int: bool| {
        let mean = format!("({c} * n + excluded.{c} * excluded.n) * 1.0 / (n + excluded.n)");
        let mean = if int {
            format!("CAST(round({mean}) AS INTEGER)")
        } else {
            mean
        };
        format!(
            "{c} = CASE WHEN excluded.{c} IS NULL THEN {c} WHEN {c} IS NULL THEN excluded.{c} \
             ELSE {mean} END"
        )
    };
    let sum = |c: &str| format!("{c} = {c} + excluded.{c}");
    let sets = [
        sum("n"),
        fold("min", "util_min"),
        wavg("util_avg", false),
        fold("max", "util_max"),
        wavg("mem_avg", true),
        fold("max", "mem_max"),
        wavg("power_avg_mw", true),
        fold("max", "power_max_mw"),
        wavg("temp_avg_c", false),
        fold("max", "temp_max_c"),
        fold("max", "fan_max_pct"),
        fold("min", "sm_clock_min"),
        wavg("sm_clock_avg", true),
        fold("max", "sm_clock_max"),
        sum("throttle_n"),
        sum("throttle_thermal_n"),
        sum("throttle_power_n"),
        sum("throttle_hw_n"),
        sum("throttle_observed_n"),
        fold("max", "ecc_uncorr_max"),
        fold("max", "ecc_corr_max"),
        fold("max", "retired_pages_max"),
        fold("max", "remapped_rows_max"),
        fold("max", "bar1_used_max"),
        fold("max", "gtt_used_max"),
    ];
    format!(
        "ON CONFLICT(device_id, bucket_ms) DO UPDATE SET {}",
        sets.join(", ")
    )
}

/// Outcome of the open-time integrity probe.
enum Integrity {
    Ok,
    /// quick_check reported damage, or failed with a corruption-class error.
    Corrupt,
    /// The check could not run for a reason that says nothing about the contents.
    Unverifiable(StoreError),
}

/// True only for SQLite's two "the bytes are not a sound database" codes — the errors
/// that justify renaming a file aside. Permission, read-only, disk-full, I/O and busy
/// errors are conditions of the ENVIRONMENT, not the file, and never qualify.
fn is_corruption(e: &StoreError) -> bool {
    matches!(
        e,
        StoreError::Sqlite(err) if matches!(
            err.sqlite_error_code(),
            Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
        )
    )
}

fn placeholders(cols: &str) -> String {
    let n = cols.split(',').count();
    (1..=n)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(",")
}

/// Persistence failures. Per-metric absence is never one of these (it is `NULL` in the row);
/// an error here means the database itself is unusable.
#[derive(Debug)]
pub enum StoreError {
    /// Underlying SQLite/IO failure.
    Sqlite(rusqlite::Error),
    /// Could not resolve a data directory for `open_default`.
    NoDataDir,
    /// `export_to` refused to clobber an existing output file — a .gpvr someone may
    /// already have shared must never be silently replaced.
    OutputExists(PathBuf),
    /// A recording open found the database stamped with the OTHER data source. Writing
    /// would silently corrupt the product's core asset (mock rows in a real recording, or
    /// real rows hiding inside a simulation file), so it is refused before any row lands.
    /// `db_source` keeps the raw stored token so an unrecognized future value still names
    /// itself in the message instead of being mistaken for one of ours.
    DataSourceMismatch {
        path: PathBuf,
        db_source: String,
        session_source: DataSource,
    },
    /// A write open found the database stamped with a `PRAGMA user_version` GREATER than
    /// this build's [`SCHEMA_VERSION`] — it was written by a NEWER gpuviewer. Refused
    /// before any read-write connection exists: "migrating" a future schema (the
    /// `init_schema` down-stamp, the dedupe migration's DELETE, retention pruning) would
    /// silently corrupt history this build cannot understand — the one thing the product
    /// promises to keep. The file is left byte-for-byte untouched, and read-only opens
    /// are unaffected (refuse-to-WRITE is the contract).
    SchemaTooNew {
        path: PathBuf,
        /// The `user_version` the file is stamped with.
        db_version: u32,
        /// The newest version this build understands ([`SCHEMA_VERSION`]).
        supported: u32,
    },
    /// Another live instance already holds the database's exclusive instance lock. Letting
    /// a second writer in would double-count every rollup bucket and insert every narrated
    /// event twice (the audit's duplicate-narration blocker), so a write open is refused
    /// while the lock is held. The loser is expected to keep running live-only — this is
    /// "someone else is recording", not "the database is broken".
    Locked { path: PathBuf },
    /// The instance-lock sidecar could not be created or locked for a reason other than
    /// contention (permissions, an exotic filesystem without advisory locks). Refused
    /// rather than recorded unlocked: an unenforceable lock silently reopens the
    /// double-recording hole the lock exists to close.
    LockIo {
        lock_path: PathBuf,
        error: std::io::Error,
    },
    /// A filesystem step outside SQLite failed: creating the database's directory, or
    /// moving a corrupt file aside. Kept apart from [`StoreError::NoDataDir`] — that one
    /// blames the environment ("set $HOME"), a confidently wrong diagnosis for an
    /// uncreatable `--db /nonexistent/dir/x.db` with every variable set.
    Io {
        /// What was being done, e.g. "create the directory".
        what: &'static str,
        path: PathBuf,
        error: std::io::Error,
    },
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Sqlite(e) => write!(f, "sqlite: {e}"),
            StoreError::NoDataDir => {
                // Per-OS advice naming the variables this OS's resolution actually reads
                // (see `default_data_dir`) — telling a Windows user to set $XDG_DATA_HOME
                // would be a dead end.
                #[cfg(target_os = "windows")]
                {
                    write!(f, "no data directory (set %LOCALAPPDATA% or %USERPROFILE%)")
                }
                #[cfg(target_os = "macos")]
                {
                    write!(f, "no data directory (set $HOME)")
                }
                #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                {
                    write!(f, "no data directory (set $XDG_DATA_HOME or $HOME)")
                }
            }
            StoreError::OutputExists(p) => {
                write!(f, "refusing to overwrite existing file {}", p.display())
            }
            StoreError::DataSourceMismatch {
                path,
                db_source,
                session_source,
            } => write!(
                f,
                "refusing to record {session_source} data into {} — it contains {db_source} \
                 history (use --db elsewhere or --no-persist)",
                path.display()
            ),
            StoreError::SchemaTooNew {
                path,
                db_version,
                supported,
            } => write!(
                f,
                "refusing to open {} for recording — its schema is v{db_version}, written \
                 by a newer gpuviewer than this build (which understands up to \
                 v{supported}); upgrade gpuviewer, or use --db elsewhere / --no-persist \
                 (the file has not been modified)",
                path.display()
            ),
            StoreError::Locked { path } => write!(
                f,
                "another gpuviewer instance is already recording to {} (instance lock {} \
                 is held) — close it, or use --db elsewhere / --no-persist",
                path.display(),
                lock_path_for(path).display()
            ),
            StoreError::LockIo { lock_path, error } => write!(
                f,
                "cannot acquire the instance lock {}: {error}",
                lock_path.display()
            ),
            StoreError::Io { what, path, error } => {
                write!(f, "cannot {what} {}: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sqlite(e)
    }
}

/// The writer connection plus its file path. The `Recorder` owns one of these; the replay
/// view opens its own read-only connection via [`SqliteStore::open_readonly`].
#[derive(Debug)]
pub struct SqliteStore {
    conn: Connection,
    path: PathBuf,
    /// The exclusive instance lock on the `<db>.lock` sidecar, held for this write
    /// handle's whole lifetime so a second recording instance is refused for exactly as
    /// long as this one could write ([`StoreError::Locked`]). `None` on read-only
    /// connections and on export destinations (a fresh file no second instance can race
    /// for). Never touched after acquisition — closing the `File` (drop, or the process
    /// dying ANY way, including SIGKILL) is what releases the kernel lock.
    instance_lock: Option<File>,
}

/// A millisecond window bound as SQLite's signed integer. `as i64` wrapped anything past
/// `i64::MAX` negative, so an open-ended window (`u64::MAX`) matched nothing at all;
/// clamping keeps "until the end of time" meaning exactly that.
fn sql_ms(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

impl SqliteStore {
    /// Open (creating if absent) the history database at `path`.
    ///
    /// Corruption-tolerant: an existing file is `PRAGMA quick_check`-ed first; if that fails,
    /// or if opening/initializing it errors, the file is renamed aside to
    /// `<path>.corrupt-<unix_seconds>` (never deleted — a user may want to recover it) and a
    /// fresh database is created. The returned `bool` is `was_reset`: `true` iff such a
    /// recovery happened, so the caller can emit a `HistoryReset` event and stop the gap
    /// masquerading as device behavior.
    pub fn open(path: impl AsRef<Path>) -> Result<(Self, bool), StoreError> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                private::create_dir(parent).map_err(|error| StoreError::Io {
                    what: "create the directory",
                    path: parent.to_path_buf(),
                    error,
                })?;
            }
        }

        // Instance lock FIRST, before any look at the database itself (the audit's
        // duplicate-narration blocker: one writer per file, ever). The ordering is
        // load-bearing twice over: a lock refusal must return here, where it can never
        // reach the corruption machinery below — a database that is merely BUSY (another
        // instance recording) must not be quarantined as corrupt — and winning the lock
        // before `try_open_init` means two racing opens can never both initialize/write.
        let lock = Self::acquire_instance_lock(&path)?;

        // Forward-schema guard SECOND, still before any read-write connection exists: a
        // database stamped with a `user_version` from a NEWER gpuviewer must be refused
        // with the file byte-for-byte untouched. Like `Locked`, the refusal must return
        // here, where it can never reach the corruption machinery below — a future-schema
        // file is healthy, just newer; quarantining (or "migrating") it would BE the
        // history loss the guard exists to prevent.
        Self::check_schema_not_newer(&path)?;

        // Write-permission guard THIRD, for the same reason: SQLite opens an unwritable
        // file read-only without complaint and the WAL pragma then fails. Unwritable is
        // not corrupt — refuse up front with an error that names the file and the OS
        // cause, file untouched. (The corruption filter below would also refuse it; this
        // layer exists for the clear message.)
        let existed = path.exists();
        if existed {
            if let Err(error) = OpenOptions::new().write(true).open(&path) {
                if error.kind() == std::io::ErrorKind::PermissionDenied {
                    return Err(StoreError::Io {
                        what: "record into",
                        path,
                        error,
                    });
                }
            }
        }
        // Only a file that is PROVABLY corrupt reaches quarantine. Every other failure —
        // a read-only file or directory, a full disk, an I/O error, a busy lock — says
        // nothing about the file's contents, and renaming a healthy history aside on a
        // transient condition (then failing the fresh open on the same condition) is the
        // history loss this machinery exists to prevent. Those return the error: the
        // caller runs live-only with the reason on stderr, the file untouched.
        let corrupt = match Self::try_open_init(&path) {
            Ok(store) if !existed => Ok(store),
            Ok(store) => match store.integrity() {
                Integrity::Ok => Ok(store),
                Integrity::Corrupt => Err(None),
                Integrity::Unverifiable(e) => return Err(e),
            },
            // The second guard layer (inside `try_open_init`, for files the read-only
            // probe above could not read) passes its refusal through verbatim — never
            // quarantine a healthy, merely-newer database as corrupt.
            Err(e @ StoreError::SchemaTooNew { .. }) => return Err(e),
            Err(e) if existed && is_corruption(&e) => Err(Some(e)),
            Err(e) => return Err(e),
        };
        let (mut store, was_reset) = match corrupt {
            Ok(store) => (store, false),
            // Open succeeded but the integrity check failed, or open/init itself failed
            // with a corruption-class error: the existing file is unusable. Rename it
            // aside and start fresh.
            failed => {
                // Bind and drop the failed store BEFORE the rename: a `_` arm would keep
                // the scrutinee — an open SQLite connection — alive through the arm.
                // POSIX rename tolerates that, but SQLite's win32 VFS opens the file
                // without FILE_SHARE_DELETE, so on Windows the rename would hit a sharing
                // violation and corrupt-db RECOVERY would become a hard startup FAILURE.
                drop(failed);
                Self::quarantine(&path)?;
                (Self::try_open_init(&path)?, true)
            }
        };
        store.instance_lock = Some(lock);
        Ok((store, was_reset))
    }

    /// Open `path` for RECORDING as `source`, enforcing the data-source stamp: a fresh (or
    /// pre-marker) database is stamped with this session's source; one stamped with the
    /// OTHER source is refused ([`StoreError::DataSourceMismatch`]) before any row is
    /// written. Read paths ([`Self::open_readonly`]) never consult the stamp — replaying
    /// or reporting on mock history is fine (the UI labels it "(mock data)"), only
    /// co-mingling WRITES is forbidden.
    pub fn open_recording(
        path: impl AsRef<Path>,
        source: DataSource,
    ) -> Result<(Self, bool), StoreError> {
        let (store, was_reset) = Self::open(path)?;
        store.claim_data_source(source)?;
        Ok((store, was_reset))
    }

    /// Resolve the default history path and open it for recording. `mock=true` selects a
    /// SEPARATE file (`history-mock.db`) so simulated runs can NEVER contaminate the real
    /// recording — the demo and CI must not pollute a user's flight history. The same flag
    /// doubles as the data-source stamp: the default files are only ever opened with the
    /// mode their name encodes, so routing through [`Self::open_recording`] also
    /// retro-stamps pre-marker default databases correctly.
    pub fn open_default(mock: bool) -> Result<(Self, bool), StoreError> {
        let dir = default_data_dir()?;
        let (file, source) = if mock {
            ("history-mock.db", DataSource::Mock)
        } else {
            ("history.db", DataSource::Real)
        };
        Self::open_recording(dir.join(file), source)
    }

    /// A second, read-only connection to an existing database. WAL mode lets this reader run
    /// concurrently with the writer connection — the TUI replay view uses it while the
    /// collector keeps appending. Does not create or modify the file, and deliberately does
    /// NOT take the instance lock: only concurrent WRITERS double-record; `report`, `view`,
    /// and replay must keep working alongside a live recording instance.
    pub fn open_readonly(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        Self::open_readonly_waiting(path, 5000)
    }

    /// [`Self::open_readonly`] with a caller-chosen busy timeout: how long a query waits
    /// for a lock another program holds before failing with "database is locked". A GUI
    /// reading on its UI thread passes a short one — a foreign exclusive lock must cost
    /// it a brief stall and a clear error, never a frozen window.
    pub fn open_readonly_waiting(
        path: impl AsRef<Path>,
        busy_timeout_ms: u32,
    ) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        let conn = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.pragma_update(None, "busy_timeout", busy_timeout_ms)?;
        // A WAL database in a directory this reader cannot write (a read-only share, a
        // mounted image, someone else's folder) fails its first read with "attempt to
        // write a readonly database": WAL readers create the `-shm` index beside the
        // file. Nothing can be WRITING there either, so fall back to SQLite's
        // `immutable` open, which reads the file as-is without any index.
        let conn = match conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)) {
            Err(rusqlite::Error::SqliteFailure(f, _))
                if matches!(
                    f.code,
                    rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::CannotOpen
                ) =>
            {
                drop(conn);
                let conn = Connection::open_with_flags(
                    immutable_uri(&path),
                    OpenFlags::SQLITE_OPEN_READ_ONLY
                        | OpenFlags::SQLITE_OPEN_NO_MUTEX
                        | OpenFlags::SQLITE_OPEN_URI,
                )?;
                conn.pragma_update(None, "busy_timeout", busy_timeout_ms)?;
                conn
            }
            // Anything else (junk bytes, a missing file) surfaces at the caller's first
            // real query, exactly as before.
            _ => conn,
        };
        Ok(Self {
            conn,
            path,
            instance_lock: None,
        })
    }

    /// The file's `PRAGMA user_version` (its schema version; 0 for a pre-versioning file).
    /// Read-only safe — `gpuviewer doctor` reports it without migrating anything.
    pub fn schema_version(&self) -> Result<u32, StoreError> {
        let v: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;
        Ok(v.max(0) as u32)
    }

    /// The on-disk path of this store's database.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The database's data-source stamp, if it has one. `None` for a pre-marker file (or an
    /// unrecognized token). Works on read-only connections — a viewer may want to label
    /// what a file holds without ever claiming it.
    pub fn data_source(&self) -> Result<Option<DataSource>, StoreError> {
        // Decoded through `decode::text`: a hostile `.gpvr` can hold an INTEGER or BLOB
        // here, which is an unrecognized token (None), not a read error.
        let v: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'data_source'",
                [],
                |r| Ok(crate::decode::text(r, 0)),
            )
            .optional()?;
        Ok(v.flatten().as_deref().and_then(DataSource::parse))
    }

    // ---- open helpers ----

    fn try_open_init(path: &Path) -> Result<Self, StoreError> {
        // Owner-only BEFORE SQLite touches the file: SQLite creates `-wal`/`-shm` with the
        // main file's mode, so a 0600 db keeps its whole family private.
        private::secure_db_file(path);
        let conn = Connection::open(path)?;
        // Second forward-schema layer (the read-only probe in `open` is the first):
        // every route to a read-write connection re-checks BEFORE the pragmas and
        // `init_schema` run, because `init_schema` would re-stamp `user_version` DOWN
        // and run migrations against a shape this build has never seen. A no-op on the
        // fresh files `copy_window` and post-quarantine reopens create (version 0).
        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        Self::refuse_if_newer(path, user_version)?;
        let store = Self {
            conn,
            path: path.to_path_buf(),
            // No lock here: `open` slots the session lock in after the integrity check;
            // export destinations (`copy_window`) are fresh single-use files that need none.
            instance_lock: None,
        };
        store.init_pragmas()?;
        store.init_schema()?;
        Ok(store)
    }

    /// Acquire the exclusive per-database instance lock: a kernel advisory lock
    /// (`File::try_lock`, std-only, stable since Rust 1.89 — flock semantics on Linux) on
    /// the `<db>.lock` sidecar.
    ///
    /// WHY a kernel lock and not a pidfile: the lock dies with the process — a crash
    /// (panic, SIGKILL, OOM, power loss) releases it automatically, so a previous run can
    /// never wedge future ones. The sidecar file left on disk is inert; its existence means
    /// nothing (only the currently-held lock does), which is exactly the staleness bug
    /// pidfiles have and this design cannot.
    ///
    /// WHY a sidecar and not the database file itself: SQLite owns the db file's locking
    /// protocol (WAL readers and the writer coordinate through it); piling a foreign
    /// exclusive lock onto the same file could starve the concurrent read-only opens the
    /// product depends on.
    fn acquire_instance_lock(db_path: &Path) -> Result<File, StoreError> {
        let lock_path = lock_path_for(db_path);
        let mut opts = OpenOptions::new();
        opts.create(true)
            .write(true)
            // Explicitly no truncate: the file carries no data (the kernel lock state is
            // the whole mechanism), and truncating a sidecar another instance holds locked
            // would be pointless churn.
            .truncate(false);
        private::owner_only(&mut opts);
        let file = opts.open(&lock_path).map_err(|error| StoreError::LockIo {
            lock_path: lock_path.clone(),
            error,
        })?;
        match file.try_lock() {
            // Hold the handle: the lock lives exactly as long as this `File` (the store
            // keeps it for the session; drop or process death releases it).
            Ok(()) => {
                let env = std::env::var(RECORDER_ENV).ok();
                write_lock_holder(db_path, env.as_deref());
                Ok(file)
            }
            Err(TryLockError::WouldBlock) => Err(StoreError::Locked {
                path: db_path.to_path_buf(),
            }),
            Err(TryLockError::Error(error)) => Err(StoreError::LockIo { lock_path, error }),
        }
    }

    /// Forward-schema guard, first layer: probe `PRAGMA user_version` over a READ-ONLY
    /// connection so a refusal provably leaves the file byte-identical — no WAL
    /// checkpoint, no `-wal`/`-shm` creation, no pragma writes, and `init_schema` (the
    /// down-stamp + migrations) never runs.
    ///
    /// Best-effort on an unreadable file: if the probe cannot open or read the pragma,
    /// the verdict is left to the normal open path — `try_open_init` re-checks the
    /// version on its read-write connection, and `quick_check` decides corruption. The
    /// guard only ever REFUSES; it never rescues a file from the corruption machinery.
    fn check_schema_not_newer(path: &Path) -> Result<(), StoreError> {
        if !path.exists() {
            return Ok(());
        }
        let Ok(probe) = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            return Ok(());
        };
        match probe.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)) {
            Ok(v) => Self::refuse_if_newer(path, v),
            Err(_) => Ok(()),
        }
    }

    /// Shared verdict for both forward-schema layers: a `user_version` beyond
    /// [`SCHEMA_VERSION`] is refused; anything else (including a pre-versioning 0)
    /// proceeds to the normal migrate-forward path.
    fn refuse_if_newer(path: &Path, user_version: i64) -> Result<(), StoreError> {
        if user_version > SCHEMA_VERSION as i64 {
            return Err(StoreError::SchemaTooNew {
                path: path.to_path_buf(),
                // `user_version` is a signed 32-bit header field, so a value above
                // SCHEMA_VERSION is in (SCHEMA_VERSION+1)..=i32::MAX — the cast is
                // lossless everywhere this branch is reachable.
                db_version: user_version as u32,
                supported: SCHEMA_VERSION,
            });
        }
        Ok(())
    }

    fn init_pragmas(&self) -> Result<(), StoreError> {
        // WAL for concurrent reader; NORMAL is the WAL-recommended durability/speed balance
        // (a crash can lose the last transaction, never corrupt the file). busy_timeout so a
        // writer waiting on the reader's checkpoint blocks briefly instead of erroring.
        self.conn.pragma_update(None, "journal_mode", "WAL")?;
        self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        self.conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(())
    }

    /// Test seam (also used by the collector's tests in gpuviewer-tui): make every write
    /// on this connection fail (`PRAGMA query_only`) — the in-process stand-in for a full
    /// disk, so the degraded-recording paths are testable without filling one.
    #[doc(hidden)]
    pub fn set_query_only(&self, on: bool) -> Result<(), StoreError> {
        self.conn.pragma_update(None, "query_only", on)?;
        Ok(())
    }

    /// `PRAGMA quick_check` — the cheap integrity probe (skips the full index
    /// cross-check); a healthy database returns the single row "ok". A check that could
    /// not RUN (I/O error, lock, permissions) is not a verdict on the contents.
    fn integrity(&self) -> Integrity {
        match self
            .conn
            .query_row("PRAGMA quick_check", [], |r| r.get::<_, String>(0))
        {
            Ok(s) if s == "ok" => Integrity::Ok,
            Ok(_) => Integrity::Corrupt,
            Err(e) => {
                let e = StoreError::from(e);
                if is_corruption(&e) {
                    Integrity::Corrupt
                } else {
                    Integrity::Unverifiable(e)
                }
            }
        }
    }

    /// Move a corrupt/unreadable file aside, preserving it for manual recovery. Best-effort
    /// on the sidecar WAL/SHM files (they are regenerated on the fresh open).
    fn quarantine(path: &Path) -> Result<(), StoreError> {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut corrupt = path.as_os_str().to_os_string();
        corrupt.push(format!(".corrupt-{secs}"));
        std::fs::rename(path, &corrupt).map_err(|error| StoreError::Io {
            what: "move the unreadable database aside:",
            path: path.to_path_buf(),
            error,
        })?;
        for ext in ["-wal", "-shm"] {
            let mut side = path.as_os_str().to_os_string();
            side.push(ext);
            let _ = std::fs::remove_file(side);
        }
        Ok(())
    }

    fn init_schema(&self) -> Result<(), StoreError> {
        self.conn.execute_batch(SCHEMA_SQL)?;
        // Migrations run after the base tables exist and before the version stamps, so a
        // database is only ever stamped with a shape it actually has.
        self.migrate_event_dedupe()?;
        self.migrate_throttle_observed()?;
        self.migrate_process_cmdline()?;
        self.migrate_vendor_maxima()?;
        self.conn
            .pragma_update(None, "user_version", SCHEMA_VERSION)?;
        let now = now_ms_wall();
        // `schema_version` is REPLACED (it must describe the shape the file has NOW, which
        // the migration above may just have changed); `created_ms` stays `INSERT OR
        // IGNORE` so it remains pinned to first creation across reopens.
        self.conn.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('schema_version', ?1)",
            params![SCHEMA_VERSION.to_string()],
        )?;
        self.conn.execute(
            "INSERT OR IGNORE INTO meta(key, value) VALUES ('created_ms', ?1)",
            params![now.to_string()],
        )?;
        Ok(())
    }

    /// Schema v1 → v2: collapse any duplicate narrations already in the event log, then
    /// add the UNIQUE index that makes new ones impossible.
    ///
    /// Defense in depth behind the instance lock (the audit's duplicate-narration
    /// blocker): the lock stops two NEW binaries from co-recording, but a database that
    /// was already double-recorded by pre-lock binaries — or that a pre-lock binary keeps
    /// writing to alongside a new one — must still converge to one row per narration.
    /// "GPU0 began throttling" twice at the same second kills the trust thesis.
    ///
    /// Gated on the index's existence rather than `user_version`: idempotent, self-healing
    /// if a version stamp ever exists without the index, and a cheap no-op probe on every
    /// later open (no scan of `events`).
    ///
    /// The DELETE and CREATE INDEX share one transaction deliberately: a process dying
    /// between them would otherwise leave rows deleted WITHOUT the constraint gained —
    /// data loss with nothing to show for it. All-or-nothing means a crashed migration
    /// simply reruns whole on the next open.
    fn migrate_event_dedupe(&self) -> Result<(), StoreError> {
        let have_index: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = 'idx_events_dedupe'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if have_index.is_some() {
            return Ok(());
        }
        // Keep MIN(id) per (ts, device, kind, title) group: ids are append-ordered, so the
        // survivor is the original narration and the deleted rows are its echoes. Severity/
        // confidence/evidence are not in the key — a duplicated narration differing only
        // there is still the same line on screen twice, which is exactly the bug.
        self.conn.execute_batch(
            "BEGIN;
             DELETE FROM events WHERE id NOT IN (
                 SELECT MIN(id) FROM events GROUP BY ts_ms, device_id, kind, title
             );
             CREATE UNIQUE INDEX idx_events_dedupe ON events (ts_ms, device_id, kind, title);
             COMMIT;",
        )?;
        Ok(())
    }

    /// Schema v2 -> v3: add `throttle_observed_n` to both rollup tables.
    ///
    /// Before v3 a bucket could not say whether the throttle bitmask was readable, so
    /// `throttle_n == 0` meant both "not throttling" and "could not see" — and replay
    /// rendered the second as the first. The column separates them.
    ///
    /// Gated on the column's presence rather than `user_version`, matching
    /// [`Self::migrate_event_dedupe`]: idempotent, self-healing if a stamp ever exists
    /// without the column, and a cheap PRAGMA on every later open.
    ///
    /// ADD COLUMN is used deliberately instead of a table rebuild: it cannot fail on
    /// existing data (unlike a CREATE UNIQUE), it is O(1) in SQLite regardless of row
    /// count, and it preserves every existing row. `DEFAULT 0` leaves historical rows
    /// reading as "observability unknown", which is the honest answer for buckets folded
    /// by a binary that never tracked it — NOT "never throttled".
    fn migrate_throttle_observed(&self) -> Result<(), StoreError> {
        for table in ["samples_10s", "samples_1m"] {
            let have: Option<i64> = self
                .conn
                .query_row(
                    &format!(
                        "SELECT 1 FROM pragma_table_info('{table}') \
                         WHERE name = 'throttle_observed_n'"
                    ),
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            if have.is_none() {
                self.conn.execute_batch(&format!(
                    "ALTER TABLE {table} \
                     ADD COLUMN throttle_observed_n INTEGER NOT NULL DEFAULT 0"
                ))?;
            }
        }
        Ok(())
    }

    /// Schema v3 -> v4: add the nullable `processes_10s.cmdline` column. Same shape and
    /// rationale as [`Self::migrate_throttle_observed`]: gated on the column's presence,
    /// ADD COLUMN (cannot fail on existing data, O(1), keeps every row), and historical
    /// rows read NULL — "not captured", which is the truth for them.
    fn migrate_process_cmdline(&self) -> Result<(), StoreError> {
        let have: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM pragma_table_info('processes_10s') WHERE name = 'cmdline'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        if have.is_none() {
            self.conn
                .execute_batch("ALTER TABLE processes_10s ADD COLUMN cmdline TEXT")?;
        }
        Ok(())
    }

    /// Schema v4 -> v5: add the nullable vendor maxima ([`V5_SAMPLE_COLS`]) to both
    /// rollup tables. Same shape and rationale as [`Self::migrate_throttle_observed`]:
    /// gated on presence, ADD COLUMN only (cannot fail on existing data, O(1), keeps every
    /// row), and historical buckets read NULL — "not recorded", the truth for them. All
    /// six columns of a table land in one transaction, so a crash never leaves half of
    /// them (the read path keys on the first column standing for all).
    fn migrate_vendor_maxima(&self) -> Result<(), StoreError> {
        for table in ["samples_10s", "samples_1m"] {
            if has_column(&self.conn, "main", table, V5_SAMPLE_COLS[0]) {
                continue;
            }
            let adds: String = V5_SAMPLE_COLS
                .iter()
                .map(|c| format!("ALTER TABLE {table} ADD COLUMN {c} INTEGER;"))
                .collect();
            self.conn.execute_batch(&format!("BEGIN; {adds} COMMIT;"))?;
        }
        Ok(())
    }

    /// Verify (or establish) the `meta.data_source` stamp for a recording session.
    ///
    /// An absent stamp is claimed with the session's own source. One rule covers two cases:
    /// - A fresh database: trivially correct — this session is its first writer.
    /// - A pre-marker database (created before the stamp existed): we cannot know what it
    ///   holds. The default-path files are unambiguous by construction (`history.db` only
    ///   ever recorded real sessions; `history-mock.db`/`history-demo.db` only mock ones)
    ///   and are always opened with the matching mode, so the self-stamp is exact there.
    ///   An arbitrary `--db` file is unknowable — refusing it outright would brick every
    ///   database existing users already have, so the conservative rule is: behave exactly
    ///   as before this change for the adopting open, then enforce from the stamp onward.
    fn claim_data_source(&self, source: DataSource) -> Result<(), StoreError> {
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = 'data_source'",
                [],
                |r| r.get(0),
            )
            .optional()?;
        match existing {
            None => {
                self.conn.execute(
                    "INSERT OR IGNORE INTO meta(key, value) VALUES ('data_source', ?1)",
                    params![source.as_str()],
                )?;
                Ok(())
            }
            Some(s) if s == source.as_str() => Ok(()),
            Some(s) => Err(StoreError::DataSourceMismatch {
                path: self.path.clone(),
                db_source: s,
                session_source: source,
            }),
        }
    }

    // ---- writes (each batch is one transaction) ----

    /// Upsert a device's static identity. Re-registration refreshes name/vendor/mem.
    pub fn register_device(
        &self,
        device_id: &DeviceId,
        name: &str,
        vendor: Vendor,
        mem_total_bytes: Option<u64>,
    ) -> Result<(), StoreError> {
        self.conn.execute(
            "INSERT INTO devices(device_id, name, vendor, mem_total_bytes) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(device_id) DO UPDATE SET name=?2, vendor=?3, mem_total_bytes=?4",
            params![
                device_id.0,
                name,
                vendor_str(vendor),
                mem_total_bytes.map(|v| v as i64)
            ],
        )?;
        Ok(())
    }

    /// Batch-insert sample rollups into the given tier (one transaction). Re-inserting a
    /// bucket MERGES into the existing row (never duplicates it, never discards it): the
    /// two writes hold disjoint samples of the same bucket — a forced partial flush then
    /// the rest of the bucket, or two sessions sharing a bucket across a restart. See
    /// [`sample_merge_clause`].
    pub fn insert_sample_rollups(
        &mut self,
        tier: Tier,
        rows: &[SampleRollup],
    ) -> Result<(), StoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "INSERT INTO {} ({SAMPLE_COLS}) \
             VALUES ({}) {}",
            tier.samples_table(),
            placeholders(SAMPLE_COLS),
            sample_merge_clause()
        );
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(&sql)?;
            for r in rows {
                stmt.execute(params![
                    r.device_id.0,
                    r.bucket_ms as i64,
                    r.n as i64,
                    r.util_min,
                    r.util_avg,
                    r.util_max,
                    r.mem_avg.map(|v| v as i64),
                    r.mem_max.map(|v| v as i64),
                    r.power_avg_mw.map(|v| v as i64),
                    r.power_max_mw.map(|v| v as i64),
                    r.temp_avg_c,
                    r.temp_max_c,
                    r.fan_max_pct,
                    r.sm_clock_min.map(|v| v as i64),
                    r.sm_clock_avg.map(|v| v as i64),
                    r.sm_clock_max.map(|v| v as i64),
                    r.throttle_n as i64,
                    r.throttle_thermal_n as i64,
                    r.throttle_power_n as i64,
                    r.throttle_hw_n as i64,
                    r.throttle_observed_n as i64,
                    r.extra.ecc_uncorr_max.map(sql_u64),
                    r.extra.ecc_corr_max.map(sql_u64),
                    r.extra.retired_pages_max.map(sql_u64),
                    r.extra.remapped_rows_max.map(sql_u64),
                    r.extra.bar1_used_max.map(sql_u64),
                    r.extra.gtt_used_max.map(sql_u64),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Batch-insert process rollups (one transaction). 10s tier only — the long tail does not
    /// keep per-process detail.
    pub fn insert_process_rollups(&mut self, rows: &[ProcessRollup]) -> Result<(), StoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(&format!(
                "INSERT OR REPLACE INTO processes_10s ({PROC_COLS}) \
                 VALUES ({})",
                placeholders(PROC_COLS)
            ))?;
            for r in rows {
                stmt.execute(params![
                    r.device_id.0,
                    r.bucket_ms as i64,
                    r.pid as i64,
                    r.name,
                    kind_str(r.kind),
                    r.mem_max.map(|v| v as i64),
                    r.util_avg,
                    r.cpu_avg,
                    r.container,
                    r.cmdline,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Append events (one transaction). The `evidence` and reconstruction fields are stored
    /// as serde strings so [`SqliteStore::events_between`] can rebuild the exact `Event`.
    ///
    /// `INSERT OR IGNORE` against `idx_events_dedupe`: the same narration (same instant,
    /// device, kind, title) lands at most once no matter who replays it — a second writer
    /// the instance lock could not see (a pre-lock binary), a future double-feed bug,
    /// anything. Duplicate narration is the trust-killer the audit calls the
    /// duplicate-narration blocker, so the log itself refuses it.
    pub fn insert_events(&mut self, events: &[Event]) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(&format!(
                "INSERT OR IGNORE INTO events ({EVENT_COLS}) VALUES ({})",
                placeholders(EVENT_COLS)
            ))?;
            for e in events {
                stmt.execute(params![
                    e.ts_ms as i64,
                    e.device.0,
                    kind_to_str(e.kind),
                    severity_to_str(e.severity),
                    confidence_to_str(e.confidence),
                    e.title,
                    e.evidence,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    // ---- reads ----

    /// Sample rollups for one device in `[from_ms, to_ms]` at the given tier, oldest first.
    pub fn samples_between(
        &self,
        device: &DeviceId,
        from_ms: u64,
        to_ms: u64,
        tier: Tier,
    ) -> Result<Vec<SampleRollup>, StoreError> {
        let table = tier.samples_table();
        let sql = format!(
            "SELECT {} FROM {table} WHERE device_id = ?1 AND bucket_ms >= ?2 \
             AND bucket_ms <= ?3 ORDER BY bucket_ms ASC",
            sample_select_cols(&self.conn, "main", table)
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(
            params![device.0, sql_ms(from_ms), sql_ms(to_ms)],
            sample_rollup_from_row,
        )?;
        collect_valid(rows)
    }

    /// Events in `[from_ms, to_ms]`, oldest first. The stored kind/severity/confidence
    /// strings are parsed back through serde so the reconstructed `Event` is identical to the
    /// one inserted (a corrupt/unknown enum string drops that one row rather than failing the
    /// whole query — old recordings must still replay).
    pub fn events_between(&self, from_ms: u64, to_ms: u64) -> Result<Vec<Event>, StoreError> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {EVENT_COLS} FROM events \
             WHERE ts_ms >= ?1 AND ts_ms <= ?2 ORDER BY ts_ms ASC, id ASC"
        ))?;
        let rows = stmt.query_map(params![sql_ms(from_ms), sql_ms(to_ms)], |row| {
            use crate::decode::{text, ts_ms};
            Ok((
                ts_ms(row, 0),
                text(row, 1),
                text(row, 2),
                text(row, 3),
                text(row, 4),
                text(row, 5),
                text(row, 6),
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            // A row whose key or text columns are unusable (wrong storage class in a
            // hostile `.gpvr`) is skipped, like an unknown enum string below.
            let (
                Some(ts_ms),
                Some(device),
                Some(kind),
                Some(severity),
                Some(confidence),
                Some(title),
                evidence,
            ) = row?
            else {
                continue;
            };
            let evidence = evidence.unwrap_or_default();
            let (Some(kind), Some(severity), Some(confidence)) = (
                kind_from_str(&kind),
                severity_from_str(&severity),
                confidence_from_str(&confidence),
            ) else {
                continue;
            };
            out.push(Event {
                ts_ms,
                device: DeviceId(device),
                kind,
                severity,
                confidence,
                title,
                evidence,
            });
        }
        Ok(out)
    }

    /// Per-process rollups for the 10s bucket covering `at_ms`. If that exact bucket is empty,
    /// fall back to the nearest earlier bucket within 60s (a replay cursor between buckets
    /// should still show the processes that were attached just before it).
    pub fn processes_at(
        &self,
        device: &DeviceId,
        at_ms: u64,
    ) -> Result<Vec<ProcessRollup>, StoreError> {
        let bucket = at_ms - at_ms % Tier::TenSec.width_ms();
        // The newest bucket at or before `bucket` but no older than 60s — one query so we
        // pick the right bucket even when intervening buckets are missing.
        let floor = bucket.saturating_sub(60_000);
        let chosen: Option<i64> = self
            .conn
            .query_row(
                "SELECT MAX(bucket_ms) FROM processes_10s WHERE device_id = ?1 \
                 AND bucket_ms <= ?2 AND bucket_ms >= ?3",
                params![device.0, sql_ms(bucket), sql_ms(floor)],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        let Some(chosen) = chosen else {
            return Ok(Vec::new());
        };
        let cols = proc_select_cols(&self.conn, "main", true);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {cols} FROM processes_10s \
             WHERE device_id = ?1 AND bucket_ms = ?2 ORDER BY pid ASC"
        ))?;
        let rows = stmt.query_map(params![device.0, chosen], process_rollup_from_row)?;
        collect_valid(rows)
    }

    /// Every 10s rollup of ONE pid on one device in `[from_ms, to_ms]`, oldest first — the
    /// recorded lifetime the replay process-detail popup reads (sparklines, first/last
    /// recorded bucket). A recycled pid shows up as a separate run of buckets; splitting
    /// runs is the caller's job. Read-only; no schema change.
    pub fn process_buckets(
        &self,
        device: &DeviceId,
        pid: u32,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<Vec<ProcessRollup>, StoreError> {
        let cols = proc_select_cols(&self.conn, "main", true);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {cols} FROM processes_10s WHERE device_id = ?1 AND pid = ?2 \
             AND bucket_ms >= ?3 AND bucket_ms <= ?4 ORDER BY bucket_ms ASC"
        ))?;
        let rows = stmt.query_map(
            params![device.0, pid as i64, sql_ms(from_ms), sql_ms(to_ms)],
            process_rollup_from_row,
        )?;
        collect_valid(rows)
    }

    /// How many OTHER pids shared at least one 10s bucket with `pid` on `device` within
    /// `[from_ms, to_ms]` — the "(shared with N other processes)" qualifier on a replayed
    /// "device energy while it ran".
    pub fn coresident_pids(
        &self,
        device: &DeviceId,
        pid: u32,
        from_ms: u64,
        to_ms: u64,
    ) -> Result<usize, StoreError> {
        let n: i64 = self.conn.query_row(
            "SELECT COUNT(DISTINCT o.pid) FROM processes_10s s JOIN processes_10s o \
             ON o.device_id = s.device_id AND o.bucket_ms = s.bucket_ms \
             WHERE s.device_id = ?1 AND s.pid = ?2 AND o.pid != ?2 \
             AND s.bucket_ms >= ?3 AND s.bucket_ms <= ?4",
            params![device.0, pid as i64, sql_ms(from_ms), sql_ms(to_ms)],
            |r| r.get(0),
        )?;
        Ok(n as usize)
    }

    /// All registered devices, ordered by id for stable UI.
    pub fn devices(&self) -> Result<Vec<DeviceRow>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT device_id, name, vendor, mem_total_bytes FROM devices ORDER BY device_id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            use crate::decode::{bounded_u64, text, MAX_MEM_BYTES};
            Ok(text(row, 0).map(|id| DeviceRow {
                device_id: DeviceId(id),
                name: text(row, 1).unwrap_or_default(),
                vendor: vendor_from_str(&text(row, 2).unwrap_or_default()),
                mem_total_bytes: bounded_u64(row, 3, MAX_MEM_BYTES),
            }))
        })?;
        collect_valid(rows)
    }

    /// Newest event timestamp in the log, optionally restricted to one kind — the seek
    /// anchor for `gpuviewer demo` (the most recent throttle onset) and for the file
    /// viewer (a recording opens at its last event). `None` when no such event exists.
    pub fn latest_event_ms(&self, kind: Option<EventKind>) -> Result<Option<u64>, StoreError> {
        let ok = format!(
            "typeof(ts_ms) = 'integer' AND ts_ms >= 0 AND ts_ms <= {}",
            crate::decode::MAX_TS_MS
        );
        let v: Option<i64> = match kind {
            Some(k) => self.conn.query_row(
                &format!("SELECT MAX(ts_ms) FROM events WHERE kind = ?1 AND {ok}"),
                params![kind_to_str(k)],
                |r| Ok(crate::decode::int(r, 0)),
            )?,
            None => self.conn.query_row(
                &format!("SELECT MAX(ts_ms) FROM events WHERE {ok}"),
                [],
                |r| Ok(crate::decode::int(r, 0)),
            )?,
        };
        Ok(crate::decode::ts_from_i64(v))
    }

    /// Oldest bucket across both sample tiers, or `None` if no samples are stored. Defines the
    /// left edge of the replay timeline.
    pub fn earliest_bucket_ms(&self) -> Result<Option<u64>, StoreError> {
        self.bucket_extreme("MIN")
    }

    /// Newest bucket across both sample tiers, or `None` if empty.
    pub fn latest_bucket_ms(&self) -> Result<Option<u64>, StoreError> {
        self.bucket_extreme("MAX")
    }

    fn bucket_extreme(&self, agg: &str) -> Result<Option<u64>, StoreError> {
        // Combine the per-tier extreme; MIN-of-MINs / MAX-of-MAXs is correct for both aggs.
        // Only integer buckets inside the plausible clock range count: a hostile `.gpvr`
        // with one negative or far-future (or TEXT) `bucket_ms` must not stretch the
        // replay window into a span whose start lies after its end.
        let sql = format!(
            "SELECT {agg}(b) FROM (SELECT {agg}(bucket_ms) AS b FROM samples_10s {ok} \
             UNION ALL SELECT {agg}(bucket_ms) AS b FROM samples_1m {ok})",
            ok = format_args!(
                "WHERE typeof(bucket_ms) = 'integer' AND bucket_ms >= 0 AND bucket_ms <= {}",
                crate::decode::MAX_TS_MS
            ),
        );
        let v: Option<i64> = self
            .conn
            .query_row(&sql, [], |r| Ok(crate::decode::int(r, 0)))?;
        Ok(crate::decode::ts_from_i64(v))
    }

    /// Drop history past its retention window: 10s samples and per-process rows older than
    /// `RETAIN_10S_MS`, 1m samples and events older than their longer windows. `now_ms` is
    /// passed in (not read from the clock) so the caller can prune relative to the newest
    /// sample it has seen — and so tests are deterministic.
    pub fn prune(&mut self, now_ms: u64) -> Result<(), StoreError> {
        let cut_10s = now_ms.saturating_sub(RETAIN_10S_MS) as i64;
        let cut_1m = now_ms.saturating_sub(RETAIN_1M_MS) as i64;
        let cut_events = now_ms.saturating_sub(RETAIN_EVENTS_MS) as i64;
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM samples_10s WHERE bucket_ms < ?1",
            params![cut_10s],
        )?;
        tx.execute(
            "DELETE FROM processes_10s WHERE bucket_ms < ?1",
            params![cut_10s],
        )?;
        tx.execute(
            "DELETE FROM samples_1m WHERE bucket_ms < ?1",
            params![cut_1m],
        )?;
        tx.execute("DELETE FROM events WHERE ts_ms < ?1", params![cut_events])?;
        tx.commit()?;
        Ok(())
    }

    // ---- export (.gpvr incident files) ----

    /// Copy the `[from_ms, to_ms]` window into a fresh standalone database at `out_path` —
    /// the shareable incident file (`.gpvr`). `meta` and `devices` travel whole (identity
    /// and provenance ride with the data); the sample/process/event tables are restricted
    /// to the window. Implemented as ATTACH + `INSERT..SELECT` in one transaction on a NEW
    /// writer connection, with THIS store's file attached `mode=ro` — the export can never
    /// modify the recording it reads, and no row round-trips through Rust.
    ///
    /// Refuses to overwrite an existing `out_path` ([`StoreError::OutputExists`]); a failed
    /// export removes its half-written file so a retry is not blocked by that refusal.
    ///
    /// `keep_cmdline: false` (the CLI default) writes the process rows with `cmdline`
    /// NULL. Capture redacts secret-looking argument values, but a shareable file must not
    /// rely on a heuristic: someone's `--model /home/alice/clients/acme/…` is nobody
    /// else's business either. Opting in is explicit (`export --keep-cmdline`).
    pub fn export_to(
        &self,
        out_path: impl AsRef<Path>,
        from_ms: u64,
        to_ms: u64,
        keep_cmdline: bool,
    ) -> Result<ExportCounts, StoreError> {
        let out_path = out_path.as_ref();
        if out_path.exists() {
            return Err(StoreError::OutputExists(out_path.to_path_buf()));
        }
        let result = self.copy_window(out_path, from_ms, to_ms, keep_cmdline);
        if result.is_err() {
            let _ = std::fs::remove_file(out_path);
            for ext in ["-wal", "-shm"] {
                let mut side = out_path.as_os_str().to_os_string();
                side.push(ext);
                let _ = std::fs::remove_file(side);
            }
        }
        result
    }

    fn copy_window(
        &self,
        out_path: &Path,
        from_ms: u64,
        to_ms: u64,
        keep_cmdline: bool,
    ) -> Result<ExportCounts, StoreError> {
        let mut dest = Self::try_open_init(out_path)?;
        // ATTACH cannot run inside a transaction, so bind the source first. `mode=ro` is
        // load-bearing: the recording stays untouchable even though this connection writes.
        dest.conn.execute(
            "ATTACH DATABASE ?1 AS src",
            params![format!("file:{}?mode=ro", uri_path(&self.path))],
        )?;
        let (from, to) = (sql_ms(from_ms), sql_ms(to_ms));
        let proc_cols = proc_select_cols(&dest.conn, "src", keep_cmdline);
        let tx = dest.conn.transaction()?;
        // Source meta wins over the fresh file's own stamps: created_ms etc. describe the
        // recording, not the export. The window is stamped alongside so the file says what
        // slice it claims to hold.
        tx.execute(
            "INSERT OR REPLACE INTO meta SELECT key, value FROM src.meta",
            [],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) \
             VALUES ('export_from_ms', ?1), ('export_to_ms', ?2)",
            params![from.to_string(), to.to_string()],
        )?;
        let devices = tx.execute(
            "INSERT INTO devices (device_id, name, vendor, mem_total_bytes) \
             SELECT device_id, name, vendor, mem_total_bytes \
             FROM src.devices",
            [],
        )?;
        // Every copy names its destination columns. A positional `INSERT INTO t SELECT …`
        // silently depends on the destination's physical column order, and the
        // migration-added columns sit in different places in a fresh file (SCHEMA_SQL) and
        // in a migrated one (ALTER TABLE appends): the positional form shipped in 0.1/0.2.0
        // and scrambled four throttle counters in every export — `throttle_observed_n`
        // landed in `throttle_hw_n`, so a replayed file read "hw slowdown" or "throttle
        // n/a" where the recording said "observed, quiet".
        // A source older than this build lacks the migration-added columns: copy them as
        // "not recorded" (sample_select_cols) rather than failing the export.
        let src_10s = sample_select_cols(&tx, "src", "samples_10s");
        let src_1m = sample_select_cols(&tx, "src", "samples_1m");
        let samples_10s = tx.execute(
            &format!(
                "INSERT INTO samples_10s ({SAMPLE_COLS}) SELECT {src_10s} FROM src.samples_10s \
                 WHERE bucket_ms >= ?1 AND bucket_ms <= ?2"
            ),
            params![from, to],
        )?;
        let samples_1m = tx.execute(
            &format!(
                "INSERT INTO samples_1m ({SAMPLE_COLS}) SELECT {src_1m} FROM src.samples_1m \
                 WHERE bucket_ms >= ?1 AND bucket_ms <= ?2"
            ),
            params![from, to],
        )?;
        let processes_10s = tx.execute(
            &format!(
                "INSERT INTO processes_10s ({PROC_COLS}) SELECT {proc_cols} FROM src.processes_10s \
                 WHERE bucket_ms >= ?1 AND bucket_ms <= ?2"
            ),
            params![from, to],
        )?;
        // Fresh autoincrement ids in the copy; ORDER BY preserves the source's intra-tick
        // event order so `events_between` reads the export in the original sequence.
        // OR IGNORE because the source is opened read-only and may predate the dedupe
        // migration (a pre-v2 file can still hold duplicate narrations): the export must
        // collapse them against the fresh file's unique index, not abort on them.
        let events = tx.execute(
            &format!(
                "INSERT OR IGNORE INTO events ({EVENT_COLS}) SELECT {EVENT_COLS} \
                 FROM src.events \
                 WHERE ts_ms >= ?1 AND ts_ms <= ?2 ORDER BY ts_ms ASC, id ASC"
            ),
            params![from, to],
        )?;
        tx.commit()?;
        Ok(ExportCounts {
            devices: devices as u64,
            samples_10s: samples_10s as u64,
            samples_1m: samples_1m as u64,
            processes_10s: processes_10s as u64,
            events: events as u64,
        })
    }
}

// ---- row decoders ----

/// Decode one `samples_*` row through the checked decoders (`decode.rs`). `Ok(None)` skips
/// a row whose key (device id, bucket, frame count) is unusable; an implausible metric reads
/// as `None`. Never an `Err` for a bad VALUE — one hostile row must not blank the window.
fn sample_rollup_from_row(row: &rusqlite::Row) -> rusqlite::Result<Option<SampleRollup>> {
    use crate::decode::*;
    let (Some(device), Some(bucket_ms), Some(n)) = (text(row, 0), ts_ms(row, 1), count(row, 2))
    else {
        return Ok(None);
    };
    let util = |i| bounded_f32(row, i, 0.0, MAX_UTIL_PCT);
    let mem = |i| bounded_u64(row, i, MAX_MEM_BYTES);
    let power = |i| bounded_u32(row, i, MAX_POWER_MW);
    let temp = |i| bounded_f32(row, i, MIN_TEMP_C, MAX_TEMP_C);
    let clock = |i| bounded_u32(row, i, MAX_CLOCK_MHZ);
    // The throttle tallies are one unit: if ANY is unreadable none can be trusted, and
    // all-zero with `throttle_observed_n == 0` is exactly how the schema spells "unknown".
    let throttle = match (
        count(row, 16),
        count(row, 17),
        count(row, 18),
        count(row, 19),
        count(row, 20),
    ) {
        (Some(a), Some(b), Some(c), Some(d), Some(e)) => (a, b, c, d, e),
        _ => (0, 0, 0, 0, 0),
    };
    Ok(Some(SampleRollup {
        device_id: DeviceId(device),
        bucket_ms,
        n,
        util_min: util(3),
        util_avg: util(4),
        util_max: util(5),
        mem_avg: mem(6),
        mem_max: mem(7),
        power_avg_mw: power(8),
        power_max_mw: power(9),
        temp_avg_c: temp(10),
        temp_max_c: temp(11),
        fan_max_pct: bounded_f32(row, 12, 0.0, MAX_FAN_PCT),
        sm_clock_min: clock(13),
        sm_clock_avg: clock(14),
        sm_clock_max: clock(15),
        throttle_n: throttle.0,
        throttle_thermal_n: throttle.1,
        throttle_power_n: throttle.2,
        throttle_hw_n: throttle.3,
        throttle_observed_n: throttle.4,
        extra: SampleExtras {
            ecc_uncorr_max: bounded_u64(row, 21, MAX_COUNTER),
            ecc_corr_max: bounded_u64(row, 22, MAX_COUNTER),
            retired_pages_max: bounded_u64(row, 23, MAX_COUNTER),
            remapped_rows_max: bounded_u64(row, 24, MAX_COUNTER),
            bar1_used_max: bounded_u64(row, 25, MAX_MEM_BYTES),
            gtt_used_max: bounded_u64(row, 26, MAX_MEM_BYTES),
        },
    }))
}

/// A u64 reading as SQLite's i64, clamped rather than wrapped (`as` turned `u64::MAX`
/// negative — see [`sql_ms`]).
fn sql_u64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Decode one `processes_10s` row; same contract as [`sample_rollup_from_row`].
fn process_rollup_from_row(row: &rusqlite::Row) -> rusqlite::Result<Option<ProcessRollup>> {
    use crate::decode::*;
    let (Some(device), Some(bucket_ms), Some(pid)) = (
        text(row, 0),
        ts_ms(row, 1),
        bounded_u32(row, 2, u64::from(u32::MAX)),
    ) else {
        return Ok(None);
    };
    Ok(Some(ProcessRollup {
        device_id: DeviceId(device),
        bucket_ms,
        pid,
        name: text(row, 3).unwrap_or_default(),
        kind: kind_from_proc_str(&text(row, 4).unwrap_or_default()),
        mem_max: bounded_u64(row, 5, MAX_MEM_BYTES),
        util_avg: bounded_f32(row, 6, 0.0, MAX_UTIL_PCT),
        cpu_avg: bounded_f32(row, 7, 0.0, MAX_CPU_PCT),
        container: text(row, 8),
        cmdline: text(row, 9),
    }))
}

/// Run a row-decoding query, dropping the rows the decoder refused.
fn collect_valid<T>(
    rows: impl Iterator<Item = rusqlite::Result<Option<T>>>,
) -> Result<Vec<T>, StoreError> {
    let mut out = Vec::new();
    for r in rows {
        if let Some(v) = r? {
            out.push(v);
        }
    }
    Ok(out)
}

// ---- enum <-> string helpers ----
//
// Events round-trip through serde (the NDJSON contract is the source of truth for those
// spellings, so the stored strings match the wire format). Vendor/ProcessKind use the same
// serde spellings for consistency.

fn serde_str<T: serde::Serialize>(v: &T) -> String {
    // These enums serialize to a bare JSON string (`"lowercase"`); strip the quotes so the
    // column holds the plain token. Infallible for these `#[serde(rename_all)]` C-like enums.
    serde_json::to_string(v)
        .ok()
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_default()
}

fn serde_parse<T: for<'de> serde::Deserialize<'de>>(s: &str) -> Option<T> {
    serde_json::from_str(&format!("\"{s}\"")).ok()
}

fn kind_to_str(k: EventKind) -> String {
    serde_str(&k)
}
fn kind_from_str(s: &str) -> Option<EventKind> {
    serde_parse(s)
}
fn severity_to_str(s: Severity) -> String {
    serde_str(&s)
}
fn severity_from_str(s: &str) -> Option<Severity> {
    serde_parse(s)
}
fn confidence_to_str(c: Confidence) -> String {
    serde_str(&c)
}
fn confidence_from_str(s: &str) -> Option<Confidence> {
    serde_parse(s)
}
fn vendor_str(v: Vendor) -> String {
    serde_str(&v)
}
fn vendor_from_str(s: &str) -> Vendor {
    serde_parse(s).unwrap_or(Vendor::Unknown)
}
fn kind_str(k: ProcessKind) -> String {
    serde_str(&k)
}
fn kind_from_proc_str(s: &str) -> ProcessKind {
    serde_parse(s).unwrap_or(ProcessKind::Unknown)
}

/// Count active throttle reasons across an aggregate — exposed for the `Recorder` so the
/// per-reason bucket counters live in one place.
pub fn throttle_flags(t: &ThrottleReasons) -> (bool, bool, bool, bool) {
    (t.any(), t.thermal, t.power_cap, t.hw_slowdown)
}

/// The instance-lock sidecar path: `<db>.lock` next to the database, following the
/// `-wal`/`-shm` sidecar convention so it is obviously associated with its file.
fn lock_path_for(db_path: &Path) -> PathBuf {
    let mut p = db_path.as_os_str().to_os_string();
    p.push(".lock");
    PathBuf::from(p)
}

/// `file:` URI for `path` with `immutable=1` (see [`SqliteStore::open_readonly`]). Every
/// byte outside the URI-safe set is percent-encoded, so spaces, `%`, `?` and `#` in a
/// file name stay part of the path instead of becoming query or fragment syntax.
fn immutable_uri(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy();
    #[cfg(windows)]
    let (prefix, s) = ("file:///", s.replace('\\', "/"));
    #[cfg(not(windows))]
    let prefix = "file:";
    let mut uri = String::from(prefix);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/:".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri.push_str("?immutable=1");
    uri
}

/// The environment variable a supervising process sets on the recorder it starts, so
/// the lock holder note ([`lock_holder`]) names it. `gpuviewer-tray` sets it to
/// [`TRAY_RECORDER`] on its `gpuviewer --json` child.
pub const RECORDER_ENV: &str = "GPUVIEWER_RECORDER";
/// The holder label of a recorder supervised by gpuviewer-tray.
pub const TRAY_RECORDER: &str = "gpuviewer-tray";

/// The holder-note sidecar: `<db>.lock.holder`. A SEPARATE file from `<db>.lock`
/// because Windows' `LockFileEx` locks the whole byte range of the lock file, so a
/// second process could not even read a note written inside it.
fn holder_path_for(db_path: &Path) -> PathBuf {
    let mut p = lock_path_for(db_path).into_os_string();
    p.push(".holder");
    PathBuf::from(p)
}

/// A holder label is a short program name: `[A-Za-z0-9._-]`, at most 40 chars.
fn sane_label(s: &str) -> Option<&str> {
    let s = s.trim();
    (!s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
    .then_some(s)
}

/// Written right after the instance lock is won: who records into this file
/// (`$GPUVIEWER_RECORDER`, else "gpuviewer") and its pid. Best-effort — the note only
/// improves the lock loser's message; the kernel lock remains the whole mechanism.
pub(crate) fn write_lock_holder(db_path: &Path, label: Option<&str>) {
    use std::io::Write;
    let label = label.and_then(sane_label).unwrap_or("gpuviewer");
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    private::owner_only(&mut opts);
    if let Ok(mut f) = opts.open(holder_path_for(db_path)) {
        let _ = write!(f, "{label}\npid {}\n", std::process::id());
    }
}

/// Owner-only permissions for everything a recording writes (CLAUDE.md security rules).
///
/// The history db holds every process name, user, container id and (redacted) command
/// line seen on the GPU. It was created 0644 under a 0755 data dir, so any local user
/// could read another user's GPU history wherever home directories are traversable. On
/// Unix the data dir is now created 0700 and the db, its `-wal`/`-shm`, the lock and
/// holder sidecars, and `.gpvr` exports 0600; an existing gpuviewer data dir and existing
/// db files are tightened on the next write open. Windows needs nothing here: per-user
/// `%LOCALAPPDATA%` already carries an owner-only ACL.
mod private {
    use std::fs::OpenOptions;
    use std::path::Path;

    /// `create_dir_all`, with the LAST component created owner-only. The gpuviewer data
    /// dir itself (the default history location) is also tightened when it already exists
    /// — a user-chosen `--db` directory is created private but never re-permissioned.
    pub(super) fn create_dir(dir: &Path) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
            if !dir.exists() {
                if let Some(up) = dir.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(up)?;
                }
                match std::fs::DirBuilder::new().mode(0o700).create(dir) {
                    Ok(()) => return Ok(()),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e),
                }
            }
            let is_default = super::default_data_dir().ok().as_deref() == Some(dir);
            if is_default {
                if let Ok(m) = std::fs::metadata(dir) {
                    let mode = m.permissions().mode();
                    if mode & 0o077 != 0 {
                        let _ = std::fs::set_permissions(
                            dir,
                            std::fs::Permissions::from_mode(mode & 0o700),
                        );
                    }
                }
            }
            if dir.is_dir() {
                Ok(())
            } else {
                std::fs::create_dir_all(dir)
            }
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(dir)
        }
    }

    /// New files opened through `opts` are created 0600.
    pub(super) fn owner_only(opts: &mut OpenOptions) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = opts;
    }

    /// Make the db file (pre-creating it empty — SQLite reads a zero-length file as an
    /// empty database) and any existing `-wal`/`-shm` owner-only. Best effort: a file we
    /// do not own cannot be re-permissioned, and the open then proceeds as before.
    pub(super) fn secure_db_file(path: &Path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if !path.exists() {
                let mut o = OpenOptions::new();
                o.write(true).create_new(true);
                owner_only(&mut o);
                let _ = o.open(path);
            }
            let mut family = vec![path.to_path_buf()];
            for ext in ["-wal", "-shm"] {
                let mut p = path.as_os_str().to_os_string();
                p.push(ext);
                family.push(p.into());
            }
            for f in family {
                if let Ok(m) = std::fs::symlink_metadata(&f) {
                    let mode = m.permissions().mode();
                    if m.is_file() && mode & 0o077 != 0 {
                        let _ = std::fs::set_permissions(
                            &f,
                            std::fs::Permissions::from_mode(mode & 0o600),
                        );
                    }
                }
            }
        }
        #[cfg(not(unix))]
        let _ = path;
    }
}

/// Who holds the recording lock on `db_path`, per the note its holder wrote when it won
/// the lock. Meaningful only right after a [`StoreError::Locked`] (the note of a holder
/// that has since exited is stale by construction); `None` when there is no readable,
/// well-formed note.
pub fn lock_holder(db_path: &Path) -> Option<String> {
    let note = std::fs::read_to_string(holder_path_for(db_path)).ok()?;
    sane_label(note.lines().next()?).map(str::to_string)
}

/// Percent-encode a filesystem path for a `file:` SQLite URI: `%`, `?`, and `#` would
/// otherwise read as URI syntax. SQLite percent-decodes the path, so this is lossless.
fn uri_path(p: &Path) -> String {
    p.to_string_lossy()
        .replace('%', "%25")
        .replace('?', "%3F")
        .replace('#', "%23")
}

fn now_ms_wall() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Default per-OS data dir, creating nothing here (the caller's `open` makes the dir):
/// Linux `$XDG_DATA_HOME/gpuviewer` (else `~/.local/share/gpuviewer`), Windows
/// `%LOCALAPPDATA%\gpuviewer`, macOS `~/Library/Application Support/gpuviewer`.
///
/// Resolved from ENVIRONMENT VARIABLES on every OS — deliberately not the Windows Known
/// Folder API: child processes must be able to redirect it via env, which the hermetic
/// test pattern (and `--db`-less CI runs) depends on. The trade-off (ignoring
/// registry-redirected/roaming AppData) is acceptable for a CLI tool and is the reason
/// the `dirs`/`directories` crates were rejected (SHGetKnownFolderPath cannot be
/// redirected per-process; their path shapes also differ from ours on Windows AND macOS).
/// Empty values count as unset throughout: an empty override would silently root the
/// history under the current directory.
pub fn default_data_dir() -> Result<PathBuf, StoreError> {
    #[cfg(target_os = "windows")]
    {
        // %LOCALAPPDATA% is set for every interactive logon (and on GitHub runners) but
        // can be absent under service accounts — hence the %USERPROFILE% fallback.
        if let Some(v) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(v).join("gpuviewer"));
        }
        if let Some(v) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(v)
                .join("AppData")
                .join("Local")
                .join("gpuviewer"));
        }
        Err(StoreError::NoDataDir)
    }
    #[cfg(target_os = "macos")]
    {
        // XDG is deliberately NOT consulted on macOS: native tools put per-user data in
        // Application Support, and a half-XDG layout would scatter the history.
        if let Some(v) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(v).join("Library/Application Support/gpuviewer"));
        }
        Err(StoreError::NoDataDir)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        // BYTE-IDENTICAL to the shipped v1 chain — existing users' history.db must not move.
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(xdg).join("gpuviewer"));
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Ok(PathBuf::from(home).join(".local/share/gpuviewer"));
        }
        Err(StoreError::NoDataDir)
    }
}

const SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT
);
CREATE TABLE IF NOT EXISTS devices (
    device_id       TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    vendor          TEXT NOT NULL,
    mem_total_bytes INTEGER
);
CREATE TABLE IF NOT EXISTS samples_10s (
    device_id          TEXT NOT NULL,
    bucket_ms          INTEGER NOT NULL,
    n                  INTEGER NOT NULL,
    util_min           REAL,
    util_avg           REAL,
    util_max           REAL,
    mem_avg            INTEGER,
    mem_max            INTEGER,
    power_avg_mw       INTEGER,
    power_max_mw       INTEGER,
    temp_avg_c         REAL,
    temp_max_c         REAL,
    fan_max_pct        REAL,
    sm_clock_min       INTEGER,
    sm_clock_avg       INTEGER,
    sm_clock_max       INTEGER,
    throttle_n         INTEGER NOT NULL DEFAULT 0,
    throttle_observed_n INTEGER NOT NULL DEFAULT 0,
    throttle_thermal_n INTEGER NOT NULL DEFAULT 0,
    throttle_power_n   INTEGER NOT NULL DEFAULT 0,
    throttle_hw_n      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (device_id, bucket_ms)
);
CREATE TABLE IF NOT EXISTS samples_1m (
    device_id          TEXT NOT NULL,
    bucket_ms          INTEGER NOT NULL,
    n                  INTEGER NOT NULL,
    util_min           REAL,
    util_avg           REAL,
    util_max           REAL,
    mem_avg            INTEGER,
    mem_max            INTEGER,
    power_avg_mw       INTEGER,
    power_max_mw       INTEGER,
    temp_avg_c         REAL,
    temp_max_c         REAL,
    fan_max_pct        REAL,
    sm_clock_min       INTEGER,
    sm_clock_avg       INTEGER,
    sm_clock_max       INTEGER,
    throttle_n         INTEGER NOT NULL DEFAULT 0,
    throttle_observed_n INTEGER NOT NULL DEFAULT 0,
    throttle_thermal_n INTEGER NOT NULL DEFAULT 0,
    throttle_power_n   INTEGER NOT NULL DEFAULT 0,
    throttle_hw_n      INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (device_id, bucket_ms)
);
CREATE TABLE IF NOT EXISTS processes_10s (
    device_id TEXT NOT NULL,
    bucket_ms INTEGER NOT NULL,
    pid       INTEGER NOT NULL,
    name      TEXT NOT NULL,
    kind      TEXT NOT NULL,
    mem_max   INTEGER,
    util_avg  REAL,
    cpu_avg   REAL,
    container TEXT,
    PRIMARY KEY (device_id, bucket_ms, pid)
);
CREATE TABLE IF NOT EXISTS events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    ts_ms      INTEGER NOT NULL,
    device_id  TEXT NOT NULL,
    kind       TEXT NOT NULL,
    severity   TEXT NOT NULL,
    confidence TEXT NOT NULL,
    title      TEXT NOT NULL,
    evidence   TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events (ts_ms);
";
// NOTE: the UNIQUE dedupe index on events (idx_events_dedupe) is deliberately NOT in
// SCHEMA_SQL. Creating it here would fail on a pre-v2 database that already holds
// duplicate narrations — and a failed init reads as corruption to `open`, which would
// quarantine a perfectly healthy file. `migrate_event_dedupe` (which collapses the
// duplicates first, in the same transaction) is the only place that creates it.

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    /// A unique, non-existent scratch db path (same convention as the store tests in
    /// lib.rs: pid + counter under the temp dir); removed — with WAL/SHM/lock/corrupt
    /// siblings — by Drop so a failing test still tidies up.
    /// Security: a recording and everything around it is owner-only on Unix — the data
    /// dir 0700, the db, `-wal`, `-shm`, lock and holder sidecars, and an export 0600 —
    /// and a pre-existing world-readable db is tightened on the next write open.
    #[cfg(unix)]
    #[test]
    fn recording_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let root = std::env::temp_dir().join(format!(
            "gpv-perm-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let dir = root.join("data");
        let db = dir.join("history.db");
        {
            let (store, _) = SqliteStore::open(&db).unwrap();
            store
                .register_device(&DeviceId("d".into()), "GPU", Vendor::Nvidia, None)
                .unwrap();
            assert_eq!(mode(&dir), 0o700, "data dir");
            for ext in ["", "-wal", "-shm", ".lock"] {
                let mut p = db.as_os_str().to_os_string();
                p.push(ext);
                let p = PathBuf::from(p);
                if p.exists() {
                    assert_eq!(mode(&p), 0o600, "{}", p.display());
                } else {
                    assert!(ext == "-wal" || ext == "-shm", "{} missing", p.display());
                }
            }
            assert_eq!(mode(&holder_path_for(&db)), 0o600, "holder note");
            let out = root.join("x.gpvr");
            store.export_to(&out, 0, u64::MAX, false).unwrap();
            assert_eq!(mode(&out), 0o600, "export");
        }
        // An older build's 0644 db is tightened on the next write open.
        std::fs::set_permissions(&db, std::fs::Permissions::from_mode(0o644)).unwrap();
        drop(SqliteStore::open(&db).unwrap());
        assert_eq!(mode(&db), 0o600, "existing db tightened");
        let _ = std::fs::remove_dir_all(&root);
    }

    struct Scratch {
        path: PathBuf,
    }

    impl Scratch {
        fn new() -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!("gpuviewer-store-test-{}-{}.db", std::process::id(), n);
            Scratch {
                path: std::env::temp_dir().join(name),
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            for ext in ["-wal", "-shm", ".lock"] {
                let mut p = self.path.as_os_str().to_os_string();
                p.push(ext);
                let _ = std::fs::remove_file(p);
            }
            if let (Some(dir), Some(stem)) = (
                self.path.parent(),
                self.path.file_name().and_then(|s| s.to_str()),
            ) {
                if let Ok(rd) = std::fs::read_dir(dir) {
                    for e in rd.flatten() {
                        if let Some(n) = e.file_name().to_str() {
                            if n.starts_with(&format!("{stem}.corrupt-")) {
                                let _ = std::fs::remove_file(e.path());
                            }
                        }
                    }
                }
            }
        }
    }

    /// Stamp the database with a `user_version` exactly as a newer gpuviewer would leave
    /// it, via a raw connection (no store code paths). Closing the connection checkpoints
    /// the WAL, so the stamp lands in the main file before any snapshot is taken.
    fn bump_user_version(path: &Path, v: u32) {
        let conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "user_version", v).unwrap();
    }

    /// Read `user_version` without store code, read-only.
    fn raw_user_version(path: &Path) -> i64 {
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .unwrap();
        conn.query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap()
    }

    /// Forward-schema honesty (audit G9/P1-14): a database whose `user_version` is
    /// A v2 database (no `throttle_observed_n`) must migrate in place on open, keep every
    /// existing row, and read those rows back as observability-UNKNOWN — not as an
    /// observed all-clear, which is exactly the claim the column exists to stop a reader
    /// making.
    ///
    /// The v2 file is produced by building a real database and DROPPING the column, so
    /// everything else about it is genuinely this build's schema and the test isolates
    /// the migration instead of also testing a hand-copied CREATE TABLE.
    #[test]
    fn v2_database_migrates_and_old_rows_read_as_unknown() {
        let scratch = Scratch::new();
        let dev = DeviceId("gpu0".into());

        {
            let (mut store, _) =
                SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
            store
                .insert_sample_rollups(
                    Tier::TenSec,
                    &[SampleRollup {
                        device_id: dev.clone(),
                        bucket_ms: 10_000,
                        n: 5,
                        util_min: Some(42.0),
                        util_avg: Some(42.0),
                        util_max: Some(42.0),
                        mem_avg: None,
                        mem_max: None,
                        power_avg_mw: None,
                        power_max_mw: None,
                        temp_avg_c: None,
                        temp_max_c: None,
                        fan_max_pct: None,
                        sm_clock_min: None,
                        sm_clock_avg: None,
                        sm_clock_max: None,
                        throttle_n: 0,
                        // Written as OBSERVED; the DROP below is what makes it a v2 row,
                        // so the assertion proves the migration's default, not this value.
                        throttle_observed_n: 5,
                        extra: Default::default(),
                        throttle_thermal_n: 0,
                        throttle_power_n: 0,
                        throttle_hw_n: 0,
                    }],
                )
                .unwrap();
        }
        {
            let conn = rusqlite::Connection::open(&scratch.path).unwrap();
            for table in ["samples_10s", "samples_1m"] {
                conn.execute_batch(&format!(
                    "ALTER TABLE {table} DROP COLUMN throttle_observed_n"
                ))
                .unwrap();
            }
            conn.pragma_update(None, "user_version", 2u32).unwrap();
        }

        let (store, was_reset) =
            SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        assert!(
            !was_reset,
            "a v2 file is old, not corrupt — it must not be quarantined"
        );
        let rows = store
            .samples_between(&dev, 0, 1_000_000, Tier::TenSec)
            .unwrap();
        assert_eq!(
            rows.len(),
            1,
            "the pre-existing row must survive the migration"
        );
        assert_eq!(
            rows[0].throttle_observed_n, 0,
            "a v2 row never recorded observability, so it reads as unknown — NOT as an \
             observed all-clear"
        );

        // Idempotent: reopening neither re-runs the ALTER nor loses anything.
        drop(store);
        let (store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        assert_eq!(
            store
                .samples_between(&dev, 0, 1_000_000, Tier::TenSec)
                .unwrap()
                .len(),
            1
        );
    }

    /// One bucket carrying every v5 maximum (and util, so the row is plainly real).
    fn v5_row(dev: &DeviceId, bucket_ms: u64, scale: u64) -> SampleRollup {
        SampleRollup {
            device_id: dev.clone(),
            bucket_ms,
            n: 2,
            util_min: Some(10.0),
            util_avg: Some(10.0),
            util_max: Some(10.0),
            mem_avg: None,
            mem_max: None,
            power_avg_mw: None,
            power_max_mw: None,
            temp_avg_c: None,
            temp_max_c: None,
            fan_max_pct: None,
            sm_clock_min: None,
            sm_clock_avg: None,
            sm_clock_max: None,
            throttle_n: 0,
            throttle_thermal_n: 0,
            throttle_power_n: 0,
            throttle_hw_n: 0,
            throttle_observed_n: 2,
            extra: SampleExtras {
                ecc_uncorr_max: Some(scale),
                ecc_corr_max: Some(2 * scale),
                retired_pages_max: Some(3 * scale),
                remapped_rows_max: Some(4 * scale),
                bar1_used_max: Some((5 * scale) << 20),
                gtt_used_max: Some((6 * scale) << 20),
            },
        }
    }

    /// Schema v5: the vendor maxima round-trip, and a second write of the same bucket
    /// (a restart inside it) MERGES them by max — a cumulative ECC counter must never
    /// read lower after a merge than either session saw.
    #[test]
    fn v5_vendor_maxima_round_trip_and_merge_by_max() {
        let scratch = Scratch::new();
        let dev = DeviceId("gpu0".into());
        let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        store
            .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 10_000, 3)])
            .unwrap();
        let mut lower = v5_row(&dev, 10_000, 1);
        lower.extra.bar1_used_max = None;
        store.insert_sample_rollups(Tier::TenSec, &[lower]).unwrap();
        let rows = store
            .samples_between(&dev, 0, 100_000, Tier::TenSec)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].n, 4, "the two writes merged");
        assert_eq!(
            rows[0].extra,
            v5_row(&dev, 0, 3).extra,
            "max wins, NULL never erases"
        );
    }

    /// A v4 database (no v5 columns) migrates in place on a write open: rows survive and
    /// read the new maxima as "not recorded" (None) — never as zero errors. Read-only, the
    /// same file replays and EXPORTS without migrating (the columns stay absent in it),
    /// and the export reads back with the maxima unknown.
    #[test]
    fn v4_database_migrates_and_replays_read_only_without_v5_columns() {
        let scratch = Scratch::new();
        let dev = DeviceId("gpu0".into());
        {
            let (mut store, _) =
                SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
            store
                .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 10_000, 7)])
                .unwrap();
            store
                .insert_sample_rollups(Tier::OneMin, &[v5_row(&dev, 0, 7)])
                .unwrap();
        }
        let drop_v5 = || {
            let conn = rusqlite::Connection::open(&scratch.path).unwrap();
            for table in ["samples_10s", "samples_1m"] {
                for c in V5_SAMPLE_COLS {
                    conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {c}"))
                        .unwrap();
                }
            }
            conn.pragma_update(None, "user_version", 4u32).unwrap();
        };
        drop_v5();
        // Read-only first: no migration may run, and the query must not fail.
        {
            let ro = SqliteStore::open_readonly(&scratch.path).unwrap();
            let rows = ro.samples_between(&dev, 0, 100_000, Tier::TenSec).unwrap();
            assert_eq!(rows.len(), 1, "a v4 recording still replays");
            assert_eq!(rows[0].util_avg, Some(10.0));
            assert_eq!(
                rows[0].extra,
                SampleExtras::default(),
                "not recorded = None"
            );
            let out = scratch.path.with_extension("v4.gpvr");
            let _ = std::fs::remove_file(&out);
            let counts = ro.export_to(&out, 0, 100_000, false).unwrap();
            assert_eq!((counts.samples_10s, counts.samples_1m), (1, 1));
            let gpvr = SqliteStore::open_readonly(&out).unwrap();
            let rows = gpvr
                .samples_between(&dev, 0, 100_000, Tier::TenSec)
                .unwrap();
            assert_eq!(rows[0].extra, SampleExtras::default());
            drop(gpvr);
            let _ = std::fs::remove_file(&out);
        }
        assert!(
            !has_column(
                &rusqlite::Connection::open(&scratch.path).unwrap(),
                "main",
                "samples_10s",
                V5_SAMPLE_COLS[0]
            ),
            "a read-only open never migrates"
        );
        // A write open migrates: the old row survives with unknown maxima, new rows
        // carry them, and the file is stamped v5.
        let (mut store, was_reset) =
            SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        assert!(!was_reset, "a v4 file is old, not corrupt");
        store
            .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 20_000, 1)])
            .unwrap();
        let rows = store
            .samples_between(&dev, 0, 100_000, Tier::TenSec)
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].extra, SampleExtras::default());
        assert_eq!(rows[1].extra, v5_row(&dev, 0, 1).extra);
        let v: u32 = store
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, SCHEMA_VERSION);
        assert_eq!(SCHEMA_VERSION, 5);
    }

    /// A hostile v5 cell (negative, past the bound, wrong type) reads as unknown, never
    /// as a wrapped count — the decode rules for every other metric apply here too.
    #[test]
    fn hostile_v5_cells_read_as_unknown() {
        let scratch = Scratch::new();
        let dev = DeviceId("gpu0".into());
        let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        store
            .insert_sample_rollups(Tier::TenSec, &[v5_row(&dev, 10_000, 1)])
            .unwrap();
        store
            .conn
            .execute_batch(
                "UPDATE samples_10s SET ecc_uncorr_max = -1, ecc_corr_max = 9.2e18, \
                 retired_pages_max = 'many', bar1_used_max = 1e300",
            )
            .unwrap();
        let rows = store
            .samples_between(&dev, 0, 100_000, Tier::TenSec)
            .unwrap();
        let x = rows[0].extra;
        assert_eq!(
            (
                x.ecc_uncorr_max,
                x.ecc_corr_max,
                x.retired_pages_max,
                x.bar1_used_max
            ),
            (None, None, None, None)
        );
        assert_eq!(x.remapped_rows_max, Some(4), "the sound cells still read");
    }

    /// GREATER than this build's `SCHEMA_VERSION` — written by a newer gpuviewer — is
    /// refused on every write open with the upgrade message, and the refusal is a
    /// provable no-op on the file: byte-identical afterwards (marker row and the bumped
    /// version included), no migration, no downgrade re-stamp, no quarantine sibling.
    #[test]
    fn future_schema_db_is_refused_with_file_untouched() {
        let scratch = Scratch::new();
        let future_version = SCHEMA_VERSION + 7;

        // A real recording with a marker row, closed cleanly, then stamped as a newer
        // gpuviewer would leave it.
        {
            let (store, was_reset) =
                SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
            assert!(!was_reset);
            store
                .register_device(
                    &DeviceId("gpu-marker".into()),
                    "Marker GPU",
                    Vendor::Nvidia,
                    Some(8 << 30),
                )
                .unwrap();
        }
        bump_user_version(&scratch.path, future_version);
        let before = std::fs::read(&scratch.path).unwrap();

        // Both write opens refuse with SchemaTooNew, naming the file and both versions
        // and telling the user the database came from a newer gpuviewer.
        let err = SqliteStore::open(&scratch.path).unwrap_err();
        assert!(
            matches!(
                err,
                StoreError::SchemaTooNew { db_version, supported, .. }
                    if db_version == future_version && supported == SCHEMA_VERSION
            ),
            "a future-schema db must refuse with SchemaTooNew, got: {err}"
        );
        let msg = err.to_string();
        assert!(
            msg.contains("newer gpuviewer"),
            "the refusal must say the db came from a newer version: {msg}"
        );
        assert!(
            msg.contains(scratch.path.to_str().unwrap()),
            "the refusal must name the file: {msg}"
        );
        assert!(
            msg.contains(&format!("v{future_version}"))
                && msg.contains(&format!("v{SCHEMA_VERSION}")),
            "the refusal must name both versions: {msg}"
        );
        let err = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap_err();
        assert!(
            matches!(err, StoreError::SchemaTooNew { .. }),
            "the recording open must be refused identically, got: {err}"
        );

        // The refusals were no-ops on the file: byte-identical, still stamped with the
        // future version, marker still present.
        let after = std::fs::read(&scratch.path).unwrap();
        assert!(
            before == after,
            "a refused open must leave the database byte-identical"
        );
        assert_eq!(raw_user_version(&scratch.path), future_version as i64);

        // And no *.corrupt-* sibling: a merely-newer database must never reach the
        // corruption machinery and be quarantined.
        let dir = scratch.path.parent().unwrap();
        let stem = scratch.path.file_name().unwrap().to_str().unwrap();
        let quarantined = std::fs::read_dir(dir).unwrap().flatten().any(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with(&format!("{stem}.corrupt-")))
        });
        assert!(
            !quarantined,
            "a future-schema database must never be quarantined as corrupt"
        );
    }

    /// Refuse-to-WRITE is the contract: the same future-schema file still opens
    /// read-only, so `report`/`view`/replay of newer history keep working — a reader
    /// never migrates, prunes, or stamps, so it cannot corrupt anything.
    #[test]
    fn future_schema_db_still_opens_readonly() {
        let scratch = Scratch::new();
        {
            let (store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
            store
                .register_device(&DeviceId("gpu0".into()), "Kept GPU", Vendor::Amd, None)
                .unwrap();
        }
        bump_user_version(&scratch.path, SCHEMA_VERSION + 1);

        let reader = SqliteStore::open_readonly(&scratch.path).unwrap();
        let devs = reader.devices().unwrap();
        assert_eq!(devs.len(), 1, "newer history must still be viewable");
        assert_eq!(devs[0].name, "Kept GPU");
        assert_eq!(reader.data_source().unwrap(), Some(DataSource::Real));
    }

    /// The guard refuses strictly NEWER versions only: a file at exactly
    /// `SCHEMA_VERSION` reopens for writing without friction — the boundary must not
    /// be off by one, or every healthy reopen would brick.
    #[test]
    fn current_schema_version_reopens_for_writing() {
        let scratch = Scratch::new();
        {
            let (store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
            store
                .register_device(
                    &DeviceId("gpu0".into()),
                    "Same-Version GPU",
                    Vendor::Intel,
                    None,
                )
                .unwrap();
        }
        assert_eq!(raw_user_version(&scratch.path), SCHEMA_VERSION as i64);

        let (store, was_reset) =
            SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        assert!(
            !was_reset,
            "a same-version reopen must not look like a reset"
        );
        assert_eq!(store.devices().unwrap().len(), 1);
    }

    /// The replay process-detail queries: one pid's buckets in order (other pids and
    /// other devices excluded), and the count of DISTINCT other pids that shared a bucket
    /// with it — a pid on the device only outside its buckets does not count.
    #[test]
    fn process_buckets_and_coresident_pids() {
        let scratch = Scratch::new();
        let (mut store, _) = SqliteStore::open_recording(&scratch.path, DataSource::Real).unwrap();
        let dev = DeviceId("gpu0".into());
        let other_dev = DeviceId("gpu1".into());
        let row = |device: &DeviceId, bucket_ms: u64, pid: u32| ProcessRollup {
            device_id: device.clone(),
            bucket_ms,
            pid,
            name: format!("p{pid}"),
            kind: ProcessKind::Compute,
            mem_max: Some(pid as u64),
            util_avg: None,
            cpu_avg: None,
            container: None,
            cmdline: Some("python train.py".into()),
        };
        store
            .insert_process_rollups(&[
                row(&dev, 10_000, 7),
                row(&dev, 20_000, 7),
                row(&dev, 30_000, 7),
                row(&dev, 20_000, 8),
                row(&dev, 30_000, 9),
                row(&dev, 30_000, 8),
                // Outside pid 7's buckets: must not count as a co-resident.
                row(&dev, 90_000, 10),
                // Another device's pid 7 must not leak in.
                row(&other_dev, 20_000, 7),
            ])
            .unwrap();
        let b = store.process_buckets(&dev, 7, 0, 100_000).unwrap();
        assert_eq!(
            b.iter().map(|r| r.bucket_ms).collect::<Vec<_>>(),
            vec![10_000, 20_000, 30_000]
        );
        assert_eq!(b[0].cmdline.as_deref(), Some("python train.py"));
        assert_eq!(store.coresident_pids(&dev, 7, 0, 100_000).unwrap(), 2);
        assert_eq!(store.coresident_pids(&dev, 7, 0, 15_000).unwrap(), 0);
        assert!(store
            .process_buckets(&dev, 7, 40_000, 100_000)
            .unwrap()
            .is_empty());
    }
}
