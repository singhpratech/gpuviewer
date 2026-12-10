//! Schema creation and the ADD-COLUMN-only migrations (v2 event dedupe, v3
//! `throttle_observed_n`, v4 `processes_10s.cmdline`, v5 vendor maxima), and the
//! real/mock data-source stamp.

use super::*;

impl SqliteStore {
    pub(super) fn init_schema(&self) -> Result<(), StoreError> {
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
    pub(super) fn migrate_event_dedupe(&self) -> Result<(), StoreError> {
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
    pub(super) fn migrate_throttle_observed(&self) -> Result<(), StoreError> {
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
    pub(super) fn migrate_process_cmdline(&self) -> Result<(), StoreError> {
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
    pub(super) fn migrate_vendor_maxima(&self) -> Result<(), StoreError> {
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
    pub(super) fn claim_data_source(&self, source: DataSource) -> Result<(), StoreError> {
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
}
