//! Drawing the dashboard from a built [`Dash`]: the size policy (rail, hero share,
//! compact layout), the device rail, the hero chart with its legend chips, sparklines and
//! details row, and the "Processes & events" drawer.

use super::*;
use iced::widget::{column, row};

pub fn view<'a>(app: &'a App, d: Dash) -> El<'a> {
    responsive(move |size| body(app, &d, size)).into()
}

/// Pixel height of the hero chart for a body of `size` (the window minus the header):
/// about [`HERO_SHARE`] of the window, less the hero's header and legend rows — and
/// never under [`HERO_FLOOR`] of the window, so the main chart stays the big thing on
/// the page at common sizes (1280×800, a 1146×636 desktop) with the drawer open.
///
/// It is also capped to what the body leaves under the hero's rows above the chart
/// (`above_h`: header, ranges, verdict, legend), so on a short window the floor never
/// pushes the chart below the bottom edge.
pub fn hero_chart_height(body_h: f32, above_h: f32) -> f32 {
    let window_h = body_h + 60.0;
    (window_h * HERO_SHARE - 130.0)
        .max(window_h * HERO_FLOOR)
        .min(body_h - above_h)
        .clamp(160.0, 1400.0)
}

/// The hero's rows above its chart, plus the page padding: header with the ranges on
/// one line (wide) or two (narrow), the verdict detail and the legend's rows.
pub fn hero_above_h(narrow: bool) -> f32 {
    if narrow {
        305.0
    } else {
        245.0
    }
}

/// The closed Details toggle's line.
pub const DETAILS_TOGGLE_H: f32 = 30.0;

/// The least share of the window's height the hero chart gets with the drawer open.
pub const HERO_FLOOR: f32 = 0.42;

/// The hero chart's height when the drawer is CLOSED: what the body leaves after the
/// hero's own rows (header, legend, caption, sparklines; [`HERO_ROWS_H`]), the details
/// row and the drawer's summary line — the chart takes the room the drawer gave up
/// instead of leaving the bottom third of the window empty.
pub fn hero_chart_height_drawer_closed(body_h: f32, details_h: f32) -> f32 {
    (body_h - HERO_ROWS_H - details_h).clamp(160.0, 2000.0)
}

/// The hero's rows other than the chart, plus the page padding and the closed drawer's
/// line (an upper bound: the legend may take two rows).
pub const HERO_ROWS_H: f32 = 340.0;

/// About how tall the details row will draw at `body_w`: one 34 px line per ~170 px
/// chips' worth of width (they wrap). 0 without details.
pub fn details_height(n: usize, body_w: f32) -> f32 {
    if n == 0 {
        return 0.0;
    }
    let per_line = ((body_w - RAIL_W - 64.0) / 170.0).floor().max(1.0);
    (n as f32 / per_line).ceil() * 34.0
}

/// The compact layout's chart height: what is left of the body under the device line
/// (and the padding), never below 72 px.
pub fn compact_chart_height(body_h: f32) -> f32 {
    (body_h - 62.0).clamp(72.0, 400.0)
}

/// Whether the drawer stacks its panes (processes above events) instead of putting them
/// side by side: whenever the processes pane's 2/3 share of what the rail leaves would be
/// narrower than its table. A fixed 1100 px window cut-off let a 1120 px window with the
/// rail open squeeze the Process column to nothing — "Process" drawn over "User".
pub fn drawer_stacks(window_w: f32, rail_collapsed: bool) -> bool {
    let rail = if rail_collapsed {
        RAIL_W_COLLAPSED
    } else {
        RAIL_W
    };
    // The body's padding (16 each side) and the 12 px gap between the panes.
    let procs_w = (window_w - rail - 32.0 - 12.0) * 2.0 / 3.0;
    procs_w < crate::view::procs::TABLE_MIN_W
}

pub(super) fn body<'a>(app: &'a App, d: &Dash, size: Size) -> El<'a> {
    let narrow = size.width < RAIL_AUTO_COLLAPSE_W;
    let compact = size.width < COMPACT_W || size.height < COMPACT_H;
    let collapsed = rail_collapsed(
        app.settings.rail_collapsed,
        size.width,
        app.rail_narrow_open,
    );
    let side = rail(app, d, collapsed, narrow);
    let mut main = column![]
        .spacing(if compact { 8 } else { 12 })
        .width(Length::Fill);
    if let Some(at) = d.replay_at {
        // The bar's width: the body less the rail, the page padding and the scrollbar.
        let rail_w = if collapsed { RAIL_W_COLLAPSED } else { RAIL_W };
        let pad = if compact { 12.0 } else { 32.0 };
        let bar_w = size.width - rail_w - pad - 10.0;
        main = main.push(crate::view::replay_bar(app, at, bar_w));
        if let Some(note) = app.young_history_note(app.replay.span) {
            main = main.push(crate::view::timeline::young_note(app, note));
        }
    }
    let has_device = !d.readings.is_empty();
    if d.replay_at.is_none() && has_device {
        if let Some(msg) = collector_down(app) {
            main = main.push(collector_down_banner(app, msg));
        }
    }
    let small = size.height < DRAWER_AUTO_COLLAPSE_H;
    let drawer_shut = !drawer_open(app.settings.drawer_open, small, app.drawer_small_open);
    if has_device {
        let rail_w = if collapsed { RAIL_W_COLLAPSED } else { RAIL_W };
        main = main.push(if compact {
            hero_compact(
                app,
                d,
                compact_chart_height(size.height),
                name_chars(size.width - rail_w),
            )
        } else {
            // The details row lives inside the hero's share: the chart gives up its
            // height, so the drawer below never moves for it.
            let details = match (d.details.is_empty(), app.details_open) {
                (true, _) => 0.0,
                (false, true) => DETAILS_TOGGLE_H + details_height(d.details.len(), size.width),
                (false, false) => DETAILS_TOGGLE_H,
            };
            let h = if drawer_shut {
                hero_chart_height_drawer_closed(size.height, details)
            } else {
                hero_chart_height(size.height, hero_above_h(size.width < 1280.0))
            };
            // The hero's inner column: the body less the rail, the page padding (16
            // each side), the hero's (16 each side) and the scrollbar.
            let inner_w = size.width - rail_w - 64.0 - 10.0;
            hero(app, d, h, size.width < 1280.0, inner_w)
        });
    } else if d.replay_at.is_none() {
        main = main.push(waiting(app));
    }
    main = main.push(drawer(app, d, drawer_stacks(size.width, collapsed), small));
    row![
        side,
        scrollable(container(main).padding(if compact { [8, 6] } else { [14, 16] }))
            .height(Length::Fill),
    ]
    .height(Length::Fill)
    .into()
}

/// The "zoomed" chip and its reset, when the chart shows a custom window.
pub(super) fn zoom_chip<'a>(app: &'a App, d: &Dash) -> Option<El<'a>> {
    let pal = app.pal();
    let zoomed = match d.replay_at {
        None => app.live_zoom.is_some(),
        Some(_) => app.replay.zoom.is_some(),
    };
    zoomed.then(|| {
        tip(
            button(t(
                format!("{} · reset", fmt::dur(d.t1.saturating_sub(d.t0))),
                12.0,
                pal.link,
            ))
            .padding([5, 8])
            .style(pal.ghost())
            .on_press(Message::Chart(Gesture::Reset)),
            "Zoomed: Ctrl+wheel or +/− to zoom (a plain wheel after a click on the chart), drag to select, shift- or middle-drag to pan. \
             Double-click the chart or Ctrl+0 resets."
                .into(),
            pal,
        )
    })
}

/// The range presets (live), or the source note (replay), plus the zoom chip and any
/// `extra` (the narrow hero's "Rewind to onset →").
pub(super) fn range_row<'a>(app: &'a App, d: &Dash, extra: Option<El<'a>>) -> El<'a> {
    let pal = app.pal();
    let mut tail = row![].spacing(8).align_y(Alignment::Center);
    if d.replay_at.is_none() {
        let preset = app.live_zoom.is_none();
        let ranges = row(Range::ALL.iter().map(|&r| {
            let on = preset && r == app.range;
            button(
                text(r.label())
                    .size(12)
                    .font(if on { SANS_SEMI } else { SANS }),
            )
            .padding([5, 8])
            .style(pal.seg(on))
            .on_press(Message::Range(r))
            .into()
        }))
        .spacing(2);
        tail = tail.push(container(ranges).padding(2).style(pal.sunken()));
    } else {
        tail = tail.push(t(d.source_note.clone(), 12.0, pal.muted));
    }
    if let Some(z) = zoom_chip(app, d) {
        tail = tail.push(z);
    }
    tail = tail.push(extra);
    tail.wrap().vertical_spacing(6).into()
}

/// How many characters of a GPU name fit the compact hero's device line in a main column
/// `main_w` layout px wide (13 px semibold ≈ 7.5 px a character; the paddings, the index
/// badge and the scrollbar come off first). A name is cut by the room it has — a fixed
/// 18 cut "GeForce RTX 4090 ..." beside empty space on a 720 px window.
pub fn name_chars(main_w: f32) -> usize {
    ((main_w - 80.0) / 7.5).floor().clamp(8.0, 80.0) as usize
}

/// The hero for a small window: device line, chart, then the ranges and readings.
pub(super) fn hero_compact<'a>(app: &'a App, d: &Dash, chart_h: f32, chars: usize) -> El<'a> {
    let pal = app.pal();
    let mut head = row![].spacing(8).align_y(Alignment::Center);
    if let Some(c) = d.cards.get(d.sel) {
        head = head.push(idx_badge(c.idx, vendor_color(c.vendor, pal), pal));
        head = head.push(semi(fmt::ellipsize(&c.name, chars), 13.0, pal.text));
    }
    // The "why" banner goes right under the chart here: on one line with the device it
    // would wrap and push the chart off a 240 px window.
    let why = d.why.as_ref().map(|w| why_pill(w, pal));
    let chips = d.readings.iter().map(|r| {
        let on = r.metric.is_some_and(|m| app.shown.has(m));
        let value: El<'a> = match &r.value {
            Some(v) => mono_b(v.clone(), 13.0, if r.hot { pal.red_text } else { pal.text }).into(),
            None => tip(mono_b(NA, 13.0, pal.muted), r.why.clone(), pal),
        };
        let body = row![
            swatch(r.color, r.area, on || r.metric.is_none()),
            t(r.label, 11.0, pal.muted),
            value
        ]
        .spacing(5)
        .align_y(Alignment::Center);
        match r.metric {
            Some(m) => button(body)
                .padding([4, 7])
                .style(pal.chip(on))
                .on_press(Message::ToggleSeries(m))
                .into(),
            None => container(body).padding([4, 7]).style(pal.sunken()).into(),
        }
    });
    container(
        column![head.wrap().vertical_spacing(4), main_chart(app, d, chart_h)]
            .push(why)
            .push(range_row(app, d, None))
            .push(row(chips).spacing(6).wrap().vertical_spacing(6))
            .push(details_toggle(app, d))
            .push(details_row(app, d))
            .spacing(8),
    )
    .padding(8)
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}

/// The live collector is down: what happened, and when it is retried. `None` while it
/// runs (or before it ever started).
pub fn collector_down(app: &App) -> Option<String> {
    let what = match &app.child {
        crate::app::ChildState::Failed(e) => format!("Could not start the live collector: {e}"),
        crate::app::ChildState::Exited(e) => format!("The live collector stopped: {e}"),
        _ => return None,
    };
    Some(match app.child_restart.due_ms {
        Some(due) => format!(
            "{what} — restarting in {}",
            fmt::dur(due.saturating_sub(app.now()).max(1000))
        ),
        None => what,
    })
}

/// Shown above the (now frozen) live panes when the collector died after frames had
/// arrived: the STALE pill alone said "old numbers" but never why, or that a restart is
/// coming.
pub(super) fn collector_down_banner<'a>(app: &'a App, msg: String) -> El<'a> {
    let pal = app.pal();
    container(
        row![
            icon(Icon::Warning(pal.red), 20.0, pal),
            column![
                semi(msg, 14.0, pal.red_text),
                t(
                    "The numbers below are the last ones received — not current.",
                    12.0,
                    pal.muted
                ),
            ]
            .spacing(4),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .padding([10, 14])
    .width(Length::Fill)
    .style(pal.banner(pal.red, true))
    .into()
}

pub(super) fn waiting<'a>(app: &'a App) -> El<'a> {
    let pal = app.pal();
    let msg =
        collector_down(app).unwrap_or_else(|| "Waiting for the first frame from gpuviewer…".into());
    container(
        column![
            semi(msg, 15.0, pal.text),
            t(app.notes.join("\n"), 12.0, pal.muted)
        ]
        .spacing(6),
    )
    .padding(16)
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}

pub(super) fn badge_colors(lvl: Level, pal: Pal) -> (Color, Color) {
    match lvl {
        Level::Critical => (Pal::alpha(pal.red, 0.14), pal.red_text),
        Level::Warning => (Pal::alpha(pal.amber, 0.14), pal.amber),
        _ => (pal.raised, pal.muted),
    }
}

/// How many unmonitored entries a list shows before "+N more".
pub const UNMONITORED_SHOWN: usize = 4;

/// The rail's cards for [`crate::live::LiveModel::unmonitored`] (`None` when there are
/// none): title + cause, never clickable (there is no dashboard to open). Collapsed, one
/// warning chip whose tooltip carries every entry.
pub fn unmonitored_cards(app: &App, collapsed: bool) -> Option<El<'_>> {
    let all = &app.model.unmonitored;
    if all.is_empty() {
        return None;
    }
    let pal = app.pal();
    if collapsed {
        let hint = all
            .iter()
            .map(|u| {
                let (title, why) = crate::live::unmonitored_text(u);
                format!("{title}: {why}")
            })
            .collect::<Vec<_>>()
            .join("\n");
        return Some(tip(
            container(t(format!("!{}", all.len()), 12.0, pal.amber))
                .padding([6, 4])
                .width(Length::Fill)
                .align_x(Alignment::Center)
                .style(pal.sunken()),
            hint,
            pal,
        ));
    }
    let mut col = column![].spacing(6);
    for u in all.iter().take(UNMONITORED_SHOWN) {
        let (title, why) = crate::live::unmonitored_text(u);
        col = col.push(
            container(column![t(title, 12.0, pal.amber), t(why, 11.0, pal.muted)].spacing(3))
                .padding(10)
                .width(Length::Fill)
                .style(pal.sunken()),
        );
    }
    if all.len() > UNMONITORED_SHOWN {
        col = col.push(t(
            format!("+{} more not monitored", all.len() - UNMONITORED_SHOWN),
            11.0,
            pal.muted,
        ));
    }
    Some(col.into())
}

/// The note under the rail: who records, and whether closing this window stops it —
/// true to what is actually running. With "Keep recording in the tray" on, the claim
/// that the tray records needs both halves of the evidence:
/// - the tray LAUNCH: a tray that was not found or failed to start records nothing (the
///   setting only says who SHOULD record), and before our launch answers the note says
///   the tray is being started — never that it records — unless the database already
///   answers (fresh tray rows, or nothing recording it);
/// - the DATABASE itself (the header pill's [`RecStatus`], which reads fresh rows and the
///   lock-holder note): a tray that serves ANOTHER database (single instance per flavor —
///   a `--db history-demo.db` window beside the mock tray recording `history-mock.db`)
///   leaves this one unrecorded, and a TUI that holds the lock is named.
pub fn recording_note(app: &App) -> String {
    use crate::app::RecStatus;
    use crate::procs::TrayLaunch;
    use gpuviewer_history::store::TRAY_RECORDER;
    const TRAY_RECORDS: &str =
        "Closing this window keeps recording in the tray. Quit from the tray icon.";
    if !app.tray_owns_recording() {
        use crate::live::ChildRecording;
        if app.tray_running() {
            return "gpuviewer-tray is still running and keeps recording in the background \
                    (Settings can quit it)."
                .into();
        }
        // Another gpuviewer holds this database's recording lock: our child lost it and
        // records nothing, and closing this window does not stop that recording (the
        // header pill names the same holder).
        if let Some(h) = app.foreign_recorder() {
            return format!(
                "{h} is recording this database (it holds the recording lock); this \
                 window's collector records nothing and closing it does not stop that \
                 recording."
            );
        }
        return match app.model.child_recording {
            ChildRecording::Recording => {
                "Recording runs in this window's collector (no tray): it stops when the \
                 window closes."
            }
            ChildRecording::Degraded => {
                "This window's collector (no tray) is failing to write history; what it \
                 records stops when the window closes."
            }
            ChildRecording::Stopped => {
                "Not recording: this window's collector (no tray) stopped recording."
            }
            // Before our collector announces its recording (or while nothing at all
            // writes this database): never claim a recording that is not shown to run.
            ChildRecording::Unknown => {
                "Waiting for this window's collector (no tray) to start recording; it \
                 records only while the window is open."
            }
        }
        .into();
    }
    if let RecStatus::Recording {
        holder: Some(h), ..
    } = &app.rec
    {
        if h != TRAY_RECORDER {
            return format!(
                "{h} is recording this database (it holds the recording lock); closing this \
                 window does not stop it."
            );
        }
    }
    if !app.tray_running() {
        match &app.tray {
            Some(TrayLaunch::NotFound) => {
                return "Not recording: gpuviewer-tray was not found (next to this app or on \
                        PATH); this window shows live data only."
                    .into()
            }
            Some(TrayLaunch::Failed(e)) => {
                return format!(
                    "Not recording: gpuviewer-tray did not start ({}); this window shows live \
                     data only.",
                    crate::fmt::ellipsize(e, 120)
                )
            }
            // Our launch has not answered yet: the tray is being started — unless the
            // evidence already answers (rows landing from the tray, our stream coming
            // from it, or nothing recording this database: all said below).
            None if !matches!(app.rec, RecStatus::Off(_) | RecStatus::Recording { .. })
                && !matches!(
                    app.live_source,
                    Some(crate::livesource::LiveSource::Tray { .. })
                ) =>
            {
                return "Starting gpuviewer-tray to record in the background…".into()
            }
            None => {}
            Some(TrayLaunch::Started | TrayLaunch::AlreadyRunning) => {}
        }
    }
    match &app.rec {
        RecStatus::Recording { .. } | RecStatus::Starting(_) => TRAY_RECORDS.into(),
        RecStatus::Unknown => "Checking who records this database…".into(),
        // No row yet: the tray we stream from is starting its recorder; any other
        // source has not shown that anything will record this database.
        RecStatus::Paused(_)
            if matches!(
                app.live_source,
                Some(crate::livesource::LiveSource::Tray { .. })
            ) =>
        {
            TRAY_RECORDS.into()
        }
        RecStatus::Paused(_) | RecStatus::Off(_) => {
            let why = match &app.live_source {
                Some(crate::livesource::LiveSource::Own { why }) => format!(" ({why})"),
                _ => String::new(),
            };
            format!(
                "Nothing is recording this database now{why}. This window's own collector \
                 does not record while \"Keep recording in the tray\" is on."
            )
        }
    }
}

pub(super) fn rail<'a>(app: &'a App, d: &Dash, collapsed: bool, narrow: bool) -> El<'a> {
    let pal = app.pal();
    let units = app.settings.units;
    let chevron = tip(
        button(icon(
            Icon::Chevron(if collapsed { Dir::Right } else { Dir::Left }),
            14.0,
            pal,
        ))
        .padding(8)
        .style(pal.ghost())
        .on_press(Message::ToggleRail { narrow }),
        if collapsed {
            "Expand the device list".into()
        } else {
            "Collapse the device list".into()
        },
        pal,
    );
    let head: El<'a> = if collapsed {
        container(chevron)
            .width(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .into()
    } else {
        row![
            eyebrow("Devices", pal),
            Space::new().width(Length::Fill),
            chevron
        ]
        .align_y(Alignment::Center)
        .into()
    };
    let mut col = column![head].spacing(8).width(Length::Fill);
    for c in &d.cards {
        let selected = c.idx == d.sel;
        let dimc = |col: Color| if c.lost { pal.dim(col) } else { col };
        if collapsed {
            let body = column![
                idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
                mono_b(fmt::pct_opt(c.util), 11.0, dimc(pal.text)),
                dot(c.dot(pal), 8.0),
            ]
            .spacing(6)
            .align_x(Alignment::Center);
            let mut hint = format!("GPU{} {} · util {}", c.idx, c.name, fmt::pct_opt(c.util));
            if let Some((b, _)) = &c.badge {
                hint.push_str(" · ");
                hint.push_str(b);
            }
            col = col.push(tip(
                button(
                    container(body)
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                )
                .padding([8, 4])
                .width(Length::Fill)
                .style(pal.card(selected, c.lost))
                .on_press(Message::OpenDevice { idx: c.idx, narrow }),
                hint,
                pal,
            ));
            continue;
        }
        let frac = c
            .mem_used
            .zip(c.mem_total)
            .map(|(u, t)| u as f64 / t.max(1) as f64);
        let mut body = column![
            row![
                idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
                semi(fmt::ellipsize(&c.name, 24), 13.0, dimc(pal.text)).width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                mono("util ", 12.0, pal.muted),
                mono_b(fmt::pct_opt(c.util), 12.0, dimc(pal.text)),
                Space::new().width(Length::Fill),
                mono(units.temp_opt(c.temp), 12.0, pal.muted),
                Space::new().width(Length::Fill),
                mono(fmt::watts_opt(c.power), 12.0, pal.muted),
            ],
            bar(c.util.map(|u| u as f64 / 100.0), dimc(pal.util), pal),
            mono(
                format!("VRAM {}", units.used_of(c.mem_used, c.mem_total)),
                11.0,
                pal.muted
            ),
            bar(frac, dimc(pal.vram), pal),
        ]
        .spacing(7);
        if let Some((b, lvl)) = &c.badge {
            let (bg, fg) = badge_colors(*lvl, pal);
            body = body.push(pill(badge_text(b.clone(), 10.0, fg), bg, fg, None));
        }
        col = col.push(
            button(body)
                .padding(11)
                .width(Length::Fill)
                .style(pal.card(selected, c.lost))
                .on_press(Message::SelectDevice(c.idx)),
        );
    }
    // Present but not monitored (a GPU NVML counts but cannot open, a backend that
    // failed): named with its observed cause, live only — replay shows the recording.
    if let Some(cards) = unmonitored_cards(app, collapsed).filter(|_| d.replay_at.is_none()) {
        col = col.push(cards);
    }
    if d.cards.len() > 1 && d.replay_at.is_none() {
        let b = if collapsed {
            tip(
                button(
                    container(t("All", 12.0, pal.text))
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                )
                .padding([6, 4])
                .width(Length::Fill)
                .style(pal.ghost())
                .on_press(Message::Nav(Screen::Overview)),
                "All GPUs overview".into(),
                pal,
            )
        } else {
            button(t("All GPUs overview", 13.0, pal.text))
                .padding([8, 12])
                .width(Length::Fill)
                .style(pal.ghost())
                .on_press(Message::Nav(Screen::Overview))
                .into()
        };
        col = col.push(b);
    }
    if !collapsed {
        col = col.push(
            container(t(recording_note(app), 12.0, pal.muted))
                .padding(10)
                .width(Length::Fill)
                .style(pal.sunken()),
        );
    }
    container(scrollable(col.padding([14, 10])).height(Length::Fill))
        .width(if collapsed { RAIL_W_COLLAPSED } else { RAIL_W })
        .height(Length::Fill)
        .style(pal.rail())
        .into()
}

/// The "why" pill on the chart: the compact verdict + FACT/LIKELY chip; the full
/// headline, detail and provenance on hover.
pub(super) fn why_pill<'a>(w: &Why, pal: Pal) -> El<'a> {
    let lc = level_color(w.level, pal);
    let (bg, fg, edge) = match w.level {
        Level::Critical => (Pal::alpha(pal.red, 0.12), pal.red_text, pal.red),
        Level::Warning => (Pal::alpha(pal.amber, 0.12), pal.amber, pal.amber_border),
        Level::Info => (Pal::alpha(pal.util, 0.10), pal.text, Pal::alpha(lc, 0.7)),
        Level::Calm => (pal.raised, pal.text2, pal.border),
    };
    let mut r = row![semi(w.short.clone(), 12.0, fg)]
        .spacing(8)
        .align_y(Alignment::Center);
    if !matches!(w.kind, WhyKind::NoData | WhyKind::Unobservable) {
        let fact = w.basis == Basis::Fact;
        r = r.push(conf_chip(fact, if fact { "FACT" } else { "LIKELY" }, pal));
    }
    // The chip wraps under the verdict when the pill is too narrow for both: on one line
    // at 320 px the FACT chip was squeezed to a sliver, its text past its own edge.
    tip(
        container(r.wrap().vertical_spacing(4))
            .padding([4, 10])
            .style(Pal::pill(bg, fg, Some(edge))),
        format!("{}\n{}\n{}", w.headline, w.detail, w.chip),
        pal,
    )
}

pub(super) fn hero<'a>(
    app: &'a App,
    d: &Dash,
    chart_h: f32,
    compact: bool,
    inner_w: f32,
) -> El<'a> {
    let pal = app.pal();
    let mut head = row![].spacing(10).align_y(Alignment::Center);
    if let Some(c) = d.cards.get(d.sel) {
        head = head.push(idx_badge(c.idx, vendor_color(c.vendor, pal), pal));
        head = head.push(semi(fmt::ellipsize(&c.name, 40), 16.0, pal.text));
    }
    let mut rewind: Option<El<'a>> = None;
    if let Some(w) = &d.why {
        head = head.push(why_pill(w, pal));
        if let (Some(onset), None) = (w.onset_ms, d.replay_at) {
            let dev = app.model.devices.get(app.sel).map(|d| d.id.clone());
            let b = button(
                semi("Rewind to onset →", 13.0, pal.link)
                    .wrapping(iced::widget::text::Wrapping::None),
            )
            .padding([2, 4])
            .style(pal.link_btn());
            rewind = Some(if app.db.is_some() {
                El::from(b.on_press(Message::Rewind(dev, onset)))
            } else {
                tip(
                    b,
                    "No readable recording to rewind (is the tray recording?)".into(),
                    pal,
                )
            });
        }
    }
    // On a narrow window the ranges get their own line under the header, "Rewind to
    // onset →" moves onto it, and the header wraps: all on one line at 640 px the rewind
    // link was squeezed to 13 px, its words past its edge.
    let mut col = if compact {
        column![head.wrap().vertical_spacing(6), range_row(app, d, rewind)].spacing(10)
    } else {
        let head = head
            .push(rewind)
            .push(Space::new().width(Length::Fill))
            .push(range_row(app, d, None));
        column![head].spacing(10)
    };
    if let Some(w) = &d.why {
        if !w.detail.is_empty() {
            col = col.push(t(w.detail.clone(), 12.0, pal.muted));
        }
    }
    col = col.push(legend(app, d));
    col = col.push(main_chart(app, d, chart_h));
    col = col.push(
        row![
            t(
                "throttling shaded (observed only) · hatched = not recorded · dots = events",
                11.0,
                pal.muted
            ),
            Space::new().width(Length::Fill),
            t(
                if d.replay_at.is_none() {
                    format!(
                        "{} · Ctrl+wheel zooms, drag selects, click a dot to rewind",
                        d.source_note
                    )
                } else {
                    "click to move the cursor · Ctrl+wheel zooms, drag selects".into()
                },
                11.0,
                pal.muted
            ),
        ]
        .spacing(12),
    );
    col = col.push(sparks(app, d, inner_w));
    if let Some(b) = details_toggle(app, d) {
        col = col.push(b);
    }
    if let Some(row) = details_row(app, d) {
        col = col.push(row);
    }
    container(col)
        .padding([14, 16])
        .width(Length::Fill)
        .style(pal.panel())
        .into()
}

pub(super) fn swatch<'a>(c: Color, area: bool, on: bool) -> El<'a> {
    let c = if on { c } else { Pal::alpha(c, 0.3) };
    container(Space::new().width(12).height(if area { 10 } else { 3 }))
        .style(Pal::bar_fill(c))
        .into()
}

/// The "Details" disclosure under the sparklines: how many readings it holds, and how
/// many of them this GPU does not report. `None` when the source has none.
pub(super) fn details_toggle<'a>(app: &'a App, d: &Dash) -> Option<El<'a>> {
    if d.details.is_empty() {
        return None;
    }
    let pal = app.pal();
    let open = app.details_open;
    let n = d.details.len();
    let absent = d.details.iter().filter(|r| r.value.is_none()).count();
    let mut label = format!(
        "Details · {n} more reading{}",
        if n == 1 { "" } else { "s" }
    );
    if absent > 0 {
        label.push_str(&format!(" ({absent} not reported)"));
    }
    Some(
        button(
            row![
                icon(
                    Icon::Chevron(if open { Dir::Down } else { Dir::Right }),
                    12.0,
                    pal
                ),
                t(label, 12.0, pal.link),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        )
        .padding([3, 4])
        .style(pal.link_btn())
        .on_press(Message::ToggleDetails)
        .into(),
    )
}

/// The details row under the chart: the vendor readings as small read-only chips, each
/// "—" with its reason on hover. `None` when the source has none or the row is closed.
pub(super) fn details_row<'a>(app: &'a App, d: &Dash) -> Option<El<'a>> {
    if d.details.is_empty() || !app.details_open {
        return None;
    }
    let pal = app.pal();
    // One tooltip per chip: the reason for a "—", else what the number is.
    let chips = d.details.iter().map(|r| {
        let (value, hover) = match &r.value {
            Some(v) => (mono_b(v.clone(), 12.0, pal.text), r.sub.clone()),
            None => (mono_b(NA, 12.0, pal.muted), r.why.clone()),
        };
        let body = row![t(r.label, 11.0, pal.muted), value]
            .spacing(6)
            .align_y(Alignment::Center);
        tip(
            container(body).padding([4, 8]).style(pal.sunken()),
            hover,
            pal,
        )
    });
    Some(row(chips).spacing(6).wrap().vertical_spacing(6).into())
}

/// How the sparkline tiles fit a hero column `inner_w` px wide with `n` tiles: stacked
/// (the mini chart under the text) when a tile is too narrow to put them side by side,
/// and how many mono 13 px characters the reading line holds.
pub fn spark_fit(inner_w: f32, n: usize) -> (bool, usize) {
    let n = n.max(1) as f32;
    let tile = (inner_w - 8.0 * (n - 1.0)) / n;
    let stacked = tile < 250.0;
    // The tile's padding (10 each side), and beside the chart its 90 px + 10 px gap.
    let text_w = tile - 20.0 - if stacked { 0.0 } else { 100.0 };
    (
        stacked,
        (text_w / (13.0 * 0.6)).floor().clamp(4.0, 80.0) as usize,
    )
}

/// A sparkline reading in at most `chars` characters: whole when it fits, else its
/// first part (before " · " or " / " — "2053 rpm · 67%" → "2053 rpm", "302 / 450 W" →
/// "302 W"), else ellipsized.
pub fn spark_value(v: &str, chars: usize) -> String {
    if v.chars().count() <= chars {
        return v.to_string();
    }
    let short = if let Some((a, _)) = v.split_once(" · ") {
        a.to_string()
    } else if let Some((a, b)) = v.split_once(" / ") {
        // "302 / 450 W": keep the unit of the limit on the value.
        match b.rsplit_once(' ') {
            Some((_, unit)) => format!("{a} {unit}"),
            None => a.to_string(),
        }
    } else {
        v.to_string()
    };
    if short.chars().count() <= chars {
        short
    } else {
        fmt::ellipsize(&short, chars)
    }
}

/// Legend-as-readings: each chip shows its series' value now and its context; clicking
/// toggles the series in the main chart.
pub(super) fn legend<'a>(app: &'a App, d: &Dash) -> El<'a> {
    let pal = app.pal();
    let chips = d.readings.iter().map(|r| {
        let on = r.metric.is_some_and(|m| app.shown.has(m));
        let value: El<'a> = match &r.value {
            Some(v) => mono_b(v.clone(), 15.0, if r.hot { pal.red_text } else { pal.text }).into(),
            None => tip(mono_b(NA, 15.0, pal.muted), r.why.clone(), pal),
        };
        let mut body = row![
            swatch(r.color, r.area, on || r.metric.is_none()),
            t(r.label, 12.0, pal.muted),
            value,
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if !r.sub.is_empty() {
            body = body.push(t(r.sub.clone(), 11.0, pal.muted));
        }
        match r.metric {
            Some(m) => button(body)
                .padding([6, 10])
                .style(pal.chip(on))
                .on_press(Message::ToggleSeries(m))
                .into(),
            None => container(body).padding([6, 10]).style(pal.sunken()).into(),
        }
    });
    row(chips).spacing(8).wrap().into()
}

/// The hero's right-most tick reads "now" only while the window actually ends now: live
/// and following. A zoomed/panned live window pinned to an older end is not "now".
pub(crate) fn labels_now(app: &App, d: &Dash) -> bool {
    d.replay_at.is_none() && app.live_key().1.is_none()
}

/// What the hero says when it has nothing to draw — never "nothing recorded" for a
/// window the device WAS recorded in: then the shown readings are simply not reported,
/// and each says why (the absence reason the legend's "—" carries).
pub fn hero_empty_note(app: &App, d: &Dash, none_on: bool) -> String {
    if none_on {
        return "No series selected — click a reading above to chart it".into();
    }
    if !d.recorded {
        return "Nothing recorded in this window".into();
    }
    let shown: Vec<&Track> = d
        .tracks
        .iter()
        .filter(|tr| app.shown.has(tr.metric))
        .collect();
    if let [tr] = shown.as_slice() {
        return tr.empty.clone();
    }
    const MAX: usize = 3;
    let mut lines = vec![if d.replay_at.is_some() {
        "Recorded here, but none of the shown readings were reported:".to_string()
    } else {
        "This GPU reports none of the shown readings:".to_string()
    }];
    lines.extend(shown.iter().take(MAX).map(|tr| tr.empty.clone()));
    if shown.len() > MAX {
        lines.push(format!(
            "+{} more — hover a \u{2014} in the legend for why",
            shown.len() - MAX
        ));
    }
    lines.join("\n")
}

pub(super) fn main_chart<'a>(app: &'a App, d: &Dash, h: f32) -> El<'a> {
    container(hero_time_chart(app, d).view(Length::Fill, h))
        .id(HERO_CHART_ID)
        .width(Length::Fill)
        .into()
}

/// The hero chart as data: the shown tracks' series and reference lines, throttle bands,
/// holes, markers and the gestures. (Tests lay it out at the size it was given.)
pub(crate) fn hero_time_chart(app: &App, d: &Dash) -> TimeChart<Message> {
    let pal = app.pal();
    let mut c: TimeChart<Message> = TimeChart::new(d.t0, d.t1, pal, app.settings.units);
    for tr in &d.tracks {
        if !app.shown.has(tr.metric) {
            continue;
        }
        c.series
            .extend(tr.series.iter().cloned().map(|s| s.gap(d.gap_ms)));
        c.refs.extend(tr.refs.iter().cloned());
    }
    let none_on = c.series.is_empty();
    c.throttle = d.throttle.clone();
    c.holes = d.holes.clone();
    c.markers = d.markers.clone();
    c.axis = true;
    c.y_labels = true;
    c.now_label = labels_now(app, d);
    c.cursor = d.replay_at;
    c.empty_note = Some(hero_empty_note(app, d, none_on));
    if d.replay_at.is_some() {
        c.on_click = Some(Box::new(Message::ReplayAt));
    } else {
        // A dot on the live chart rewinds to its event, like a row in the feed.
        let dev = app.model.devices.get(app.sel).map(|d| d.id.clone());
        c.on_marker = Some(Box::new(move |t| Message::Rewind(dev.clone(), t)));
    }
    c.on_gesture = Some(Box::new(Message::Chart));
    c
}

/// The sparkline strip: power vs limit, temperature, SM clock, fan. Clicking one
/// promotes it — the main chart then shows only that reading.
pub(super) fn sparks<'a>(app: &'a App, d: &Dash, inner_w: f32) -> El<'a> {
    let pal = app.pal();
    let shown: Vec<&Track> = [Metric::Power, Metric::Temp, Metric::Clock, Metric::Fan]
        .into_iter()
        .filter_map(|m| d.track(m))
        .collect();
    let (stacked, chars) = spark_fit(inner_w, shown.len());
    let tiles = shown.into_iter().map(|tr| {
        let mut c: TimeChart<Message> = TimeChart::new(d.t0, d.t1, pal, app.settings.units);
        c.series = tr
            .series
            .iter()
            .take(1)
            .cloned()
            .map(|s| {
                let mut s = s.gap(d.gap_ms);
                s.width = 1.5;
                s.fill = false;
                s
            })
            .collect();
        c.refs = tr
            .refs
            .iter()
            .cloned()
            .map(|mut r| {
                r.label.clear();
                r
            })
            .collect();
        c.holes = d.holes.clone();
        c.hover = false;
        let solo = app.shown.sole() == Some(tr.metric);
        // Every tile's reading stays on ONE line: compact form first (the extra
        // after " · " / the " / limit" goes), then "…" — the full text on hover.
        let now = spark_value(&tr.now, chars);
        let cut = now != tr.now;
        let one = iced::widget::text::Wrapping::None;
        let text = column![
            t(tr.title, 11.0, pal.muted).wrapping(one),
            mono_b(now, 13.0, pal.text).wrapping(one),
        ]
        .spacing(2)
        .width(Length::Fill)
        .clip(true);
        let body: El<'a> = if stacked {
            column![text, c.view(Length::Fill, 22)].spacing(4).into()
        } else {
            row![text, c.view(90, 28)]
                .spacing(10)
                .align_y(Alignment::Center)
                .into()
        };
        let b = button(body)
            .padding([8, 10])
            .width(Length::Fill)
            .style(pal.chip(solo))
            .on_press(Message::Promote(tr.metric));
        if cut {
            tip(b, format!("{}: {}", tr.title, tr.now), pal)
        } else {
            b.into()
        }
    });
    container(row(tiles).spacing(8).width(Length::Fill))
        .padding(iced::Padding {
            top: 8.0,
            ..Default::default()
        })
        .into()
}

/// The drawer's one-line summary: "3 running · 2 exited · 5 events in range".
pub fn drawer_summary(app: &App, d: &Dash) -> String {
    match d.replay_at {
        Some(_) => format!(
            "{} at the cursor · {} events in this window",
            app.replay.procs.len(),
            d.events_in_range
        ),
        None => {
            let (running, exited) = app.model.devices.get(app.sel).map_or((0, 0), |dev| {
                let led = &app.model.ledger;
                (
                    led.running(&dev.id).count(),
                    led.exited().filter(|e| e.rec.dev == dev.id).count(),
                )
            });
            format!(
                "{running} running · {exited} left the GPU · {} events in range",
                d.events_in_range
            )
        }
    }
}

/// Whether the drawer renders open: the saved choice, except on a short window, where
/// it starts collapsed unless opened this session (like the rail).
pub fn drawer_open(saved: bool, small: bool, small_open: bool) -> bool {
    if small {
        small_open
    } else {
        saved
    }
}

pub(super) fn drawer<'a>(app: &'a App, d: &Dash, stack: bool, small: bool) -> El<'a> {
    let pal = app.pal();
    let open = drawer_open(app.settings.drawer_open, small, app.drawer_small_open);
    let toggle = row![
        button(
            row![
                icon(
                    Icon::Chevron(if open { Dir::Down } else { Dir::Right }),
                    12.0,
                    pal
                ),
                t("Processes & events", 13.0, pal.text),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([7, 12])
        .style(pal.ghost())
        .on_press(Message::ToggleDrawer { small }),
        t(drawer_summary(app, d), 12.0, pal.muted),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .wrap()
    .vertical_spacing(4);
    let mut col = column![toggle].spacing(12);
    if open {
        let procs = crate::view::procs::panel(app, d.replay_at);
        let feed = crate::view::feed::panel(app, d.replay_at);
        let panes: El<'a> = if stack {
            column![procs, feed].spacing(12).into()
        } else {
            row![
                container(procs).width(Length::FillPortion(2)),
                container(feed).width(Length::FillPortion(1)),
            ]
            .spacing(12)
            .into()
        };
        col = col.push(panes);
    }
    col.into()
}
