//! The training manual's tray reel (`docs/manual/tray-menu.gif`). The menu and tooltip
//! are drawn by the desktop, not by this crate, so the reel is static frames: the real
//! icon pixels (`icon::rgba`) for every state, and the real headline, tooltip body and
//! menu labels — computed by `status` from a real `gpuviewer --json --once --mock` run
//! recording into a scratch db. `tools/make-manual.py` lays them out as a panel, a
//! tooltip and a menu.
//!
//! ```sh
//! cargo build -p gpuviewer-tui
//! cargo test -p gpuviewer-tray -- --ignored --exact manual::manual_frames
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::json;

use crate::app::{pause_label, MENU_ABOUT, MENU_AUTOSTART, MENU_OPEN, MENU_QUIT};
use crate::icon;
use crate::status::{self, IconState, Status};

fn frames_root() -> PathBuf {
    std::env::var_os("GPV_MANUAL_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/manual-frames"))
}

/// The gpuviewer binary to record from: `$GPV_GPUVIEWER`, else the workspace's debug
/// build.
fn gpuviewer() -> PathBuf {
    std::env::var_os("GPV_GPUVIEWER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let exe = if cfg!(windows) {
                "gpuviewer.exe"
            } else {
                "gpuviewer"
            };
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/debug")
                .join(exe)
        })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The menu, top to bottom, as the frontends build it (`None` = a separator).
fn menu(headline: &str, paused: bool) -> Vec<Option<String>> {
    vec![
        Some(headline.to_string()),
        None,
        Some(MENU_OPEN.into()),
        Some(pause_label(paused).into()),
        Some(format!("☐ {MENU_AUTOSTART}")),
        Some(MENU_ABOUT.into()),
        None,
        Some(MENU_QUIT.into()),
    ]
}

#[test]
#[ignore = "writes the training manual's tray frames (needs a built gpuviewer)"]
fn manual_frames() {
    let bin = gpuviewer();
    assert!(
        bin.exists(),
        "{} not found — `cargo build -p gpuviewer-tui` first (or set GPV_GPUVIEWER)",
        bin.display()
    );
    let scratch =
        std::env::temp_dir().join(format!("gpuviewer-tray-manual-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    // A mock session recording into a scratch db, every data/config dir redirected.
    let out = Command::new(&bin)
        .args(["--json", "--once", "--mock", "--db"])
        .arg(scratch.join("h.db"))
        .env("HOME", &scratch)
        .env("XDG_DATA_HOME", &scratch)
        .env("XDG_CONFIG_HOME", &scratch)
        .env("LOCALAPPDATA", &scratch)
        .env("APPDATA", &scratch)
        .env("USERPROFILE", &scratch)
        .env("GPUVIEWER_RECORDER", "gpuviewer-tray")
        .output()
        .expect("run gpuviewer");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    let _ = std::fs::remove_dir_all(&scratch);

    // Folded exactly as the supervisor folds the child's stdout — up to (not including)
    // the run's stop mark: the tray is shown mid-session, recording.
    let mut s = Status::default();
    s.child_spawned(false);
    let mut now = 0;
    for line in stdout.lines() {
        if line.contains("\"recording_stopped\"") {
            break;
        }
        s.apply_line(line);
        if let Some(ts) = serde_json::from_str::<serde_json::Value>(line)
            .ok()
            .and_then(|v| v.get("ts_ms").and_then(serde_json::Value::as_u64))
        {
            now = now.max(ts);
        }
    }
    let headline = status::headline(&s);
    assert!(headline.contains("recording"), "{headline}");
    let body = status::body_lines(&s, now + 500);
    let state = status::icon_state(&s, now + 500);
    let mut paused = Status::default();
    paused.child_spawned(true);
    let paused_headline = status::headline(&paused);

    let icons: serde_json::Map<String, serde_json::Value> = [
        ("busy", IconState::Busy),
        ("idle", IconState::Idle),
        ("throttling", IconState::Throttling),
        ("lost", IconState::Lost),
        ("unknown", IconState::Unknown),
    ]
    .into_iter()
    .map(|(k, st)| (k.to_string(), json!(hex(&icon::rgba(st)))))
    .collect();
    let current = format!("{state:?}").to_lowercase();
    let frames = json!([
        {"scene": {"icon": current, "tooltip": false, "menu": null},
         "cursor": null, "caption": "gpuviewer-tray: the recorder lives in the system tray", "hold_ms": 1700},
        {"scene": {"icon": current, "tooltip": true, "menu": null},
         "cursor": "icon", "caption": "Hover the icon: what it records, and every GPU at a glance", "hold_ms": 2800},
        {"scene": {"icon": "legend", "tooltip": false, "menu": null},
         "cursor": null, "caption": "Its color is the state: busy · idle · throttling · lost · unknown", "hold_ms": 2400},
        {"scene": {"icon": current, "tooltip": false, "menu": {"paused": false, "hover": null}},
         "cursor": "icon", "click": true, "caption": "Click (right-click on some desktops) for the menu", "hold_ms": 1700},
        {"scene": {"icon": current, "tooltip": false, "menu": {"paused": false, "hover": 2}},
         "cursor": "item:2", "caption": "Open gpuviewer: the desktop app (or the TUI in a terminal)", "hold_ms": 1700},
        {"scene": {"icon": current, "tooltip": false, "menu": {"paused": false, "hover": 3}},
         "cursor": "item:3", "caption": "Pause recording: live view stays, nothing is written", "hold_ms": 1700},
        {"scene": {"icon": current, "tooltip": false, "menu": {"paused": false, "hover": 4}},
         "cursor": "item:4", "caption": "Start at login: record from the moment you log in", "hold_ms": 1700},
        {"scene": {"icon": current, "tooltip": false, "menu": {"paused": false, "hover": 5}},
         "cursor": "item:5", "caption": "About gpuviewer: version, license and credits", "hold_ms": 1700},
        {"scene": {"icon": current, "tooltip": false, "menu": {"paused": false, "hover": 7}},
         "cursor": "item:7", "caption": "Quit stops recording (cleanly, with a stop mark)", "hold_ms": 1700},
    ]);
    let script = json!({
        "name": "tray-menu",
        "title": "Tray menu",
        "kind": "tray",
        "icon_size": icon::SIZE,
        "icons": icons,
        "headline": headline,
        "body": body,
        "paused_headline": paused_headline,
        "menu": menu(&headline, false),
        "frames": frames,
    });
    // Nothing identifying this machine may reach the manual.
    let text = script.to_string();
    let needles = ["USER", "LOGNAME", "USERNAME", "HOME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .chain(std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() >= 3);
    for n in needles {
        assert!(
            !text.contains(&n),
            "the tray frames contain a private string"
        );
    }
    let dir = frames_root().join("tray-menu");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("script.json"),
        serde_json::to_string_pretty(&script).unwrap(),
    )
    .unwrap();
    eprintln!("wrote {}", dir.display());
}
