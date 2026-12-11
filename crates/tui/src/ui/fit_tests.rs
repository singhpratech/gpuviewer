//! Single-line text at the default 80 columns (checklist 1.1, 1.5, 5.3) and the
//! recorded-but-unreported strips (checklist row 5), through the real `ui::render`.
//!
//! The bar: no line is clipped mid-word or mid-number — a cut is between whole words and
//! marked "…" (a hard clip once showed "ollama (pid 777" for pid 7777) — and every state
//! word of the process pane (the filter being typed, the active filter and what it
//! hides, tree, all GPUs) survives at 80×24.

use std::path::{Path, PathBuf};

use gpuviewer_core::absence::cause;
use gpuviewer_core::{DeviceId, DynamicSample, ProcessKind, ProcessSample, StaticInfo, Vendor};
use gpuviewer_history::{DataSource, Recorder, SqliteStore};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::KeyCode;
use ratatui::Terminal;

use super::clip::{cuts_a_number, ELLIPSIS};
use crate::app::App;
use crate::collector::{test_collector, Collector};

fn draw(app: &App, w: u16, h: u16) -> String {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    let shared = std::sync::Arc::clone(&app.collector_shared());
    let sh = shared.lock().unwrap();
    t.draw(|f| super::render(f, app, &sh)).unwrap();
    t.backend().to_string()
}

fn proc(pid: u32, name: &str, mem_gib: u64) -> ProcessSample {
    ProcessSample {
        pid,
        name: name.into(),
        kind: ProcessKind::Compute,
        mem_bytes: Some(mem_gib << 30),
        util_pct: Some(10.0),
        ..Default::default()
    }
}

/// The process pane's top border row (the title lives there).
fn proc_title(screen: &str) -> String {
    screen
        .lines()
        .find(|l| l.contains("processes") || l.contains("procs"))
        .unwrap_or_default()
        .to_string()
}

fn key(app: &mut App, c: char) {
    app.handle_key(KeyCode::Char(c));
}

/// Checklist 1.1 at the default terminal: the title used to run past the border and lose
/// every state word ("+9 cols hi┐"). Each state now shows — the needle while typing, the
/// active filter and how many rows it hides, tree, all GPUs — and the rows of an
/// all-GPUs list say which GPU they are on even when the gpu column does not fit.
#[test]
fn process_title_keeps_every_state_word_at_80_columns() {
    let mut app = App::new(test_collector(None));
    {
        let shared = app.collector_shared();
        let mut sh = shared.lock().unwrap();
        sh.processes[0] = vec![
            proc(48213, "python", 8),
            proc(7777, "Xorg", 1),
            proc(1203, "glxgears", 1),
        ];
        sh.processes[1] = vec![proc(31337, "blender", 4)];
    }
    let base = proc_title(&draw(&app, 80, 24));
    assert!(base.contains("processes · mem↓"), "{base}");
    assert!(!base.contains("hi┐"), "no word cut by the border: {base}");

    key(&mut app, '/');
    key(&mut app, 'p');
    key(&mut app, 'y');
    let typing = proc_title(&draw(&app, 80, 24));
    assert!(
        typing.contains("/py▏"),
        "the needle shows while typed: {typing}"
    );
    assert!(typing.contains("hides 2"), "{typing}");
    app.handle_key(KeyCode::Enter);
    let screen = draw(&app, 80, 24);
    let active = proc_title(&screen);
    assert!(
        active.contains("/py") || active.contains("filter \"py\""),
        "{active}"
    );
    assert!(
        active.contains("hides 2"),
        "a filtered list says so: {active}"
    );
    assert!(
        screen.contains("48213"),
        "the 5-digit pid is whole:\n{screen}"
    );
    assert!(!screen.contains("Xorg"), "{screen}");

    // Clear the filter; tree and all-GPUs each say so on their own.
    key(&mut app, '/');
    app.handle_key(KeyCode::Backspace);
    app.handle_key(KeyCode::Enter);
    key(&mut app, 'T');
    let tree = proc_title(&draw(&app, 80, 24));
    assert!(tree.contains("tree"), "{tree}");
    key(&mut app, 'T');
    key(&mut app, 'u');
    let screen = draw(&app, 80, 24);
    let all = proc_title(&screen);
    assert!(all.contains("all GPUs"), "{all}");
    assert!(
        screen.contains("[1] blender") && screen.contains("[0] python"),
        "rows from several GPUs carry their GPU when the column does not fit:\n{screen}"
    );
    assert!(screen.contains("[gpu] name"), "{screen}");

    // Everything at once: the filter and its count outrank the rest, and what had to go
    // is marked "…", never cut mid-word.
    key(&mut app, 'T');
    key(&mut app, '/');
    key(&mut app, 'o');
    app.handle_key(KeyCode::Enter);
    let both = proc_title(&draw(&app, 80, 24));
    assert!(
        both.contains("/o") || both.contains("filter \"o\""),
        "{both}"
    );
    assert!(both.contains(ELLIPSIS), "dropped words are marked: {both}");
    // Wide, every word in full.
    let wide = proc_title(&draw(&app, 220, 40));
    for want in ["filter \"o\"", "hides", "all GPUs", "tree", "mem↓"] {
        assert!(wide.contains(want), "{want}: {wide}");
    }
}

/// A demo recording opened as `gpuviewer view` opens a file.
fn viewer(db: &Path) -> App {
    let store = SqliteStore::open_readonly(db).unwrap();
    let infos: Vec<StaticInfo> = store
        .devices()
        .unwrap()
        .into_iter()
        .map(crate::static_info_from_row)
        .collect();
    let collector = Collector::stationary(infos, Some(db.to_path_buf()));
    App::viewer(collector, store, "t.gpvr".into())
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("gpv-fit-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Checklist 1.5/5.3: the timeline readout and the story rows at 80 columns (and every
/// width down to 20) never end on part of a number. The demo's nearest event names
/// ollama, pid 7777 — a hard clip read "(pid 777".
#[test]
fn timeline_readout_and_story_rows_never_cut_a_number() {
    let dir = scratch("demo");
    let db = dir.join("demo.db");
    let t0 = 1_767_268_800_000;
    crate::seed_demo(&db, t0, t0 + 8 * 3_600_000).unwrap();
    let mut app = viewer(&db);
    key(&mut app, 't');
    let w = app.timeline_window().expect("timeline loaded");
    let line = |width: u16| -> String {
        super::timeline::timeline_status_line(&app, w, "99%", "20.4 GiB", width)
            .spans
            .iter()
            .map(|s| s.content.to_string())
            .collect()
    };
    let full = line(1000);
    assert!(
        full.split("(pid ")
            .skip(1)
            .any(|t| t.chars().take_while(char::is_ascii_digit).count() >= 4),
        "the nearest event carries a 4+ digit pid: {full}"
    );
    for width in 20..=120u16 {
        let got = line(width);
        assert!(
            super::clip::width(&got) <= usize::from(width),
            "{width}: {got}"
        );
        assert!(!cuts_a_number(&got, &full), "{width}: {got}");
        if got != full {
            assert!(got.ends_with(ELLIPSIS), "{width}: a cut is marked: {got}");
        }
    }
    let screen = draw(&app, 80, 24);
    let status = screen
        .lines()
        .find(|l| l.contains(" cursor "))
        .expect("the readout row");
    assert!(
        !status.contains("(pid 777 ") && !status.contains("(pid 777\""),
        "{status}"
    );

    // Every event the recording holds, as a story row at every narrow width.
    let events = w.events.clone();
    assert!(!events.is_empty());
    for e in &events {
        let full: String = super::story::event_line(e)
            .spans
            .iter()
            .map(|s| s.content.to_string())
            .collect();
        for width in 20..=100usize {
            let got: String = super::story::fitted_event_line(e, width)
                .spans
                .iter()
                .map(|s| s.content.to_string())
                .collect();
            assert!(super::clip::width(&got) <= width, "{width}: {got}");
            assert!(!cuts_a_number(&got, &full), "{width}: {got} (of {full})");
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// One integrated GPU whose rows hold clocks but never util or VRAM (the Intel iGPU).
fn seed_igpu(path: &Path, t0: u64) {
    let (store, _) = SqliteStore::open_recording(path, DataSource::Real).unwrap();
    let mut rec = Recorder::new(store);
    let dev = DeviceId("0000:00:02.0".into());
    rec.store_mut()
        .register_device(&dev, "Intel UHD Graphics 770", Vendor::Intel, None)
        .unwrap();
    for k in 0..600u64 {
        let s = DynamicSample {
            ts_ms: t0 + k * 1000,
            sm_clock_mhz: Some(300 + (k % 7) as u32 * 100),
            ..Default::default()
        };
        rec.observe(&dev, &s, &[]);
    }
    rec.flush();
}

/// Checklist row 5: a device whose rows ARE recorded but carry no util/VRAM drew blank
/// timeline strips — exactly what a recording gap looks like — and replay said only
/// "util — REPLAY". With the device collected now (the live TUI's replay/timeline) the
/// strips, the readout and the replay titles say what is known: VRAM is a device fact
/// (an iGPU has none), util's cause is today's, labeled "now".
#[test]
fn recorded_igpu_strips_say_why_they_are_empty() {
    let dir = scratch("igpu");
    let db = dir.join("igpu.db");
    let t0 = 1_767_268_800_000;
    seed_igpu(&db, t0);
    let mut app = viewer(&db);
    {
        let shared = app.collector_shared();
        let mut sh = shared.lock().unwrap();
        sh.infos[0].backend = "intel".into();
        let mut now = DynamicSample {
            ts_ms: t0 + 700_000,
            sm_clock_mhz: Some(700),
            ..Default::default()
        };
        now.note_absent("mem_used_bytes", cause::INTEGRATED);
        now.note_absent("util_pct", cause::NEEDS_PRIVILEGE);
        sh.latest[0] = Some(now);
    }
    let replay = draw(&app, 120, 30);
    assert!(
        replay.contains("util — not recorded · now needs root (fdinfo)"),
        "{replay}"
    );
    assert!(replay.contains("vram — n/a on this device"), "{replay}");

    key(&mut app, 't');
    let screen = draw(&app, 120, 30);
    assert!(
        screen.contains(
            "recorded, but no vram reading — integrated GPU: no VRAM — it shares system RAM"
        ),
        "{screen}"
    );
    assert!(
        screen.contains("recorded, but no util reading — now: a device figure needs every"),
        "{screen}"
    );
    assert!(
        screen.contains("util — not recorded · now needs root (fdinfo)")
            && screen.contains("vram — n/a on this device"),
        "the cursor readout says why too:\n{screen}"
    );
    // A recorded column with no value is marked on the baseline — not left as a hole.
    assert!(screen.contains("····"), "{screen}");
    // At 80 columns the sentence is cut between words and marked, never mid-word.
    let narrow = draw(&app, 80, 24);
    let strip_text = narrow
        .lines()
        .find(|l| l.contains("recorded, but no util"))
        .expect("the util strip says why at 80 columns");
    assert!(strip_text.contains(ELLIPSIS), "{strip_text}");

    // The device gone (lost): nothing is borrowed from a stale sample.
    {
        let shared = app.collector_shared();
        shared.lock().unwrap().lost[0] = Some(t0 + 800_000);
    }
    let lost = draw(&app, 120, 30);
    assert!(
        lost.contains("recorded, but no util reading — why was not recorded"),
        "{lost}"
    );
    assert!(!lost.contains("needs root"), "{lost}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The empty story wraps instead of ending mid-sentence ("…stalls are"), and the gauge
/// row at 80 columns keeps every number with its unit.
#[test]
fn empty_story_wraps_and_gauges_keep_units_at_80_columns() {
    let app = App::new(test_collector(None));
    let screen = draw(&app, 80, 24);
    assert!(screen.contains("narrated"), "{screen}");
    assert!(
        screen.contains("as they happen"),
        "the whole sentence is there:\n{screen}"
    );
    for l in screen.lines() {
        for unit_cut in ["MH│", "MH ", " M│", "°│", "THROTTL│"] {
            assert!(!l.contains(unit_cut), "{unit_cut:?} in {l}");
        }
    }
}

/// The text of `screen`'s line containing `needle`, up to the first pane border after
/// it (`│`, or the closing quote `TestBackend` prints) — the row as one pane drew it.
fn pane_text_from(screen: &str, needle: &str) -> Option<String> {
    let line = screen.lines().find(|l| l.contains(needle))?;
    let at = line.find(needle)?;
    Some(
        line[at..]
            .split(['│', '"'])
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_string(),
    )
}

/// Checklist 1.5/5.3 (regression, the real i915 iGPU): the live dashboard's absence line
/// — the one that says why every pane is "—" — was hard-cut mid-word at every width
/// ("(i: every reason) · power, power l│" at 120, "(its te│" at 220), and the info
/// panel's driver read "i915 (in-tree, kernel 7.0.0-42-g". At every width from 60 to
/// 220 columns the line is now whole, or cut between whole words and marked "…"; the
/// driver is whole across wrapped rows, or marked.
#[test]
fn igpu_absence_line_and_info_values_fit_at_every_width() {
    let full = {
        let app = crate::goldens::live_igpu_app();
        let shared = app.collector_shared();
        let sh = shared.lock().unwrap();
        super::charts::absence_summary("intel", sh.latest[0].as_ref().unwrap())
            .expect("the iGPU's panes are mostly '—'")
            .full()
    };
    let words: Vec<&str> = full.split_whitespace().collect();
    let driver = "i915 (in-tree, kernel 7.0.0-42-generic)";
    for w in 60..=220u16 {
        let mut app = crate::goldens::live_igpu_app();
        let screen = draw(&app, w, 40);
        let shown = pane_text_from(&screen, " 22/24 ")
            .unwrap_or_else(|| panic!("no absence line at {w} cols:\n{screen}"));
        let shown = format!(" {}", shown.trim_start());
        assert!(
            shown.starts_with(" 22/24 readings unavailable (i:")
                || shown.starts_with(" 22/24 unavailable (i:"),
            "{w}: {shown:?}"
        );
        if shown != full {
            let body = shown.strip_suffix(ELLIPSIS).unwrap_or(&shown);
            assert!(
                shown.ends_with(ELLIPSIS)
                    || body.ends_with("(i: every reason)")
                    || body.ends_with("(i: why)"),
                "{w}: cut without a mark: {shown:?}"
            );
            // A whole word of the full text (a cut drops a dangling ':' or ',').
            let bare = |t: &str| t.trim_end_matches([':', ',']).to_string();
            let last = body.split_whitespace().last().unwrap_or_default();
            assert!(
                words.iter().any(|x| bare(x) == bare(last)) || last == "them:",
                "{w}: the cut ends mid-word ({last:?}): {shown:?}"
            );
            assert!(!cuts_a_number(&shown, &full), "{w}: {shown:?}");
        }

        // The info panel: the driver row and its continuation rows.
        app.handle_key(KeyCode::Char('i'));
        let screen = draw(&app, w, 40);
        let lines: Vec<Vec<char>> = screen.lines().map(|l| l.chars().collect()).collect();
        let (row, col) = lines
            .iter()
            .enumerate()
            .find_map(|(y, l)| {
                let s: String = l.iter().collect();
                s.find("│driver ").map(|b| (y, s[..b].chars().count() + 1))
            })
            .unwrap_or_else(|| panic!("no driver row at {w} cols:\n{screen}"));
        let value_at = col + 14;
        let cell = |l: &Vec<char>, from: usize| -> String {
            l.iter()
                .skip(from)
                .take_while(|c| **c != '│' && **c != '"')
                .collect::<String>()
                .trim_end()
                .to_string()
        };
        let mut parts = vec![cell(&lines[row], value_at)];
        for l in &lines[row + 1..] {
            let label: String = l.iter().skip(col).take(14).collect();
            if !label.trim().is_empty() {
                break;
            }
            parts.push(cell(l, value_at));
        }
        let joined = parts.join(" ");
        assert!(
            joined == driver || joined.ends_with(ELLIPSIS),
            "{w}: the driver is cut without a mark: {joined:?}\n{screen}"
        );
        assert!(!cuts_a_number(&joined, driver), "{w}: {joined:?}");
    }
}
