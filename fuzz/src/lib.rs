//! Shared harness for the cargo-fuzz targets in `fuzz_targets/`.
//!
//! The invariants are the same ones the in-tree fixed-seed `mod fuzz` suites assert
//! (CLAUDE.md "Parser fuzzing"): never panic; every utilization-like value is `None` or
//! a finite 0..=100; garbage reads as `None`, never as a wrapped or saturated number.
//! Coverage guidance finds the inputs; these assertions decide what a bug is.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gpuviewer_core::{DeviceId, DynamicSample, ProcessSample};
use gpuviewer_history::{SqliteStore, Tier};

/// Panics unless `v` is `None` or a finite percentage.
pub fn pct_ok(v: Option<f32>, what: &str) {
    if let Some(v) = v {
        assert!(
            v.is_finite() && (0.0..=100.0).contains(&v),
            "{what} = {v} escaped as a percentage"
        );
    }
}

pub fn check_sample(s: &DynamicSample) {
    pct_ok(s.util_pct, "util_pct");
    pct_ok(s.fan_pct, "fan_pct");
    pct_ok(s.encoder_pct, "encoder_pct");
    pct_ok(s.decoder_pct, "decoder_pct");
    pct_ok(s.mem_bw_util_pct, "mem_bw_util_pct");
    if let Some(t) = s.temp_c {
        assert!(t.is_finite(), "temp_c = {t}");
    }
    if let Some(engines) = &s.engines {
        for e in engines {
            pct_ok(Some(e.pct), "engine pct");
        }
    }
}

pub fn check_procs(ps: &[ProcessSample]) {
    for p in ps {
        pct_ok(p.util_pct, "process util_pct");
        if let Some(c) = p.cpu_pct {
            assert!(c.is_finite() && c >= 0.0, "process cpu_pct = {c}");
        }
    }
}

/// The repo's committed fixture trees (`crates/core/tests/fixtures`).
pub fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/core/tests/fixtures")
}

/// Remove `<dir>/<prefix><pid>` scratch directories whose fuzzer process is gone.
///
/// libFuzzer ends a run with `exit()` (time budget, crash, `-runs`), so no destructor
/// ever removes a per-process scratch dir: every run used to leave one behind (in
/// `/dev/shm`, RAM). Each new process reaps its dead predecessors instead; a live
/// sibling (`-jobs`/`-workers`) keeps its own, since its `/proc/<pid>` still exists.
pub fn reap_stale_scratch(dir: &Path, prefix: &str) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let Some(pid) = name
            .to_str()
            .and_then(|n| n.strip_prefix(prefix))
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !Path::new("/proc").join(pid.to_string()).exists() {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// A private scratch directory for this fuzzer process.
pub fn scratch() -> &'static Path {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        reap_stale_scratch(&std::env::temp_dir(), "gpv-fuzz-");
        let d = std::env::temp_dir().join(format!("gpv-fuzz-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).expect("scratch dir");
        d
    })
}

/// Copies of every fixture tree whose name starts with a prefix, plus each tree's
/// regular files and their original bytes (to restore after an iteration).
pub struct Trees {
    pub roots: Vec<PathBuf>,
    pub files: Vec<Vec<(PathBuf, Vec<u8>)>>,
}

fn copy_tree(src: &Path, dst: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
    fs::create_dir_all(dst).unwrap();
    let mut entries: Vec<_> = fs::read_dir(src).unwrap().flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let (s, d) = (e.path(), dst.join(e.file_name()));
        if e.file_type().unwrap().is_dir() {
            copy_tree(&s, &d, files);
        } else {
            let bytes = fs::read(&s).unwrap();
            fs::write(&d, &bytes).unwrap();
            files.push((d, bytes));
        }
    }
}

/// A `pci.ids` for a scratch tree, naming its boards (the committed trees carry none, so
/// `gpuviewer_core::pci_ids::device_name` was unreachable from the tree targets): every
/// card's `vendor:device` under its vendor, with the same id under another vendor and a
/// subsystem line as decoys. Appended LAST to the tree's mutable files, so the existing
/// file indices of a seed keep their meaning and the fuzzer can rewrite the database too.
fn add_pci_ids(root: &Path, files: &mut Vec<(PathBuf, Vec<u8>)>) {
    use gpuviewer_core::pci_ids::PATHS;
    if PATHS.iter().any(|p| root.join(p).exists()) {
        return;
    }
    let read_id = |p: PathBuf| {
        fs::read_to_string(p)
            .ok()
            .map(|s| s.trim().trim_start_matches("0x").to_ascii_lowercase())
    };
    let mut ids: Vec<(String, String)> = Vec::new();
    if let Ok(cards) = fs::read_dir(root.join("sys/class/drm")) {
        for c in cards.flatten() {
            let dev = c.path().join("device");
            if let (Some(v), Some(d)) = (read_id(dev.join("vendor")), read_id(dev.join("device"))) {
                if !ids.contains(&(v.clone(), d.clone())) {
                    ids.push((v, d));
                }
            }
        }
    }
    if ids.is_empty() {
        return;
    }
    ids.sort();
    let mut text = String::from("# pci.ids (gpuviewer fuzz harness)\n");
    for vendor in ["1002", "10de", "8086"] {
        text.push_str(&format!("{vendor}  Vendor {vendor}\n"));
        for (v, d) in &ids {
            if v == vendor {
                text.push_str(&format!(
                    "\t{d}  Board {d} [fuzz]\n\t\t1028 0c06  Subsystem decoy\n"
                ));
            } else {
                text.push_str(&format!("\t{d}  Decoy: {d} under {vendor}\n"));
            }
        }
    }
    text.push_str("C 03  Display controller\n\t00  VGA compatible controller\n");
    let db = root.join(PATHS[1]);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    fs::write(&db, &text).unwrap();
    files.push((db, text.into_bytes()));
}

pub fn trees(prefix: &str) -> Trees {
    let mut names: Vec<_> = fs::read_dir(fixtures_dir())
        .expect("fixtures dir")
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.file_name())
        .collect();
    names.sort();
    let mut t = Trees {
        roots: Vec::new(),
        files: Vec::new(),
    };
    for n in names {
        let dst = scratch().join(&n);
        let mut files = Vec::new();
        copy_tree(&fixtures_dir().join(&n), &dst, &mut files);
        add_pci_ids(&dst, &mut files);
        t.roots.push(dst);
        t.files.push(files);
    }
    t
}

/// Apply a fuzz input to one fixture tree, run `drive` on it, then restore the tree.
///
/// Input format: `[tree index] ([file index] [len lo] [len hi] [bytes...])*` — each
/// record replaces one fixture file's whole content (truncated at the input's end).
/// Fixture-shaped seeds keep the parsers deep; the fuzzer rewrites the values.
pub fn with_mutated_tree(t: &Trees, data: &[u8], drive: impl FnOnce(&Path)) {
    let Some((&which, mut rest)) = data.split_first() else {
        return;
    };
    if t.roots.is_empty() {
        return;
    }
    let i = which as usize % t.roots.len();
    let files = &t.files[i];
    let mut touched = Vec::new();
    while rest.len() >= 3 && !files.is_empty() {
        let f = rest[0] as usize % files.len();
        let len = u16::from_le_bytes([rest[1], rest[2]]) as usize;
        rest = &rest[3..];
        let take = len.min(rest.len());
        let _ = fs::write(&files[f].0, &rest[..take]);
        touched.push(f);
        rest = &rest[take..];
    }
    drive(&t.roots[i]);
    for f in touched {
        let _ = fs::write(&files[f].0, &files[f].1);
    }
}

/// Every public read the UIs make of a history file (`report`, `view`, the GUI's
/// replay/timeline), asserting what comes back is plausible — the coverage-guided
/// twin of `crates/history/tests/hostile_gpvr.rs`.
pub fn read_gpvr(path: &Path) {
    read_gpvr_with(path, true);
}

/// [`read_gpvr`], with the export pass optional: a structure-aware target that reuses one
/// file runs it only when the input asks (it writes a whole new database).
pub fn read_gpvr_with(path: &Path, export: bool) {
    const MAX_TS_MS: u64 = 253_402_300_799_999;
    const MAX_MEM: u64 = 1 << 50;
    let Ok(store) = SqliteStore::open_readonly(path) else {
        return;
    };
    let _ = store.schema_version();
    let _ = store.data_source();
    let early = store.earliest_bucket_ms().ok().flatten();
    let late = store.latest_bucket_ms().ok().flatten();
    if let (Some(a), Some(b)) = (early, late) {
        assert!(a <= b && b <= MAX_TS_MS, "bucket bounds {a}..{b}");
    }
    let devices = store.devices().unwrap_or_default();
    for d in &devices {
        assert!(d.mem_total_bytes.is_none_or(|m| m <= MAX_MEM));
    }
    let mut ids: Vec<DeviceId> = devices.into_iter().map(|d| d.device_id).collect();
    ids.push(DeviceId("0000:01:00.0".into()));
    for id in &ids {
        for tier in [Tier::TenSec, Tier::OneMin] {
            for r in store
                .samples_between(id, 0, u64::MAX, tier)
                .unwrap_or_default()
            {
                assert!(r.bucket_ms <= MAX_TS_MS);
                pct_ok(r.util_avg, "util_avg");
                pct_ok(r.util_min, "util_min");
                pct_ok(r.util_max, "util_max");
                assert!(r.mem_max.is_none_or(|m| m <= MAX_MEM));
                assert!(r.mem_avg.is_none_or(|m| m <= MAX_MEM));
            }
        }
        if let Some(b) = late {
            for p in store.processes_at(id, b).unwrap_or_default() {
                assert!(p.mem_max.is_none_or(|m| m <= MAX_MEM));
                pct_ok(p.util_avg, "process util_avg");
                let _ = store.process_buckets(id, p.pid, 0, u64::MAX);
                let _ = store.coresident_pids(id, p.pid, 0, u64::MAX);
            }
        }
    }
    for e in store.events_between(0, u64::MAX).unwrap_or_default() {
        assert!(e.ts_ms <= MAX_TS_MS, "event ts {}", e.ts_ms);
    }
    let _ = store.latest_event_ms(None);
    if export {
        let out = path.with_extension("out.gpvr");
        let _ = store.export_to(&out, 0, u64::MAX, false);
        let _ = fs::remove_file(&out);
    }
}
