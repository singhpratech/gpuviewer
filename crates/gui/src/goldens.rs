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
//! UPDATE_GOLDENS=1. Exact hashes committed today: linux-x86_64 (fingerprints below
//! cover the rest).
//!
//! On CI the skip is not available: with `CI=true` and tiny-skia pinned, a platform with
//! no hashes FAILS (`unrecorded_verdict`) unless it is named in
//! `GPV_GUI_GOLDENS_PENDING` (comma-separated `<os>-<arch>`).
//!
//! **Every platform compares something.** Beside the exact hashes, each screen has a
//! platform-independent FINGERPRINT recorded on linux-x86_64
//! (`tests/goldens/<screen>.fingerprint`): the mean luminance of each cell of a
//! [`FP_COLS`]×[`FP_ROWS`] grid over the render. A platform with no exact hashes yet
//! (windows-x86_64, macos-aarch64) compares its render against the fingerprint within a
//! tolerance ([`fp_compare`]) — anti-aliasing, SIMD rounding, a fallback glyph or an
//! OS-specific line of text (a path, a menu hint) move a few cells a little; a moved
//! panel, a missing chart, a wrong colour or an empty screen moves many cells a lot and
//! FAILS. So CI asserts `checked == total` on all three OSes. Exact per-OS hashes remain
//! the stricter check: ci.yml's "Record GUI golden hashes" step prints them for
//! committing, and a platform that has them compares exactly.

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

/// Fingerprint grid: columns × rows of cells, each the mean luminance (0..=255) of the
/// pixels in it. At the 1440×980 fixture size a cell is 30×~33 px.
pub const FP_COLS: u32 = 48;
pub const FP_ROWS: u32 = 30;
/// A cell "differs" when its mean luminance moved more than this (of 255).
const FP_CELL_TOL: u8 = 18;
/// At most this share of cells may differ (OS-specific text, fallback glyphs).
const FP_MAX_DIFF_SHARE: f64 = 0.04;
/// …and the whole-screen mean absolute change must stay under this (of 255).
const FP_MAX_MEAN_ABS: f64 = 3.0;

/// The fingerprint of an RGBA image: [`FP_COLS`]×[`FP_ROWS`] mean luminances, row-major.
pub fn fingerprint(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let (w, h) = (w.max(1), h.max(1));
    let mut sum = vec![0u64; (FP_COLS * FP_ROWS) as usize];
    let mut n = vec![0u64; sum.len()];
    for y in 0..h {
        let cy = (y * FP_ROWS / h).min(FP_ROWS - 1);
        for x in 0..w {
            let cx = (x * FP_COLS / w).min(FP_COLS - 1);
            let i = ((y * w + x) * 4) as usize;
            let Some(p) = rgba.get(i..i + 3) else {
                continue;
            };
            // Rec. 601 luma, integer.
            let l = (299 * u64::from(p[0]) + 587 * u64::from(p[1]) + 114 * u64::from(p[2])) / 1000;
            let c = (cy * FP_COLS + cx) as usize;
            sum[c] += l;
            n[c] += 1;
        }
    }
    sum.iter()
        .zip(&n)
        .map(|(s, n)| (s / (*n).max(1)) as u8)
        .collect()
}

/// A fingerprint as committed: one line of hex per grid row.
pub fn fp_to_text(fp: &[u8]) -> String {
    fp.chunks(FP_COLS as usize)
        .map(|row| row.iter().map(|v| format!("{v:02x}")).collect::<String>() + "\n")
        .collect()
}

/// Parse [`fp_to_text`]; `None` for anything else.
pub fn fp_from_text(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let line = line.trim();
        if line.len() != FP_COLS as usize * 2 {
            return None;
        }
        for i in (0..line.len()).step_by(2) {
            out.push(u8::from_str_radix(line.get(i..i + 2)?, 16).ok()?);
        }
    }
    (out.len() == (FP_COLS * FP_ROWS) as usize).then_some(out)
}

/// Whether `got` matches the reference fingerprint `want` within the tolerance (see the
/// module docs); `Err` says by how much it does not.
pub fn fp_compare(want: &[u8], got: &[u8]) -> Result<(), String> {
    if want.len() != got.len() || want.is_empty() {
        return Err("fingerprint sizes differ".into());
    }
    let diffs: Vec<u8> = want.iter().zip(got).map(|(a, b)| a.abs_diff(*b)).collect();
    let over = diffs.iter().filter(|d| **d > FP_CELL_TOL).count();
    let share = over as f64 / diffs.len() as f64;
    let mean = diffs.iter().map(|d| f64::from(*d)).sum::<f64>() / diffs.len() as f64;
    if share > FP_MAX_DIFF_SHARE || mean > FP_MAX_MEAN_ABS {
        return Err(format!(
            "{over} of {} cells moved by more than {FP_CELL_TOL} (limit {:.0}%), mean change \
             {mean:.2} (limit {FP_MAX_MEAN_ABS})",
            diffs.len(),
            FP_MAX_DIFF_SHARE * 100.0
        ));
    }
    Ok(())
}

/// Where the fingerprints are recorded from (and so compared exactly-ish everywhere).
const FP_REFERENCE: &str = "linux-x86_64";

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
    let mut by_fingerprint = 0;
    let mut unrecorded = Vec::new();
    let screens = screens();
    let total = screens.len();
    for (name, app) in screens {
        let snap = render(&app, &[]);
        // iced_test names the file `<stem>-<renderer>.sha256`.
        let stem = dir.join(format!("{name}-{arch}.golden"));
        let file = dir.join(format!("{name}-{arch}-tiny-skia.sha256"));
        let fp_file = dir.join(format!("{name}.fingerprint"));
        if update {
            let _ = std::fs::remove_file(&file);
            assert!(snap.matches_hash(&stem).unwrap());
            if arch == FP_REFERENCE {
                let (w, h, px) = crate::snapshots::pixels(&snap);
                std::fs::write(&fp_file, fp_to_text(&fingerprint(w, h, &px))).unwrap();
            }
            continue;
        }
        if !file.exists() {
            // No exact hashes here yet: the platform-independent fingerprint still
            // compares this render (module docs).
            if let Some(want) = std::fs::read_to_string(&fp_file)
                .ok()
                .and_then(|t| fp_from_text(&t))
            {
                let (w, h, px) = crate::snapshots::pixels(&snap);
                checked += 1;
                by_fingerprint += 1;
                if let Err(e) = fp_compare(&want, &fingerprint(w, h, &px)) {
                    let (stem, png) = render_paths(&std::env::temp_dir(), name);
                    let _ = std::fs::remove_file(&png);
                    let _ = snap.matches_image(&stem);
                    failures.push(format!(
                        "{name}: off its fingerprint — {e} (render written to {})",
                        png.display()
                    ));
                }
                continue;
            }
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
    eprintln!(
        "GUI goldens: {checked} of {total} screen(s) compared on {arch} ({} exact, \
         {by_fingerprint} by fingerprint)",
        checked - by_fingerprint
    );
}

/// The fingerprint tolerance accepts what differs between platforms and rejects what a
/// regression looks like — measured on the real fixture: the dashboard against itself
/// with a few cells nudged (anti-aliasing) and one text row replaced (an OS-specific
/// path) passes; another screen, the light theme, a blank render, or a panel moved by
/// a quarter of the width fails. And the committed fingerprints parse, one per screen.
#[test]
fn fingerprints_tolerate_platform_noise_and_catch_regressions() {
    let fp = |app: &crate::app::App| {
        let (w, h, px) = crate::snapshots::pixels(&render(app, &[]));
        fingerprint(w, h, &px)
    };
    let dark = fp(&app_on(Screen::Live, false));
    assert_eq!(fp_from_text(&fp_to_text(&dark)).as_deref(), Some(&dark[..]));
    assert!(fp_compare(&dark, &dark).is_ok());
    // Platform noise: every cell ±1, plus one whole row of cells rewritten (text).
    let mut noisy: Vec<u8> = dark
        .iter()
        .enumerate()
        .map(|(i, v)| {
            if i % 2 == 0 {
                v.saturating_add(1)
            } else {
                v.saturating_sub(1)
            }
        })
        .collect();
    for v in &mut noisy[(FP_COLS * 12) as usize..(FP_COLS * 13) as usize] {
        *v = v.wrapping_add(40);
    }
    assert!(
        fp_compare(&dark, &noisy).is_ok(),
        "{:?}",
        fp_compare(&dark, &noisy)
    );
    // Regressions.
    let light = fp(&app_on(Screen::Live, true));
    assert!(fp_compare(&dark, &light).is_err(), "the other theme");
    let overview = fp(&app_on(Screen::Overview, false));
    assert!(fp_compare(&dark, &overview).is_err(), "another screen");
    assert!(
        fp_compare(&dark, &vec![0; dark.len()]).is_err(),
        "a blank render"
    );
    let shifted: Vec<u8> = dark
        .chunks(FP_COLS as usize)
        .flat_map(|row| {
            let k = FP_COLS as usize / 4;
            row[k..]
                .iter()
                .chain(&row[..k])
                .copied()
                .collect::<Vec<_>>()
        })
        .collect();
    assert!(
        fp_compare(&dark, &shifted).is_err(),
        "a layout moved sideways"
    );
    // Every screen has a committed fingerprint (recorded with the Linux hashes).
    for (name, _) in screens() {
        let path = golden_dir().join(format!("{name}.fingerprint"));
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
            panic!("{}: {e} (UPDATE_GOLDENS=1 on linux-x86_64)", path.display())
        });
        assert!(
            fp_from_text(&text).is_some(),
            "{name}: malformed fingerprint"
        );
    }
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
