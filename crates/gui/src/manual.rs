//! The animated training manual's GUI frames (`docs/manual/gui-*.gif`), rendered from the
//! REAL app: the seeded mock fixture of `snapshots.rs`, driven through real `Message`s —
//! clicks land through iced_test on the widget under the cursor, wheel and drag gestures go
//! through the chart's own canvas handler, keys through the app's key handler. Nothing is
//! drawn by hand; only the pointer, the caption bar and the key badge are composed on top
//! afterwards, by `tools/make-manual.py`, from the positions recorded here.
//!
//! ```sh
//! ICED_TEST_BACKEND=tiny-skia cargo test -p gpuviewer-gui -- --ignored --exact manual::manual_frames
//! python3 tools/make-manual.py target/manual-frames docs/manual
//! ```
//!
//! Privacy: only the mock backend and the seeded fixture db are on screen. Every frame's
//! text is checked against this machine's user name, home directory and host name before
//! it is written — a leak fails the run instead of landing in a committed GIF.

use std::path::{Path, PathBuf};

use iced::keyboard::{key::Named, Key, Modifiers};
use iced::{mouse, Event, Point, Rectangle};
use iced_test::selector::Candidate;
use iced_test::simulator::Snapshot;
use iced_test::Simulator;
use serde_json::json;

use crate::app::{App, KillAsk, Message, Metric, Range, Screen, Shown};
use crate::chart::Gesture;
use crate::snapshots::{app_on, has_text, simulator};
use crate::theme::ThemePref;
use crate::view;
use crate::view::dashboard::HERO_CHART_ID;

/// The manual's window: big enough for the full layout (rail, chart, sparklines,
/// drawer summary), small enough that a 1:1 GIF frame keeps 13 px text readable.
const W: f32 = 1120.0;
const H: f32 = 760.0;
/// Reels about the drawer scroll the body down to it, in a slightly taller window.
const H_TALL: f32 = 900.0;

/// Where the frames go: `$GPV_MANUAL_DIR`, else `<workspace>/target/manual-frames`.
pub(crate) fn frames_root() -> PathBuf {
    std::env::var_os("GPV_MANUAL_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/manual-frames"))
}

/// Strings that must never appear in a manual frame: this machine's identity (read
/// before the generator points HOME at a neutral directory).
fn private_needles() -> Vec<String> {
    let mut v = Vec::new();
    for var in ["USER", "LOGNAME", "USERNAME"] {
        if let Ok(u) = std::env::var(var) {
            if u.len() >= 3 && u != "root" && u != "you" {
                v.push(u);
            }
        }
    }
    if let Some(h) = std::env::var_os("HOME") {
        let h = h.to_string_lossy().into_owned();
        if h.len() > 1 && h != NEUTRAL_HOME {
            v.push(h);
        }
    }
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        let h = h.trim().to_string();
        if h.len() >= 3 && h != "localhost" {
            v.push(h);
        }
    }
    v
}

/// The home directory the Settings screen's paths are resolved against in the manual.
const NEUTRAL_HOME: &str = "/home/you";

/// Every text on screen that names this machine (user, home, host).
pub(crate) fn leaks(sim: &mut Simulator<'_, Message>, needles: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let _ = sim.find(|c: Candidate<'_>| {
        if let Candidate::Text { content, .. } = c {
            if needles.iter().any(|n| content.contains(n.as_str())) {
                out.push(content.to_string());
            }
        }
        None::<()>
    });
    out
}

/// One GIF's worth of frames: the app it drives, the frames written so far, and where
/// the (composited) pointer currently is.
struct Reel {
    name: String,
    title: String,
    dir: PathBuf,
    app: App,
    size: (f32, f32),
    cursor: Option<Point>,
    /// How far the dashboard body is scrolled down (px).
    scroll: f32,
    frames: Vec<serde_json::Value>,
    private: Vec<String>,
}

impl Reel {
    fn new(name: &str, title: &str, app: App) -> Reel {
        Reel::sized(name, title, app, (W, H))
    }

    fn sized(name: &str, title: &str, mut app: App, size: (f32, f32)) -> Reel {
        let dir = frames_root().join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        app.win_w = size.0;
        Reel {
            name: name.into(),
            title: title.into(),
            dir,
            app,
            size,
            cursor: None,
            scroll: 0.0,
            frames: Vec::new(),
            private: PRIVATE.get().cloned().unwrap_or_else(private_needles),
        }
    }

    /// A simulator over the current state, the dashboard body scrolled down by
    /// `self.scroll` px — a real wheel event over the body's own scrollbar, replayed on
    /// every fresh simulator so each frame (and each hit test) sees the same offset.
    fn base(&self) -> Simulator<'_, Message> {
        let mut sim = simulator(self.size, view::view(&self.app));
        if self.scroll > 0.0 {
            let p = Point::new(self.size.0 - 5.0, self.size.1 * 0.5);
            sim.point_at(p);
            let _ = sim.simulate([
                moved(p),
                Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Pixels {
                        x: 0.0,
                        y: -self.scroll,
                    },
                }),
            ]);
        }
        sim
    }

    /// [`Self::base`] with the pointer (if any) really over it: hover styles, tooltips
    /// and the chart's hover readout are the app's own.
    fn sim(&self) -> Simulator<'_, Message> {
        let mut sim = self.base();
        if let Some(p) = self.cursor {
            sim.point_at(p);
            let _ = sim.simulate([moved(p)]);
        }
        sim
    }

    /// Snapshot `sim` after checking it names nothing of this machine.
    fn snap(&self, sim: &mut Simulator<'_, Message>) -> Snapshot {
        let leaked = leaks(sim, &self.private);
        assert!(
            leaked.is_empty(),
            "{}: frame {} would publish this machine's identity: {leaked:?}",
            self.name,
            self.frames.len()
        );
        sim.snapshot(&self.app.pal().iced_theme())
            .expect("snapshot renders")
    }

    /// Append a rendered snapshot as the next frame.
    fn push(
        &mut self,
        snap: &Snapshot,
        caption: &str,
        hold_ms: u64,
        click: bool,
        key: Option<&str>,
    ) {
        let file = format!("frame-{:03}.png", self.frames.len());
        save_png(snap, &self.dir, &file);
        self.frames.push(json!({
            "png": file,
            "caption": caption,
            "cursor": self.cursor.map(|p| [p.x, p.y]),
            "click": click,
            "key": key,
            "hold_ms": hold_ms,
        }));
    }

    /// Render the current state (hover included) and append it.
    fn frame(&mut self, caption: &str, hold_ms: u64, click: bool, key: Option<&str>) {
        let snap = {
            let mut sim = self.sim();
            self.snap(&mut sim)
        };
        self.push(&snap, caption, hold_ms, click, key);
    }

    fn shot(&mut self, caption: &str, hold_ms: u64) {
        self.frame(caption, hold_ms, false, None);
    }

    /// The centre of the visible text `needle` (exact match, else the first containing it).
    fn locate(&self, needle: &str) -> Point {
        let mut sim = self.base();
        let mut find = |exact: bool| {
            let n = needle.to_string();
            sim.find(move |c: Candidate<'_>| match c {
                Candidate::Text {
                    content,
                    visible_bounds: Some(v),
                    ..
                } if v.width > 0.0
                    && v.height > 0.0
                    && (if exact {
                        content == n.as_str()
                    } else {
                        content.contains(n.as_str())
                    }) =>
                {
                    Some(v.center())
                }
                _ => None,
            })
            .ok()
        };
        find(true)
            .or_else(|| find(false))
            .unwrap_or_else(|| panic!("{}: {needle:?} is not on screen", self.name))
    }

    /// Scroll the dashboard body so the text `needle` sits `top` px below the window's
    /// top edge (clamped by the scrollable itself at the end of the page).
    fn scroll_to(&mut self, needle: &str, top: f32) {
        self.scroll = 0.0;
        let y = {
            let mut sim = self.base();
            let n = needle.to_string();
            sim.find(move |c: Candidate<'_>| match c {
                Candidate::Text {
                    content, bounds, ..
                } if content.contains(n.as_str()) => Some(bounds.y),
                _ => None,
            })
            .unwrap_or_else(|_| panic!("{}: no {needle:?} to scroll to", self.name))
        };
        self.scroll = (y - top).max(0.0);
    }

    /// The hero chart's bounds on screen.
    fn chart(&self) -> Rectangle {
        let mut sim = self.base();
        let want = iced::widget::Id::from(HERO_CHART_ID);
        sim.find(move |c: Candidate<'_>| match c {
            Candidate::Container {
                id: Some(id),
                visible_bounds: Some(v),
                ..
            } if *id == want => Some(v),
            _ => None,
        })
        .expect("the hero chart is on screen")
    }

    /// Where an icon-only control is: the centre of every point within `radius` of
    /// `near` where a real click sends a message `want` accepts.
    fn probe(&self, near: Point, radius: f32, want: impl Fn(&Message) -> bool) -> Point {
        let mut hits = Vec::new();
        let step = 4.0;
        let n = (radius / step) as i32;
        for iy in -n..=n {
            for ix in -n..=n {
                let p = Point::new(near.x + ix as f32 * step, near.y + iy as f32 * step);
                let mut sim = self.base();
                sim.point_at(p);
                let _ = sim.simulate([moved(p)]);
                let _ = sim.simulate(iced_test::simulator::click());
                if sim.into_messages().any(|m| want(&m)) {
                    hits.push(p);
                }
            }
        }
        assert!(!hits.is_empty(), "{}: no control near {near:?}", self.name);
        let k = hits.len() as f32;
        Point::new(
            hits.iter().map(|p| p.x).sum::<f32>() / k,
            hits.iter().map(|p| p.y).sum::<f32>() / k,
        )
    }

    /// Apply messages the way the runtime would (their tasks are not run).
    fn apply(&mut self, msgs: &[Message]) {
        for m in msgs {
            let _ = self.app.update(m.clone());
        }
    }

    /// Move to `p` (hover shown), click there with the real widget tree, apply what the
    /// click sent, show the result. Returns the messages.
    fn click_at(&mut self, p: Point, caption: &str, after: &str) -> Vec<Message> {
        self.cursor = Some(p);
        self.shot(caption, 700);
        let msgs: Vec<Message> = {
            let mut sim = self.sim();
            let _ = sim.simulate(iced_test::simulator::click());
            sim.into_messages().collect()
        };
        assert!(
            !msgs.is_empty(),
            "{}: the click at {p:?} ({caption}) did nothing",
            self.name
        );
        self.apply(&msgs);
        self.frame(after, 1300, true, None);
        msgs
    }

    fn click(&mut self, needle: &str, caption: &str, after: &str) -> Vec<Message> {
        let p = self.locate(needle);
        self.click_at(p, caption, after)
    }

    /// Press a key: the badge before, the app's real key handler, the result.
    fn key(&mut self, key: Key, mods: Modifiers, badge: &str, caption: &str, after: &str) {
        self.frame(caption, 700, false, Some(badge));
        let _ = self.app.update(crate::app::shortcut(key, mods));
        self.frame(after, 1300, false, Some(badge));
    }

    fn char_key(&mut self, c: &str, caption: &str, after: &str) {
        self.key(
            Key::Character(c.into()),
            Modifiers::empty(),
            c,
            caption,
            after,
        );
    }

    /// Raw mouse events at `at` through the real widget tree; the messages applied.
    fn gesture(&mut self, events: Vec<Event>, at: Point) -> Vec<Message> {
        self.cursor = Some(at);
        let msgs: Vec<Message> = {
            let mut sim = self.sim();
            let _ = sim.simulate(events);
            sim.into_messages().collect()
        };
        self.apply(&msgs);
        msgs
    }

    /// A left-button drag from `a` to `b` in ONE simulator (the chart keeps its press
    /// state), a frame every few steps showing the selection band; `mods` held
    /// throughout (Shift = pan). The release's messages are applied.
    fn drag(&mut self, a: Point, b: Point, mods: Modifiers, caption: &str) -> Vec<Message> {
        self.cursor = Some(a);
        self.shot(caption, 700);
        let steps = 10;
        let mut snaps = Vec::new();
        let msgs: Vec<Message> = {
            let mut sim = self.sim();
            let _ = sim.simulate([Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                mods,
            ))]);
            let _ = sim.simulate([PRESS]);
            for k in 1..=steps {
                let t = k as f32 / steps as f32;
                let p = Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t);
                sim.point_at(p);
                let _ = sim.simulate([moved(p)]);
                if k % 2 == 0 {
                    snaps.push((p, self.snap(&mut sim)));
                }
            }
            let _ = sim.simulate([RELEASE]);
            let _ = sim.simulate([Event::Keyboard(iced::keyboard::Event::ModifiersChanged(
                Modifiers::empty(),
            ))]);
            sim.into_messages().collect()
        };
        for (p, s) in snaps {
            self.cursor = Some(p);
            self.push(&s, caption, 90, false, None);
        }
        self.apply(&msgs);
        msgs
    }

    fn finish(self) {
        let script = json!({
            "name": self.name,
            "title": self.title,
            "size": [self.size.0, self.size.1],
            "scale": 2,
            "frames": self.frames,
        });
        std::fs::write(
            self.dir.join("script.json"),
            serde_json::to_string_pretty(&script).unwrap(),
        )
        .unwrap();
        eprintln!(
            "wrote {} ({} frames)",
            self.dir.display(),
            self.frames.len()
        );
    }
}

/// The identity needles, captured once before HOME is neutralized.
static PRIVATE: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// Write a snapshot as `dir/file` (iced_test writes `<stem>-<renderer>.png` when absent).
fn save_png(snap: &Snapshot, dir: &Path, file: &str) {
    let tmp = dir.join(".tmp");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    assert!(snap.matches_image(tmp.join("shot.png")).unwrap());
    let written = std::fs::read_dir(&tmp)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x == "png"))
        .expect("snapshot png");
    std::fs::rename(&written, dir.join(file)).unwrap();
    std::fs::remove_dir_all(&tmp).ok();
}

fn moved(p: Point) -> Event {
    Event::Mouse(mouse::Event::CursorMoved { position: p })
}

const PRESS: Event = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left));
const RELEASE: Event = Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left));

fn esc() -> Key {
    Key::Named(Named::Escape)
}

fn live() -> App {
    app_on(Screen::Live, false)
}

fn has(msgs: &[Message], f: impl Fn(&Message) -> bool) -> bool {
    msgs.iter().any(f)
}

/// The GPU0 training job (the biggest VRAM holder) — the row the process reels use.
fn train_key(app: &App) -> crate::ledger::ProcKey {
    let d = &app.model.devices[0].id;
    app.model
        .ledger
        .running(d)
        .max_by_key(|r| r.sample.mem_bytes.unwrap_or(0))
        .map(|r| r.key())
        .expect("a running process on GPU0")
}

// ---- the reels ----

fn reel_legend() {
    let mut r = Reel::new("gui-legend", "Live chart & legend chips", live());
    assert_eq!(r.app.shown, Shown::all(), "every series starts on");
    r.shot(
        "The live chart: every reading on one chart, each on its own scale",
        2000,
    );
    r.cursor = Some(r.locate("duty cycle"));
    r.shot(
        "The legend chips ARE the readings: current value and context",
        1800,
    );
    let m = r.click(
        "Temp",
        "Click the Temp chip to hide temperature",
        "Temperature is off the chart — its chip dims",
    );
    assert!(has(&m, |m| matches!(
        m,
        Message::ToggleSeries(Metric::Temp)
    )));
    let m = r.click(
        "Power",
        "Click the Power chip to hide power too",
        "Two series hidden: the rest are easier to read",
    );
    assert!(has(&m, |m| matches!(
        m,
        Message::ToggleSeries(Metric::Power)
    )));
    r.click(
        "Temp",
        "Click Temp again to bring it back",
        "Temperature is back",
    );
    r.click("Power", "…and Power", "Every series on again");
    assert_eq!(r.app.shown, Shown::all());
    r.finish();
}

fn reel_hover() {
    let mut r = Reel::new("gui-hover", "Hover values", live());
    let c = r.chart();
    for (k, fx) in [0.35f32, 0.55, 0.72].into_iter().enumerate() {
        r.cursor = Some(Point::new(c.x + c.width * fx, c.y + c.height * 0.45));
        r.shot(
            if k == 0 {
                "Hover the chart: every series' value at that moment"
            } else {
                "Move along the chart: the readout follows the pointer"
            },
            1500,
        );
    }
    r.finish();
}

fn reel_sparklines() {
    let mut r = Reel::new("gui-sparklines", "Sparkline strip", live());
    r.cursor = Some(r.locate("Power vs limit"));
    r.shot("Under the chart: a sparkline tile for each reading", 1700);
    let m = r.click(
        "Temperature",
        "Click the Temperature tile to promote it",
        "Promoted: temperature is the main chart's only series",
    );
    assert!(has(&m, |m| matches!(m, Message::Promote(Metric::Temp))));
    assert_eq!(r.app.shown.sole(), Some(Metric::Temp));
    let m = r.click(
        "Power vs limit",
        "Click another tile to promote that one instead",
        "Now power, with its limit line",
    );
    assert!(has(&m, |m| matches!(m, Message::Promote(Metric::Power))));
    r.click(
        "Power vs limit",
        "Click the promoted tile again to go back",
        "Every series is back on the main chart",
    );
    assert_eq!(r.app.shown, Shown::all());
    r.finish();
}

fn reel_rail() {
    let mut r = Reel::new("gui-rail", "Device rail", live());
    r.cursor = Some(r.locate("Radeon RX 7900 XTX"));
    r.shot(
        "The device rail: one card per GPU, with its key readings",
        1800,
    );
    let dev = r.locate("DEVICES");
    let chevron = r.probe(Point::new(218.0, dev.y), 16.0, |m| {
        matches!(m, Message::ToggleRail { .. })
    });
    let m = r.click_at(
        chevron,
        "Click the chevron to collapse the rail",
        "Collapsed: chips with util and a status dot — more room for the chart",
    );
    assert!(has(&m, |m| matches!(m, Message::ToggleRail { .. })));
    assert!(r.app.settings.rail_collapsed, "remembered as a setting");
    let chip = r.probe(r.locate("1"), 12.0, |m| {
        matches!(m, Message::OpenDevice { idx: 1, .. })
    });
    let m = r.click_at(
        chip,
        "Click a collapsed card…",
        "…the rail opens on that GPU",
    );
    assert!(has(&m, |m| matches!(m, Message::OpenDevice { idx: 1, .. })));
    assert_eq!(r.app.sel, 1);
    let m = r.click(
        "Intel Arc A770 (mock)",
        "Click any card to switch GPU",
        "The whole dashboard follows the selected GPU",
    );
    assert!(has(&m, |m| matches!(m, Message::SelectDevice(2))));
    r.finish();
}

fn reel_drawer() {
    let mut r = Reel::sized(
        "gui-drawer",
        "Processes & events drawer",
        live(),
        (W, H_TALL),
    );
    r.cursor = Some(r.locate("Processes & events"));
    r.shot("Under the chart: the Processes & events drawer", 1500);
    r.scroll_to("Processes & events", 70.0);
    r.cursor = Some(r.locate("Running · "));
    r.shot("Scroll down: the processes on this GPU, live", 1800);
    let m = r.click(
        "Left the GPU · ",
        "Left the GPU: processes that released it",
        "They stay listed, with whether each is still running (none yet)",
    );
    assert!(has(&m, |m| matches!(m, Message::ProcTab(_))));
    r.scroll_to("What happened", 90.0);
    r.cursor = Some(r.locate("What happened"));
    r.shot(
        "What happened: the session narrated — FACT plainly, guesses LIKELY",
        2200,
    );
    let m = r.click(
        "Warnings",
        "Filter the feed: Warnings",
        "Only warnings and worse",
    );
    assert!(has(&m, |m| matches!(m, Message::FeedFilter(_))));
    r.scroll_to("Processes & events", 70.0);
    let m = r.click(
        "Processes & events",
        "Click the drawer's title to fold it",
        "Folded to one summary line",
    );
    assert!(has(&m, |m| matches!(m, Message::ToggleDrawer { .. })));
    r.click(
        "Processes & events",
        "Click again to open it",
        "Open again — the choice is remembered",
    );
    r.finish();
}

fn reel_processes() {
    let mut r = Reel::sized(
        "gui-processes",
        "Sort, filter, process record",
        live(),
        (W, H_TALL),
    );
    r.scroll_to("Processes & events", 70.0);
    r.cursor = Some(r.locate("VRAM ↓"));
    r.shot("The process table, sorted by VRAM (↓)", 1600);
    let m = r.click(
        "PID",
        "Click a column header to sort by it",
        "Sorted by PID",
    );
    assert!(has(&m, |m| matches!(m, Message::Sort(_))));
    r.click(
        "VRAM",
        "Click VRAM to sort by memory again",
        "Biggest VRAM holder first",
    );
    // The filter box: typed into, one keystroke at a time (the real on_input message).
    let input = {
        let mut sim = r.base();
        sim.find(|c: Candidate<'_>| match c {
            Candidate::TextInput {
                visible_bounds: Some(v),
                ..
            } => Some(v.center()),
            _ => None,
        })
        .expect("the filter input")
    };
    r.cursor = Some(input);
    r.shot(
        "Type in the filter box: name, user, container or command",
        1100,
    );
    for k in 1..="train".len() {
        let _ = r.app.update(Message::Filter("train"[..k].to_string()));
        r.shot(
            "Type in the filter box: name, user, container or command",
            220,
        );
    }
    r.shot("Filtered: only matching rows", 1400);
    let key = train_key(&r.app);
    let row = r.locate("python train.py");
    let m = r.click_at(row, "Click a row to select it", "Selected");
    assert!(has(
        &m,
        |m| matches!(m, Message::SelectProc(k) if *k == key)
    ));
    r.frame(
        "Press Enter (or double-click) to open its record",
        900,
        false,
        Some("Enter"),
    );
    let _ = r.app.update(Message::Key(Key::Named(Named::Enter)));
    assert_eq!(r.app.screen, Screen::Record);
    r.scroll = 0.0;
    r.cursor = None;
    r.frame(
        "The process record: its whole recorded run, peaks, energy, gaps",
        2400,
        false,
        Some("Enter"),
    );
    r.click("← Back", "Back to the dashboard", "Back where you were");
    let _ = r.app.update(Message::Filter(String::new()));
    r.finish();
}

fn reel_end_process() {
    let mut r = Reel::sized(
        "gui-end-process",
        "End a process (with confirmation)",
        live(),
        (W, H_TALL),
    );
    let key = train_key(&r.app);
    r.scroll_to("Processes & events", 70.0);
    r.click("python train.py", "Select the process", "Selected");
    let actions = r.locate("Actions…");
    r.cursor = Some(actions);
    r.shot(
        "Simulated data: Actions… is off, and its tip says why",
        2200,
    );
    // What a real process gets (the menu opens on Actions… / right-click). Opened here
    // by state on the simulated row: the real menu and confirm views render it.
    let _ = r.app.update(Message::ProcMenu(key.clone()));
    r.shot(
        "On a real GPU process, Actions… (or right-click) opens this menu",
        2200,
    );
    let m = r.click(
        "End process (SIGTERM)…",
        "Choose End process…",
        "gpuviewer refuses: a simulated process has nothing to end",
    );
    assert!(has(&m, |m| matches!(m, Message::AskKill(..))));
    assert!(r.app.kill.is_none(), "a simulated row never arms a signal");
    let rec = r.app.model.ledger.find(&key).unwrap().0.sample.clone();
    r.app.kill = Some(KillAsk {
        key: key.clone(),
        pid: rec.pid,
        name: rec.name.clone(),
        user: rec.user.clone(),
        start_ms: rec.start_ms,
        sig: gpuviewer_core::proc_signal::Sig::Term,
    });
    r.app.toast = None;
    r.cursor = None;
    r.shot(
        "For a real process it asks first: what is sent, to whom, which checks run",
        3000,
    );
    r.click("Cancel", "Cancel (or any other key)", "Nothing was sent");
    assert!(r.app.kill.is_none());
    r.finish();
}

fn reel_zoom() {
    let mut r = Reel::new("gui-zoom", "Zoom and pan the chart", live());
    let _ = r.app.update(Message::Range(Range::H1));
    let c = r.chart();
    let mid = Point::new(c.x + c.width * 0.7, c.y + c.height * 0.5);
    r.cursor = Some(mid);
    r.shot(
        "The last hour. Hold Ctrl and scroll the wheel over the chart to zoom",
        1500,
    );
    let wheel = Event::Mouse(mouse::Event::WheelScrolled {
        delta: mouse::ScrollDelta::Lines { x: 0.0, y: 2.0 },
    });
    let ctrl = Event::Keyboard(iced::keyboard::Event::ModifiersChanged(Modifiers::COMMAND));
    for _ in 0..3 {
        let m = r.gesture(vec![ctrl.clone(), wheel.clone()], mid);
        assert!(has(&m, |m| matches!(
            m,
            Message::Chart(Gesture::Zoom { .. })
        )));
        r.frame(
            "Ctrl+wheel up: zoom in, centred on the pointer",
            700,
            false,
            None,
        );
    }
    let a = Point::new(c.x + c.width * 0.3, c.y + c.height * 0.5);
    let b = Point::new(c.x + c.width * 0.55, c.y + c.height * 0.5);
    let m = r.drag(
        a,
        b,
        Modifiers::empty(),
        "Drag across the chart to select a range",
    );
    assert!(has(&m, |m| matches!(
        m,
        Message::Chart(Gesture::Select(..))
    )));
    r.frame(
        "Released: the chart shows exactly that range",
        1500,
        true,
        None,
    );
    let m = r.drag(
        b,
        Point::new(b.x + c.width * 0.3, b.y),
        Modifiers::SHIFT,
        "Shift-drag (or middle-drag) pans back in time",
    );
    assert!(has(&m, |m| matches!(m, Message::Chart(Gesture::Pan(_)))));
    r.frame("Panned: earlier data, same span", 1400, false, None);
    let at = Point::new(c.x + c.width * 0.5, c.y + c.height * 0.5);
    r.cursor = Some(at);
    r.shot("Double-click the chart to reset", 900);
    let m = r.gesture(vec![PRESS, RELEASE, PRESS, RELEASE], at);
    assert!(has(&m, |m| matches!(m, Message::Chart(Gesture::Reset))));
    r.frame("Back to the preset range, following now", 1700, true, None);
    r.finish();
}

fn reel_why() {
    let mut r = Reel::new("gui-why", "The why pill", live());
    r.cursor = Some(r.locate("Thermal throttling since"));
    r.shot(
        "The why pill: what limits this GPU now, and since when",
        2200,
    );
    r.cursor = Some(r.locate("FACT"));
    r.shot(
        "FACT = the driver said so; an inference would read LIKELY",
        2000,
    );
    // The fixture's recording is a separate simulation from its live feed, so what is
    // recorded at the live onset differs. Find (on a scratch copy) which `event` step
    // lands on recorded throttling, so every caption below is true of its frame.
    let rewind = {
        let mut sim = r.sim();
        sim.point_at(r.locate("Rewind to onset →"));
        let _ = sim.simulate(iced_test::simulator::click());
        sim.into_messages().collect::<Vec<_>>()
    };
    assert!(has(&rewind, |m| matches!(m, Message::Rewind(..))));
    let throttled = |app: &App| {
        let mut sim = simulator((W, H), view::view(app));
        has_text(&mut sim, "throttling at") || has_text(&mut sim, "Throttling at")
    };
    // (button label, its message, the caption naming it)
    let moves: [(&str, Message, &str); 4] = [
        (
            "+10s",
            Message::ReplayStep(10_000),
            "+10s steps the recording forward",
        ),
        ("−10s", Message::ReplayStep(-10_000), "−10s steps it back"),
        (
            "event →",
            Message::ReplayEvent(true),
            "event → jumps to the next recorded event",
        ),
        (
            "← event",
            Message::ReplayEvent(false),
            "← event jumps to the previous one",
        ),
    ];
    let route = moves
        .iter()
        .filter_map(|(label, msg, caption)| {
            let mut probe = live();
            for m in &rewind {
                let _ = probe.update(m.clone());
            }
            (0..=4usize)
                .find(|&n| {
                    if n > 0 {
                        let _ = probe.update(msg.clone());
                    }
                    throttled(&probe)
                })
                .map(|n| (n, *label, *caption))
        })
        .min_by_key(|(n, ..)| *n)
        .expect("recorded throttling within 4 steps of the onset");
    let m = r.click(
        "Rewind to onset →",
        "Click Rewind to onset",
        "Replay opens at that moment, from the recording",
    );
    assert!(has(&m, |m| matches!(m, Message::Rewind(..))));
    assert_eq!(r.app.screen, Screen::Replay);
    let (steps, label, caption) = route;
    for k in 0..steps {
        let after = if k + 1 == steps {
            "Recorded throttle bits, counted per 10 s bucket"
        } else {
            "Not throttled in this bucket yet"
        };
        r.click(label, caption, after);
    }
    assert!(
        throttled(&r.app),
        "the last frame shows recorded throttling"
    );
    r.cursor = None;
    r.shot("Every pane as it was at that moment", 1800);
    r.finish();
}

fn reel_timeline() {
    let mut r = Reel::new("gui-timeline", "Timeline", live());
    let m = r.click(
        "Timeline",
        "Click Timeline (or press t)",
        "Every GPU's recorded history, with an event lane on top",
    );
    assert!(has(&m, |m| matches!(m, Message::Nav(Screen::Timeline))));
    r.click(
        "6h",
        "Zoom out: 6 hours",
        "Six hours — the blank band was not recorded",
    );
    r.click("← earlier", "Step back in time", "Earlier");
    r.click("1h", "Zoom in: 1 hour", "One hour, at 10 s resolution");
    let strip = r.locate("GeForce RTX 4090 (mock)");
    let at = r.probe(Point::new(strip.x + 500.0, strip.y + 80.0), 8.0, |m| {
        matches!(m, Message::Rewind(..))
    });
    let m = r.click_at(
        at,
        "Click any moment on a strip…",
        "…and replay opens right there",
    );
    assert!(has(&m, |m| matches!(m, Message::Rewind(..))));
    assert_eq!(r.app.screen, Screen::Replay);
    r.finish();
}

fn reel_replay() {
    let mut r = Reel::new("gui-replay", "Replay", app_on(Screen::Replay, false));
    r.cursor = Some(r.locate("REPLAY"));
    r.shot(
        "Replay: the recording at one moment, every pane as it was",
        2000,
    );
    r.click("+1m", "Step forward a minute", "One minute later");
    r.click("+10s", "Step 10 seconds", "Ten seconds later");
    r.click(
        "event →",
        "Jump to the next event",
        "At the next recorded event",
    );
    let c = r.chart();
    let at = Point::new(c.x + c.width * 0.3, c.y + c.height * 0.5);
    let m = r.gesture(vec![PRESS, RELEASE], at);
    assert!(has(&m, |m| matches!(m, Message::ReplayAt(_))));
    r.frame("Click the chart to move the cursor there", 1600, true, None);
    let m = r.click("Back to live", "Back to live", "Live again");
    assert!(!m.is_empty());
    assert_eq!(r.app.screen, Screen::Live);
    r.finish();
}

fn reel_overview() {
    let mut r = Reel::new("gui-overview", "All-GPUs overview", live());
    let m = r.click(
        "All GPUs overview",
        "Click All GPUs overview (or press o)",
        "One card per GPU: readings, why badge, the last 5 minutes",
    );
    assert!(has(&m, |m| matches!(m, Message::Nav(Screen::Overview))));
    r.cursor = Some(r.locate("THERMAL THROTTLE"));
    r.shot("A badge says what limits each GPU", 1800);
    let m = r.click(
        "Radeon RX 7900 XTX (mock)",
        "Click a card…",
        "…for that GPU's dashboard",
    );
    assert!(has(&m, |m| matches!(m, Message::SelectDevice(1))));
    r.finish();
}

fn reel_settings() {
    let mut r = Reel::new("gui-settings", "Settings", live());
    let gear = r.probe(Point::new(W - 35.0, 26.0), 14.0, |m| {
        matches!(m, Message::Nav(Screen::Settings))
    });
    r.click_at(
        gear,
        "Click the gear (or Ctrl+,)",
        "Settings: one file, every choice explained",
    );
    assert_eq!(r.app.screen, Screen::Settings);
    let m = r.click("Light", "Theme: Light", "Light theme");
    assert!(has(&m, |m| matches!(
        m,
        Message::SetTheme(ThemePref::Light)
    )));
    r.click("°F", "Temperature in °F", "Thresholds convert too");
    r.click("°C", "Back to °C", "°C");
    r.click("Dark", "Theme: Dark", "Dark theme");
    r.cursor = Some(r.locate("Keep recording in the tray"));
    r.shot("The tray keeps recording when this window closes", 2000);
    r.click("Done", "Done", "Back to the dashboard");
    r.finish();
}

fn reel_about() {
    let mut r = Reel::new("gui-about", "About & shortcuts", live());
    let m = r.click(
        "gpuviewer",
        "Click the logo (or press F1)",
        "About: version, author, license, credits",
    );
    assert!(has(&m, |m| matches!(m, Message::About(true))));
    r.cursor = None;
    r.key(esc(), Modifiers::empty(), "Esc", "Esc closes it", "Closed");
    r.char_key(
        "?",
        "Press ? for every keyboard shortcut",
        "The shortcut list — the TUI's keys where they overlap",
    );
    assert!(r.app.shortcuts_open);
    r.key(esc(), Modifiers::empty(), "Esc", "Esc closes it", "Closed");
    r.finish();
}

/// The manual's GUI frames. Ignored: run by hand (see the module docs), then encode
/// with `tools/make-manual.py`. `GPV_MANUAL_ONLY=gui-zoom,gui-why` renders a subset.
#[test]
#[ignore = "writes the training manual's frames (target/manual-frames)"]
fn manual_frames() {
    // The Settings screen prints the config path: resolve it under a neutral home, and
    // capture the real identity first so the leak check still knows it.
    let _ = PRIVATE.set(private_needles());
    std::env::set_var("HOME", NEUTRAL_HOME);
    std::env::set_var("XDG_CONFIG_HOME", format!("{NEUTRAL_HOME}/.config"));
    let only = std::env::var("GPV_MANUAL_ONLY").ok();
    let reels: &[(&str, fn())] = &[
        ("gui-legend", reel_legend),
        ("gui-hover", reel_hover),
        ("gui-sparklines", reel_sparklines),
        ("gui-rail", reel_rail),
        ("gui-drawer", reel_drawer),
        ("gui-processes", reel_processes),
        ("gui-end-process", reel_end_process),
        ("gui-zoom", reel_zoom),
        ("gui-why", reel_why),
        ("gui-timeline", reel_timeline),
        ("gui-replay", reel_replay),
        ("gui-overview", reel_overview),
        ("gui-settings", reel_settings),
        ("gui-about", reel_about),
    ];
    for (name, f) in reels {
        if only
            .as_deref()
            .is_none_or(|o| o.split(',').any(|x| x == *name))
        {
            f();
        }
    }
    // The seeded fixture recording is only scratch.
    if let Some(dir) = crate::snapshots::fixture().db.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// The manual's generator refuses to publish this machine's identity: a frame whose
/// text names the user, home directory or host fails the run. A planted needle (a device
/// name that IS on screen) is caught; the fixture itself names nothing of this machine.
#[test]
fn manual_privacy_guard_catches_a_planted_needle() {
    let app = live();
    let mut sim = simulator((W, H), view::view(&app));
    let planted = crate::fmt::ellipsize(&app.model.devices[0].name, 24);
    assert!(
        !leaks(&mut sim, &[planted]).is_empty(),
        "a planted needle is caught"
    );
    assert_eq!(leaks(&mut sim, &private_needles()), Vec::<String>::new());
}

/// Found while recording the manual: with a SIMULATED process selected, the disabled
/// "Actions…" button's tip said "Select a running process" — false, one was selected.
/// It now gives the true reason; with nothing selected the old hint stays.
#[test]
fn the_actions_tip_names_the_real_reason() {
    use crate::view::procs::{actions_disabled_why, table};
    let mut app = live();
    let why = |app: &App| actions_disabled_why(app, &table(app, None).rows);
    assert!(why(&app).starts_with("Select a running process"));
    let _ = app.update(Message::SelectProc(train_key(&app)));
    assert!(
        why(&app).contains("simulated process (--mock)"),
        "{}",
        why(&app)
    );
    assert!(!why(&app).contains("Select a running process"));
}

/// Found while recording the manual: at 1120 px with the rail open the drawer put the
/// panes side by side (the cut-off was a fixed 1100 px window) and the process table's
/// Process column got no width — "Process" was drawn over "User". The drawer now stacks
/// whenever the processes pane would be narrower than its table, and the header labels
/// never overlap.
#[test]
fn the_process_table_header_never_overlaps() {
    use crate::view::dashboard::drawer_stacks;
    assert!(drawer_stacks(1120.0, false), "1120 px, rail open: stacked");
    assert!(
        !drawer_stacks(1440.0, false),
        "the 1440 px snapshots keep side by side"
    );
    assert!(!drawer_stacks(1280.0, true), "a collapsed rail leaves room");
    for (w, collapsed) in [
        (1120.0, false),
        (1280.0, false),
        (1300.0, true),
        (1440.0, false),
    ] {
        let mut app = live();
        app.win_w = w;
        app.settings.rail_collapsed = collapsed;
        let mut sim = simulator((w, 2000.0), view::view(&app));
        let mut heads = Vec::new();
        let _ = sim.find(|c: Candidate<'_>| {
            if let Candidate::Text {
                content, bounds, ..
            } = c
            {
                if ["PID", "Process", "User"].contains(&content) || content == "VRAM ↓" {
                    heads.push((content.to_string(), bounds));
                }
            }
            None::<()>
        });
        assert!(heads.len() >= 4, "{w}: headers {heads:?}");
        // A column squeezed to nothing lays its label out 0 px wide and draws it over
        // the next one.
        for (h, r) in &heads {
            assert!(
                r.width > 1.0,
                "{w}px: the {h:?} column has no width ({r:?})"
            );
        }
        for (i, (a, ra)) in heads.iter().enumerate() {
            for (b, rb) in &heads[i + 1..] {
                let apart = ra.x + ra.width <= rb.x + 0.5
                    || rb.x + rb.width <= ra.x + 0.5
                    || ra.y + ra.height <= rb.y + 0.5
                    || rb.y + rb.height <= ra.y + 0.5;
                assert!(apart, "{w}px: {a:?} {ra:?} overlaps {b:?} {rb:?}");
            }
        }
    }
}

/// Print every text on screen with its visible bounds (for writing new reels):
/// `cargo test -p gpuviewer-gui -- --ignored manual_texts --nocapture`.
#[test]
#[ignore = "prints the on-screen texts of each screen (writing reels)"]
fn manual_texts() {
    let dump = |app: &App, size: (f32, f32), label: &str| {
        let mut sim = simulator(size, view::view(app));
        eprintln!("== {label}");
        let _ = sim.find(|c: Candidate<'_>| {
            if let Candidate::Text {
                content,
                visible_bounds: Some(v),
                ..
            } = c
            {
                eprintln!("  {:>4.0},{:>4.0} {content:?}", v.x, v.y);
            }
            None::<()>
        });
    };
    for s in [
        Screen::Live,
        Screen::Overview,
        Screen::Timeline,
        Screen::Replay,
        Screen::Settings,
        Screen::Record,
    ] {
        let mut a = app_on(s, false);
        a.win_w = W;
        dump(&a, (W, H_TALL), &format!("{s:?}"));
    }
}
