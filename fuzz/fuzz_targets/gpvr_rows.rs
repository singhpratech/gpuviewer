//! Structure-aware `.gpvr` fuzzing: the input is a ROW SET, not a file. One valid store
//! (the real schema, created once by `SqliteStore`) lives in a scratch file reused across
//! iterations; each input empties its tables and inserts rows whose every cell is chosen
//! from hostile shapes — NULL, edge integers, NaN/inf-adjacent reals, numeric-looking and
//! arbitrary text, BLOBs, out-of-range timestamps — biased toward a small pool of device
//! ids and timestamps so the joins and windowed reads actually return the rows. Then
//! every read path the UIs make runs over it (`gpuviewer_fuzz::read_gpvr`: devices,
//! both sample tiers, process rows and per-process queries, events, export).
//!
//! The byte-level `gpvr` target spends nearly every execution rejecting a corrupt file
//! (~95 exec/s, a whole SQLite file per input); this one starts from a valid file every
//! time, so coverage lands in `decode.rs` and the read paths instead.
#![no_main]

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use gpuviewer_history::{DataSource, SqliteStore};
use libfuzzer_sys::arbitrary::{Result as ArbResult, Unstructured};
use libfuzzer_sys::fuzz_target;
use rusqlite::types::Value;
use rusqlite::Connection;

const TABLES: [&str; 6] = [
    "meta",
    "devices",
    "samples_10s",
    "samples_1m",
    "processes_10s",
    "events",
];

struct Db {
    path: PathBuf,
    conn: Connection,
    /// Column names per table (from the real schema, so new columns are fuzzed too).
    cols: Vec<(&'static str, Vec<String>)>,
}

fn db() -> &'static Mutex<Db> {
    static DB: OnceLock<Mutex<Db>> = OnceLock::new();
    DB.get_or_init(|| {
        // tmpfs when there is one: every input rewrites the file, and disk I/O, not
        // the parse, would otherwise set the pace.
        let shm = std::path::Path::new("/dev/shm");
        let dir = if shm.is_dir() {
            gpuviewer_fuzz::reap_stale_scratch(shm, "gpv-fuzz-rows-");
            let d = shm.join(format!("gpv-fuzz-rows-{}", std::process::id()));
            std::fs::create_dir_all(&d).expect("tmpfs scratch");
            d
        } else {
            gpuviewer_fuzz::scratch().to_path_buf()
        };
        let path = dir.join("rows.gpvr");
        let _ = std::fs::remove_file(&path);
        {
            let (store, _) =
                SqliteStore::open_recording(&path, DataSource::Mock).expect("create the store");
            drop(store);
        }
        let conn = Connection::open(&path).expect("reopen for row writes");
        // Rollback journal (no WAL/-shm): each input's rows are one plain commit that the
        // read-only opener sees directly.
        let _: String = conn
            .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
            .expect("journal mode");
        conn.execute_batch("PRAGMA synchronous = OFF").unwrap();
        let cols = TABLES
            .iter()
            .map(|t| {
                let mut st = conn
                    .prepare(&format!("SELECT name FROM pragma_table_info('{t}')"))
                    .unwrap();
                let names: Vec<String> = st
                    .query_map([], |r| r.get(0))
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                (*t, names)
            })
            .collect();
        Mutex::new(Db { path, conn, cols })
    })
}

const NOW_MS: i64 = 1_796_000_000_000;
const DEVICES: [&str; 3] = ["0000:01:00.0", "mock:0000:05:00.0", ""];

/// One hostile cell, biased by what the column holds so plausible rows are common too.
fn cell(u: &mut Unstructured, table: &str, col: &str) -> ArbResult<Value> {
    let ts_like = col.ends_with("_ms") || col == "ts_ms" || col == "bucket_ms";
    Ok(match u.int_in_range(0u8..=11)? {
        0 => Value::Null,
        1 => Value::Integer(i64::from(u.arbitrary::<u8>()?)),
        2 => Value::Integer(*u.choose(&[
            i64::MIN,
            i64::MAX,
            -1,
            0,
            1 << 53,
            (1 << 53) + 1,
            u32::MAX as i64,
            253_402_300_800_000, // year 10000
        ])?),
        3 => Value::Integer(u.arbitrary()?),
        4 => Value::Real(f64::from_bits(u.arbitrary()?)),
        5 => Value::Real(*u.choose(&[
            f64::INFINITY,
            f64::NEG_INFINITY,
            -0.0,
            1e308,
            -1e308,
            100.000_001,
            -0.000_1,
            f64::MIN_POSITIVE,
        ])?),
        6 => Value::Text(u.arbitrary::<String>()?),
        7 => Value::Text(
            (*u.choose(&[
                "12",
                "1e5",
                "nan",
                "-0",
                "0x10",
                " 7",
                "9223372036854775808",
            ])?)
            .to_string(),
        ),
        8 => Value::Blob(u.arbitrary::<Vec<u8>>()?),
        // Plausible values: what makes the reads return rows.
        _ if col == "device_id" => Value::Text((*u.choose(&DEVICES)?).to_string()),
        _ if ts_like => Value::Integer(NOW_MS - i64::from(u.int_in_range(0u32..=86_400_000)?)),
        _ if col == "key" && table == "meta" => Value::Text(
            (*u.choose(&[
                "data_source",
                "created_ms",
                "export_from_ms",
                "export_to_ms",
                "x",
            ])?)
            .to_string(),
        ),
        _ if col == "value" && table == "meta" => {
            Value::Text((*u.choose(&["mock", "real", "", "1796000000000"])?).to_string())
        }
        _ if col == "kind" => Value::Text(
            (*u.choose(&[
                "throttle_start",
                "process_exit",
                "recording_started",
                "compute",
                "graphics",
                "nonsense",
            ])?)
            .to_string(),
        ),
        _ if col == "vendor" => {
            Value::Text((*u.choose(&["nvidia", "amd", "intel", "apple", "?"])?).to_string())
        }
        _ => Value::Integer(i64::from(u.int_in_range(0u16..=10_000)?)),
    })
}

/// Write one input's rows. `Err` = the input is rejected (nothing is read).
///
/// SQLite can end the transaction ITSELF: a hostile `events.id = i64::MAX` in the
/// AUTOINCREMENT table makes the next NULL-id insert fail with SQLITE_FULL ("database or
/// disk is full"), and SQLITE_FULL rolls the whole transaction back. The harness used to
/// `commit().expect(..)` regardless and panicked ("cannot commit - no transaction is
/// active") — a harness crash on a 14-byte input (`fuzz/regressions/gpvr_rows/`) that hid
/// every real finding behind it. Such an input is now rejected, like any other row set
/// SQLite refuses as a whole.
fn fill(d: &mut Db, u: &mut Unstructured) -> ArbResult<()> {
    let tx = d.conn.transaction().expect("tx");
    // AUTOINCREMENT remembers the largest id ever used, across DELETEs: one input's
    // i64::MAX id would otherwise make every LATER input's inserts fail as well.
    let _ = tx.execute("DELETE FROM sqlite_sequence", []);
    for (table, cols) in &d.cols {
        tx.execute(&format!("DELETE FROM {table}"), [])
            .expect("delete");
        let rows = u.int_in_range(0u8..=6)?;
        let list = cols.join(", ");
        let marks = vec!["?"; cols.len()].join(", ");
        // OR IGNORE: a duplicate primary key or the event dedupe index is a skipped row,
        // not a failed input.
        let sql = format!("INSERT OR IGNORE INTO {table} ({list}) VALUES ({marks})");
        for _ in 0..rows {
            let vals: Vec<Value> = cols
                .iter()
                .map(|c| cell(u, table, c))
                .collect::<ArbResult<_>>()?;
            let _ = tx.execute(&sql, rusqlite::params_from_iter(vals));
            if tx.is_autocommit() {
                // SQLite rolled the transaction back on its own (see above).
                return Err(libfuzzer_sys::arbitrary::Error::IncorrectFormat);
            }
        }
    }
    if tx.commit().is_err() {
        return Err(libfuzzer_sys::arbitrary::Error::IncorrectFormat);
    }
    Ok(())
}

fuzz_target!(|data: &[u8]| {
    let mut guard = db().lock().unwrap_or_else(|e| e.into_inner());
    // First byte: whether this input also runs the export pass (it writes a whole new
    // database, so it is the input's choice rather than every execution's cost).
    let Some((&flags, rest)) = data.split_first() else {
        return;
    };
    let mut u = Unstructured::new(rest);
    if fill(&mut guard, &mut u).is_err() {
        return;
    }
    let path = guard.path.clone();
    gpuviewer_fuzz::read_gpvr_with(&path, flags & 0x0f == 0);
});
