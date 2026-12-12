//! Opening a store, in the load-bearing order: the `<db>.lock` kernel lock → refuse a
//! newer schema byte-untouched → refuse a file this user cannot write → only then
//! `quick_check`, quarantining real corruption. Plus the read-only opens.

use super::*;

/// Refuse an existing path that is not a regular file (after following symlinks). SQLite
/// would open a FIFO and block forever on its first read (`gpuviewer view <fifo>` hung
/// until killed), and reads a directory or device as a cryptic I/O error. A missing path
/// passes: the caller's own "no such file" / create logic handles it.
pub(crate) fn refuse_non_regular(path: &Path) -> Result<(), StoreError> {
    match std::fs::metadata(path) {
        Ok(m) if !m.is_file() => Err(StoreError::Io {
            what: "open",
            path: path.to_path_buf(),
            error: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                if m.is_dir() {
                    "is a directory, not a gpuviewer recording"
                } else {
                    "is not a regular file (a pipe, socket or device), not a gpuviewer recording"
                },
            ),
        }),
        _ => Ok(()),
    }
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
        refuse_non_regular(&path)?;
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
        let source = if mock {
            DataSource::Mock
        } else {
            DataSource::Real
        };
        Self::open_recording(Self::default_path(mock)?, source)
    }

    /// The default recording file for the flavor: `history.db`, or `history-mock.db` for
    /// simulated sessions, in [`default_data_dir`]. Resolves only — opens nothing.
    pub fn default_path(mock: bool) -> Result<PathBuf, StoreError> {
        let file = if mock {
            "history-mock.db"
        } else {
            "history.db"
        };
        Ok(default_data_dir()?.join(file))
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
        refuse_non_regular(&path)?;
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

    pub(super) fn try_open_init(path: &Path) -> Result<Self, StoreError> {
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
    pub(super) fn acquire_instance_lock(db_path: &Path) -> Result<File, StoreError> {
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
    pub(super) fn check_schema_not_newer(path: &Path) -> Result<(), StoreError> {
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
    pub(super) fn refuse_if_newer(path: &Path, user_version: i64) -> Result<(), StoreError> {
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

    pub(super) fn init_pragmas(&self) -> Result<(), StoreError> {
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
    pub(super) fn integrity(&self) -> Integrity {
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
    pub(super) fn quarantine(path: &Path) -> Result<(), StoreError> {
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
}
