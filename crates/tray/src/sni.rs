//! Linux frontend: a StatusNotifierItem over D-Bus (ksni). No GTK — KDE Plasma, Cinnamon
//! (xapp-sn-watcher), XFCE/MATE/LXQt with their SNI plugins, and GNOME with the
//! AppIndicator extension all host it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{MenuItem, ToolTip};

use crate::app::{now_ms, Controller, Snapshot, REFRESH};
use crate::icon;

struct SniTray {
    ctl: Arc<Controller>,
    snap: Snapshot,
    quit: mpsc::Sender<()>,
}

impl SniTray {
    fn refresh(&mut self) {
        self.snap = self.ctl.snapshot(now_ms());
    }
}

impl ksni::Tray for SniTray {
    fn id(&self) -> String {
        "gpuviewer-tray".into()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::Hardware
    }

    fn title(&self) -> String {
        self.snap.headline.clone()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![ksni::Icon {
            width: icon::SIZE as i32,
            height: icon::SIZE as i32,
            data: icon::rgba_to_argb(icon::rgba(self.snap.icon)),
        }]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.snap.headline.clone(),
            description: self.snap.body.join("\n"),
            ..Default::default()
        }
    }

    /// Left click.
    fn activate(&mut self, _x: i32, _y: i32) {
        self.ctl.open_viewer();
        self.refresh();
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: self.snap.headline.clone(),
                enabled: false,
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Open gpuviewer".into(),
                activate: Box::new(|t: &mut Self| {
                    t.ctl.open_viewer();
                    t.refresh();
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: if self.snap.paused {
                    "Resume recording".into()
                } else {
                    "Pause recording".into()
                },
                activate: Box::new(|t: &mut Self| {
                    t.ctl.toggle_pause();
                    t.refresh();
                }),
                ..Default::default()
            }
            .into(),
            CheckmarkItem {
                label: "Start at login".into(),
                checked: self.snap.autostart,
                activate: Box::new(|t: &mut Self| {
                    t.ctl.toggle_autostart();
                    t.refresh();
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "About gpuviewer".into(),
                icon_name: "help-about".into(),
                activate: Box::new(|t: &mut Self| {
                    t.ctl.show_about();
                    t.refresh();
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit (stop recording)".into(),
                icon_name: "application-exit".into(),
                // Never block the D-Bus thread on the child's shutdown: hand it to main.
                activate: Box::new(|t: &mut Self| {
                    let _ = t.quit.send(());
                }),
                ..Default::default()
            }
            .into(),
        ]
    }

    fn watcher_offline(&self, reason: ksni::OfflineReason) -> bool {
        log!(
            "gpuviewer-tray: no system tray host right now ({reason:?}) — still recording; \
             the icon appears when a StatusNotifierItem host starts"
        );
        true
    }
}

/// Run until Quit (menu) or a termination signal; then stop the recorder cleanly.
pub fn run(ctl: Arc<Controller>, term: Arc<AtomicBool>) -> Result<(), String> {
    let (quit_tx, quit_rx) = mpsc::channel();
    let tray = SniTray {
        snap: ctl.snapshot(now_ms()),
        ctl: Arc::clone(&ctl),
        quit: quit_tx,
    };
    // Assume a host will exist: launched at login, the tray can start before the panel.
    // The recorder runs regardless; the icon shows up once a watcher registers it.
    let handle = tray
        .assume_sni_available(true)
        .spawn()
        .map_err(|e| format!("cannot register the tray icon over D-Bus: {e}"))?;
    let mut last = Instant::now();
    loop {
        match quit_rx.recv_timeout(Duration::from_millis(250)) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if term.load(Ordering::SeqCst) || handle.is_closed() {
            break;
        }
        if last.elapsed() >= REFRESH {
            last = Instant::now();
            let snap = ctl.snapshot(now_ms());
            handle.update(|t| {
                if t.snap != snap {
                    t.snap = snap;
                }
            });
        }
    }
    // Stop the recorder first (bounded by STOP_GRACE), then drop the icon.
    ctl.quit();
    handle.shutdown().wait();
    Ok(())
}
