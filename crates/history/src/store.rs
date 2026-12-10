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

mod lock;
pub use lock::*;

mod retention;
pub use retention::*;

mod rows;
pub use rows::*;

mod migrate;

mod open;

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

    /// Start of recorded coverage at the finest resolution the store still holds: the
    /// oldest 10s bucket when it falls inside the oldest 1m bucket's minute (the usual
    /// case — every frame is folded into both tiers), else the oldest 1m bucket (the 10s
    /// rows of that era were pruned; the minute is all that is known). Unlike
    /// [`Self::earliest_bucket_ms`] — the MIN across tiers, which is always a minute
    /// floor — this never counts the up-to-50 s before the first frame as recorded.
    pub fn earliest_recorded_ms(&self) -> Result<Option<u64>, StoreError> {
        let ten = self.tier_min("samples_10s")?;
        let one = self.tier_min("samples_1m")?;
        Ok(match (ten, one) {
            (Some(t), Some(m)) if t >= m.saturating_add(60_000) => Some(m),
            (Some(t), Some(m)) => Some(t.max(m)),
            (t, m) => t.or(m),
        })
    }

    fn tier_min(&self, table: &str) -> Result<Option<u64>, StoreError> {
        let sql = format!(
            "SELECT MIN(bucket_ms) FROM {table} WHERE typeof(bucket_ms) = 'integer' \
             AND bucket_ms >= 0 AND bucket_ms <= {}",
            crate::decode::MAX_TS_MS
        );
        let v: Option<i64> = self
            .conn
            .query_row(&sql, [], |r| Ok(crate::decode::int(r, 0)))?;
        Ok(crate::decode::ts_from_i64(v))
    }

    /// How much of `[from_ms, to_ms)` is actually recorded: the distinct 10s buckets any
    /// device has there × 10 s, plus — for the stretch before the window's first 10s
    /// bucket, whose 10s rows were pruned — the distinct 1m buckets × 60 s. The `bool`
    /// is `true` when that minute-granular part counted anything: a minute holding one
    /// frame counts whole, so the total is then an upper bound ("≤"), never exact. Gaps
    /// between sessions count as nothing — the span `to − from` is what the caller
    /// compares this against. A bucket straddling `from_ms` counts (its key is floored
    /// to the tier); the total is capped at the span.
    pub fn recorded_ms_between(&self, from_ms: u64, to_ms: u64) -> Result<(u64, bool), StoreError> {
        if to_ms <= from_ms {
            return Ok((0, false));
        }
        let floor = |ms: u64, w: u64| sql_ms(ms - ms % w);
        let lo10 = floor(from_ms, Tier::TenSec.width_ms());
        let lo1m = floor(from_ms, Tier::OneMin.width_ms());
        let hi = sql_ms(to_ms);
        let valid = "typeof(bucket_ms) = 'integer' AND bucket_ms >= ?1 AND bucket_ms < ?2";
        let (n10, first10): (i64, Option<i64>) = self.conn.query_row(
            &format!(
                "SELECT COUNT(DISTINCT bucket_ms), MIN(bucket_ms) FROM samples_10s WHERE {valid}"
            ),
            rusqlite::params![lo10, hi],
            |r| {
                Ok((
                    crate::decode::int(r, 0).unwrap_or(0),
                    crate::decode::int(r, 1),
                ))
            },
        )?;
        // Minutes wholly before the first 10s bucket (or the whole window when there is
        // none): only there is the 1m tier the sole record.
        let minute_end = match first10 {
            Some(f) => f - f.rem_euclid(60_000),
            None => hi,
        };
        let n1m: i64 = if minute_end > lo1m {
            self.conn.query_row(
                &format!("SELECT COUNT(DISTINCT bucket_ms) FROM samples_1m WHERE {valid}"),
                rusqlite::params![lo1m, minute_end],
                |r| Ok(crate::decode::int(r, 0).unwrap_or(0)),
            )?
        } else {
            0
        };
        let (n10, n1m) = (n10.max(0) as u64, n1m.max(0) as u64);
        // A 10s bucket straddling `from_ms` counts only its part inside the window.
        let straddle = match first10 {
            Some(f) if f == lo10 && n1m == 0 => from_ms % Tier::TenSec.width_ms(),
            _ => 0,
        };
        let total = n10
            .saturating_mul(Tier::TenSec.width_ms())
            .saturating_add(n1m.saturating_mul(Tier::OneMin.width_ms()))
            .saturating_sub(straddle);
        Ok((total.min(to_ms - from_ms), n1m > 0))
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
        self.prune_scaled(now_ms, 1)
    }

    /// [`Self::prune`] with every retention window divided by `divisor` (the
    /// [`RETENTION_DIVISOR_ENV`] soak knob; 0 counts as 1).
    pub fn prune_scaled(&mut self, now_ms: u64, divisor: u64) -> Result<(), StoreError> {
        let d = divisor.max(1);
        let cut_10s = sql_ms(now_ms.saturating_sub(RETAIN_10S_MS / d));
        let cut_1m = sql_ms(now_ms.saturating_sub(RETAIN_1M_MS / d));
        let cut_events = sql_ms(now_ms.saturating_sub(RETAIN_EVENTS_MS / d));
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
        // Process NAMES are redacted again on the way out (with or without
        // `--keep-cmdline`): capture has redacted them only since 0.3 — a recording made
        // earlier can hold a setproctitle name that is a whole command line
        // (`train --api-key=…`), and a `.gpvr` is made to be shared.
        let names: Vec<String> = {
            let mut stmt = tx.prepare("SELECT DISTINCT name FROM processes_10s")?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
            rows.filter_map(Result::ok).collect()
        };
        for name in names {
            let clean = gpuviewer_core::redact::redact_process_name(&name);
            if clean != name {
                tx.execute(
                    "UPDATE processes_10s SET name = ?1 WHERE name = ?2",
                    params![clean, name],
                )?;
            }
        }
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
mod tests;
