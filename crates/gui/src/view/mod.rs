//! Rendering. `view(app)` = header + the current screen + the toast. Views never query
//! the database: everything they draw was loaded into `App` by `update`.

pub mod dashboard;
pub mod detail;
pub mod feed;
pub mod overview;
pub mod procs;
pub mod record;
pub mod report;
pub mod settings;
pub mod timeline;
pub mod widgets;

use iced::widget::{button, column, container, mouse_area, opaque, row, scrollable, stack, Space};
use iced::{Alignment, Length};

use crate::app::{App, Message, RecStatus, Screen};
use crate::fmt;
use crate::theme::Pal;
use widgets::*;

pub fn view(app: &App) -> El<'_> {
    let pal = app.pal();
    let body: El<'_> = match app.screen {
        Screen::Live => dashboard::view(app, dashboard::live(app)),
        Screen::Replay => dashboard::view(app, dashboard::replay(app)),
        Screen::Overview => overview::view(app),
        Screen::Timeline => timeline::view(app),
        Screen::Record => record::view(app),
        Screen::Report => report::view(app),
        Screen::Settings => settings::view(app),
    };
    // The header adapts to the window width (two rows below HEADER_WIDE_W).
    // In layout units: the interface scale shrinks the room the header gets.
    // A toast is a line in the page under the header, not an overlay: anchored in a
    // corner it covered the feed's text ("SIGTERM from gpu[toast]").
    let mut page = column![header(app, app.layout_width())];
    if let Some((msg, err, _)) = &app.toast {
        page = page.push(toast(app, msg.clone(), *err));
    }
    let page = page.push(body);
    let mut layers = stack![container(page)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(pal.ground())];
    if app.shortcuts_open {
        layers = layers.push(shortcuts_overlay(app));
    }
    if app.about_open {
        layers = layers.push(about_modal(app));
    }
    if app.info_open {
        layers = layers.push(modal(app, detail::info_box(app)));
    }
    if let Some(e) = &app.event_detail {
        layers = layers.push(modal(app, detail::event_box(app, e)));
    }
    if let Some((title, lines)) = &app.env_view {
        layers = layers.push(modal(app, detail::env_box(app, title, lines)));
    }
    if let Some(a) = &app.kill {
        layers = layers.push(modal(app, procs::confirm(app, a)));
    } else if let Some(k) = &app.proc_menu {
        layers = layers.push(modal(app, procs::menu(app, k)));
    }
    layers.into()
}

/// The toast line: the notice, and Dismiss (it also clears itself after 8 s).
fn toast(app: &App, msg: String, err: bool) -> El<'_> {
    let pal = app.pal();
    container(
        row![
            t(msg, 13.0, if err { pal.red_text } else { pal.text }).width(Length::Fill),
            button(t("Dismiss", 12.0, pal.link))
                .style(pal.link_btn())
                .on_press(Message::DismissToast),
        ]
        .spacing(14)
        .align_y(Alignment::Center),
    )
    .padding([8, 16])
    .width(Length::Fill)
    .style(pal.banner(if err { pal.red } else { pal.util }, false))
    .into()
}

/// A dialog over a dimmed page: clicks outside it close it (and never reach the page).
fn modal<'a>(app: &'a App, content: El<'a>) -> El<'a> {
    let pal = app.pal();
    let shade = Pal::alpha(iced::Color::BLACK, if pal.dark { 0.45 } else { 0.25 });
    stack![
        opaque(
            mouse_area(
                container(Space::new().width(Length::Fill).height(Length::Fill)).style(
                    move |_: &iced::Theme| container::Style {
                        background: Some(shade.into()),
                        ..Default::default()
                    }
                )
            )
            .on_press(Message::CloseOverlay)
        ),
        container(opaque(container(content).padding(20).style(pal.tooltip())))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(12)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    ]
    .into()
}

fn nav_btn<'a>(
    app: &'a App,
    label: &'static str,
    key: &'static str,
    s: Screen,
    tiny: bool,
) -> El<'a> {
    let pal = app.pal();
    let on = app.screen == s
        || (s == Screen::Live && app.screen == Screen::Overview)
        || (s == Screen::Live && app.screen == Screen::Record && app.prev_screen == Screen::Live);
    let b = button(text_of(label, on, pal))
        .padding(if tiny { [4, 6] } else { [6, 12] })
        .style(pal.seg(on))
        .on_press(Message::Nav(s));
    tip(
        b,
        format!("{label} — Ctrl+{key} · ? lists every shortcut"),
        pal,
    )
}

/// The `?` overlay: every shortcut, from the same table the handlers bind.
pub(crate) fn shortcuts_overlay(app: &App) -> El<'_> {
    let pal = app.pal();
    // The key column: 190 px beside its description on a roomy window; on a narrow one
    // (a 320 px window left the descriptions ~70 px, one word a line) each key sits
    // above its description instead.
    let narrow = app.layout_width() < SHORTCUTS_NARROW_W;
    let entry = |k: &'static str, what: &'static str, kc, wc, size| -> El<'_> {
        if narrow {
            column![mono_b(k, 12.0, kc), t(what, size, wc)]
                .spacing(2)
                .into()
        } else {
            row![
                container(mono_b(k, 12.0, kc)).width(Length::Fixed(190.0)),
                t(what, size, wc),
            ]
            .spacing(12)
            .align_y(Alignment::Center)
            .into()
        }
    };
    // Close sits beside the title, so a mouse user never has to scroll for it.
    let mut rows = column![row![
        semi("Keyboard shortcuts", 15.0, pal.text),
        Space::new().width(Length::Fixed(12.0)),
        button(t("Close", 12.0, pal.link))
            .style(pal.link_btn())
            .on_press(Message::Shortcuts(false)),
    ]
    .align_y(Alignment::Center)]
    .spacing(8);
    for (k, what) in crate::app::SHORTCUTS {
        rows = rows.push(entry(k, what, pal.text, pal.muted, 13.0));
    }
    // The TUI keys this window does not bind, each with its reason (never silently).
    rows = rows.push(semi("Terminal app (gpuviewer) only", 13.0, pal.text));
    for (k, why) in crate::app::TUI_ONLY {
        rows = rows.push(entry(k, why, pal.muted, pal.muted, 12.0));
    }
    rows = rows.push(t("Esc or ? closes this", 12.0, pal.muted));
    // Scrolls on a short window: the list is longer than a 640×480 screen. The content
    // keeps clear of the floating scrollbar, so no text runs under it.
    container(
        container(scrollable(scroll_gutter(rows)).height(Length::Shrink))
            .padding(20)
            .style(pal.tooltip()),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(8)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .into()
}

/// Below this layout width the `?` list stacks each key above its description.
pub const SHORTCUTS_NARROW_W: f32 = 560.0;

/// The room [`scroll_gutter`] keeps for a floating scrollbar (10 px + air).
pub const SCROLL_GUTTER: f32 = 14.0;

/// A scrollable's content with room on its right for the floating scrollbar: text never
/// runs under the bar.
pub(crate) fn scroll_gutter<'a>(content: impl Into<El<'a>>) -> El<'a> {
    container(content)
        .padding(iced::Padding::ZERO.right(SCROLL_GUTTER))
        .into()
}

/// The About box's content width on a window `layout_w` layout px wide: 600, less when
/// the window is narrower than the box plus the modal's margin (12) and padding (20) on
/// each side and the scrollbar's gutter — at 4K ×2 in a 1280×800 window the fixed 600
/// ran the NVML note under the scrollbar.
pub fn about_width(layout_w: f32) -> f32 {
    (layout_w - 64.0 - SCROLL_GUTTER).clamp(160.0, 600.0)
}

/// The About box in its modal (the layer drawn over the page).
pub(crate) fn about_modal(app: &App) -> El<'_> {
    modal(app, about_box(app))
}

/// The About box: the mark, version, tagline, author, license, links, the NVML note and
/// credit to every open-source project gpuviewer is built on (`gpuviewer_ipc::about`, the
/// same table `gpuviewer about` prints). Scrolls on a small window.
fn about_box(app: &App) -> El<'_> {
    use gpuviewer_ipc::about::{self, CREDITS};
    let pal = app.pal();
    let link = |label: &'static str, url: &'static str| {
        button(t(label, 13.0, pal.link))
            .padding([2, 0])
            .style(pal.link_btn())
            .on_press(Message::OpenUrl(url))
    };
    // The box fits the window: 600 px, less on a window too narrow for it (the modal's
    // 12 px margin and 20 px padding, and the scrollbar's gutter, come off first).
    let box_w = about_width(app.layout_width());
    // A two-column table: the project (a link) in a fixed-width column, its license
    // left-aligned right beside it, and what gpuviewer uses it for under the name.
    let name_w = (box_w * 0.42).min(250.0);
    let mut credits = column![].spacing(9);
    for c in CREDITS {
        credits = credits.push(
            column![
                row![
                    container(
                        button(semi(c.name, 13.0, pal.link))
                            .padding(0)
                            .style(pal.link_btn())
                            .on_press(Message::OpenUrl(c.url)),
                    )
                    .width(Length::Fixed(name_w)),
                    mono(c.license, 11.0, pal.muted),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                t(c.what, 12.0, pal.muted),
            ]
            .spacing(1),
        );
    }
    let body = column![
        row![
            icon(Icon::Logo, 64.0, pal),
            column![
                semi("gpuviewer", 24.0, pal.text),
                mono(
                    format!("version {}", env!("CARGO_PKG_VERSION")),
                    12.0,
                    pal.muted
                ),
                t(gpuviewer_ipc::TAGLINE, 13.0, pal.text),
            ]
            .spacing(4),
        ]
        .spacing(16)
        .align_y(Alignment::Center),
        row![
            t("Created by", 13.0, pal.text),
            link(about::AUTHOR, about::AUTHOR_URL),
            t(format!("· license {}", about::LICENSE), 13.0, pal.text),
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .wrap(),
        row![
            link("Source & releases", about::REPO_URL),
            t("·", 13.0, pal.muted),
            link("Website", about::SITE_URL),
            t("·", 13.0, pal.muted),
            link("Report your hardware", about::HARDWARE_REPORT_URL),
        ]
        .spacing(8)
        .align_y(Alignment::Center)
        .wrap(),
        t(about::NVML_NOTE, 12.0, pal.muted),
        semi(
            "Built on these open-source projects — thank you",
            14.0,
            pal.text
        ),
        credits,
    ]
    .spacing(12)
    .width(Length::Fixed(box_w));
    // The × stays pinned in the top-right corner while the credits scroll beneath it.
    let close = tip(
        button(t("×", 22.0, pal.muted))
            .padding([0, 8])
            .style(pal.ghost())
            .on_press(Message::About(false)),
        "Close (Esc)".to_string(),
        pal,
    );
    // The modal bounds the height to the window, so a small window scrolls the credits.
    stack![
        scrollable(scroll_gutter(body)).height(Length::Shrink),
        container(close)
            .width(Length::Fixed(box_w))
            .align_x(iced::alignment::Horizontal::Right),
    ]
    .into()
}

fn text_of<'a>(label: &'static str, on: bool, pal: Pal) -> El<'a> {
    if on {
        semi(label, 13.0, pal.text).into()
    } else {
        t(label, 13.0, pal.muted).into()
    }
}

/// The header's shortcut-list button (the `?` key's twin, for the mouse).
pub const SHORTCUTS_BTN: &str = "?";

/// Below this window width the header stacks into two rows (brand + screens + gear, then
/// the honesty pills, host and recording status, wrapping as needed) — nothing is
/// clipped off the right edge on a small window.
pub const HEADER_WIDE_W: f32 = 1100.0;
/// Below this the brand word is dropped (the logo stays) so the four screens fit at 320 px.
const HEADER_BRAND_W: f32 = 480.0;
/// Below this width the header shrinks to two short lines: no logo, tighter screen
/// buttons, no host CPU/RAM line, and a short recording pill (its tooltip keeps the
/// detail) — on a 320×240 window the chart needs the height.
pub const HEADER_TINY_W: f32 = 440.0;

/// The top bar: brand, screens, host CPU/RAM, honesty pills, recording status. `width` is
/// the window's, so the layout adapts (see [`HEADER_WIDE_W`]).
pub fn header(app: &App, width: f32) -> El<'_> {
    let pal = app.pal();
    let units = app.settings.units;
    let narrow = width < HEADER_WIDE_W;
    let tiny = width < HEADER_TINY_W;
    let mut brand_row = row![icon(Icon::Logo, 26.0, pal)]
        .spacing(8)
        .align_y(Alignment::Center);
    if width >= HEADER_BRAND_W {
        brand_row = brand_row.push(semi("gpuviewer", 16.0, pal.text));
    }
    // The brand opens the About box (version, author, license, credits).
    let brand = tip(
        button(brand_row)
            .padding(2)
            .style(pal.ghost())
            .on_press(Message::About(true)),
        "About gpuviewer (F1)".to_string(),
        pal,
    );
    let nav = container(
        row![
            nav_btn(app, "Live", "1", Screen::Live, tiny),
            nav_btn(app, "Timeline", "2", Screen::Timeline, tiny),
            nav_btn(app, "Replay", "3", Screen::Replay, tiny),
            nav_btn(app, "Report", "4", Screen::Report, tiny),
        ]
        .spacing(2),
    )
    .padding(2)
    .style(pal.sunken());
    // The honesty pills, in order; laid out after the screens (wide) or on the second row.
    let mut pills: Vec<El<'_>> = Vec::new();
    if app.model.is_simulated() {
        pills.push(tip(
            pill(pill_text("Simulated data", pal.purple), Pal::alpha(pal.purple, 0.14), pal.purple, None),
            "Running against the mock backend (--mock or no GPU found). Recorded to the separate mock database."
                .into(),
            pal,
        ));
    }
    // Where the live numbers come from: the tray's collector, or this window's own.
    if let Some(src) = app
        .live_source
        .as_ref()
        .filter(|_| app.screen != Screen::Replay)
    {
        pills.push(tip(
            pill(
                pill_text(src.label(), pal.muted),
                pal.raised,
                pal.muted,
                Some(pal.border),
            ),
            src.tooltip(),
            pal,
        ));
    }
    if app.screen == Screen::Replay {
        pills.push(pill(
            pill_text("REPLAY", pal.amber),
            Pal::alpha(pal.amber, 0.14),
            pal.amber,
            None,
        ));
    }
    let now = app.now();
    if app.screen != Screen::Replay {
        if let Some(stale) = app.model.stale_for(now, app.stale_interval_ms()) {
            pills.push(tip(
                pill(pill_text(format!("STALE {}", fmt::dur(stale)), pal.red_text), Pal::alpha(pal.red, 0.14), pal.red_text, None),
                "No frame from the collector for longer than its stall threshold (max(3×cadence, 5s)). \
                 Numbers on screen are the last ones received."
                    .into(),
                pal,
            ));
        }
    }

    let host = app.model.host.as_ref();
    let cpu = host.and_then(|h| h.cpu_pct).map(fmt::pct);
    let ram = host.and_then(|h| h.mem_used_bytes.zip(h.mem_total_bytes));
    let host_el = row![
        t("CPU", 12.0, pal.muted),
        value_or_na(
            cpu,
            "Host CPU is not readable here yet (needs two readings).",
            12.0,
            pal.text,
            pal
        ),
        t("RAM", 12.0, pal.muted),
        value_or_na(
            ram.map(|(u, tot)| format!("{} / {}", units.bytes(u), units.bytes(tot))),
            "Host memory is not readable here.",
            12.0,
            pal.text,
            pal
        ),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let (rec_dot, rec_text, rec_tip) = match &app.rec {
        RecStatus::Recording { kept_ms, holder } => (
            pal.red,
            if tiny {
                format!("Rec · {}", fmt::dur(*kept_ms))
            } else {
                format!("Recording · {} kept", fmt::dur(*kept_ms))
            },
            rec_tooltip(app.tray_owns_recording(), holder.as_deref()),
        ),
        RecStatus::Paused(why) => (pal.amber, "Recording starting".to_string(), why.clone()),
        RecStatus::Starting(why) => (
            pal.red,
            if tiny {
                "Rec · starting".to_string()
            } else {
                "Recording · starting".to_string()
            },
            why.clone(),
        ),
        RecStatus::Off(why) => (pal.muted, "Not recording".to_string(), why.clone()),
        RecStatus::Unknown => (
            pal.muted,
            "Recording status unknown".to_string(),
            app.db_error
                .clone()
                .unwrap_or_else(|| "No recording database is readable yet.".into()),
        ),
    };
    let rec = tip(
        container(
            row![dot(rec_dot, 8.0), pill_text(rec_text, pal.text)]
                .spacing(6)
                .align_y(Alignment::Center),
        )
        .padding(if tiny { [3, 7] } else { [4, 10] })
        .style(Pal::pill(pal.raised, pal.text, Some(pal.border))),
        rec_tip,
        pal,
    );
    let gear = button(icon(Icon::Gear, if tiny { 16.0 } else { 18.0 }, pal))
        .padding(if tiny { 4 } else { 6 })
        .style(pal.ghost())
        .on_press(Message::Nav(Screen::Settings));
    // The shortcut list, reachable by mouse too (the header tooltips promise `?`).
    let help = tip(
        button(semi(
            SHORTCUTS_BTN,
            if tiny { 14.0 } else { 16.0 },
            pal.muted,
        ))
        .padding(if tiny { [2, 7] } else { [3, 9] })
        .style(pal.ghost())
        .on_press(Message::Shortcuts(true)),
        "Keyboard shortcuts (?)".to_string(),
        pal,
    );
    let gear = row![help, gear].spacing(2).align_y(Alignment::Center);
    let inner: El<'_> = if narrow {
        let mut top = row![]
            .spacing(if tiny { 4 } else { 8 })
            .align_y(Alignment::Center);
        if !tiny {
            top = top.push(brand);
        }
        let top = top
            .push(nav)
            .push(Space::new().width(Length::Fill))
            .push(gear);
        let mut second = iced::widget::Row::with_children(pills)
            .spacing(if tiny { 6 } else { 8 })
            .align_y(Alignment::Center);
        if !tiny {
            second = second.push(host_el);
        }
        second = second.push(rec);
        column![top, second.wrap().vertical_spacing(6)]
            .spacing(6)
            .into()
    } else {
        let mut left = row![brand, nav].spacing(12).align_y(Alignment::Center);
        for p in pills {
            left = left.push(p);
        }
        row![left, Space::new().width(Length::Fill), host_el, rec, gear]
            .spacing(16)
            .align_y(Alignment::Center)
            .into()
    };
    container(inner)
        .padding(if narrow { [6, 8] } else { [10, 20] })
        .width(Length::Fill)
        .style(pal.header())
        .into()
}

/// The replay strip: REPLAY + timestamp, step/seek, back to live.
/// Who is writing the history, for the recording pill's tooltip. `holder` is the lock
/// holder's own note; without one we say only what we launched, never more.
pub fn rec_tooltip(tray_owns: bool, holder: Option<&str>) -> String {
    use gpuviewer_history::store::TRAY_RECORDER;
    match (tray_owns, holder) {
        (true, None) | (true, Some(TRAY_RECORDER)) => {
            "The tray (gpuviewer-tray) is writing the history. Closing this window keeps it recording."
                .to_string()
        }
        (true, Some(h)) => format!(
            "Another recorder ({h}) holds the history lock and is writing it; gpuviewer-tray \
             takes over when it exits."
        ),
        (false, None) => {
            "This window's collector is recording (--no-tray). Closing the window stops it."
                .to_string()
        }
        (false, Some(h)) => format!(
            "{h} holds the history lock and is writing it; this window shows live data \
             and replays that recording."
        ),
    }
}

/// The least width (px) of the replay bar that holds the REPLAY pill, the clock, the
/// recording span and all seven buttons on ONE line (~900 px of content at full label
/// widths, plus the bar's own padding). Narrower, the buttons get a line of their own and
/// wrap: on one line beside a 244 px rail at 1000 px, "event →" and "Back to live" were
/// squeezed to 0 px wide — unreadable and unclickable.
pub const REPLAY_BAR_ONE_LINE_W: f32 = 960.0;

/// The replay bar for a moment `at`, laid out for a bar `width` px wide.
pub fn replay_bar(app: &App, at: u64, width: f32) -> El<'_> {
    let pal = app.pal();
    let one = iced::widget::text::Wrapping::None;
    let step = |label: &'static str, m: Message| -> El<'_> {
        button(t(label, 12.0, pal.text).wrapping(one))
            .padding([5, 10])
            .style(pal.ghost())
            .on_press(m)
            .into()
    };
    let span = app
        .replay
        .span
        .map(|(a, b)| format!("recording {} → {}", fmt::date_hm(a), fmt::date_hm(b)))
        .unwrap_or_else(|| "no recording".into());
    let when = row![
        pill(
            mono_b("REPLAY", 12.0, pal.amber).wrapping(one),
            Pal::alpha(pal.amber, 0.14),
            pal.amber,
            None
        ),
        mono_b(fmt::day_clock(at), 15.0, pal.text).wrapping(one),
        t(span, 12.0, pal.muted),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let buttons = row![
        step("← event", Message::ReplayEvent(false)),
        step("−1m", Message::ReplayStep(-60_000)),
        step("−10s", Message::ReplayStep(-10_000)),
        step("+10s", Message::ReplayStep(10_000)),
        step("+1m", Message::ReplayStep(60_000)),
        step("event →", Message::ReplayEvent(true)),
        button(semi("Back to live", 13.0, pal.bg).wrapping(one))
            .padding([6, 12])
            .style(pal.primary_btn())
            .on_press(Message::Nav(Screen::Live)),
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let body: El<'_> = if width >= REPLAY_BAR_ONE_LINE_W {
        row![when, Space::new().width(Length::Fill), buttons]
            .spacing(8)
            .align_y(Alignment::Center)
            .into()
    } else {
        column![
            when.wrap().vertical_spacing(6),
            buttons.wrap().vertical_spacing(6),
        ]
        .spacing(8)
        .into()
    };
    container(body)
        .padding([10, 14])
        .width(Length::Fill)
        .style(pal.banner(pal.amber, true))
        .into()
}

#[cfg(test)]
mod rec_tooltip_tests {
    use super::rec_tooltip;

    /// The pill must never credit the tray with a recording another gpuviewer writes
    /// (the tray's child waits on the held lock until that session exits).
    #[test]
    fn the_recording_pill_names_the_real_lock_holder() {
        assert!(rec_tooltip(true, None).contains("gpuviewer-tray"));
        assert!(rec_tooltip(true, Some("gpuviewer-tray")).contains("keeps it recording"));
        let other = rec_tooltip(true, Some("gpuviewer"));
        assert!(other.contains("Another recorder (gpuviewer)"), "{other}");
        assert!(!other.contains("keeps it recording"), "{other}");
        assert!(rec_tooltip(false, None).contains("--no-tray"));
        assert!(rec_tooltip(false, Some("gpuviewer-tray")).starts_with("gpuviewer-tray holds"));
    }
}
