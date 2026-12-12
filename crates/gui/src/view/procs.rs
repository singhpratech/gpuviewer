//! The process manager: Running / Left the GPU, filter, sortable columns, row
//! selection (click), the process record (double-click or Enter).

use gpuviewer_core::proc_signal::{Guard, Sig};
use iced::widget::{button, column, container, mouse_area, row, scrollable, text_input, Space};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, Col, Focus, Message, ProcTab, Screen};
use crate::chart::{Fmt, Pt, Series, TimeChart};
use crate::fmt::{self, NA};
use crate::ledger::ProcKey;
use crate::theme::Pal;

/// Rows shown before "+N more".
pub const MAX_ROWS: usize = 12;

#[derive(Clone, Debug)]
pub struct Row {
    /// The row's identity for selection (live: the run; replay: pid at the cursor).
    pub key: Option<ProcKey>,
    /// A process running now, on a real device: one that can be ended.
    pub live: bool,
    pub open: Option<Message>,
    pub pid: u32,
    pub cmd: String,
    pub tag: String,
    pub user: Option<String>,
    pub vram: Option<u64>,
    pub gpu: Option<f32>,
    pub cpu: Option<f32>,
    /// Runtime (running) or seen-for (exited), ms.
    pub runtime: Option<u64>,
    pub spark: Vec<Pt>,
    pub search: String,
}

pub struct Table {
    pub rows: Vec<Row>,
    pub running: usize,
    pub exited: usize,
    pub exited_dropped: usize,
    /// `Some` = the probe could not list processes this tick.
    pub unknown: bool,
    pub hint: Option<String>,
}

fn tag_of(kind: gpuviewer_core::ProcessKind, container: Option<&str>) -> String {
    let mut t = kind.prose().to_string();
    if let Some(c) = container {
        t.push_str(" · ");
        t.push_str(c);
    }
    t
}

/// Why "Actions…" is disabled, in the words that are TRUE for the selection: a selected
/// simulated row is not "nothing selected" (the old tip told the user to select a running
/// process while one was selected), and an exited one cannot be ended.
pub fn actions_disabled_why(app: &App, rows: &[Row]) -> &'static str {
    let selected = rows
        .iter()
        .any(|r| r.key.is_some() && r.key == app.sel_proc);
    if !selected {
        "Select a running process (click it, or ↑/↓) for its actions — also on right-click."
    } else if app.proc_tab == ProcTab::Exited {
        "This process already exited — there is nothing to end."
    } else if app
        .model
        .devices
        .get(app.sel)
        .is_some_and(crate::live::Device::is_simulated)
    {
        "A simulated process (--mock) — there is nothing to end."
    } else {
        "Select a running process (click it, or ↑/↓) for its actions — also on right-click."
    }
}

/// Build the current table (live or replay), filtered and sorted.
pub fn table(app: &App, replay_at: Option<u64>) -> Table {
    let now = app.model.last_frame_ms.unwrap_or_else(|| app.now());
    let mut rows = Vec::new();
    let (mut running, mut exited, mut unknown, mut hint, mut dropped) = (0, 0, false, None, 0);
    if let Some(at) = replay_at {
        let r = &app.replay;
        if let Some(dev) = r.devices.get(r.sel) {
            for p in &r.procs {
                rows.push(Row {
                    key: Some(ProcKey {
                        dev: dev.device_id.clone(),
                        pid: p.pid,
                        first_seen_ms: at,
                    }),
                    live: false,
                    open: Some(Message::OpenRecorded(dev.device_id.clone(), p.pid, at)),
                    pid: p.pid,
                    cmd: p.cmdline.clone().unwrap_or_else(|| p.name.clone()),
                    tag: tag_of(p.kind, p.container.as_deref()),
                    user: None,
                    vram: p.mem_max,
                    gpu: p.util_avg,
                    cpu: p.cpu_avg,
                    runtime: None,
                    spark: Vec::new(),
                    search: format!(
                        "{} {} {}",
                        p.pid,
                        p.name,
                        p.cmdline.as_deref().unwrap_or("")
                    ),
                });
            }
            running = rows.len();
            hint = Some(
                "Recorded 10s rollups at the cursor: user and runtime are not recorded."
                    .to_string(),
            );
        }
    } else if let Some(d) = app.model.devices.get(app.sel) {
        unknown = d.processes.is_none() && d.latest().is_some();
        hint = d.info.process_hint.clone();
        let led = &app.model.ledger;
        // `u`: every GPU's processes in one list, each row naming its GPU (the TUI's
        // all-GPUs toggle); otherwise the selected GPU's.
        let devs: Vec<(usize, &crate::live::Device)> = if app.all_gpus {
            app.model.devices.iter().enumerate().collect()
        } else {
            vec![(app.sel, d)]
        };
        let on = |dev: &gpuviewer_core::DeviceId| devs.iter().any(|(_, x)| x.id == *dev);
        let gpu_tag = |dev: &gpuviewer_core::DeviceId| {
            devs.iter()
                .find(|(_, x)| x.id == *dev)
                .filter(|_| app.all_gpus)
                .map(|(i, _)| format!("GPU{i} · "))
                .unwrap_or_default()
        };
        running = devs.iter().map(|(_, x)| led.running(&x.id).count()).sum();
        exited = led.exited().filter(|e| on(&e.rec.dev)).count();
        // Per device, like the TUI: the shown GPUs' own overflow, not every GPU's.
        dropped = devs
            .iter()
            .map(|(_, x)| led.exited_dropped(Some(&x.id)))
            .sum();
        match app.proc_tab {
            ProcTab::Running => {
                for (r, real) in devs
                    .iter()
                    .flat_map(|(_, x)| led.running(&x.id).map(|r| (r, !x.is_simulated())))
                {
                    let p = &r.sample;
                    let mut tag = tag_of(p.kind, p.container.as_deref());
                    // An integrated GPU's buffers live in system RAM: named as such,
                    // never put in the VRAM column.
                    if let Some(b) = p.gpu_sysmem_bytes {
                        tag.push_str(&format!(
                            " · GPU mem (system RAM) {}",
                            app.settings.units.bytes(b)
                        ));
                    }
                    rows.push(Row {
                        key: Some(r.key()),
                        live: real,
                        open: Some(Message::OpenProc(r.key())),
                        pid: p.pid,
                        cmd: p.cmdline.clone().unwrap_or_else(|| p.name.clone()),
                        tag: gpu_tag(&r.dev) + &tag,
                        user: p.user.clone(),
                        vram: p.mem_bytes,
                        gpu: p.util_pct,
                        cpu: p.cpu_pct,
                        runtime: p.start_ms.map(|s| now.saturating_sub(s)),
                        spark: r
                            .series
                            .iter()
                            .map(|x| Pt::new(x.ts_ms, x.util.map(f64::from)))
                            .collect(),
                        search: search_of(p),
                    });
                }
            }
            ProcTab::Exited => {
                for e in led.exited().filter(|e| on(&e.rec.dev)) {
                    let p = &e.rec.sample;
                    rows.push(Row {
                        key: Some(e.rec.key()),
                        live: false,
                        open: Some(Message::OpenProc(e.rec.key())),
                        pid: p.pid,
                        cmd: p.cmdline.clone().unwrap_or_else(|| p.name.clone()),
                        tag: format!(
                            "{}{} · left the GPU by {}{}",
                            gpu_tag(&e.rec.dev),
                            tag_of(p.kind, p.container.as_deref()),
                            fmt::clock(e.gone_ms),
                            crate::ledger::fate_label(e.still_running)
                        ),
                        user: p.user.clone(),
                        vram: e.rec.peak_mem,
                        gpu: None,
                        cpu: None,
                        runtime: Some(e.rec.seen_for_ms()),
                        spark: e
                            .rec
                            .series
                            .iter()
                            .map(|x| Pt::new(x.ts_ms, x.util.map(f64::from)))
                            .collect(),
                        search: search_of(p),
                    });
                }
            }
        }
    }
    let f = app.filter.to_lowercase();
    if !f.is_empty() {
        rows.retain(|r| r.search.to_lowercase().contains(&f));
    }
    sort(&mut rows, app.sort.0, app.sort.1);
    Table {
        rows,
        running,
        exited,
        exited_dropped: dropped,
        unknown,
        hint,
    }
}

fn search_of(p: &gpuviewer_core::ProcessSample) -> String {
    format!(
        "{} {} {} {} {}",
        p.pid,
        p.name,
        p.cmdline.as_deref().unwrap_or(""),
        p.user.as_deref().unwrap_or(""),
        p.container.as_deref().unwrap_or("")
    )
}

/// Sort with absent values LAST in both directions — an unknown is never "smallest".
pub fn sort(rows: &mut [Row], col: Col, desc: bool) {
    use std::cmp::Ordering;
    fn opt<T: PartialOrd>(a: Option<T>, b: Option<T>, desc: bool) -> Ordering {
        match (a, b) {
            (Some(a), Some(b)) => {
                let o = a.partial_cmp(&b).unwrap_or(Ordering::Equal);
                if desc {
                    o.reverse()
                } else {
                    o
                }
            }
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    }
    rows.sort_by(|a, b| {
        let o = match col {
            Col::Pid => opt(Some(a.pid), Some(b.pid), desc),
            Col::Process => opt(Some(a.cmd.to_lowercase()), Some(b.cmd.to_lowercase()), desc),
            Col::User => opt(a.user.clone(), b.user.clone(), desc),
            Col::Vram => opt(a.vram, b.vram, desc),
            Col::Gpu => opt(a.gpu, b.gpu, desc),
            Col::Cpu => opt(a.cpu, b.cpu, desc),
            Col::Runtime => opt(a.runtime, b.runtime, desc),
        };
        o.then(a.pid.cmp(&b.pid))
    });
}

/// Row keys in display order (keyboard navigation), on the screen being shown.
/// The process filter's widget id: `/` focuses it, as in the TUI.
pub const FILTER_ID: &str = "proc-filter";

pub fn visible_keys(app: &App) -> Vec<ProcKey> {
    let replay_at = (app.screen == Screen::Replay).then_some(app.replay.at);
    table(app, replay_at)
        .rows
        .into_iter()
        .take(MAX_ROWS)
        .filter_map(|r| r.key)
        .collect()
}

const W_PID: f32 = 62.0;
/// The User column fits the longest name listed, between these many mono 13 px
/// characters ("User" itself, and a cap). A longer name is ellipsized with the full name
/// on hover — it used to run into the VRAM column; a fixed 9 cut "longuse…" beside a
/// Process column with hundreds of spare pixels.
const USER_CHARS_MIN: usize = 5;
pub const USER_CHARS_MAX: usize = 16;

/// Characters the User column shows for these names.
pub fn user_chars<'u>(names: impl Iterator<Item = &'u str>) -> usize {
    names
        .map(|n| n.chars().count())
        .max()
        .unwrap_or(0)
        .clamp(USER_CHARS_MIN, USER_CHARS_MAX)
}

/// The User column's width for `chars` characters: Fira Mono advances 0.6 em, plus the
/// cell's padding.
pub fn user_width(chars: usize) -> f32 {
    (chars as f32 * 13.0 * 0.6 + 14.0).ceil()
}
const W_NUM: f32 = 78.0;
const W_SPARK: f32 = 104.0;
/// The User column at a typical 9-character name (the column fits the longest listed
/// name, 5–16 chars). The Process column's 160 px share in [`TABLE_MIN_W`] absorbs the
/// widest User column (16 chars, ~55 px more) and still leaves Process ~105 px.
const W_USER_TYPICAL: f32 = 9.0 * 13.0 * 0.6 + 14.0;
pub const TABLE_MIN_W: f32 = W_PID + W_USER_TYPICAL + 4.0 * W_NUM + W_SPARK + 160.0 + 40.0;

/// The processes pane's width in layout px for a window `window_w` wide: the body (less
/// the rail and its padding), all of it when the drawer stacks its panes, else the
/// pane's 2/3 share beside the events.
pub fn pane_width(window_w: f32, rail_collapsed: bool) -> f32 {
    use crate::view::dashboard::{drawer_stacks, RAIL_W, RAIL_W_COLLAPSED};
    let rail = if rail_collapsed {
        RAIL_W_COLLAPSED
    } else {
        RAIL_W
    };
    // The body's padding and scrollbar.
    let body = window_w - rail - 32.0 - 10.0;
    if drawer_stacks(window_w, rail_collapsed) {
        body
    } else {
        (body - 12.0) * 2.0 / 3.0
    }
}

/// How many Fira Mono 13 px characters of a command line fit the Process column of a
/// pane `pane_w` wide whose User column is `w_user`: a longer command is ellipsized to
/// ONE line (full text on hover). Wrapped, `python3 -I /tmp/…/s/…` took four lines and
/// every row had its own height.
pub fn cmd_chars(pane_w: f32, w_user: f32) -> usize {
    let fixed = W_PID + w_user + 2.0 * W_NUM + 2.0 * 56.0 + W_SPARK;
    // The pane's padding (16 each side) and the cell's (6 each side).
    let col = pane_w - fixed - 32.0 - 12.0;
    ((col / (13.0 * 0.6)).floor()).clamp(6.0, 200.0) as usize
}

pub fn panel<'a>(app: &'a App, replay_at: Option<u64>) -> El<'a> {
    let pal = app.pal();
    let units = app.settings.units;
    let tb = table(app, replay_at);
    let exited_tab = app.proc_tab == ProcTab::Exited && replay_at.is_none();
    let tabs: El<'a> = if replay_at.is_some() {
        container(semi(
            format!("At the cursor · {}", tb.running),
            13.0,
            pal.text,
        ))
        .padding([6, 12])
        .into()
    } else {
        container(
            row![
                button(semi(
                    format!("Running · {}", tb.running),
                    13.0,
                    if exited_tab { pal.muted } else { pal.text }
                ))
                .padding([6, 12])
                .style(pal.seg(!exited_tab))
                .on_press(Message::ProcTab(ProcTab::Running)),
                button(semi(
                    format!("Left the GPU · {}", tb.exited),
                    13.0,
                    if exited_tab { pal.text } else { pal.muted }
                ))
                .padding([6, 12])
                .style(pal.seg(exited_tab))
                .on_press(Message::ProcTab(ProcTab::Exited)),
            ]
            .spacing(2),
        )
        .padding(2)
        .style(pal.sunken())
        .into()
    };
    // The selected row's actions (also on right-click): enabled only for a process that
    // is running now on a real device — the menu and the confirm say why otherwise.
    let selected_live = tb
        .rows
        .iter()
        .find(|r| r.key.is_some() && r.key == app.sel_proc)
        .filter(|r| r.live)
        .and_then(|r| r.key.clone());
    let actions: Option<El<'a>> = replay_at.is_none().then(|| {
        let b = button(t("Actions…", 13.0, pal.text))
            .padding([7, 12])
            .style(pal.ghost());
        match selected_live {
            Some(k) => b.on_press(Message::ProcMenu(k)).into(),
            None => tip(b, actions_disabled_why(app, &tb.rows).into(), pal),
        }
    });
    let filter = text_input("Filter name, user, container…  (/)", &app.filter)
        .id(FILTER_ID)
        .on_input(Message::Filter)
        .size(13)
        .padding([8, 10])
        .width(230)
        .font(SANS)
        .style(pal.input());
    let head_cell = |label: &str, col: Col, w: Option<f32>| -> El<'a> {
        let active = app.sort.0 == col;
        let arrow = if !active {
            ""
        } else if app.sort.1 {
            " ↓"
        } else {
            " ↑"
        };
        let b = button(t(
            format!("{label}{arrow}"),
            12.0,
            if active { pal.text } else { pal.muted },
        ))
        .padding([4, 6])
        .style(pal.link_btn())
        .on_press(Message::Sort(col));
        match w {
            Some(w) => container(b).width(w).into(),
            None => container(b).width(Length::Fill).into(),
        }
    };
    let user_n = user_chars(
        tb.rows
            .iter()
            .take(MAX_ROWS)
            .filter_map(|r| r.user.as_deref()),
    );
    let w_user = user_width(user_n);
    let win_w = app.layout_width();
    let pane_w = pane_width(
        win_w,
        crate::settings::rail_collapsed(app.settings.rail_collapsed, win_w, app.rail_narrow_open),
    );
    // A pane narrower than the table's floor scrolls the table sideways at the floor's
    // width (below): squeezed, the Process column was 0 px wide at 320–560 px.
    let scrolls = pane_w < TABLE_MIN_W;
    let cmd_n = cmd_chars(pane_w.max(TABLE_MIN_W), w_user);
    let header = row![
        head_cell("PID", Col::Pid, Some(W_PID)),
        head_cell("Process", Col::Process, None),
        head_cell("User", Col::User, Some(w_user)),
        head_cell(
            if exited_tab { "Peak VRAM" } else { "VRAM" },
            Col::Vram,
            Some(W_NUM)
        ),
        head_cell("GPU", Col::Gpu, Some(56.0)),
        head_cell("CPU", Col::Cpu, Some(56.0)),
        head_cell(
            if exited_tab { "Seen for" } else { "Runtime" },
            Col::Runtime,
            Some(W_NUM)
        ),
        container(t("Last 10 min", 12.0, pal.muted))
            .width(W_SPARK)
            .padding([4, 6]),
    ]
    .align_y(Alignment::Center);

    let mut body = column![header].spacing(0);
    let total = tb.rows.len();
    let user_why = "Owner unreadable (another user's process without privilege) — never guessed.";
    let vram_why = tb
        .hint
        .clone()
        .unwrap_or_else(|| "The driver does not attribute memory to this process here.".into());
    for r in tb.rows.iter().take(MAX_ROWS) {
        let selected = r.key.is_some() && r.key == app.sel_proc;
        let focused = selected && app.focus == Focus::Procs;
        let cell = |v: Option<String>, why: &str, w: f32| -> El<'a> {
            container(match v {
                Some(s) => El::from(mono(s, 13.0, pal.text)),
                None => tip(mono(NA, 13.0, pal.muted), why.to_string(), pal),
            })
            .width(w)
            .padding([0, 6])
            .into()
        };
        let mut spark: TimeChart<Message> = TimeChart::new(
            r.spark.first().map_or(0, |p| p.t),
            r.spark.last().map_or(1, |p| p.t),
            pal,
            units,
        );
        spark.series.push(Series::line(
            "util",
            pal.util,
            r.spark.clone(),
            0.0,
            100.0,
            Fmt::Pct,
        ));
        spark.series[0].width = 1.5;
        spark.hover = false;
        let spark_el: El<'a> = if r.spark.iter().any(|p| p.v.is_some()) {
            spark.view(100, 24)
        } else {
            tip(
                mono(NA, 12.0, pal.muted),
                if replay_at.is_some() {
                    "Per-process history lives in the process record.".into()
                } else {
                    "No per-process utilization reported for this process.".into()
                },
                pal,
            )
        };
        let line = row![
            container(mono(r.pid.to_string(), 13.0, pal.muted))
                .width(W_PID)
                .padding([0, 6]),
            container({
                // One line each, whatever the width: an over-long command is cut with
                // "…" and shown whole on hover.
                let cmd = mono(fmt::ellipsize(&r.cmd, cmd_n), 13.0, pal.text)
                    .wrapping(iced::widget::text::Wrapping::None);
                let cmd: El<'a> = if r.cmd.chars().count() > cmd_n {
                    tip(cmd, r.cmd.clone(), pal)
                } else {
                    cmd.into()
                };
                column![
                    cmd,
                    t(r.tag.clone(), 11.0, pal.muted).wrapping(iced::widget::text::Wrapping::None)
                ]
                .spacing(1)
            })
            .width(Length::Fill)
            .clip(true)
            .padding([0, 6]),
            match r.user.as_deref() {
                Some(u) if u.chars().count() > user_n => container(tip(
                    mono(fmt::ellipsize(u, user_n), 13.0, pal.text),
                    u.to_string(),
                    pal,
                ))
                .width(w_user)
                .padding([0, 6])
                .into(),
                _ => cell(
                    r.user.clone(),
                    if replay_at.is_some() {
                        "User is not recorded in replay."
                    } else {
                        user_why
                    },
                    w_user,
                ),
            },
            container(match r.vram {
                Some(b) => El::from(mono_b(units.bytes(b), 13.0, pal.text)),
                None => tip(mono(NA, 13.0, pal.muted), vram_why.clone(), pal),
            })
            .width(W_NUM)
            .padding([0, 6]),
            cell(
                r.gpu.map(fmt::pct),
                if exited_tab {
                    "The process has left the GPU."
                } else {
                    "No per-process utilization from this driver."
                },
                56.0
            ),
            cell(
                r.cpu.map(|c| format!("{c:.0}%")),
                if exited_tab {
                    "The process has left the GPU."
                } else {
                    "CPU use unreadable for this process."
                },
                56.0
            ),
            cell(
                r.runtime.map(fmt::dur),
                if replay_at.is_some() {
                    "Runtime is not recorded in replay."
                } else {
                    "Start time unreadable for this process."
                },
                W_NUM
            ),
            container(spark_el).width(W_SPARK).padding([0, 2]),
        ]
        .align_y(Alignment::Center);
        let mut area = mouse_area(
            container(line)
                .padding([8, 0])
                .width(Length::Fill)
                .style(row_style(pal, selected, focused)),
        );
        if let Some(k) = &r.key {
            area = area.on_press(Message::SelectProc(k.clone()));
            if r.live {
                area = area.on_right_press(Message::ProcMenu(k.clone()));
            }
        }
        if let Some(open) = &r.open {
            area = area.on_double_click(open.clone());
            if r.key.is_none() {
                area = area.on_press(open.clone());
            }
        }
        body = body.push(area);
    }
    if total > MAX_ROWS {
        body = body.push(
            container(t(
                format!("+{} more — narrow with the filter", total - MAX_ROWS),
                12.0,
                pal.muted,
            ))
            .padding([6, 6]),
        );
    }
    if total == 0 {
        let msg = if tb.unknown {
            "The process list could not be read this tick — unknown, not empty."
        } else if !app.filter.is_empty() {
            "No process matches the filter."
        } else if exited_tab {
            "Nothing has left the GPU since this window opened."
        } else {
            "No process is attached to this GPU."
        };
        body = body.push(container(t(msg, 13.0, pal.muted)).padding([10, 6]));
    }
    let body: El<'a> = if scrolls {
        scrollable(container(body).width(TABLE_MIN_W - 32.0))
            .direction(scrollable::Direction::Horizontal(
                scrollable::Scrollbar::new().spacing(4),
            ))
            .width(Length::Fill)
            .into()
    } else {
        body.into()
    };
    let mut foot = match &tb.hint {
        Some(h) => format!("{h}. "),
        None => String::new(),
    };
    foot.push_str(if replay_at.is_some() {
        "\"—\" = not reported here (hover for why). Double-click or Enter opens the process record."
    } else {
        "\"—\" = not reported here (hover for why). Double-click or Enter opens the process record; \
         right-click or Actions… to end one."
    });
    if exited_tab && tb.exited_dropped > 0 {
        foot.push_str(&format!(" {} older exits not kept.", tb.exited_dropped));
    }
    let mut bar = row![tabs, Space::new().width(Length::Fill)]
        .spacing(10)
        .align_y(Alignment::Center);
    if let Some(a) = actions {
        bar = bar.push(a);
    }
    bar = bar.push(filter);
    mouse_area(
        container(
            column![
                bar.wrap().vertical_spacing(8),
                body,
                t(foot, 12.0, pal.muted),
            ]
            .spacing(10),
        )
        .padding([14, 16])
        .width(Length::Fill)
        .style(pal.pane(app.focus == Focus::Procs)),
    )
    .on_press(Message::SetFocus(Focus::Procs))
    .into()
}

fn row_style(pal: Pal, selected: bool, focused: bool) -> impl Fn(&iced::Theme) -> container::Style {
    move |_| container::Style {
        background: selected.then_some(pal.selected.into()),
        border: iced::Border {
            color: Pal::alpha(pal.util, 0.6),
            width: if focused { 1.0 } else { 0.0 },
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

/// The process actions menu (right-click on a row, or Actions…): open the record, end
/// the process, force-kill it. Modal; Esc or a click outside closes it.
pub fn menu<'a>(app: &'a App, k: &ProcKey) -> El<'a> {
    let pal = app.pal();
    let name = app.model.ledger.find(k).map_or_else(
        || "this process".to_string(),
        |(r, _)| r.sample.name.clone(),
    );
    // Whatever `gpuviewer_core::proc_signal` can do safely on this OS (Linux pidfd,
    // the Windows process handle, macOS start-time check); a build that cannot says so.
    let can_signal = gpuviewer_core::proc_signal::guard() != Guard::Unavailable;
    let item = |label: &'static str, m: Option<Message>, why: &'static str| -> El<'a> {
        let b = button(t(
            label,
            13.0,
            if m.is_some() { pal.text } else { pal.muted },
        ))
        .padding([8, 14])
        .width(Length::Fill)
        .style(pal.ghost());
        match m {
            Some(m) => b.on_press(m).into(),
            None => tip(b, why.into(), pal),
        }
    };
    let unsupported = "Ending processes is not supported in this build.";
    let mut items = column![
        semi(
            format!("{} (pid {})", fmt::ellipsize(&name, 40), k.pid),
            14.0,
            pal.text
        ),
        item("Open record", Some(Message::OpenProc(k.clone())), ""),
    ]
    .spacing(6)
    .width(300);
    // Windows has no SIGTERM: one honest item instead of two that do the same thing.
    for (label, sig) in signal_items() {
        items = items.push(item(
            label,
            can_signal.then(|| Message::AskKill(k.clone(), sig)),
            unsupported,
        ));
    }
    // More signals (unix): checkpoint, pause, resume — each through the same confirm and
    // guards. Compact, so the menu stays short on a small window.
    let more = gpuviewer_core::proc_signal::more_signals();
    if !more.is_empty() {
        items = items.push(t("More signals", 11.0, pal.muted)).push(
            row(more.iter().map(|&sig| {
                let b = button(t(signal_words(sig).2, 12.0, pal.text))
                    .padding([5, 9])
                    .style(pal.ghost());
                let b: El<'a> = if can_signal {
                    b.on_press(Message::AskKill(k.clone(), sig)).into()
                } else {
                    b.into()
                };
                tip(b, sig.what().into(), pal)
            }))
            .spacing(4)
            .wrap()
            .vertical_spacing(4),
        );
    }
    items
        .push(item("Cancel", Some(Message::CloseOverlay), ""))
        .into()
}

/// The menu's end-process items on this OS: SIGTERM and SIGKILL on unix; on Windows one
/// "End process (TerminateProcess)" — there is no graceful request to offer.
pub fn signal_items() -> Vec<(&'static str, Sig)> {
    if cfg!(windows) {
        vec![("End process (TerminateProcess)…", Sig::Kill)]
    } else {
        vec![
            ("Interrupt (SIGINT)…", Sig::Int),
            ("End process (SIGTERM)…", Sig::Term),
            ("Force kill (SIGKILL)…", Sig::Kill),
        ]
    }
}

/// The confirm dialog's wording for `sig` on this OS: `(title, what it does, button)`.
pub fn signal_words(sig: Sig) -> (&'static str, &'static str, &'static str) {
    match sig {
        _ if cfg!(windows) => (
            "End this process?",
            "Windows has no graceful stop: TerminateProcess ends it at once — no cleanup, \
             unsaved work is lost.",
            "End process",
        ),
        Sig::Int => (
            "Interrupt this process?",
            "SIGINT is what Ctrl-C sends: a Python job raises KeyboardInterrupt and can \
             save a checkpoint; it may also ignore it.",
            "Interrupt (SIGINT)",
        ),
        Sig::Term => (
            "End this process?",
            "SIGTERM asks it to exit; it may clean up first, or ignore the request.",
            "End process (SIGTERM)",
        ),
        Sig::Kill => (
            "Force kill this process?",
            "SIGKILL ends it at once: no cleanup, unsaved work is lost.",
            "Force kill (SIGKILL)",
        ),
        Sig::Hup => (
            "Send SIGHUP?",
            "Many jobs reload or save a checkpoint on SIGHUP; a process that does not \
             handle it ends.",
            "Send SIGHUP",
        ),
        Sig::Usr1 => (
            "Send SIGUSR1?",
            "SIGUSR1 means whatever the program defines — training loops often save a \
             checkpoint; a process that does not handle it ends.",
            "Send SIGUSR1",
        ),
        Sig::Usr2 => (
            "Send SIGUSR2?",
            "SIGUSR2 means whatever the program defines; a process that does not handle \
             it ends.",
            "Send SIGUSR2",
        ),
        Sig::Stop => (
            "Pause this process?",
            "SIGSTOP pauses it: it stops using the GPU but keeps its GPU memory until it \
             gets SIGCONT.",
            "Pause (SIGSTOP)",
        ),
        Sig::Cont => (
            "Resume this process?",
            "SIGCONT resumes a paused process.",
            "Resume (SIGCONT)",
        ),
    }
}

/// The confirm step: what will be sent to whom, the guards that run first, and the two
/// signals (the menu's choice is the primary button; `y` / `K` as in the TUI).
pub fn confirm<'a>(app: &'a App, a: &crate::app::KillAsk) -> El<'a> {
    let pal = app.pal();
    let (title, what, _) = signal_words(a.sig);
    let btn = |label: &'static str, sig: Sig| -> El<'a> {
        let b = button(semi(
            label,
            13.0,
            if sig == a.sig { pal.bg } else { pal.text },
        ))
        .padding([8, 14])
        .on_press(Message::ConfirmKill(sig));
        if sig == a.sig {
            b.style(pal.primary_btn()).into()
        } else {
            b.style(pal.ghost()).into()
        }
    };
    column![
        semi(title, 16.0, pal.text),
        mono_b(
            format!(
                "{} · pid {}{}",
                fmt::ellipsize(&a.name, 40),
                a.pid,
                a.user
                    .as_deref()
                    .map(|u| format!(" · {u}"))
                    .unwrap_or_default()
            ),
            13.0,
            pal.text
        ),
        t(what, 13.0, pal.muted),
        t(guard_words(a.pid, a.start_ms.is_some()), 12.0, pal.muted),
        // One row: Cancel, then the signals. (A Fill spacer here made the wrapping row,
        // and with it the whole dialog, as wide as the window — Cancel alone on a line.)
        row![button(t("Cancel", 13.0, pal.text))
            .padding([8, 14])
            .style(pal.ghost())
            .on_press(Message::CloseOverlay)]
        .extend(
            confirm_sigs(a.sig)
                .into_iter()
                .map(|sig| btn(signal_words(sig).2, sig))
        )
        .spacing(8)
        .wrap()
        .vertical_spacing(8),
        t(
            if Sig::ALL.contains(&a.sig) {
                format!(
                    "{} · Esc cancels",
                    gpuviewer_core::proc_signal::confirm_choices()
                )
            } else {
                "Enter sends · Esc cancels".to_string()
            },
            11.0,
            pal.muted
        ),
    ]
    .spacing(12)
    .width(confirm_width(app.layout_width()))
    .into()
}

/// The confirm dialog's send buttons for a dialog opened on `sig`: the ending signals for
/// an ending choice; a "more signals" choice (pause, resume, checkpoint) offers only
/// itself — a pause dialog must not put "Force kill" one click away.
pub fn confirm_sigs(sig: Sig) -> Vec<Sig> {
    if Sig::ALL.contains(&sig) {
        signal_items().into_iter().map(|(_, s)| s).collect()
    } else {
        vec![sig]
    }
}

/// The confirm dialog's width for a window `win_w` layout px wide: [`CONFIRM_W`], less on
/// a window too narrow for it (the modal's margins and padding stay on screen).
pub fn confirm_width(win_w: f32) -> f32 {
    (win_w - 88.0).clamp(160.0, CONFIRM_W)
}

/// The confirm dialog's content width on a roomy window: Cancel plus the three unix
/// signal buttons measure ~525 px in the bundled Fira Sans (13 px, padding 14, spacing
/// 8), so 520 wrapped "Force kill" to a second row; 600 keeps them on one with room.
/// Pinned by `the_end_process_confirm_is_a_centred_dialog` (every button on Cancel's row).
pub const CONFIRM_W: f32 = 600.0;

/// What runs before anything is sent, stated for THIS row and OS: the start-time check
/// only when the row knew the start time (Windows/macOS rows carry it since 0.3.0; a
/// row without it is checked for existence and ownership only — and says so).
pub fn guard_words(pid: u32, knows_start: bool) -> String {
    use gpuviewer_core::proc_signal::guard;
    let pin = match guard() {
        Guard::Pidfd => " The signal goes through a pidfd, so it cannot reach a recycled pid.",
        Guard::Handle => " The process handle pins it, so a recycled pid cannot be reached.",
        Guard::StartTimeCheck => {
            " A tiny pid-reuse window remains between the check and the signal."
        }
        Guard::Unavailable => "",
    };
    if knows_start {
        format!(
            "Before sending, gpuviewer checks that pid {pid} is still this process (its start \
             time) and that it is yours — otherwise nothing is sent.{pin}"
        )
    } else {
        // No pin sentence here: the pidfd/handle is taken at CONFIRM time, so with no
        // start time to compare it pins whatever owns the pid now — a pid recycled to
        // another of your processes since the row was drawn WOULD be signalled.
        format!(
            "This row has no start time, so gpuviewer can only check that pid {pid} still \
             exists and is yours before sending — otherwise nothing is sent. It cannot tell \
             whether the pid was reused by another of your processes since this row was \
             drawn."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(pid: u32, vram: Option<u64>) -> Row {
        Row {
            key: None,
            live: false,
            open: None,
            pid,
            cmd: format!("p{pid}"),
            tag: String::new(),
            user: None,
            vram,
            gpu: None,
            cpu: None,
            runtime: None,
            spark: Vec::new(),
            search: String::new(),
        }
    }

    /// Fira Mono advances 0.6 em: the ellipsized name plus the cell padding must fit the
    /// User column, or it overprints VRAM (seen on a real 12-character login).
    #[test]
    fn a_long_user_name_fits_its_column() {
        for n in USER_CHARS_MIN..=USER_CHARS_MAX {
            assert!(n as f32 * 13.0 * 0.6 + 12.0 <= user_width(n));
        }
        let n = user_chars(["averylongloginnameindeed"].into_iter());
        assert_eq!(n, USER_CHARS_MAX, "capped");
        let shown = crate::fmt::ellipsize("averylongloginnameindeed", n);
        assert_eq!(shown.chars().count(), n);
        assert!(shown.ends_with('…'));
    }

    /// Cycle-2 grading: a 12-character login was cut to "longuse…" by a fixed 9-char
    /// column while the Process column had hundreds of spare pixels. The column now
    /// fits the longest listed name (up to the cap); a list of short names keeps it narrow.
    #[test]
    fn the_user_column_fits_the_longest_name() {
        let n = user_chars(["root", "longusername1", "alice"].into_iter());
        assert_eq!(n, "longusername1".len());
        assert_eq!(crate::fmt::ellipsize("longusername1", n), "longusername1");
        assert_eq!(user_chars(["ab"].into_iter()), USER_CHARS_MIN);
        assert_eq!(user_chars(std::iter::empty()), USER_CHARS_MIN);
        assert!(user_width(USER_CHARS_MIN) < 60.0);
    }

    /// Merge of the drawer-stacking and fitted-User-column fixes: at the narrowest
    /// side-by-side width ([`TABLE_MIN_W`]) the widest User column still leaves the
    /// Process column a readable share, never a zero-width column drawn over "User".
    #[test]
    fn the_table_floor_leaves_process_room_with_the_widest_user() {
        let fixed = W_PID + user_width(USER_CHARS_MAX) + 4.0 * W_NUM + W_SPARK + 40.0;
        assert!(TABLE_MIN_W - fixed >= 100.0, "{}", TABLE_MIN_W - fixed);
    }

    #[test]
    fn unknown_values_sort_last_both_ways() {
        let mut rows = vec![r(1, None), r(2, Some(5)), r(3, Some(9))];
        sort(&mut rows, Col::Vram, true);
        assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), [3, 2, 1]);
        sort(&mut rows, Col::Vram, false);
        assert_eq!(rows.iter().map(|r| r.pid).collect::<Vec<_>>(), [2, 3, 1]);
    }
}
