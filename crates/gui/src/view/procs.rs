//! The process manager: Running / Recently exited, filter, sortable columns, row
//! selection (click), the process record (double-click or Enter).

use iced::widget::{button, canvas, column, container, mouse_area, row, text_input, Space};
use iced::{Alignment, Length};

use super::widgets::*;
use crate::app::{App, Col, Message, ProcTab};
use crate::chart::{Fmt, Pt, Series, TimeChart};
use crate::fmt::{self, NA};
use crate::ledger::ProcKey;
use crate::theme::Pal;

/// Rows shown before "+N more".
pub const MAX_ROWS: usize = 12;

#[derive(Clone, Debug)]
pub struct Row {
    pub key: Option<ProcKey>,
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
                    key: None,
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
        running = led.running(&d.id).count();
        exited = led.exited().filter(|e| e.rec.dev == d.id).count();
        dropped = led.exited_dropped();
        match app.proc_tab {
            ProcTab::Running => {
                for r in led.running(&d.id) {
                    let p = &r.sample;
                    rows.push(Row {
                        key: Some(r.key()),
                        open: Some(Message::OpenProc(r.key())),
                        pid: p.pid,
                        cmd: p.cmdline.clone().unwrap_or_else(|| p.name.clone()),
                        tag: tag_of(p.kind, p.container.as_deref()),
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
                for e in led.exited().filter(|e| e.rec.dev == d.id) {
                    let p = &e.rec.sample;
                    rows.push(Row {
                        key: Some(e.rec.key()),
                        open: Some(Message::OpenProc(e.rec.key())),
                        pid: p.pid,
                        cmd: p.cmdline.clone().unwrap_or_else(|| p.name.clone()),
                        tag: format!(
                            "{} · gone by {}",
                            tag_of(p.kind, p.container.as_deref()),
                            fmt::clock(e.gone_ms)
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

/// Row keys in display order (keyboard navigation).
pub fn visible_keys(app: &App) -> Vec<ProcKey> {
    table(app, None)
        .rows
        .into_iter()
        .take(MAX_ROWS)
        .filter_map(|r| r.key)
        .collect()
}

const W_PID: f32 = 62.0;
const W_USER: f32 = 84.0;
/// Mono 13 px characters that fit [`W_USER`] after its padding. A longer user name is
/// ellipsized with the full name on hover — it used to run into the VRAM column.
const USER_CHARS: usize = 9;
const W_NUM: f32 = 78.0;
const W_SPARK: f32 = 104.0;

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
                    format!("Recently exited · {}", tb.exited),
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
    let filter = text_input("Filter name, user, container…", &app.filter)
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
            " ▾"
        } else {
            " ▴"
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
    let header = row![
        head_cell("PID", Col::Pid, Some(W_PID)),
        head_cell("Process", Col::Process, None),
        head_cell("User", Col::User, Some(W_USER)),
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
            canvas(spark).width(100).height(24).into()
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
            container(
                column![
                    mono(fmt::ellipsize(&r.cmd, 60), 13.0, pal.text),
                    t(r.tag.clone(), 11.0, pal.muted)
                ]
                .spacing(1)
            )
            .width(Length::Fill)
            .padding([0, 6]),
            match r.user.as_deref() {
                Some(u) if u.chars().count() > USER_CHARS => container(tip(
                    mono(fmt::ellipsize(u, USER_CHARS), 13.0, pal.text),
                    u.to_string(),
                    pal,
                ))
                .width(W_USER)
                .padding([0, 6])
                .into(),
                _ => cell(
                    r.user.clone(),
                    if replay_at.is_some() {
                        "User is not recorded in replay."
                    } else {
                        user_why
                    },
                    W_USER,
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
                .style(row_style(pal, selected)),
        );
        if let Some(k) = &r.key {
            area = area.on_press(Message::SelectProc(k.clone()));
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
            "Nothing has exited since this window opened."
        } else {
            "No process is attached to this GPU."
        };
        body = body.push(container(t(msg, 13.0, pal.muted)).padding([10, 6]));
    }
    let mut foot = match &tb.hint {
        Some(h) => format!("{h}. "),
        None => String::new(),
    };
    foot.push_str("\"—\" = not reported here (hover for why). Double-click or Enter opens the process record.");
    if exited_tab && tb.exited_dropped > 0 {
        foot.push_str(&format!(" {} older exits not kept.", tb.exited_dropped));
    }
    container(
        column![
            row![tabs, Space::new().width(Length::Fill), filter]
                .spacing(10)
                .align_y(Alignment::Center),
            body,
            t(foot, 12.0, pal.muted),
        ]
        .spacing(10),
    )
    .padding([14, 16])
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}

fn row_style(pal: Pal, selected: bool) -> impl Fn(&iced::Theme) -> container::Style {
    move |_| container::Style {
        background: selected.then_some(pal.selected.into()),
        border: iced::Border {
            color: pal.grid,
            width: 0.0,
            radius: 4.0.into(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(pid: u32, vram: Option<u64>) -> Row {
        Row {
            key: None,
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
        assert!(USER_CHARS as f32 * 13.0 * 0.6 + 12.0 <= W_USER);
        let shown = crate::fmt::ellipsize("averylongloginname", USER_CHARS);
        assert_eq!(shown.chars().count(), USER_CHARS);
        assert!(shown.ends_with('…'));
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
