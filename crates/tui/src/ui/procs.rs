//! Process tables (live and replay) and their shared column layout.

use gpuviewer_core::{fmt_bytes, StaticInfo};
use ratatui::layout::{Constraint, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Row, Table};
use ratatui::Frame;

use super::{fmt_clock, fmt_span};
use crate::app::{App, ReplayWindow};
use crate::collector::Shared;

/// Process table column widths (shared by live and replay).
const PROC_WIDTHS: [Constraint; 6] = [
    Constraint::Length(7),
    Constraint::Min(10),
    Constraint::Length(4),
    Constraint::Length(9),
    Constraint::Length(6),
    Constraint::Length(6),
];

fn proc_header() -> Row<'static> {
    Row::new(vec!["pid", "name", "type", "mem", "util", "cpu"]).style(
        Style::default()
            .add_modifier(Modifier::BOLD)
            .fg(Color::DarkGray),
    )
}

/// "python train.py --cfg big [docker:3f2a9c1b]" — the command line (when captured)
/// tells three `python` processes apart, and the container identity rides with it so a
/// containerized workload is recognizable at a glance. Without a captured command line
/// the process name stands alone.
fn proc_display_name(name: &str, cmdline: Option<&str>, container: Option<&str>) -> String {
    let base = cmdline.unwrap_or(name);
    match container {
        Some(c) => format!("{base} [{c}]"),
        None => base.to_string(),
    }
}

fn fmt_opt_pct(v: Option<f32>) -> String {
    v.map(|p| format!("{p:.0}%")).unwrap_or_else(|| "—".into())
}

/// The process pane's block, with the `process_hint` (WSL2 driver limitation, privilege
/// wall) surfaced right where the user is looking for the missing rows. The hint applies
/// in replay too: the recording only ever held what the collector could see.
fn proc_block(info: &StaticInfo) -> Block<'static> {
    let mut block = Block::default().borders(Borders::ALL).title(" processes ");
    if let Some(hint) = &info.process_hint {
        block = block.title_bottom(Line::styled(
            format!(" {hint} "),
            Style::default().fg(Color::DarkGray).italic(),
        ));
    }
    block
}

pub(super) fn render_processes(
    f: &mut Frame,
    area: Rect,
    app: &App,
    shared: &Shared,
    info: &StaticInfo,
) {
    let mut procs = shared.processes[app.selected].clone();
    procs.sort_by_key(|p| std::cmp::Reverse(p.mem_bytes.unwrap_or(0)));

    let rows: Vec<Row> = procs
        .iter()
        .map(|p| {
            Row::new(vec![
                p.pid.to_string(),
                proc_display_name(&p.name, p.cmdline.as_deref(), p.container.as_deref()),
                p.kind.label().to_string(),
                p.mem_bytes.map(fmt_bytes).unwrap_or_else(|| "—".into()),
                fmt_opt_pct(p.util_pct),
                fmt_opt_pct(p.cpu_pct),
            ])
        })
        .collect();

    let mut block = proc_block(info);
    if shared.stopped.is_some() {
        // The list is the last one collected, not the present process set — say so where
        // the user is looking, like the charts' STALE tag.
        block = block.title_bottom(Line::styled(
            " stale — collection stopped ",
            Style::default().fg(Color::Red).italic(),
        ));
    } else if let Some(at) = shared.lost.get(app.selected).copied().flatten() {
        // The per-device flavor of the same affordance: this device stopped answering,
        // so its list (and the charts' frozen tails) are the last data it gave. The age
        // is measured from the last good SAMPLE, not the loss declaration — the data
        // went quiet before the verdict did.
        let age = shared.latest[app.selected]
            .as_ref()
            .map(|s| {
                format!(
                    "last data {} ago",
                    fmt_span(gpuviewer_core::now_ms().saturating_sub(s.ts_ms))
                )
            })
            .unwrap_or_else(|| "no data this session".into());
        block = block.title_bottom(Line::styled(
            format!(" stale — device lost {}, {age} ", fmt_clock(at)),
            Style::default().fg(Color::Red).italic(),
        ));
    }
    let table = Table::new(rows, PROC_WIDTHS)
        .header(proc_header())
        .block(block);
    f.render_widget(table, area);
}

/// Replay process table: the 10s rollup bucket at the cursor (`processes_at`), with the
/// bucket's peak memory and mean util/cpu per process.
pub(super) fn render_processes_replay(
    f: &mut Frame,
    area: Rect,
    app: &App,
    w: &ReplayWindow,
    info: &StaticInfo,
) {
    let mut procs = w.processes.get(app.selected).cloned().unwrap_or_default();
    procs.sort_by_key(|p| std::cmp::Reverse(p.mem_max.unwrap_or(0)));

    let rows: Vec<Row> = procs
        .iter()
        .map(|p| {
            Row::new(vec![
                p.pid.to_string(),
                proc_display_name(&p.name, p.cmdline.as_deref(), p.container.as_deref()),
                p.kind.label().to_string(),
                p.mem_max.map(fmt_bytes).unwrap_or_else(|| "—".into()),
                fmt_opt_pct(p.util_avg),
                fmt_opt_pct(p.cpu_avg),
            ])
        })
        .collect();

    let table = Table::new(rows, PROC_WIDTHS)
        .header(proc_header())
        .block(proc_block(info));
    f.render_widget(table, area);
}
