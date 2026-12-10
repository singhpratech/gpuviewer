//! Workspace-wide source guards (grading cycle 3, rows 13/14): each turns a rule the
//! docs state into a failing test, so the rule cannot rot while the docs keep saying it.
//!
//! - every file with `unsafe` code has a row in docs/architecture.md "Unsafe", and every
//!   row still names a file that has some;
//! - no source file grows past [`MAX_LINES`] unless it is on the allowlist below WITH a
//!   reason (and an allowlisted file that shrank back under is taken off it);
//! - no networking API is used anywhere (gpuviewer makes no network calls: Unix sockets
//!   and named pipes only).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Every `.rs` file under `crates/`, as a path relative to `crates/`.
fn sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if p.file_name()
                    .is_some_and(|n| n == "target" || n == "fixtures")
                {
                    continue;
                }
                walk(&p, root, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                let rel = p
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((rel, std::fs::read_to_string(&p).unwrap_or_default()));
            }
        }
    }
    let root = repo().join("crates");
    let mut out = Vec::new();
    walk(&root, &root, &mut out);
    out.sort();
    assert!(
        out.len() > 100,
        "found only {} sources under crates/",
        out.len()
    );
    out
}

/// Code lines (comment lines dropped) — what the guards look at.
fn code_lines(src: &str) -> impl Iterator<Item = &str> {
    src.lines().filter(|l| {
        let t = l.trim_start();
        !t.starts_with("//") && !t.starts_with("/*") && !t.starts_with('*')
    })
}

fn has_unsafe_code(src: &str) -> bool {
    code_lines(src).any(|l| {
        [
            "unsafe {",
            "unsafe fn",
            "unsafe impl",
            "unsafe extern",
            "unsafe(",
            "#[unsafe(",
        ]
        .iter()
        .any(|k| l.contains(k))
    })
}

/// `a/{x,y}.rs` → `a/x.rs`, `a/y.rs` (one brace group at most, as the table writes them).
fn expand(pattern: &str) -> Vec<String> {
    match (pattern.find('{'), pattern.find('}')) {
        (Some(a), Some(b)) if a < b => pattern[a + 1..b]
            .split(',')
            .map(|alt| format!("{}{}{}", &pattern[..a], alt, &pattern[b + 1..]))
            .collect(),
        _ => vec![pattern.to_string()],
    }
}

#[test]
fn every_file_with_unsafe_code_is_in_the_inventory() {
    let doc = std::fs::read_to_string(repo().join("docs/architecture.md")).unwrap();
    let section = doc
        .split("\n## Unsafe")
        .nth(1)
        .and_then(|s| s.split("\n## ").next())
        .expect("docs/architecture.md has an \"## Unsafe\" section");
    let mut listed = BTreeSet::new();
    for table_line in section.lines().filter(|l| l.starts_with('|')) {
        let where_cell = table_line.split('|').nth(1).unwrap_or("");
        let mut rest = where_cell;
        while let Some(a) = rest.find('`') {
            let Some(b) = rest[a + 1..].find('`') else {
                break;
            };
            let tok = &rest[a + 1..a + 1 + b];
            if tok.ends_with(".rs") {
                listed.extend(expand(tok));
            }
            rest = &rest[a + 1 + b + 1..];
        }
        // The tests-only row lists its files in the second cell.
        if where_cell.contains("tests") {
            let second = table_line.split('|').nth(2).unwrap_or("");
            let mut rest = second;
            while let Some(a) = rest.find('`') {
                let Some(b) = rest[a + 1..].find('`') else {
                    break;
                };
                let tok = &rest[a + 1..a + 1 + b];
                if tok.ends_with(".rs") {
                    listed.extend(expand(tok));
                }
                rest = &rest[a + 1 + b + 1..];
            }
        }
    }
    let with_unsafe: BTreeSet<String> = sources()
        .into_iter()
        // This file names the keywords it searches for.
        .filter(|(p, src)| p != "tui/tests/code_quality.rs" && has_unsafe_code(src))
        .map(|(p, _)| p)
        .collect();
    let missing: Vec<_> = with_unsafe.difference(&listed).collect();
    let stale: Vec<_> = listed.difference(&with_unsafe).collect();
    assert!(
        missing.is_empty(),
        "files with unsafe code missing from docs/architecture.md \"Unsafe\": {missing:?}"
    );
    assert!(
        stale.is_empty(),
        "docs/architecture.md \"Unsafe\" lists files with no unsafe code: {stale:?}"
    );
}

/// The size past which a source file needs a stated reason.
const MAX_LINES: usize = 1200;

/// Files allowed past [`MAX_LINES`], each with the reason it is one file. Raising a limit
/// here is a decision; the test fails when a file outgrows its entry by more than 10%
/// (or shrinks under MAX_LINES — take it off the list then).
const LONG_FILES: &[(&str, usize, &str)] = &[
    (
        "tui/src/app/tests.rs",
        3_000,
        "TUI integration tests over one App fixture; split by mode is the planned next step",
    ),
    (
        "history/src/tests.rs",
        2_050,
        "store/recorder/writer behaviour tests sharing one seeded-db fixture set",
    ),
    (
        "tui/tests/launch_artifacts.rs",
        2_050,
        "one hermetic harness that runs the real binary; every CLI surface in one place \
         (cycle 4: + doctor's home-as-~ privacy run)",
    ),
    (
        "tui/tests/packaging.rs",
        2_400,
        "every forking packaging test holds one in-file exec lock (the ETXTBSY race) and \
         forks_outside_the_lock_are_never_added scans this one file for unguarded forks \
         (cycle 4: + the per-crate `cargo package --list` allowlist and release-day pins; \
         checklist cycle 2: + the tap-dispatch and CHANGELOG signal-key pins; checklist \
         cycle 3: + the CI-soak docs pin and the unmeasured GPU-sleep claim pin; checklist \
         cycle 4: + the narration-shape table every site/draft quote is matched against)",
    ),
    (
        "core/tests/intel_fixtures.rs",
        2_150,
        "fixture-tree tests, one per i915/xe dialect case (CI floors count them)",
    ),
    (
        "core/tests/amd_fixtures.rs",
        1_800,
        "fixture-tree tests, one per gpu_metrics revision/sysfs case (CI floors count them)",
    ),
    (
        "core/src/tests.rs",
        1_320,
        "cross-module core tests (registry, mock, events wiring)",
    ),
    (
        "history/src/store.rs",
        1_320,
        "the SQLite schema, migrations and every query in one place (load-bearing open order)",
    ),
    (
        "tui/src/collector.rs",
        1_250,
        "the Engine tick loop; backoff, scale and hooks already live in submodules",
    ),
];

#[test]
fn no_source_file_grows_past_the_limit_without_a_reason() {
    let mut problems = Vec::new();
    for (path, src) in sources() {
        let n = src.lines().count();
        match LONG_FILES.iter().find(|(p, _, _)| *p == path) {
            Some((_, limit, why)) => {
                assert!(!why.is_empty());
                if n > *limit {
                    problems.push(format!("{path}: {n} lines, over its allowlisted {limit}"));
                } else if n <= MAX_LINES {
                    problems.push(format!(
                        "{path}: {n} lines, back under {MAX_LINES} — take it off LONG_FILES"
                    ));
                }
            }
            None if n > MAX_LINES => problems.push(format!(
                "{path}: {n} lines, past {MAX_LINES} with no reason in LONG_FILES — split it"
            )),
            None => {}
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// gpuviewer makes no network calls (docs/honesty.md, SECURITY.md): the tray⇄GUI stream
/// is a Unix socket or a named pipe. A networking API anywhere in the source fails here;
/// `tools/assert-no-inet.sh` and `tests/no_network.rs` watch the running binaries.
#[test]
fn no_networking_api_is_used() {
    const BANNED: &[&str] = &[
        "TcpStream",
        "TcpListener",
        "UdpSocket",
        "ToSocketAddrs",
        "SocketAddr",
        "lookup_host",
    ];
    let mut hits = Vec::new();
    for (path, src) in sources() {
        // The runtime no-network test binds a loopback socket on purpose: it is the
        // control that proves its own detector sees a socket.
        if path == "tui/tests/no_network.rs" || path == "tui/tests/code_quality.rs" {
            continue;
        }
        for (i, line) in code_lines(&src).enumerate() {
            let net = line.contains("std::net::")
                && !line.contains("std::net::Shutdown")
                && !line.contains("std::os::unix::net");
            if net || BANNED.iter().any(|b| line.contains(b)) {
                hits.push(format!("{path}:{}: {}", i + 1, line.trim()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "networking APIs in the source:\n{}",
        hits.join("\n")
    );
    // And no HTTP/network client crate in any manifest.
    for entry in std::fs::read_dir(repo().join("crates")).unwrap().flatten() {
        let manifest = entry.path().join("Cargo.toml");
        let Ok(m) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        for c in [
            "reqwest",
            "ureq",
            "hyper",
            "isahc",
            "attohttpc",
            "curl",
            "tokio",
        ] {
            assert!(
                !m.lines()
                    .any(|l| l.trim_start().starts_with(&format!("{c} "))
                        || l.trim_start().starts_with(&format!("{c}="))
                        || l.trim_start().starts_with(&format!("{c}."))),
                "{} depends on {c}",
                manifest.display()
            );
        }
    }
}
