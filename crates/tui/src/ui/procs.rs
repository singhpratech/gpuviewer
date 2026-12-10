//! The process pane — the task manager that remembers: an interactive table (live and
//! replay) with a stable-by-pid selection (`j`/`k`), a cycled sort (`S`), a filter (`/`),
//! the all-GPUs list (`u`), the left-the-GPU section (`x`), and the per-process detail
//! popup (`Space`). Columns degrade on narrow panes by dropping the least important ones
//! first; anything cut off says "+N more".

use gpuviewer_core::{fmt_bytes, now_ms, StaticInfo};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Row, Table, Wrap};
use ratatui::Frame;

use super::{fmt_clock, fmt_span};
use crate::app::{App, Focus, ReplayWindow};
use crate::collector::Shared;
use crate::proc_view::{live_detail, ProcDetail, ProcRow, ProcRows, ProcSort, ProcView};
use crate::setup::{ProcCol, ViewLayout};

/// A process-table column. Declaration order is display order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Col {
    /// The `m` mark gutter (only while something is marked).
    Mark,
    Pid,
    Gpu,
    Name,
    User,
    Kind,
    Mem,
    SysMem,
    Util,
    Cpu,
    Enc,
    Dec,
    Host,
    Runtime,
    Gone,
    Fate,
    SeenFor,
    Peak,
}

impl Col {
    fn header(self) -> &'static str {
        match self {
            Col::Mark => " ",
            Col::Pid => "pid",
            Col::Gpu => "gpu",
            Col::Name => "name",
            Col::User => "user",
            Col::Kind => "type",
            Col::Mem => "mem",
            Col::SysMem => "gpu (RAM)",
            Col::Util => "util",
            Col::Cpu => "cpu",
            Col::Enc => "enc",
            Col::Dec => "dec",
            Col::Host => "host mem",
            Col::Runtime => "runtime",
            Col::Gone => "left by",
            Col::Fate => "process",
            Col::SeenFor => "seen for",
            Col::Peak => "peak mem",
        }
    }
}

/// The name column never shrinks below this.
const NAME_MIN: u16 = 10;
/// The "nice to have" columns (runtime, type, user) join only while the name column
/// keeps at least this much — a command line is what tells three `python`s apart.
const NAME_PREF: u16 = 20;
/// Panes shorter than this show the exited section as a count, not a table.
const EXITED_MIN_PANE_H: u16 = 12;

/// Pick the columns that fit `avail` cells. `cols` is `(column, width, the name width it
/// requires to join)` in PRIORITY order; the name column is always kept and takes the
/// remainder. Returns `(column, width)` in display order (the name's width is 0 — it is
/// the flexible column).
pub(super) fn fit_columns(avail: u16, cols: &[(Col, u16, u16)]) -> Vec<(Col, u16)> {
    fit_columns_ordered(avail, cols, |c| c as usize)
}

/// [`fit_columns`] with the display order given by `order` (the setup screen's column
/// order) instead of the declaration order.
pub(super) fn fit_columns_ordered(
    avail: u16,
    cols: &[(Col, u16, u16)],
    order: impl Fn(Col) -> usize,
) -> Vec<(Col, u16)> {
    let mut chosen = vec![(Col::Name, 0)];
    let mut used: u16 = 0;
    for &(c, w, need) in cols {
        let next = used + w + 1; // +1: column spacing
        if next + need.max(NAME_MIN) <= avail {
            chosen.push((c, w));
            used = next;
        }
    }
    chosen.sort_by_key(|&(c, _)| order(c));
    chosen
}

/// The setup screen's identity for a live/replay table column (`None` for the
/// exited-section columns, which are fixed).
fn proc_col(c: Col) -> Option<ProcCol> {
    Some(match c {
        Col::Pid => ProcCol::Pid,
        Col::Gpu => ProcCol::Gpu,
        Col::Name => ProcCol::Name,
        Col::User => ProcCol::User,
        Col::Kind => ProcCol::Kind,
        Col::Mem => ProcCol::Mem,
        Col::SysMem => ProcCol::SysMem,
        Col::Util => ProcCol::Util,
        Col::Cpu => ProcCol::Cpu,
        Col::Enc => ProcCol::Enc,
        Col::Dec => ProcCol::Dec,
        Col::Host => ProcCol::Host,
        Col::Runtime => ProcCol::Runtime,
        Col::Mark | Col::Gone | Col::Fate | Col::SeenFor | Col::Peak => return None,
    })
}

/// The live/replay columns that fit, honoring the setup screen: hidden columns never
/// join, and the shown ones appear in the user's order (priority for narrow panes stays
/// the built-in one — what gets dropped first is still the least important).
fn layout_columns(avail: u16, cols: &[(Col, u16, u16)], layout: &ViewLayout) -> Vec<(Col, u16)> {
    let shown: Vec<(Col, u16, u16)> = cols
        .iter()
        .copied()
        .filter(|&(c, _, _)| proc_col(c).is_none_or(|p| layout.col_shown(p)))
        .collect();
    fit_columns_ordered(avail, &shown, |c| match c {
        // The mark gutter leads the row, whatever the user's order.
        Col::Mark => 0,
        _ => proc_col(c).map_or(usize::MAX, |p| layout.col_pos(p) + 1),
    })
}

/// Live/replay table columns in priority order. Replay has no user/runtime: the
/// recording never stored them, and a column of guaranteed dashes is noise.
fn table_columns(rows: &[ProcRow], all_gpus: bool, replay: bool) -> Vec<(Col, u16, u16)> {
    let mut v = Vec::new();
    if rows.iter().any(|r| r.marked) {
        v.push((Col::Mark, 1, NAME_MIN));
    }
    v.extend([(Col::Pid, 7, NAME_MIN), (Col::Mem, 9, NAME_MIN)]);
    if all_gpus {
        v.push((Col::Gpu, 3, NAME_MIN));
    }
    v.push((Col::Util, 5, NAME_MIN));
    v.push((Col::Cpu, 6, NAME_MIN));
    if !replay {
        v.push((Col::Runtime, 7, NAME_PREF));
        // Live-only, and only when some row carries it: a source that never attributes
        // host memory or the video engines must not grow a column of dashes.
        if rows.iter().any(|r| r.host_mem.is_some()) {
            v.push((Col::Host, 9, NAME_PREF));
        }
        // An integrated GPU's buffers live in system RAM: their own column, never "mem"
        // (VRAM) — and only when some row carries it.
        if rows.iter().any(|r| r.sysmem.is_some()) {
            v.push((Col::SysMem, 9, NAME_MIN));
        }
        if rows.iter().any(|r| r.enc.is_some() || r.dec.is_some()) {
            v.push((Col::Enc, 4, NAME_PREF));
            v.push((Col::Dec, 4, NAME_PREF));
        }
    }
    v.push((Col::Kind, 4, NAME_PREF));
    if !replay {
        // As wide as the longest user name (header-wide at least, capped).
        let uw = rows
            .iter()
            .filter_map(|r| r.user.as_deref())
            .map(|u| u.chars().count() as u16)
            .max()
            .unwrap_or(0)
            .clamp(4, 12);
        v.push((Col::User, uw, NAME_PREF));
    }
    v
}

fn exited_columns(all_gpus: bool) -> Vec<(Col, u16, u16)> {
    let mut v = vec![
        (Col::Pid, 7, NAME_MIN),
        (Col::Gone, 8, NAME_MIN),
        (Col::Fate, 7, NAME_MIN),
        (Col::SeenFor, 8, NAME_MIN),
        (Col::Peak, 9, NAME_MIN),
    ];
    if all_gpus {
        v.push((Col::Gpu, 3, NAME_MIN));
    }
    v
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

fn fmt_opt_bytes(v: Option<u64>) -> String {
    v.map(fmt_bytes).unwrap_or_else(|| "—".into())
}

fn cell(c: Col, r: &ProcRow, now: u64) -> String {
    match c {
        Col::Mark => if r.marked { "●" } else { "" }.to_string(),
        Col::Pid => r.key.pid.to_string(),
        Col::Gpu => r.key.dev.to_string(),
        Col::Name => {
            let name = proc_display_name(&r.name, r.cmdline.as_deref(), r.container.as_deref());
            if r.depth == 0 {
                name
            } else {
                format!("{}└ {name}", "  ".repeat(usize::from(r.depth) - 1))
            }
        }
        Col::User => r.user.clone().unwrap_or_else(|| "—".into()),
        Col::Kind => r.kind.label().to_string(),
        Col::Mem => fmt_opt_bytes(r.mem),
        Col::SysMem => fmt_opt_bytes(r.sysmem),
        Col::Util => fmt_opt_pct(r.util),
        Col::Cpu => fmt_opt_pct(r.cpu),
        Col::Enc => fmt_opt_pct(r.enc),
        Col::Dec => fmt_opt_pct(r.dec),
        Col::Host => fmt_opt_bytes(r.host_mem),
        Col::Runtime => r
            .start_ms
            .map(|s| fmt_span(now.saturating_sub(s)))
            .unwrap_or_else(|| "—".into()),
        Col::Gone => r
            .exit
            .map(|e| fmt_clock(e.gone_ms))
            .unwrap_or_else(|| "—".into()),
        Col::Fate => fate(r.exit.and_then(|e| e.still_running)).into(),
        Col::SeenFor => r
            .exit
            .map(|e| fmt_span(e.seen_for_ms))
            .unwrap_or_else(|| "—".into()),
        Col::Peak => fmt_opt_bytes(r.exit.and_then(|e| e.peak_mem)),
    }
}

/// What became of a process that left the GPU, per the OS: leaving the GPU is not
/// exiting (a released context keeps running). "—" when the OS cannot tell.
pub(super) fn fate(still_running: Option<bool>) -> &'static str {
    match still_running {
        Some(true) => "running",
        Some(false) => "exited",
        None => "—",
    }
}

/// First visible row so the selection stays on screen (selection rides the bottom edge
/// when scrolling down — the renderer is stateless).
pub(super) fn scroll_offset(len: usize, visible: usize, selected: Option<usize>) -> usize {
    if len <= visible || visible == 0 {
        return 0;
    }
    selected
        .map(|s| s.min(len - 1).saturating_sub(visible - 1))
        .unwrap_or(0)
}

/// "+N more ↓" — what scrolling hid, above and below.
fn more_label(above: usize, below: usize) -> Option<String> {
    let arrows = match (above > 0, below > 0) {
        (true, true) => "↑↓",
        (true, false) => "↑",
        (false, true) => "↓",
        (false, false) => return None,
    };
    Some(format!(" +{} more {arrows} ", above + below))
}

/// Draw `rows` as a table inside `block`, scrolled to keep `selected` visible.
fn render_table(
    f: &mut Frame,
    area: Rect,
    mut block: Block<'_>,
    cols: &[(Col, u16)],
    rows: &[ProcRow],
    selected: Option<usize>,
    now: u64,
) {
    let visible = area.height.saturating_sub(3) as usize; // borders + header
    let offset = scroll_offset(rows.len(), visible, selected);
    let shown = rows.len().saturating_sub(offset).min(visible);
    let below = rows.len() - offset - shown;
    if let Some(label) = more_label(offset, below) {
        block = block
            .title_bottom(Line::styled(label, Style::default().fg(Color::Yellow)).right_aligned());
    }
    let widths: Vec<Constraint> = cols
        .iter()
        .map(|&(c, w)| match c {
            Col::Name => Constraint::Min(NAME_MIN),
            _ => Constraint::Length(w),
        })
        .collect();
    let header = Row::new(cols.iter().map(|&(c, _)| c.header())).style(
        Style::default()
            .add_modifier(Modifier::BOLD)
            .fg(Color::DarkGray),
    );
    let body: Vec<Row> = rows
        .iter()
        .enumerate()
        .skip(offset)
        .take(shown)
        .map(|(i, r)| {
            let row = Row::new(cols.iter().map(|&(c, _)| cell(c, r, now)));
            if Some(i) == selected {
                row.style(Style::default().add_modifier(Modifier::REVERSED))
            } else if r.exit.is_some() {
                row.style(Style::default().fg(Color::DarkGray))
            } else {
                row
            }
        })
        .collect();
    f.render_widget(Table::new(body, widths).header(header).block(block), area);
}

/// " processes · mem↓ · all GPUs · /filter▏ " — `sort_shown` = the sorted column is on
/// screen; when it is not (the pane shrank, or setup hid it) the title says so instead of
/// ordering rows by an invisible value without a word.
fn proc_title(v: &ProcView, mark: &str, sort_shown: bool) -> String {
    let mut t = format!(" {mark}processes · {}", v.sort.label(v.reverse));
    if !sort_shown {
        t.push_str(" (column off-screen · S)");
    }
    if !v.marks.is_empty() {
        t.push_str(&format!(" · {} marked", v.marks.len()));
    }
    if v.tree {
        t.push_str(" · tree");
    }
    if v.all_gpus {
        t.push_str(" · all GPUs");
    }
    if v.filter_editing {
        t.push_str(&format!(" · /{}▏", v.filter));
    } else if !v.filter.is_empty() {
        t.push_str(&format!(" · filter \"{}\"", v.filter));
    }
    t.push(' ');
    t
}

/// The process pane's block, with the `process_hint` (WSL2 driver limitation, privilege
/// wall) surfaced right where the user is looking for the missing rows. The hint applies
/// in replay too: the recording only ever held what the collector could see.
fn proc_block(info: &StaticInfo, app: &App, sort_shown: bool) -> Block<'static> {
    let mut block = super::pane_block(app, Focus::Procs).title(proc_title(
        &app.procs,
        super::focus_mark(app, Focus::Procs),
        sort_shown,
    ));
    if let Some(hint) = &info.process_hint {
        block = block.title_bottom(Line::styled(
            format!(" {hint} "),
            Style::default().fg(Color::DarkGray).italic(),
        ));
    }
    block
}

/// The column a sort key orders by (`None` = always shown: the name).
fn sort_col(s: ProcSort) -> Option<Col> {
    Some(match s {
        ProcSort::Mem => Col::Mem,
        ProcSort::Util => Col::Util,
        ProcSort::Cpu => Col::Cpu,
        ProcSort::HostMem => Col::Host,
        ProcSort::Enc => Col::Enc,
        ProcSort::Dec => Col::Dec,
        ProcSort::Pid => Col::Pid,
        ProcSort::User => Col::User,
        ProcSort::Name => return None,
        ProcSort::Runtime => Col::Runtime,
        ProcSort::Gpu => Col::Gpu,
    })
}

/// The live/replay table columns a pane `pane_w` wide shows for `rows` — the renderer's
/// own width policy and setup choices.
fn shown_cols(app: &App, rows: &ProcRows, pane_w: u16, replay: bool) -> Vec<Col> {
    layout_columns(
        pane_w.saturating_sub(2),
        &table_columns(&rows.live, app.procs.all_gpus, replay),
        &app.layout,
    )
    .into_iter()
    .map(|(c, _)| c)
    .collect()
}

/// Whether the active sort's column is on screen.
fn sort_on_screen(app: &App, rows: &ProcRows, pane_w: u16, replay: bool) -> bool {
    sort_col(app.procs.sort).is_none_or(|c| shown_cols(app, rows, pane_w, replay).contains(&c))
}

/// The sort keys whose column the process pane shows at the last drawn size (`S` cycles
/// through only these). A layout with no process pane offers every key.
pub(crate) fn shown_proc_sorts(app: &App, rows: &ProcRows, replay: bool) -> Vec<ProcSort> {
    let Some(pane) = super::dashboard_layout(app.last_area).procs else {
        return ProcSort::ALL.to_vec();
    };
    let cols = shown_cols(app, rows, pane.width, replay);
    ProcSort::ALL
        .into_iter()
        .filter(|&s| sort_col(s).is_none_or(|c| cols.contains(&c)))
        .collect()
}

pub(super) fn render_processes(
    f: &mut Frame,
    area: Rect,
    app: &App,
    shared: &Shared,
    info: &StaticInfo,
) {
    let rows = app.procs.live_rows(shared, app.selected);
    let sort_shown = sort_on_screen(app, &rows, area.width, false);
    let mut block = proc_block(info, app, sort_shown);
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
    render_live_and_exited(f, area, app, block, &rows, false);
}

/// The pane split: the live table's area and — when there are exits and room — the
/// left-the-GPU section's. Shared by the renderer and the mouse hit-test.
pub(super) fn split_exited(area: Rect, rows: &ProcRows) -> (Rect, Option<Rect>) {
    if rows.exited.is_empty() || area.height < EXITED_MIN_PANE_H {
        return (area, None);
    }
    let want = rows.exited.len() as u16 + 3;
    let ex_h = want.min(area.height / 2).max(4);
    let [a, b] = Layout::vertical([Constraint::Min(4), Constraint::Length(ex_h)]).areas(area);
    (a, Some(b))
}

/// Which row of `rows` (an index into [`ProcRows::all`]) a click at `y` inside the pane
/// `area` lands on — the same split and scroll the renderer uses. Header, borders and
/// blank space below the last row hit nothing.
pub(super) fn proc_row_at(
    area: Rect,
    rows: &ProcRows,
    selected: Option<usize>,
    y: u16,
) -> Option<usize> {
    let n_live = rows.live.len();
    let (live_a, ex_a) = split_exited(area, rows);
    let table = |a: Rect, len: usize, sel: Option<usize>| -> Option<usize> {
        let first = a.y + 2; // border + header
        if y < first || y >= a.bottom().saturating_sub(1) {
            return None;
        }
        let visible = a.height.saturating_sub(3) as usize;
        let i = scroll_offset(len, visible, sel) + usize::from(y - first);
        (i < len).then_some(i)
    };
    if y >= live_a.y && y < live_a.bottom() {
        return table(live_a, n_live, selected.filter(|&s| s < n_live));
    }
    let ex_a = ex_a?;
    if y >= ex_a.y && y < ex_a.bottom() {
        let sel = selected.and_then(|s| s.checked_sub(n_live));
        return table(ex_a, rows.exited.len(), sel).map(|i| i + n_live);
    }
    None
}

/// The live table plus — when there are exits and room — the left-the-GPU section
/// under it. The selection spans both lists (live rows first).
fn render_live_and_exited(
    f: &mut Frame,
    area: Rect,
    app: &App,
    mut block: Block<'static>,
    rows: &ProcRows,
    replay: bool,
) {
    let now = now_ms();
    let sel = rows.position(app.procs.selected);
    let n_live = rows.live.len();
    let fits = area.height >= EXITED_MIN_PANE_H;
    let hidden = rows.exited_hidden + if fits { 0 } else { rows.exited.len() };
    if hidden > 0 {
        let why = if rows.exited_hidden > 0 {
            "x shows"
        } else {
            "pane too short"
        };
        block = block.title_bottom(Line::styled(
            format!(" {hidden} left the GPU ({why}) "),
            Style::default().fg(Color::DarkGray),
        ));
    }
    let (live_a, ex_a) = split_exited(area, rows);

    let avail = live_a.width.saturating_sub(2);
    let cols = layout_columns(
        avail,
        &table_columns(&rows.live, app.procs.all_gpus, replay),
        &app.layout,
    );
    let live_sel = sel.filter(|&s| s < n_live);
    render_table(f, live_a, block, &cols, &rows.live, live_sel, now);

    if let Some(ex_a) = ex_a {
        let mut ex_block = Block::default()
            .borders(Borders::ALL)
            .title(" left the GPU · this session ");
        if rows.exited_older > 0 {
            ex_block = ex_block.title_bottom(Line::styled(
                format!(" +{} older ", rows.exited_older),
                Style::default().fg(Color::DarkGray),
            ));
        }
        let cols = fit_columns(
            ex_a.width.saturating_sub(2),
            &exited_columns(app.procs.all_gpus),
        );
        let ex_sel = sel.and_then(|s| s.checked_sub(n_live));
        render_table(f, ex_a, ex_block, &cols, &rows.exited, ex_sel, now);
    }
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
    let rows = app.procs.replay_rows(w, app.selected);
    let sort_shown = sort_on_screen(app, &rows, area.width, true);
    let block = proc_block(info, app, sort_shown);
    render_live_and_exited(f, area, app, block, &rows, true);
}

const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// A text sparkline of at most `width` cells over `0..=max`: points are averaged into
/// columns; a column with no observed value is a blank — a gap, never a zero bar.
pub(super) fn sparkline(values: &[Option<f64>], width: usize, max: f64) -> String {
    if width == 0 || values.is_empty() {
        return String::new();
    }
    let cols = values.len().min(width);
    (0..cols)
        .map(|c| {
            let lo = c * values.len() / cols;
            let hi = ((c + 1) * values.len() / cols).max(lo + 1);
            let vs: Vec<f64> = values[lo..hi].iter().flatten().copied().collect();
            if vs.is_empty() {
                return ' ';
            }
            let v = vs.iter().sum::<f64>() / vs.len() as f64;
            let idx = if max > 0.0 {
                ((v / max) * 7.0).round().clamp(0.0, 7.0) as usize
            } else {
                0
            };
            BARS[idx]
        })
        .collect()
}

fn fmt_wh(wh: f64) -> String {
    if wh >= 100.0 {
        format!("{wh:.0} Wh")
    } else if wh >= 10.0 {
        format!("{wh:.1} Wh")
    } else if wh >= 1.0 {
        format!("{wh:.2} Wh")
    } else {
        format!("{wh:.3} Wh")
    }
}

/// "device energy while it ran: 0.420 Wh (shared with 2 other processes)". Per-process
/// energy is not measurable; this is the DEVICE's energy integrated over the process's
/// observed lifetime, and every qualifier that bounds it is spelled out.
pub(super) fn energy_text(d: &ProcDetail) -> String {
    let mut s = String::from("device energy while it ran: ");
    match d.energy.wh() {
        None => s.push_str("— (device power not observable)"),
        Some(wh) => {
            if d.replay {
                s.push('~');
            }
            s.push_str(&fmt_wh(wh));
        }
    }
    if d.others > 0 {
        let plus = if d.energy.others_saturated { "+" } else { "" };
        let noun = if d.others == 1 && !d.energy.others_saturated {
            "process"
        } else {
            "processes"
        };
        s.push_str(&format!(" (shared with {}{plus} other {noun})", d.others));
    }
    if d.energy.mj.is_some() {
        if d.energy.from_counter {
            s.push_str(" (energy counter used where power was unread)");
        }
        if d.energy.unobserved_ms > 0 {
            s.push_str(&format!(
                " (power unobserved for {} of it)",
                fmt_span(d.energy.unobserved_ms)
            ));
        }
        if d.replay {
            s.push_str(" (from 10s power averages)");
        } else if d.before_session {
            s.push_str(" (only since gpuviewer started observing)");
        }
    }
    s
}

/// Popup width: most of the frame, bounded so it stays readable.
pub(super) fn popup_width(full: Rect) -> u16 {
    full.width.saturating_sub(8).clamp(full.width.min(30), 110)
}

/// Centered popup rect `w` wide, tall enough for `lines` wrapped at the inner width
/// (bounded by the frame).
pub(super) fn popup_area(full: Rect, w: u16, lines: &[Line]) -> Rect {
    let inner_w = w.saturating_sub(2).max(1) as usize;
    // Word wrap can spend a row more than the character count suggests: one row of
    // slack per wrapping line.
    let rows: usize = lines
        .iter()
        .map(|l| l.width().max(1).div_ceil(inner_w) + usize::from(l.width() > inner_w))
        .sum();
    let h = (rows as u16).saturating_add(2).min(full.height);
    Rect {
        x: full.x + (full.width - w) / 2,
        y: full.y + (full.height - h) / 2,
        width: w,
        height: h,
    }
}

/// The popup's text lines for `d`, with sparklines sized to `inner_w`.
pub(super) fn detail_lines(d: &ProcDetail, inner_w: u16, now: u64) -> Vec<Line<'static>> {
    let r = &d.row;
    let dim = Style::default().fg(Color::DarkGray);
    let label = |s: &str| Span::styled(format!("{s:<9}"), dim);
    let dash = || "—".to_string();
    let exited = r.exit.is_some();
    let mut lines = vec![Line::from(format!(
        "GPU{} · {} · user {} · container {}",
        r.key.dev,
        r.kind.prose(),
        r.user.clone().unwrap_or_else(dash),
        r.container.clone().unwrap_or_else(dash),
    ))];
    lines.push(Line::from(vec![
        label("command"),
        Span::raw(
            r.cmdline
                .clone()
                .unwrap_or_else(|| format!("{} — (command line not captured)", r.name)),
        ),
    ]));
    let started = match r.start_ms {
        Some(s) if exited => fmt_clock(s),
        Some(s) => format!(
            "{} · runtime {}",
            fmt_clock(s),
            fmt_span(now.saturating_sub(s))
        ),
        None if d.replay => "— (not recorded)".into(),
        None => "— (start time unreadable)".into(),
    };
    lines.push(Line::from(vec![label("started"), Span::raw(started)]));

    let seen = match (d.first_seen_ms, d.last_seen_ms) {
        (Some(a), Some(b)) => {
            let first = if d.replay {
                "first recorded"
            } else {
                "first seen"
            };
            let mut s = format!("{first} {} · seen for {}", fmt_clock(a), fmt_span(b - a));
            if let Some(e) = r.exit {
                s.push_str(&format!(" · left by {}", fmt_clock(e.gone_ms)));
                s.push_str(match e.still_running {
                    Some(true) => " · process still running (it released the GPU)",
                    Some(false) => " · process exited",
                    None => "",
                });
            }
            if d.before_session {
                s.push_str(" (already running when gpuviewer started)");
            }
            if d.replay {
                s.push_str(" (10s rollups)");
            }
            s
        }
        _ => "— (not observed by this session's ledger)".into(),
    };
    lines.push(Line::from(vec![label("on GPU"), Span::raw(seen)]));

    let now_word = if d.replay {
        "at cursor"
    } else if exited {
        "last"
    } else {
        "now"
    };
    lines.push(Line::from(vec![
        label("VRAM"),
        Span::raw(format!(
            "{now_word} {} · peak {} (observed)",
            fmt_opt_bytes(r.mem),
            fmt_opt_bytes(d.peak_mem)
        )),
    ]));
    if let Some(b) = r.sysmem {
        lines.push(Line::from(vec![
            label("sys RAM"),
            Span::raw(format!(
                "{now_word} {} · GPU mem (system RAM), not VRAM",
                fmt_bytes(b)
            )),
        ]));
    }
    lines.push(Line::from(vec![
        label("util"),
        Span::raw(format!(
            "{now_word} {} · cpu {now_word} {} (100% = one core)",
            fmt_opt_pct(r.util),
            fmt_opt_pct(r.cpu)
        )),
    ]));
    // Host memory, the video engines and the parent are live-only: the recording never
    // kept them, and a replayed row says so instead of showing a dash that reads as
    // "unreadable".
    let unrecorded = || "— (not recorded)".to_string();
    let host = if d.replay {
        unrecorded()
    } else {
        let peak = d.host_series.iter().flatten().max().copied();
        format!(
            "{now_word} {} · peak {} (CPU-side RAM, not VRAM)",
            fmt_opt_bytes(r.host_mem),
            fmt_opt_bytes(peak.or(r.host_mem))
        )
    };
    lines.push(Line::from(vec![label("host mem"), Span::raw(host)]));
    let video = if d.replay {
        unrecorded()
    } else {
        format!(
            "encoder {} · decoder {}",
            fmt_opt_pct(r.enc),
            fmt_opt_pct(r.dec)
        )
    };
    lines.push(Line::from(vec![label("video"), Span::raw(video)]));
    // NVML's per-process memUtil: the process's share of the memory controller's busy
    // time over the sample — a duty-cycle share, not bandwidth and not VRAM.
    let mem_busy = if d.replay {
        unrecorded()
    } else {
        format!(
            "{} of the memory controller's busy time",
            fmt_opt_pct(r.mem_bw)
        )
    };
    lines.push(Line::from(vec![label("mem busy"), Span::raw(mem_busy)]));
    let parent = match r.ppid {
        Some(p) => format!("pid {p}"),
        None if d.replay => unrecorded(),
        None => "— (unreadable)".into(),
    };
    lines.push(Line::from(vec![label("parent"), Span::raw(parent)]));
    if !d.signals.is_empty() {
        let sent: Vec<String> = d
            .signals
            .iter()
            .map(|s| format!("{} {}", s.name, fmt_clock(s.ts_ms)))
            .collect();
        lines.push(Line::from(vec![
            label("signals"),
            Span::raw(format!("{} (sent from here)", sent.join(" · "))),
        ]));
    }
    // Why each "—" is a dash for THIS process (live): the source's observed cause first.
    let note_w = usize::from(inner_w.saturating_sub(9)).max(10);
    for (k, (col, why)) in d.why.iter().enumerate() {
        let text = format!("{col}: {why}");
        for (j, part) in wrap_words(&text, note_w).into_iter().enumerate() {
            let lbl = if k == 0 && j == 0 { "why —" } else { "" };
            lines.push(Line::from(vec![label(lbl), Span::styled(part, dim)]));
        }
    }

    // Sparklines: the scale is always stated — the device total when known, else the
    // process's own observed peak (named as such).
    let spark_w = inner_w.saturating_sub(9 + 26) as usize;
    if d.mem_series.is_empty() {
        lines.push(Line::from(vec![
            label("history"),
            Span::styled("— (no per-process series kept)", dim),
        ]));
    } else {
        let (max, scale) = match d.mem_total {
            Some(t) => (t as f64, format!("0–{}", fmt_bytes(t))),
            None => (
                d.peak_mem.unwrap_or(0) as f64,
                format!("0–peak {}", fmt_opt_bytes(d.peak_mem)),
            ),
        };
        let mem: Vec<Option<f64>> = d.mem_series.iter().map(|m| m.map(|v| v as f64)).collect();
        let util: Vec<Option<f64>> = d.util_series.iter().map(|u| u.map(f64::from)).collect();
        let spark = |name: &str, vals: &[Option<f64>], max: f64, color: Color, scale: String| {
            Line::from(vec![
                label(name),
                Span::styled(sparkline(vals, spark_w, max), Style::default().fg(color)),
                Span::styled(format!(" {scale}"), dim),
            ])
        };
        lines.push(spark("VRAM", &mem, max, Color::Magenta, scale));
        lines.push(spark("util", &util, 100.0, Color::Cyan, "0–100%".into()));
        // CPU can exceed 100% (one core = 100%): the scale is whole cores, at least one,
        // up to the observed peak — stated, so a short bar is never misread.
        let cpu: Vec<Option<f64>> = d.cpu_series.iter().map(|c| c.map(f64::from)).collect();
        match cpu_scale(&cpu) {
            Some(top) => lines.push(spark(
                "cpu",
                &cpu,
                top,
                Color::Green,
                format!("0–{top:.0}% (100% = one core)"),
            )),
            None => lines.push(Line::from(vec![
                label("cpu"),
                Span::styled("— (not observed)", dim),
            ])),
        }
        let host: Vec<Option<f64>> = d.host_series.iter().map(|m| m.map(|v| v as f64)).collect();
        let host_peak = d.host_series.iter().flatten().max().copied();
        match host_peak {
            Some(pk) if pk > 0 => lines.push(spark(
                "host mem",
                &host,
                pk as f64,
                Color::Yellow,
                format!("0–peak {}", fmt_bytes(pk)),
            )),
            _ => lines.push(Line::from(vec![
                label("host mem"),
                Span::styled(
                    if d.replay {
                        "— (not recorded)"
                    } else {
                        "— (not observed)"
                    },
                    dim,
                ),
            ])),
        }
        lines.push(Line::from(vec![
            label(""),
            Span::styled(format!("last {} observed", fmt_span(d.series_span_ms)), dim),
        ]));
    }
    lines.push(Line::from(energy_text(d)));
    lines
}

/// Greedy word wrap to `width` columns (a word longer than the width stands alone).
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for w in text.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + w.chars().count() > width {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(w);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// The CPU sparkline's top: whole cores (100% each), at least one, covering the observed
/// peak. `None` when no point was observed.
pub(super) fn cpu_scale(cpu: &[Option<f64>]) -> Option<f64> {
    let peak = cpu
        .iter()
        .flatten()
        .copied()
        .fold(None, |m: Option<f64>, v| Some(m.map_or(v, |m| m.max(v))))?;
    Some(((peak / 100.0).ceil() * 100.0).max(100.0))
}

/// The popup's environment page (`e`): what was read — your own process only, secrets
/// redacted, the start environment — or why nothing is shown; scrolls with ↑↓.
fn render_env_page(f: &mut Frame, pid: u32, env: &crate::proc_view::EnvView) {
    let full = f.area();
    let width = popup_width(full);
    let dim = Style::default().fg(Color::DarkGray);
    let mut lines = vec![Line::styled(
        "as the process started · secret-looking values *** · read now, never recorded",
        dim,
    )];
    let body = match &env.lines {
        Ok(v) if v.is_empty() => vec![Line::raw("— (empty environment)")],
        Ok(v) => v
            .iter()
            .skip(usize::from(env.scroll))
            .map(|l| Line::raw(gpuviewer_core::printable(l).into_owned()))
            .collect(),
        Err(why) => vec![Line::raw(format!("— {why}"))],
    };
    let total = env.lines.as_ref().map_or(0, Vec::len);
    // The page is as tall as the frame allows; what does not fit is counted.
    let room = usize::from(full.height.saturating_sub(3)).saturating_sub(lines.len());
    let shown = body.len().min(room);
    let below = body.len() - shown;
    lines.extend(body.into_iter().take(shown));
    let mut bottom = String::from(" ↑↓ scroll · e/Esc back to detail ");
    if below > 0 || env.scroll > 0 {
        bottom = format!(
            " {}–{} of {total} · ↑↓ scroll · e/Esc back ",
            usize::from(env.scroll) + 1,
            usize::from(env.scroll) + shown
        );
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(format!(" pid {pid} · environment "))
        .title_bottom(Line::styled(bottom, dim));
    let h = (lines.len() as u16 + 2).min(full.height);
    let area = Rect {
        x: full.x + (full.width - width) / 2,
        y: full.y + (full.height - h) / 2,
        width,
        height: h,
    };
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(lines).block(block), area);
}

/// The process detail popup (`Space`), drawn over everything. Live popups are rebuilt
/// from the ledger each frame; replay popups show what was queried at open.
pub(super) fn render_proc_popup(f: &mut Frame, app: &App, shared: &Shared) {
    let Some(p) = &app.procs.popup else { return };
    if let Some(env) = &p.env {
        return render_env_page(f, p.key.pid, env);
    }
    let detail = match &p.replay {
        Some(d) => Some(d.clone()),
        None => live_detail(shared, p.key),
    };
    let full = f.area();
    let width = popup_width(full);
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title_bottom(Line::styled(
            if p.replay.is_some() {
                " Enter replay from first seen · Esc close "
            } else {
                " Enter replay from first seen · e environment · Esc close "
            },
            Style::default().fg(Color::DarkGray),
        ));
    let Some(d) = detail else {
        block = block.title(format!(" pid {} ", p.key.pid));
        let lines = vec![Line::from(
            "— this process is no longer known to the session",
        )];
        let area = popup_area(full, width, &lines);
        f.render_widget(Clear, area);
        f.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(block),
            area,
        );
        return;
    };
    let tag = if d.replay {
        " · REPLAY"
    } else if d.row.exit.is_some() {
        " · exited"
    } else {
        ""
    };
    block = block.title(format!(" {} · pid {}{tag} ", d.row.name, d.row.key.pid));
    let lines = detail_lines(&d, width.saturating_sub(2), now_ms());
    let area = popup_area(full, width, &lines);
    f.render_widget(Clear, area);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proc_ledger::EnergyTally;
    use crate::proc_view::{ExitInfo, ProcKey};
    use gpuviewer_core::ProcessKind;

    fn row() -> ProcRow {
        ProcRow {
            key: ProcKey {
                dev: 0,
                pid: 1,
                gone_ms: None,
            },
            name: "p".into(),
            cmdline: None,
            container: None,
            user: None,
            kind: ProcessKind::Compute,
            mem: None,
            util: None,
            cpu: None,
            start_ms: None,
            exit: None,
            ppid: None,
            host_mem: None,
            sysmem: None,
            enc: None,
            dec: None,
            mem_bw: None,
            depth: 0,
            marked: false,
        }
    }

    fn names(cols: &[(Col, u16)]) -> Vec<Col> {
        cols.iter().map(|c| c.0).collect()
    }

    /// Wide panes get every column; narrowing drops user/type/runtime first, then cpu
    /// and util, and never the name, pid or mem.
    #[test]
    fn narrow_panes_drop_least_important_columns_first() {
        let rows = vec![row()];
        let cols = table_columns(&rows, false, false);
        assert_eq!(
            names(&fit_columns(74, &cols)),
            vec![
                Col::Pid,
                Col::Name,
                Col::User,
                Col::Kind,
                Col::Mem,
                Col::Util,
                Col::Cpu,
                Col::Runtime
            ]
        );
        assert_eq!(
            names(&fit_columns(45, &cols)),
            vec![Col::Pid, Col::Name, Col::Mem, Col::Util, Col::Cpu],
            "the nice-to-haves go first"
        );
        assert_eq!(
            names(&fit_columns(28, &cols)),
            vec![Col::Pid, Col::Name, Col::Mem]
        );
        assert_eq!(names(&fit_columns(12, &cols)), vec![Col::Name]);
        let combined = table_columns(&rows, true, false);
        assert!(names(&fit_columns(40, &combined)).contains(&Col::Gpu));
        // Replay never offers columns the recording does not hold.
        let replay = table_columns(&rows, false, true);
        let r = names(&fit_columns(200, &replay));
        assert!(!r.contains(&Col::User) && !r.contains(&Col::Runtime));
    }

    #[test]
    fn scroll_keeps_selection_visible_and_counts_hidden_rows() {
        assert_eq!(scroll_offset(5, 10, Some(4)), 0);
        assert_eq!(scroll_offset(20, 5, None), 0);
        assert_eq!(scroll_offset(20, 5, Some(2)), 0);
        assert_eq!(scroll_offset(20, 5, Some(9)), 5);
        assert_eq!(scroll_offset(20, 5, Some(19)), 15);
        assert_eq!(more_label(0, 0), None);
        assert_eq!(more_label(0, 15).as_deref(), Some(" +15 more ↓ "));
        assert_eq!(more_label(5, 10).as_deref(), Some(" +15 more ↑↓ "));
    }

    #[test]
    fn sparkline_scales_averages_and_leaves_gaps_blank() {
        assert_eq!(sparkline(&[Some(0.0), Some(100.0)], 10, 100.0), "▁█");
        assert_eq!(
            sparkline(&[Some(50.0), None, Some(100.0)], 10, 100.0),
            "▅ █"
        );
        // 4 points into 2 columns: averaged pairwise.
        assert_eq!(
            sparkline(&[Some(0.0), Some(0.0), Some(100.0), Some(100.0)], 2, 100.0),
            "▁█"
        );
        assert_eq!(sparkline(&[], 10, 1.0), "");
    }

    fn detail() -> ProcDetail {
        ProcDetail::from_row(row(), false)
    }

    #[test]
    fn energy_text_labels_measured_shared_unobservable_and_partial() {
        let mut d = detail();
        assert_eq!(
            energy_text(&d),
            "device energy while it ran: — (device power not observable)"
        );
        d.energy = EnergyTally {
            mj: Some(3_600_000.0 * 0.42),
            ..Default::default()
        };
        assert_eq!(energy_text(&d), "device energy while it ran: 0.420 Wh");
        d.others = 2;
        assert_eq!(
            energy_text(&d),
            "device energy while it ran: 0.420 Wh (shared with 2 other processes)"
        );
        d.others = 1;
        d.energy.unobserved_ms = 120_000;
        assert_eq!(
            energy_text(&d),
            "device energy while it ran: 0.420 Wh (shared with 1 other process) \
             (power unobserved for 2m of it)"
        );
        let mut r = detail();
        r.replay = true;
        r.energy.mj = Some(3_600_000.0 * 12.5);
        assert_eq!(
            energy_text(&r),
            "device energy while it ran: ~12.5 Wh (from 10s power averages)"
        );
    }

    /// Cycle-2 grading (nvitop's process metrics screen): the popup charts CPU and host
    /// memory beside VRAM and util, and states host memory, the video engines and the
    /// parent — each scale named, CPU in whole cores.
    #[test]
    fn detail_charts_cpu_and_host_memory_with_stated_scales() {
        let mut d = detail();
        d.row.host_mem = Some(3 << 30);
        d.row.enc = Some(7.0);
        d.row.mem_bw = Some(23.0);
        d.row.ppid = Some(4242);
        d.row.cpu = Some(250.0);
        d.mem_series = vec![Some(1 << 30), Some(2 << 30)];
        d.util_series = vec![Some(10.0), Some(90.0)];
        d.cpu_series = vec![Some(90.0), Some(250.0)];
        d.host_series = vec![Some(1 << 30), Some(3 << 30)];
        d.peak_mem = Some(2 << 30);
        d.signals = vec![crate::proc_ledger::SentSignal {
            ts_ms: 0,
            name: "SIGSTOP",
        }];
        let text: String = detail_lines(&d, 100, 0)
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect();
        for want in [
            "host mem now 3.0 GiB · peak 3.0 GiB (CPU-side RAM, not VRAM)",
            "video    encoder 7% · decoder —",
            "mem busy 23% of the memory controller's busy time",
            "parent   pid 4242",
            "0–300% (100% = one core)",
            "0–peak 3.0 GiB",
            "signals  SIGSTOP",
        ] {
            assert!(text.contains(want), "missing {want:?}:\n{text}");
        }
        let sparks = text
            .lines()
            .filter(|l| l.chars().any(|c| BARS.contains(&c)))
            .count();
        assert_eq!(sparks, 4, "VRAM, util, cpu, host mem:\n{text}");
        assert_eq!(cpu_scale(&[Some(40.0)]), Some(100.0), "at least one core");
        assert_eq!(cpu_scale(&[None]), None);

        // Replay: the recording kept CPU (bucket means) but never host memory, the
        // video engines or the parent — each says "not recorded", none is a dash alone.
        let mut r = detail();
        r.replay = true;
        r.mem_series = vec![Some(1 << 30)];
        r.util_series = vec![Some(5.0)];
        r.cpu_series = vec![Some(50.0)];
        let text: String = detail_lines(&r, 100, 0)
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect();
        // started, host mem (line + chart), video, mem busy, parent.
        assert_eq!(text.matches("— (not recorded)").count(), 6, "{text}");
        assert!(text.contains("0–100% (100% = one core)"), "{text}");
    }

    #[test]
    fn detail_lines_never_render_none_as_zero() {
        let mut d = detail();
        d.row.exit = Some(ExitInfo {
            gone_ms: 0,
            seen_for_ms: 0,
            peak_mem: None,
            before_session: false,
            still_running: Some(true),
        });
        let text: String = detail_lines(&d, 80, 0)
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect();
        assert!(text.contains("user —"), "{text}");
        assert!(text.contains("last — · peak — (observed)"), "{text}");
        assert!(text.contains("command line not captured"), "{text}");
        assert!(text.contains("start time unreadable"), "{text}");
        // Left the GPU but still running: never called an exit.
        d.first_seen_ms = Some(0);
        d.last_seen_ms = Some(1_000);
        let text: String = detail_lines(&d, 120, 0)
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect();
        assert!(text.contains("process still running"), "{text}");
        assert!(!text.contains("exited"), "{text}");
        assert_eq!(super::fate(Some(false)), "exited");
        assert_eq!(super::fate(None), "—");
        assert!(!text.contains(" 0%") && !text.contains("0 MiB"), "{text}");
    }

    /// Cycle-2 grading: the popup's "util now —" never said why, and an iGPU process's
    /// system-RAM GPU memory was never shown. The live detail now carries one reason per
    /// "—" (NVML's "no sample since the last tick" here), and system RAM is its own line.
    #[test]
    fn popup_says_why_each_dash_and_shows_system_ram_apart_from_vram() {
        use gpuviewer_core::absence::{cause, proc_absent_reasons};
        let mut p = gpuviewer_core::ProcessSample {
            pid: 1,
            mem_bytes: Some(1 << 30),
            ..Default::default()
        };
        p.note_absent("util_pct", cause::NO_UTIL_SAMPLE);
        let mut d = detail();
        d.why = proc_absent_reasons("nvidia", gpuviewer_core::Vendor::Nvidia, &p);
        let text: String = detail_lines(&d, 80, 0)
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect();
        assert!(text.contains("why —"), "{text}");
        assert!(text.contains("util: no NVML utilization sample"), "{text}");
        assert!(!text.contains("sys RAM"), "{text}");

        let mut d = detail();
        d.row.sysmem = Some(384 << 20);
        let text: String = detail_lines(&d, 80, 0)
            .iter()
            .map(|l| l.to_string() + "\n")
            .collect();
        assert!(
            text.contains("sys RAM  now 384 MiB · GPU mem (system RAM), not VRAM"),
            "{text}"
        );
        // The table grows the column only when a row carries it.
        let mut r = row();
        assert!(
            !names_of(&table_columns(std::slice::from_ref(&r), false, false))
                .contains(&Col::SysMem)
        );
        r.sysmem = Some(384 << 20);
        assert!(
            names_of(&table_columns(std::slice::from_ref(&r), false, false)).contains(&Col::SysMem)
        );
        assert_eq!(cell(Col::SysMem, &r, 0), "384 MiB");
    }

    fn names_of(cols: &[(Col, u16, u16)]) -> Vec<Col> {
        cols.iter().map(|c| c.0).collect()
    }
}
