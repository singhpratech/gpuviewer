//! Windows/macOS frontend: tauri-apps' tray-icon (Shell_NotifyIcon / NSStatusItem),
//! driven by tao's event loop on the main thread as tray-icon requires.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tao::event::{Event, StartCause};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::app::{now_ms, Controller, Snapshot, REFRESH};
use crate::icon;

/// Windows caps a notification-area tooltip at 128 UTF-16 units including the NUL.
#[cfg(windows)]
const TOOLTIP_MAX: Option<usize> = Some(127);
#[cfg(not(windows))]
const TOOLTIP_MAX: Option<usize> = None;

enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    Tick,
}

fn tray_icon_image(state: crate::status::IconState) -> Option<Icon> {
    Icon::from_rgba(icon::rgba(state), icon::SIZE, icon::SIZE).ok()
}

struct Items {
    header: MenuItem,
    open: MenuItem,
    about: MenuItem,
    pause: MenuItem,
    autostart: CheckMenuItem,
    quit: MenuItem,
}

impl Items {
    fn new(snap: &Snapshot) -> Self {
        Self {
            header: MenuItem::new(&snap.headline, false, None),
            open: MenuItem::new("Open gpuviewer", true, None),
            about: MenuItem::new("About gpuviewer", true, None),
            pause: MenuItem::new(pause_label(snap.paused), true, None),
            autostart: CheckMenuItem::new("Start at login", true, snap.autostart, None),
            quit: MenuItem::new("Quit (stop recording)", true, None),
        }
    }

    fn menu(&self) -> Menu {
        let menu = Menu::new();
        let sep1 = PredefinedMenuItem::separator();
        let sep2 = PredefinedMenuItem::separator();
        let _ = menu.append_items(&[
            &self.header,
            &sep1,
            &self.open,
            &self.pause,
            &self.autostart,
            &self.about,
            &sep2,
            &self.quit,
        ]);
        menu
    }

    fn apply(&self, snap: &Snapshot) {
        self.header.set_text(&snap.headline);
        self.pause.set_text(pause_label(snap.paused));
        self.autostart.set_checked(snap.autostart);
    }
}

fn pause_label(paused: bool) -> &'static str {
    if paused {
        "Resume recording"
    } else {
        "Pause recording"
    }
}

/// Run until Quit (menu) or a termination signal; then stop the recorder cleanly.
/// `icon_required` (a `--smoke-exit-after` run, `Options::icon_required`): an icon that
/// cannot be created stops the recorder cleanly and exits 1 — otherwise it is logged and
/// the tray keeps recording without one.
pub fn run(ctl: Arc<Controller>, term: Arc<AtomicBool>, icon_required: bool) -> Result<(), String> {
    #[allow(unused_mut)]
    let mut event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    #[cfg(target_os = "macos")]
    {
        // A menu-bar extra, not a Dock app.
        use tao::platform::macos::{ActivationPolicy, EventLoopExtMacOS};
        event_loop.set_activation_policy(ActivationPolicy::Accessory);
    }

    let proxy = event_loop.create_proxy();
    TrayIconEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Tray(e));
    }));
    let proxy = event_loop.create_proxy();
    MenuEvent::set_event_handler(Some(move |e| {
        let _ = proxy.send_event(UserEvent::Menu(e));
    }));
    let proxy = event_loop.create_proxy();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(250));
        if proxy.send_event(UserEvent::Tick).is_err() {
            break;
        }
    });

    let mut snap = ctl.snapshot(now_ms());
    let items = Items::new(&snap);
    let mut tray: Option<TrayIcon> = None;
    let mut last = Instant::now();
    let mut force = false;

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;
        let mut quit = false;
        match event {
            // macOS: the status item must be created once the loop is running.
            Event::NewEvents(StartCause::Init) => {
                let mut b = TrayIconBuilder::new()
                    .with_menu(Box::new(items.menu()))
                    .with_menu_on_left_click(false)
                    .with_tooltip(ctl.tooltip(now_ms(), TOOLTIP_MAX));
                if let Some(i) = tray_icon_image(snap.icon) {
                    b = b.with_icon(i);
                }
                match b.build() {
                    Ok(t) => {
                        // The launch smoke greps this line (ci.yml): proof, not an exit code.
                        log!("gpuviewer-tray: tray icon created");
                        tray = Some(t);
                    }
                    Err(e) if icon_required => {
                        log!(
                            "gpuviewer-tray: cannot create the tray icon ({e}) — failing this \
                             --smoke-exit-after run"
                        );
                        ctl.quit();
                        *control_flow = ControlFlow::ExitWithCode(1);
                        return;
                    }
                    Err(e) => {
                        log!("gpuviewer-tray: cannot create the tray icon ({e}) — still recording")
                    }
                }
            }
            Event::UserEvent(UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            })) => ctl.open_viewer(),
            Event::UserEvent(UserEvent::Menu(e)) => {
                if e.id == *items.open.id() {
                    ctl.open_viewer();
                } else if e.id == *items.about.id() {
                    ctl.show_about();
                } else if e.id == *items.pause.id() {
                    ctl.toggle_pause();
                } else if e.id == *items.autostart.id() {
                    ctl.toggle_autostart();
                } else if e.id == *items.quit.id() {
                    quit = true;
                }
                force = true; // reflect the action at once
            }
            Event::UserEvent(UserEvent::Tick) => {
                quit = term.load(Ordering::SeqCst);
            }
            _ => {}
        }
        if quit {
            if let Some(t) = &tray {
                let _ = t.set_tooltip(Some("gpuviewer — stopping…"));
            }
            ctl.quit();
            tray.take();
            *control_flow = ControlFlow::Exit;
            return;
        }
        if force || last.elapsed() >= REFRESH {
            force = false;
            last = Instant::now();
            let next = ctl.snapshot(now_ms());
            if let Some(t) = &tray {
                let _ = t.set_tooltip(Some(ctl.tooltip(now_ms(), TOOLTIP_MAX)));
                if next.icon != snap.icon {
                    let _ = t.set_icon(tray_icon_image(next.icon));
                }
            }
            if next != snap {
                items.apply(&next);
                snap = next;
            }
        }
    })
}
