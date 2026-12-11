//! What `export` re-redacts in the copy it writes: a `.gpvr` is made to be shared, and a
//! recording made by an older build can hold text capture redacts only since 0.3.

use gpuviewer_core::redact::{redact_home_paths, redact_process_name};
use rusqlite::{params, Transaction};

/// Re-apply the capture-time rules to the exported copy (`tx` writes the DESTINATION):
/// - every process NAME through [`redact_process_name`] — a pre-0.3 setproctitle name can
///   be a whole command line (`train --api-key=…`), and a name NVML cut at 127 bytes just
///   after a '/' kept the whole `/home/<user>/…/` path (absolute paths are basenamed, the
///   user segment of any home path is `***`);
/// - every event title and evidence: an old name embedded in a narration
///   (`<name> (pid N) attached to …`) is replaced by its redacted form, then any
///   home-directory user segment left in the text (an old name outside the copied
///   process window, a `history_reset` naming the db path) is redacted too.
pub(super) fn scrub_exported_text(tx: &Transaction) -> rusqlite::Result<()> {
    let names: Vec<String> = {
        let mut stmt = tx.prepare("SELECT DISTINCT name FROM processes_10s")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        rows.filter_map(Result::ok).collect()
    };
    let mut renamed: Vec<(String, String)> = Vec::new();
    for name in names {
        let clean = redact_process_name(&name);
        if clean != name {
            tx.execute(
                "UPDATE processes_10s SET name = ?1 WHERE name = ?2",
                params![clean, name],
            )?;
            renamed.push((name, clean));
        }
    }
    // Longest first, so a name that contains a shorter one is replaced whole.
    renamed.sort_by_key(|(old, _)| std::cmp::Reverse(old.len()));
    let events: Vec<(i64, String, String)> = {
        let mut stmt = tx.prepare("SELECT id, title, evidence FROM events")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.filter_map(Result::ok).collect()
    };
    let scrub = |text: &str| {
        let mut out = text.to_string();
        for (old, clean) in renamed.iter().filter(|(old, _)| !old.is_empty()) {
            out = out.replace(old.as_str(), clean);
        }
        redact_home_paths(&out)
    };
    for (id, title, evidence) in events {
        let (t, e) = (scrub(&title), scrub(&evidence));
        if t != title || e != evidence {
            // OR REPLACE: two narrations that differed only in the redacted part now
            // collide on the dedupe index (ts, device, kind, title); they read the same,
            // so one is kept — never the unredacted text.
            tx.execute(
                "UPDATE OR REPLACE events SET title = ?1, evidence = ?2 WHERE id = ?3",
                params![t, e, id],
            )?;
        }
    }
    Ok(())
}
