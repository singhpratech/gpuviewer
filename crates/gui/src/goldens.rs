//! Golden image hashes of the GUI's key screens: the SHA-256 of every pixel iced_test's
//! tiny-skia renderer draws for the `snapshots.rs` fixture (seeded mock recording + live
//! frames, `fixed_now`), compared with
//! `crates/gui/tests/goldens/<screen>-<os>-<arch>-tiny-skia.sha256`.
//! A layout, colour, font or wording change fails here.
//!
//! After an intended change:
//!
//! ```sh
//! UPDATE_GOLDENS=1 cargo test -p gpuviewer-gui goldens
//! ```
//!
//! On a mismatch the rendered PNG is written to the temp dir (path in the message) so the
//! change can be looked at before accepting it.
//!
//! Determinism: the renders run in a CHILD test process with `TZ=UTC` (wall-clock text is
//! local time) and `ICED_TEST_BACKEND=tiny-skia` pinned. On Linux the child also gets a
//! `FONTCONFIG_FILE` naming one EMPTY font dir, so the bundled Fira fonts are the only
//! fonts (cosmic-text otherwise loads every system font, and a glyph's fallback face —
//! and so its pixels — would depend on what the machine has installed). Windows and
//! macOS always load their system font dirs, and tiny-skia's SIMD paths differ between
//! x86_64 and aarch64, so hashes are kept per OS + architecture. A pair with no recorded
//! hashes yet (or a machine whose local zone is not UTC on an OS that ignores TZ) skips
//! with a note rather than passing silently; record one on that platform with
//! UPDATE_GOLDENS=1. Committed today: linux-x86_64.
//!
//! On CI the skip is not available: with `CI=true` and tiny-skia pinned, a platform with
//! no hashes FAILS (`unrecorded_verdict`) unless it is named in
//! `GPV_GUI_GOLDENS_PENDING` (comma-separated `<os>-<arch>`), which ci.yml sets — in
//! plain sight — for the pairs whose hashes still await a first CI recording (its
//! "Record GUI golden hashes" step prints them for committing).

use std::path::{Path, PathBuf};

use crate::app::{Message, Screen};
use crate::snapshots::{app_on, render};

const CHILD_ENV: &str = "GPV_GUI_GOLDEN_CHILD";
/// Platforms CI may still run with no recorded hashes (see the module docs).
const PENDING_ENV: &str = "GPV_GUI_GOLDENS_PENDING";

/// What a run that compared NOTHING means: a note off CI, a failure on CI where the
/// renderer is pinned — unless this platform is explicitly listed as pending. A
/// zero-comparison golden run used to pass green on every non-Linux CI leg.
fn unrecorded_verdict(
    ci: bool,
    pinned: bool,
    arch: &str,
    pending: Option<&str>,
) -> Result<&'static str, String> {
    let listed = pending.is_some_and(|p| p.split(',').any(|a| a.trim() == arch));
    match (ci && pinned, listed) {
        (false, _) => Ok("skipped (not CI with tiny-skia pinned)"),
        (true, true) => Ok("skipped: listed in GPV_GUI_GOLDENS_PENDING"),
        (true, false) => Err(format!(
            "no GUI golden hashes for {arch} on CI with tiny-skia pinned — record them \
             (UPDATE_GOLDENS=1) or list {arch} in {PENDING_ENV}"
        )),
    }
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/goldens")
}

fn screens() -> Vec<(&'static str, crate::app::App)> {
    vec![
        ("dashboard", app_on(Screen::Live, false)),
        ("dashboard-light", app_on(Screen::Live, true)),
        ("replay", app_on(Screen::Replay, false)),
        ("timeline", {
            let mut a = app_on(Screen::Timeline, false);
            let _ = a.update(Message::TlZoom(2));
            a
        }),
        ("process-record", app_on(Screen::Record, false)),
        ("overview", app_on(Screen::Overview, false)),
        ("settings", {
            // The footer prints paths: pin them (the fixture db lives under a per-run
            // temp dir; the binaries are found or not depending on the build).
            let mut a = app_on(Screen::Settings, false);
            a.db_path = Some(PathBuf::from("/data/gpuviewer/history-mock.db"));
            a.gpuviewer_bin = Some(PathBuf::from("/opt/gpuviewer/gpuviewer"));
            a.tray_bin = Some(PathBuf::from("/opt/gpuviewer/gpuviewer-tray"));
            a
        }),
        ("report", app_on(Screen::Report, false)),
    ]
}

#[test]
#[ignore = "run by gui_goldens_match in a TZ=UTC, tiny-skia child process"]
fn gui_goldens_child() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    use chrono::{Offset, TimeZone};
    let utc = chrono::Local
        .timestamp_millis_opt(1_781_100_000_000)
        .single()
        .is_some_and(|t| t.offset().fix().local_minus_utc() == 0);
    if !utc {
        eprintln!("GUI goldens skipped: local time is not UTC and TZ=UTC was not honored");
        return;
    }
    let update = std::env::var_os("UPDATE_GOLDENS").is_some();
    let arch = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    let dir = golden_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    let mut checked = 0;
    let mut unrecorded = Vec::new();
    let screens = screens();
    let total = screens.len();
    for (name, app) in screens {
        let snap = render(&app, &[]);
        // iced_test names the file `<stem>-<renderer>.sha256`.
        let stem = dir.join(format!("{name}-{arch}.golden"));
        let file = dir.join(format!("{name}-{arch}-tiny-skia.sha256"));
        if update {
            let _ = std::fs::remove_file(&file);
            assert!(snap.matches_hash(&stem).unwrap());
            continue;
        }
        if !file.exists() {
            unrecorded.push(name);
            continue;
        }
        checked += 1;
        if !snap.matches_hash(&stem).unwrap() {
            let (stem, png) = render_paths(&std::env::temp_dir(), name);
            // iced_test only WRITES a missing image (an existing one is compared): remove
            // the file it really writes, or the PNG left to look at is a stale render.
            let _ = std::fs::remove_file(&png);
            let _ = snap.matches_image(&stem);
            failures.push(format!(
                "{name}: pixels changed (render written to {})",
                png.display()
            ));
        }
    }
    // A platform is all-or-nothing: once ANY screen has a hash here, a screen without one
    // is a failure, never a quiet skip (a new screen must be recorded with the rest).
    if checked > 0 && !unrecorded.is_empty() {
        failures.push(format!(
            "{unrecorded:?}: no hash recorded for {arch} while {checked} other screen(s) have \
             one — record them with UPDATE_GOLDENS=1"
        ));
    } else if checked == 0 && !update {
        let ci = std::env::var("CI").is_ok_and(|v| v == "true");
        let pinned = std::env::var("ICED_TEST_BACKEND").is_ok_and(|v| v == "tiny-skia");
        let pending = std::env::var(PENDING_ENV).ok();
        match unrecorded_verdict(ci, pinned, &arch, pending.as_deref()) {
            Ok(why) => {
                eprintln!("GUI goldens: no hashes recorded for {arch} yet — all {total} {why}")
            }
            Err(e) => failures.push(e),
        }
    }
    assert!(
        failures.is_empty(),
        "GUI goldens changed (UPDATE_GOLDENS=1 cargo test -p gpuviewer-gui goldens to accept):\n{}",
        failures.join("\n")
    );
    if checked > 0 {
        assert_eq!(checked, total, "every screen is compared on {arch}");
    }
    eprintln!("GUI goldens: {checked} of {total} screen(s) compared on {arch}");
}

/// `(stem handed to iced_test, the PNG it actually writes)` for a mismatching screen:
/// iced_test appends `-<renderer>` to the stem.
fn render_paths(dir: &Path, name: &str) -> (PathBuf, PathBuf) {
    (
        dir.join(format!("gpuviewer-gui-golden-{name}.png")),
        dir.join(format!("gpuviewer-gui-golden-{name}-tiny-skia.png")),
    )
}

/// The mismatch render is removed at the path iced_test writes (the stem plus
/// `-tiny-skia`), so a second mismatch never leaves the FIRST render behind to inspect.
#[test]
fn a_mismatch_render_path_is_the_one_iced_test_writes() {
    let (stem, png) = render_paths(Path::new("/x"), "dashboard");
    let stem = stem.to_string_lossy().into_owned();
    let written = format!("{}-tiny-skia.png", stem.trim_end_matches(".png"));
    assert_eq!(png.to_string_lossy(), written);
}

#[test]
fn an_unrecorded_platform_fails_on_ci_unless_listed_pending() {
    assert!(unrecorded_verdict(false, true, "windows-x86_64", None).is_ok());
    assert!(unrecorded_verdict(true, false, "windows-x86_64", None).is_ok());
    let err = unrecorded_verdict(true, true, "windows-x86_64", None).unwrap_err();
    assert!(err.contains("windows-x86_64"), "{err}");
    assert!(unrecorded_verdict(true, true, "windows-x86_64", Some("macos-aarch64")).is_err());
    assert!(unrecorded_verdict(
        true,
        true,
        "windows-x86_64",
        Some("macos-aarch64, windows-x86_64")
    )
    .is_ok());
    // A prefix is not a match.
    assert!(unrecorded_verdict(true, true, "windows-x86", Some("windows-x86_64")).is_err());
}

#[test]
fn gui_goldens_match() {
    let exe = std::env::current_exe().unwrap();
    let mut cmd = std::process::Command::new(exe);
    cmd.args([
        "--exact",
        "goldens::gui_goldens_child",
        "--ignored",
        "--nocapture",
    ])
    .env(CHILD_ENV, "1")
    .env("TZ", "UTC")
    .env("ICED_TEST_BACKEND", "tiny-skia")
    // The settings screen prints the config-file path: one fixed home on every OS.
    .env("XDG_CONFIG_HOME", "/home/user/.config")
    .env("HOME", "/home/user")
    .env("APPDATA", "C:\\Users\\user\\AppData\\Roaming")
    .env("USERPROFILE", "C:\\Users\\user");
    if cfg!(target_os = "linux") {
        // fontconfig with one empty font dir: no system font can reach a pixel.
        let dir =
            std::env::temp_dir().join(format!("gpuviewer-gui-goldens-{}", std::process::id()));
        let fonts = dir.join("no-fonts");
        std::fs::create_dir_all(&fonts).unwrap();
        let conf = dir.join("fonts.conf");
        std::fs::write(
            &conf,
            format!(
                "<?xml version=\"1.0\"?>\n<fontconfig><dir>{}</dir></fontconfig>\n",
                fonts.display()
            ),
        )
        .unwrap();
        cmd.env("FONTCONFIG_FILE", &conf);
    }
    let out = cmd.output().expect("spawn the golden child");
    // The empty-fonts scratch dir is per run: remove it (it used to pile up in /tmp).
    if cfg!(target_os = "linux") {
        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("gpuviewer-gui-goldens-{}", std::process::id())),
        );
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("1 passed"),
        "the golden child did not run: {text}"
    );
}
