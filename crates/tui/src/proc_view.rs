//! Process-table view state and the row model shared by the key handler (`app.rs`) and
//! the renderer (`ui/procs.rs`): sort key, filter, the stable-by-pid selection, the
//! recently-exited section, the all-GPUs list, and the per-process detail popup.
//!
//! Rows are built the same way for both callers so that "the 3rd row" means the same
//! process to `j`/`k` and to the highlight.

use std::cmp::Ordering;

use gpuviewer_core::{ProcessKind, ProcessSample};
use gpuviewer_history::{ProcessRollup, SampleRollup, Tier};

use crate::app::ReplayWindow;
use crate::collector::Shared;
use crate::proc_ledger::{EnergyTally, ExitedRecord, ProcRecord};

/// Process-table sort key, cycled with `S`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcSort {
    #[default]
    Mem,
    /// GPU buffers in SYSTEM RAM (the `gpu (RAM)` column; integrated GPUs) — never VRAM.
    SysMem,
    Util,
    Cpu,
    /// HOST resident memory (CPU-side), the nvitop HOST-MEM column.
    HostMem,
    Enc,
    Dec,
    /// Per-process memory-BANDWIDTH share (the `mem bw` column) — not memory used.
    MemBw,
    Pid,
    User,
    Name,
    /// Client type (the `type` column): compute, compute+graphics, graphics; unknown last.
    Kind,
    Runtime,
    /// Device order (the all-GPUs list, `u`).
    Gpu,
}

impl ProcSort {
    /// Every sort key, in `S` order — one per process-table column (`setup::ProcCol::ALL`;
    /// pinned by `every_table_column_has_a_sort_key`).
    pub const ALL: [ProcSort; 14] = [
        ProcSort::Mem,
        ProcSort::SysMem,
        ProcSort::Util,
        ProcSort::Cpu,
        ProcSort::HostMem,
        ProcSort::Enc,
        ProcSort::Dec,
        ProcSort::MemBw,
        ProcSort::Pid,
        ProcSort::User,
        ProcSort::Name,
        ProcSort::Kind,
        ProcSort::Runtime,
        ProcSort::Gpu,
    ];

    pub fn next(self) -> Self {
        match self {
            ProcSort::Mem => ProcSort::SysMem,
            ProcSort::SysMem => ProcSort::Util,
            ProcSort::Util => ProcSort::Cpu,
            ProcSort::Cpu => ProcSort::HostMem,
            ProcSort::HostMem => ProcSort::Enc,
            ProcSort::Enc => ProcSort::Dec,
            ProcSort::Dec => ProcSort::MemBw,
            ProcSort::MemBw => ProcSort::Pid,
            ProcSort::Pid => ProcSort::User,
            ProcSort::User => ProcSort::Name,
            ProcSort::Name => ProcSort::Kind,
            ProcSort::Kind => ProcSort::Runtime,
            ProcSort::Runtime => ProcSort::Gpu,
            ProcSort::Gpu => ProcSort::Mem,
        }
    }

    /// Shown in the pane title, with the direction (`reverse` = `R` flipped it).
    pub fn label(self, reverse: bool) -> String {
        let (name, natural_down) = match self {
            ProcSort::Mem => ("mem", true),
            ProcSort::SysMem => ("gpu ram", true),
            ProcSort::Util => ("util", true),
            ProcSort::Cpu => ("cpu", true),
            ProcSort::HostMem => ("host", true),
            ProcSort::Enc => ("enc", true),
            ProcSort::Dec => ("dec", true),
            ProcSort::MemBw => ("mem bw", true),
            ProcSort::Pid => ("pid", false),
            ProcSort::User => ("user", false),
            ProcSort::Name => ("name", false),
            ProcSort::Kind => ("type", false),
            ProcSort::Runtime => ("runtime", true),
            ProcSort::Gpu => ("gpu", false),
        };
        let arrow = if natural_down != reverse {
            '↓'
        } else {
            '↑'
        };
        format!("{name}{arrow}")
    }
}

/// A row's identity, stable across ticks and re-sorts: the device, the pid, and — for a
/// recently-exited row — when it was seen gone (a recycled pid is a different row).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcKey {
    pub dev: usize,
    pub pid: u32,
    pub gone_ms: Option<u64>,
}

/// Summary of a process that left the GPU this session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExitInfo {
    pub gone_ms: u64,
    /// First→last observation: how long it was SEEN on the GPU.
    pub seen_for_ms: u64,
    pub peak_mem: Option<u64>,
    /// It was already attached when gpuviewer first looked.
    pub before_session: bool,
    /// The PROCESS's state per the OS: still running (it only left the GPU), exited, or
    /// unknown — see [`crate::proc_ledger::ExitedRecord::still_running`].
    pub still_running: Option<bool>,
}

/// One process-table row (live, replay, or exited).
#[derive(Clone, Debug, PartialEq)]
pub struct ProcRow {
    pub key: ProcKey,
    pub name: String,
    pub cmdline: Option<String>,
    pub container: Option<String>,
    pub user: Option<String>,
    pub kind: ProcessKind,
    pub mem: Option<u64>,
    pub util: Option<f32>,
    pub cpu: Option<f32>,
    pub start_ms: Option<u64>,
    pub exit: Option<ExitInfo>,
    /// Parent pid (the tree view's edge); `None` when unreadable or in replay.
    pub ppid: Option<u32>,
    /// HOST resident memory — CPU-side, never GPU memory.
    pub host_mem: Option<u64>,
    /// GPU buffers in SYSTEM RAM (Intel fdinfo; integrated GPUs) — never VRAM.
    pub sysmem: Option<u64>,
    /// Per-process video encoder / decoder share (NVML on Linux only).
    pub enc: Option<f32>,
    pub dec: Option<f32>,
    /// Per-process memory-bandwidth share (NVML memUtil, Linux only) — not memory used.
    pub mem_bw: Option<f32>,
    /// Tree view: nesting depth under another listed GPU process (0 = a root).
    pub depth: u16,
    /// `m` marked it for a multi-process `K` (live only).
    pub marked: bool,
}

impl ProcRow {
    fn from_sample(dev: usize, p: &ProcessSample) -> Self {
        Self {
            key: ProcKey {
                dev,
                pid: p.pid,
                gone_ms: None,
            },
            name: p.name.clone(),
            cmdline: p.cmdline.clone(),
            container: p.container.clone(),
            user: p.user.clone(),
            kind: p.kind,
            mem: p.mem_bytes,
            util: p.util_pct,
            cpu: p.cpu_pct,
            start_ms: p.start_ms,
            exit: None,
            ppid: p.ppid,
            host_mem: p.host_mem_bytes,
            sysmem: p.gpu_sysmem_bytes,
            enc: p.enc_pct,
            dec: p.dec_pct,
            mem_bw: p.mem_bw_util_pct,
            depth: 0,
            marked: false,
        }
    }

    fn from_exited(e: &ExitedRecord) -> Self {
        let mut row = Self::from_sample(e.rec.dev, &e.rec.sample);
        row.key.gone_ms = Some(e.gone_ms);
        row.exit = Some(ExitInfo {
            gone_ms: e.gone_ms,
            seen_for_ms: e.rec.seen_for_ms(),
            peak_mem: e.rec.peak_mem,
            before_session: e.rec.before_session,
            still_running: e.still_running,
        });
        row
    }

    fn from_rollup(dev: usize, p: &ProcessRollup) -> Self {
        Self {
            key: ProcKey {
                dev,
                pid: p.pid,
                gone_ms: None,
            },
            name: p.name.clone(),
            cmdline: p.cmdline.clone(),
            container: p.container.clone(),
            // The recording carries neither: "—", never a guess.
            user: None,
            kind: p.kind,
            mem: p.mem_max,
            util: p.util_avg,
            cpu: p.cpu_avg,
            start_ms: None,
            exit: None,
            // Not recorded: the tree, host memory and the video engines are live-only.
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

    /// Case-insensitive substring over name, command line, user, container and pid.
    pub fn matches(&self, needle_lower: &str) -> bool {
        if needle_lower.is_empty() {
            return true;
        }
        let hit = |s: &str| s.to_lowercase().contains(needle_lower);
        hit(&self.name)
            || self.cmdline.as_deref().is_some_and(hit)
            || self.user.as_deref().is_some_and(hit)
            || self.container.as_deref().is_some_and(hit)
            || self.key.pid.to_string().contains(needle_lower)
    }
}

/// The rows the process pane shows, in display order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProcRows {
    pub live: Vec<ProcRow>,
    /// Left the GPU (newest first); empty when the section is hidden or in replay.
    pub exited: Vec<ProcRow>,
    /// Exits that match but are hidden because `x` turned the section off.
    pub exited_hidden: usize,
    /// Exits pushed past the ledger's cap — "+N older".
    pub exited_older: usize,
    /// Rows (live and exited) the `/` filter hides — the title says how many, so a
    /// filtered list never reads as the whole one.
    pub filtered_out: usize,
}

impl ProcRows {
    /// Selectable rows in order: the live table, then the exited section.
    pub fn all(&self) -> impl Iterator<Item = &ProcRow> {
        self.live.iter().chain(self.exited.iter())
    }

    /// Where `key` sits in [`Self::all`]: the exact row, else the same process on the
    /// same device under another identity — a selected live process that just exited is
    /// followed into the exited section, and an exited one into a replayed bucket.
    pub fn position(&self, key: Option<ProcKey>) -> Option<usize> {
        let key = key?;
        self.all().position(|r| r.key == key).or_else(|| {
            self.all()
                .position(|r| r.key.dev == key.dev && r.key.pid == key.pid)
        })
    }

    pub fn get(&self, i: usize) -> Option<&ProcRow> {
        self.all().nth(i)
    }
}

/// The detail popup's content, assembled for one process — from the session ledger in
/// live, from the 10s rollups in replay.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcDetail {
    pub row: ProcRow,
    /// First/last observation. `None` when nothing beyond the row itself is known.
    pub first_seen_ms: Option<u64>,
    pub last_seen_ms: Option<u64>,
    pub before_session: bool,
    pub peak_mem: Option<u64>,
    pub mem_series: Vec<Option<u64>>,
    pub util_series: Vec<Option<f32>>,
    /// CPU, % of one core, per point (replay: the bucket mean).
    pub cpu_series: Vec<Option<f32>>,
    /// HOST resident memory per point (live only — the recording never kept it).
    pub host_series: Vec<Option<u64>>,
    /// Signals this session delivered to it (`K`), oldest first — live only.
    pub signals: Vec<crate::proc_ledger::SentSignal>,
    /// Wall time the sparklines span.
    pub series_span_ms: u64,
    pub energy: EnergyTally,
    /// The co-resident count when it comes from the store (replay), else
    /// `energy.others.len()`.
    pub others: usize,
    /// Read from the recording (10s rollups) rather than this session's observations.
    pub replay: bool,
    /// The device's memory total, for the VRAM sparkline's scale.
    pub mem_total: Option<u64>,
    /// Live: each "—" column of this process with its reason
    /// (`gpuviewer_core::absence::proc_absent_reasons`). Empty in replay.
    pub why: Vec<(&'static str, &'static str)>,
}

impl ProcDetail {
    /// Nothing but the row: no lifetime, no series, energy unknown.
    pub fn from_row(row: ProcRow, replay: bool) -> Self {
        Self {
            peak_mem: row.exit.and_then(|e| e.peak_mem).or(row.mem),
            row,
            first_seen_ms: None,
            last_seen_ms: None,
            before_session: false,
            mem_series: Vec::new(),
            util_series: Vec::new(),
            cpu_series: Vec::new(),
            host_series: Vec::new(),
            signals: Vec::new(),
            series_span_ms: 0,
            energy: EnergyTally::default(),
            others: 0,
            replay,
            mem_total: None,
            why: Vec::new(),
        }
    }

    fn from_record(row: ProcRow, rec: &ProcRecord) -> Self {
        let span = match (rec.series.front(), rec.series.back()) {
            (Some(a), Some(b)) => b.ts_ms.saturating_sub(a.ts_ms),
            _ => 0,
        };
        Self {
            row,
            first_seen_ms: Some(rec.first_seen_ms),
            last_seen_ms: Some(rec.last_seen_ms),
            before_session: rec.before_session,
            peak_mem: rec.peak_mem,
            mem_series: rec.series.iter().map(|p| p.mem).collect(),
            util_series: rec.series.iter().map(|p| p.util).collect(),
            cpu_series: rec.series.iter().map(|p| p.cpu).collect(),
            host_series: rec.series.iter().map(|p| p.host_mem).collect(),
            signals: rec.signals.clone(),
            series_span_ms: span,
            others: rec.energy.others.len(),
            energy: rec.energy.clone(),
            replay: false,
            mem_total: None,
            why: Vec::new(),
        }
    }
}

/// An open detail popup. `replay` holds the detail queried from the store when it was
/// opened in replay; a live popup is rebuilt from the ledger every frame (it keeps
/// updating while the process runs, and follows it into the exited list).
#[derive(Clone, Debug, PartialEq)]
pub struct ProcPopup {
    pub key: ProcKey,
    pub replay: Option<ProcDetail>,
    /// `e`: the process's environment (live only, your own processes, secrets redacted
    /// — `gpuviewer_core::proc_env`), read once when opened; shown instead of the detail.
    pub env: Option<EnvView>,
}

/// The popup's environment page: what was read (or why not) and how far it is scrolled.
#[derive(Clone, Debug, PartialEq)]
pub struct EnvView {
    pub lines: Result<Vec<String>, String>,
    pub scroll: u16,
}

/// A process `m` marked for a multi-process `K`: its identity as the row showed it (the
/// start time is what the signal guards check, exactly as for a single row).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub key: ProcKey,
    pub name: String,
    pub start_ms: Option<u64>,
}

impl Mark {
    pub fn of(r: &ProcRow) -> Self {
        Self {
            key: r.key,
            name: r.name.clone(),
            start_ms: r.start_ms,
        }
    }
}

/// The process pane's interactive state (lives on `App`).
#[derive(Clone, Debug)]
pub struct ProcView {
    pub sort: ProcSort,
    pub selected: Option<ProcKey>,
    pub filter: String,
    /// The `/` input line is open and consuming keys.
    pub filter_editing: bool,
    /// The input was re-opened over an existing needle, which reads as SELECTED: the
    /// first typed character replaces it (Backspace clears it, →/End keep it and append)
    /// — re-opening `/` and typing "Xorg" once produced the filter "glxXorg".
    pub filter_fresh: bool,
    /// `x`: the recently-exited section (on by default; it renders only when non-empty).
    pub show_exited: bool,
    /// `u`: every GPU's processes in one list, with a GPU column.
    pub all_gpus: bool,
    pub popup: Option<ProcPopup>,
    /// `R`: the sort's direction is flipped (unknown values still sort last).
    pub reverse: bool,
    /// `T`: nest GPU processes under a listed GPU-using parent (`ppid`).
    pub tree: bool,
    /// `m`: processes marked for one `K` over all of them (nvitop's tagging). Live
    /// processes only; Esc clears them.
    pub marks: Vec<Mark>,
    /// `z`: the process table takes the charts' width too (nvtop/nvitop show every
    /// column full-width; beside the charts some enabled columns cannot fit).
    pub maximized: bool,
}

impl Default for ProcView {
    fn default() -> Self {
        Self {
            sort: ProcSort::default(),
            selected: None,
            filter: String::new(),
            filter_editing: false,
            filter_fresh: false,
            show_exited: true,
            all_gpus: false,
            popup: None,
            reverse: false,
            tree: false,
            marks: Vec::new(),
            maximized: false,
        }
    }
}

/// `None` sorts after every value in both directions.
fn none_last<T: PartialOrd>(a: Option<T>, b: Option<T>, desc: bool) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => {
            let o = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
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

/// The `type` column's order (C, C+G, G); `Unknown` has no rank, so it sorts last.
fn kind_rank(k: ProcessKind) -> Option<u8> {
    match k {
        ProcessKind::Compute => Some(0),
        ProcessKind::Both => Some(1),
        ProcessKind::Graphics => Some(2),
        ProcessKind::Unknown => None,
    }
}

/// Sort by `sort`, flipped when `reverse` — an unknown (`None`) value still sorts LAST
/// in both directions: reversing a memory sort must not float the unmeasured rows to the
/// top as if they were the smallest.
pub fn sort_rows(rows: &mut [ProcRow], sort: ProcSort, reverse: bool) {
    let flip = |o: Ordering| if reverse { o.reverse() } else { o };
    rows.sort_by(|a, b| {
        let primary = match sort {
            ProcSort::Mem => none_last(a.mem, b.mem, !reverse),
            ProcSort::SysMem => none_last(a.sysmem, b.sysmem, !reverse),
            ProcSort::Util => none_last(a.util, b.util, !reverse),
            ProcSort::Cpu => none_last(a.cpu, b.cpu, !reverse),
            ProcSort::HostMem => none_last(a.host_mem, b.host_mem, !reverse),
            ProcSort::Enc => none_last(a.enc, b.enc, !reverse),
            ProcSort::Dec => none_last(a.dec, b.dec, !reverse),
            ProcSort::MemBw => none_last(a.mem_bw, b.mem_bw, !reverse),
            // An unknown client type is unknown, not a fourth kind: last both ways.
            ProcSort::Kind => none_last(kind_rank(a.kind), kind_rank(b.kind), reverse),
            ProcSort::Pid => flip(a.key.pid.cmp(&b.key.pid)),
            ProcSort::User => match (&a.user, &b.user) {
                (Some(x), Some(y)) => flip(x.to_lowercase().cmp(&y.to_lowercase())),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            },
            ProcSort::Gpu => flip(a.key.dev.cmp(&b.key.dev)),
            ProcSort::Name => flip(a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            // Longest-running first = oldest start first.
            ProcSort::Runtime => none_last(a.start_ms, b.start_ms, reverse),
        };
        primary
            .then(a.key.pid.cmp(&b.key.pid))
            .then(a.key.dev.cmp(&b.key.dev))
    });
}

/// Tree view: re-order already-sorted rows depth-first so a GPU process whose parent is
/// ALSO a listed GPU process (same device) sits right under it, `depth` set for the
/// indent. Siblings keep the sort order. A parent that is not on the GPU is not invented
/// as a row — its children stay roots. Cycles (pid reuse races) cannot loop: every row is
/// placed at most once.
pub fn tree_order(rows: Vec<ProcRow>) -> Vec<ProcRow> {
    let n = rows.len();
    let parent_of: Vec<Option<usize>> = rows
        .iter()
        .map(|r| {
            let pp = r.ppid?;
            rows.iter()
                .position(|p| p.key.dev == r.key.dev && p.key.pid == pp && p.key.pid != r.key.pid)
        })
        .collect();
    let mut placed = vec![false; n];
    let mut order: Vec<(usize, u16)> = Vec::with_capacity(n);
    fn visit(
        i: usize,
        depth: u16,
        parent_of: &[Option<usize>],
        placed: &mut [bool],
        order: &mut Vec<(usize, u16)>,
    ) {
        if placed[i] {
            return;
        }
        placed[i] = true;
        order.push((i, depth));
        for c in 0..parent_of.len() {
            if parent_of[c] == Some(i) {
                visit(c, depth.saturating_add(1), parent_of, placed, order);
            }
        }
    }
    for i in 0..n {
        if parent_of[i].is_none() {
            visit(i, 0, &parent_of, &mut placed, &mut order);
        }
    }
    // Rows caught in a parent cycle have no root; list them flat rather than drop them.
    for i in 0..n {
        visit(i, 0, &parent_of, &mut placed, &mut order);
    }
    let mut slots: Vec<Option<ProcRow>> = rows.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|(i, d)| {
            let mut r = slots[i].take()?;
            r.depth = d;
            Some(r)
        })
        .collect()
}

impl ProcView {
    /// Whether the live process `key` is marked (`m`).
    pub fn is_marked(&self, key: ProcKey) -> bool {
        self.marks
            .iter()
            .any(|m| m.key.dev == key.dev && m.key.pid == key.pid)
    }

    /// `m` on `row`: mark it, or unmark it when marked. Exited rows have nothing left to
    /// signal and are never marked (`false`).
    pub fn toggle_mark(&mut self, row: &ProcRow) -> bool {
        if row.exit.is_some() {
            return false;
        }
        if self.is_marked(row.key) {
            self.marks
                .retain(|m| !(m.key.dev == row.key.dev && m.key.pid == row.key.pid));
        } else {
            self.marks.push(Mark::of(row));
        }
        true
    }

    fn needle(&self) -> String {
        self.filter.to_lowercase()
    }

    /// Devices the list covers: the selected one, or every one under `u`.
    fn devices(&self, selected: usize, n: usize) -> Vec<usize> {
        if self.all_gpus {
            (0..n).collect()
        } else if selected < n {
            vec![selected]
        } else {
            Vec::new()
        }
    }

    /// Live rows: the current process lists, then this session's exits.
    pub fn live_rows(&self, shared: &Shared, selected: usize) -> ProcRows {
        let needle = self.needle();
        let devs = self.devices(selected, shared.processes.len());
        let mut filtered_out = 0;
        let mut live: Vec<ProcRow> = devs
            .iter()
            .flat_map(|&d| {
                shared.processes[d]
                    .iter()
                    .map(move |p| ProcRow::from_sample(d, p))
            })
            .filter(|r| r.matches(&needle) || count(&mut filtered_out))
            .collect();
        sort_rows(&mut live, self.sort, self.reverse);
        if self.tree {
            live = tree_order(live);
        }
        if !self.marks.is_empty() {
            for r in &mut live {
                r.marked = self.is_marked(r.key);
            }
        }

        let exited: Vec<ProcRow> = shared
            .ledger
            .exited()
            .filter(|e| devs.contains(&e.rec.dev))
            .map(ProcRow::from_exited)
            .filter(|r| r.matches(&needle) || count(&mut filtered_out))
            .collect();
        let exited_older = if self.all_gpus {
            shared.ledger.exited_dropped(None)
        } else {
            shared.ledger.exited_dropped(Some(&selected))
        };
        let (exited, exited_hidden) = if self.show_exited {
            (exited, 0)
        } else {
            let n = exited.len();
            (Vec::new(), n)
        };
        ProcRows {
            live,
            exited,
            exited_hidden,
            exited_older,
            filtered_out,
        }
    }

    /// Replay rows: the cursor bucket's rollups. The exited section is a property of the
    /// live session and is not shown over a recording.
    pub fn replay_rows(&self, w: &ReplayWindow, selected: usize) -> ProcRows {
        let needle = self.needle();
        let devs = self.devices(selected, w.processes.len());
        let mut filtered_out = 0;
        let mut live: Vec<ProcRow> = devs
            .iter()
            .flat_map(|&d| {
                w.processes[d]
                    .iter()
                    .map(move |p| ProcRow::from_rollup(d, p))
            })
            .filter(|r| r.matches(&needle) || count(&mut filtered_out))
            .collect();
        sort_rows(&mut live, self.sort, self.reverse);
        ProcRows {
            live,
            filtered_out,
            ..Default::default()
        }
    }
}

/// Count one row the filter rejected; always `false` (the row stays out).
fn count(n: &mut usize) -> bool {
    *n += 1;
    false
}

/// The live popup's detail for `key`, from the session ledger: the attached process, or
/// — once it has left — its exit record. Falls back to the bare row (no lifetime, energy
/// "—") when the ledger never saw it.
pub fn live_detail(shared: &Shared, key: ProcKey) -> Option<ProcDetail> {
    let ledger = &shared.ledger;
    let info = shared.infos.get(key.dev);
    let mem_total = info.and_then(|i| i.mem_total_bytes);
    let (mut d, sample) = if key.gone_ms.is_none() {
        if let Some(rec) = ledger.live(&key.dev, key.pid) {
            Some((
                ProcDetail::from_record(ProcRow::from_sample(key.dev, &rec.sample), rec),
                &rec.sample,
            ))
        } else if let Some(e) = ledger.exited_one(&key.dev, key.pid, None) {
            Some((
                ProcDetail::from_record(ProcRow::from_exited(e), &e.rec),
                &e.rec.sample,
            ))
        } else {
            shared
                .processes
                .get(key.dev)
                .and_then(|ps| ps.iter().find(|p| p.pid == key.pid))
                .map(|p| {
                    (
                        ProcDetail::from_row(ProcRow::from_sample(key.dev, p), false),
                        p,
                    )
                })
        }
    } else {
        ledger.exited_one(&key.dev, key.pid, key.gone_ms).map(|e| {
            (
                ProcDetail::from_record(ProcRow::from_exited(e), &e.rec),
                &e.rec.sample,
            )
        })
    }?;
    d.mem_total = mem_total;
    // Why each "—" in the popup is a dash, for this process on this source (the mock
    // scoped to the vendor it plays).
    if let Some(i) = info {
        d.why = gpuviewer_core::absence::proc_absent_reasons(&i.backend, i.vendor, sample);
    }
    Some(d)
}

/// Buckets further apart than this split a recorded pid into separate runs (a pause, a
/// suspend, a recycled pid) — the same tolerance `processes_at` uses to find a bucket.
pub const RUN_GAP_MS: u64 = 60_000;

/// The contiguous run of `buckets` (one pid, oldest first) containing `anchor_ms`'s
/// bucket — or the run nearest before it. Same-name buckets no more than [`RUN_GAP_MS`]
/// apart belong together.
pub fn contiguous_run(buckets: &[ProcessRollup], anchor_ms: u64) -> &[ProcessRollup] {
    if buckets.is_empty() {
        return buckets;
    }
    // The newest bucket at or before the anchor (else the first one).
    let i = buckets
        .iter()
        .rposition(|b| b.bucket_ms <= anchor_ms)
        .unwrap_or(0);
    let joined = |a: &ProcessRollup, b: &ProcessRollup| {
        b.bucket_ms.saturating_sub(a.bucket_ms) <= RUN_GAP_MS && a.name == b.name
    };
    let mut lo = i;
    while lo > 0 && joined(&buckets[lo - 1], &buckets[lo]) {
        lo -= 1;
    }
    let mut hi = i;
    while hi + 1 < buckets.len() && joined(&buckets[hi], &buckets[hi + 1]) {
        hi += 1;
    }
    &buckets[lo..=hi]
}

/// The replay popup's detail from a recorded run: sparklines from the per-bucket peak
/// VRAM / mean util, and device energy as Σ bucket mean power × 10s over the buckets the
/// process appears in (an approximation the popup labels as such); a bucket with no
/// power reading is unobserved time, never zero.
pub fn replay_detail(
    row: ProcRow,
    run: &[ProcessRollup],
    samples: &[SampleRollup],
    others: usize,
) -> ProcDetail {
    let mut d = ProcDetail::from_row(row, true);
    let (Some(first), Some(last)) = (run.first(), run.last()) else {
        return d;
    };
    let width = Tier::TenSec.width_ms();
    d.first_seen_ms = Some(first.bucket_ms);
    d.last_seen_ms = Some(last.bucket_ms + width);
    d.peak_mem = run.iter().filter_map(|b| b.mem_max).max();
    d.mem_series = run.iter().map(|b| b.mem_max).collect();
    d.util_series = run.iter().map(|b| b.util_avg).collect();
    d.cpu_series = run.iter().map(|b| b.cpu_avg).collect();
    d.series_span_ms = last.bucket_ms + width - first.bucket_ms;
    for b in run {
        let power = samples
            .iter()
            .find(|s| s.bucket_ms == b.bucket_ms)
            .and_then(|s| s.power_avg_mw);
        match power {
            Some(p) => {
                d.energy.mj = Some(d.energy.mj.unwrap_or(0.0) + p as f64 * width as f64 / 1000.0)
            }
            None => d.energy.unobserved_ms += width,
        }
    }
    d.others = others;
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, mem: Option<u64>, name: &str) -> ProcRow {
        ProcRow {
            key: ProcKey {
                dev: 0,
                pid,
                gone_ms: None,
            },
            name: name.into(),
            cmdline: None,
            container: None,
            user: None,
            kind: ProcessKind::Compute,
            mem,
            util: Some(pid as f32),
            cpu: None,
            start_ms: Some(1_000u64.saturating_sub(pid as u64)),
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

    #[test]
    fn reverse_flips_direction_but_unknown_stays_last() {
        let mut rows = vec![
            row(1, Some(10), "zeta"),
            row(2, None, "Alpha"),
            row(3, Some(30), "beta"),
        ];
        let pids = |r: &[ProcRow]| r.iter().map(|r| r.key.pid).collect::<Vec<_>>();
        sort_rows(&mut rows, ProcSort::Mem, true);
        assert_eq!(pids(&rows), vec![1, 3, 2], "mem asc, None STILL last");
        sort_rows(&mut rows, ProcSort::Pid, true);
        assert_eq!(pids(&rows), vec![3, 2, 1]);
        sort_rows(&mut rows, ProcSort::Name, true);
        assert_eq!(pids(&rows), vec![1, 3, 2]);
        assert_eq!(ProcSort::Mem.label(false), "mem↓");
        assert_eq!(ProcSort::Mem.label(true), "mem↑");
        assert_eq!(ProcSort::Pid.label(true), "pid↓");
    }

    #[test]
    fn tree_nests_gpu_children_under_gpu_parents_only() {
        let mut a = row(10, Some(1), "torchrun");
        let mut b = row(11, Some(5), "worker0");
        b.ppid = Some(10);
        let mut c = row(12, Some(9), "worker1");
        c.ppid = Some(10);
        let mut d = row(20, Some(2), "orphan");
        d.ppid = Some(999); // parent not on the GPU: stays a root, nothing invented
                            // A two-cycle from pid reuse must neither loop nor drop rows.
        let mut e = row(30, None, "x");
        e.ppid = Some(31);
        let mut f = row(31, None, "y");
        f.ppid = Some(30);
        a.ppid = Some(1);
        let mut rows = vec![d, c, a, b, e, f];
        sort_rows(&mut rows, ProcSort::Mem, false);
        let t = tree_order(rows);
        let got: Vec<(u32, u16)> = t.iter().map(|r| (r.key.pid, r.depth)).collect();
        assert_eq!(
            got,
            vec![(20, 0), (10, 0), (12, 1), (11, 1), (30, 0), (31, 1)],
            "children follow their parent in sort order; cycles listed, not dropped"
        );
    }

    fn sort_rows_fwd(rows: &mut [ProcRow], s: ProcSort) {
        sort_rows(rows, s, false)
    }

    #[test]
    fn sort_keys_order_rows_and_none_sorts_last() {
        let mut rows = vec![
            row(1, Some(10), "zeta"),
            row(2, None, "Alpha"),
            row(3, Some(30), "beta"),
        ];
        sort_rows_fwd(&mut rows, ProcSort::Mem);
        let pids = |r: &[ProcRow]| r.iter().map(|r| r.key.pid).collect::<Vec<_>>();
        assert_eq!(pids(&rows), vec![3, 1, 2], "mem desc, None last");
        sort_rows_fwd(&mut rows, ProcSort::Util);
        assert_eq!(pids(&rows), vec![3, 2, 1]);
        sort_rows_fwd(&mut rows, ProcSort::Pid);
        assert_eq!(pids(&rows), vec![1, 2, 3]);
        sort_rows_fwd(&mut rows, ProcSort::Name);
        assert_eq!(pids(&rows), vec![2, 3, 1], "case-insensitive name");
        sort_rows_fwd(&mut rows, ProcSort::Runtime);
        assert_eq!(
            pids(&rows),
            vec![3, 2, 1],
            "oldest start = longest runtime first"
        );
        sort_rows_fwd(&mut rows, ProcSort::Cpu);
        assert_eq!(pids(&rows), vec![1, 2, 3], "all-None falls back to pid");
    }

    /// Cycle-1 grading: the table shows user, host mem, enc, dec and the GPU, but none of
    /// them could be sorted (nvitop sorts USER and HOST-MEM). Unknown values stay last in
    /// both directions, as for the original keys.
    #[test]
    fn every_shown_column_sorts_with_unknown_last() {
        let mut a = row(1, None, "a");
        a.user = Some("zoe".into());
        a.host_mem = Some(100);
        a.enc = Some(5.0);
        a.dec = None;
        a.key.dev = 1;
        let mut b = row(2, None, "b");
        b.user = None;
        b.host_mem = Some(900);
        b.enc = None;
        b.dec = Some(40.0);
        b.key.dev = 0;
        let mut c = row(3, None, "c");
        c.user = Some("Adam".into());
        c.host_mem = None;
        c.enc = Some(50.0);
        c.dec = Some(1.0);
        c.key.dev = 2;
        // The three keys added in cycle 1 of the A checklist (type, gpu (RAM), mem bw).
        a.kind = ProcessKind::Graphics;
        a.sysmem = None;
        a.mem_bw = Some(7.0);
        b.kind = ProcessKind::Unknown;
        b.sysmem = Some(64 << 20);
        b.mem_bw = Some(70.0);
        c.kind = ProcessKind::Compute;
        c.sysmem = Some(8 << 20);
        c.mem_bw = None;
        let mut rows = vec![a, b, c];
        let pids = |r: &[ProcRow]| r.iter().map(|r| r.key.pid).collect::<Vec<_>>();
        for (sort, fwd, rev) in [
            (ProcSort::HostMem, vec![2, 1, 3], vec![1, 2, 3]),
            (ProcSort::Enc, vec![3, 1, 2], vec![1, 3, 2]),
            (ProcSort::Dec, vec![2, 3, 1], vec![3, 2, 1]),
            (ProcSort::User, vec![3, 1, 2], vec![1, 3, 2]),
            (ProcSort::Gpu, vec![2, 1, 3], vec![3, 1, 2]),
            (ProcSort::SysMem, vec![2, 3, 1], vec![3, 2, 1]),
            (ProcSort::MemBw, vec![2, 1, 3], vec![1, 2, 3]),
            (ProcSort::Kind, vec![3, 1, 2], vec![1, 3, 2]),
        ] {
            sort_rows(&mut rows, sort, false);
            assert_eq!(pids(&rows), fwd, "{sort:?}");
            sort_rows(&mut rows, sort, true);
            assert_eq!(pids(&rows), rev, "{sort:?} reversed");
        }
    }

    #[test]
    fn sort_cycle_visits_every_key_and_wraps() {
        let mut s = ProcSort::default();
        assert_eq!(s, ProcSort::Mem);
        let mut seen = vec![s.label(false)];
        let mut order = vec![s];
        for _ in 0..ProcSort::ALL.len() - 1 {
            s = s.next();
            seen.push(s.label(false));
            order.push(s);
        }
        assert_eq!(
            seen,
            vec![
                "mem↓",
                "gpu ram↓",
                "util↓",
                "cpu↓",
                "host↓",
                "enc↓",
                "dec↓",
                "mem bw↓",
                "pid↑",
                "user↑",
                "name↑",
                "type↑",
                "runtime↓",
                "gpu↑"
            ]
        );
        assert_eq!(s.next(), ProcSort::Mem);
        assert_eq!(order, ProcSort::ALL.to_vec(), "S order is ALL's order");
    }

    #[test]
    fn filter_matches_name_cmdline_user_container_and_pid() {
        let mut r = row(4242, None, "python");
        r.cmdline = Some("python train.py --cfg Big".into());
        r.user = Some("alice".into());
        r.container = Some("docker:3f2a".into());
        for needle in ["pyth", "big", "ALICE", "3f2a", "424", ""] {
            assert!(r.matches(&needle.to_lowercase()), "{needle}");
        }
        assert!(!r.matches("bob"));
    }

    #[test]
    fn position_follows_an_exited_process() {
        let mut exited = row(7, None, "x");
        exited.key.gone_ms = Some(5);
        let rows = ProcRows {
            live: vec![row(1, None, "a")],
            exited: vec![exited],
            ..Default::default()
        };
        let live_key = ProcKey {
            dev: 0,
            pid: 7,
            gone_ms: None,
        };
        assert_eq!(rows.position(Some(live_key)), Some(1));
        assert_eq!(rows.position(None), None);
        assert_eq!(
            rows.position(Some(ProcKey {
                dev: 1,
                pid: 7,
                gone_ms: None
            })),
            None,
            "another device's pid 7 is a different process"
        );
    }

    fn bucket(bucket_ms: u64, name: &str, mem: u64) -> ProcessRollup {
        ProcessRollup {
            device_id: gpuviewer_core::DeviceId("d".into()),
            bucket_ms,
            pid: 9,
            name: name.into(),
            kind: ProcessKind::Compute,
            mem_max: Some(mem),
            util_avg: Some(50.0),
            cpu_avg: None,
            container: None,
            cmdline: None,
        }
    }

    #[test]
    fn contiguous_run_splits_on_gaps_and_recycled_names() {
        let b = vec![
            bucket(0, "a", 1),
            bucket(10_000, "a", 1),
            // 2 min gap: a different run.
            bucket(130_000, "a", 1),
            bucket(140_000, "a", 1),
            // Same pid, new name: a recycled pid.
            bucket(150_000, "b", 1),
        ];
        let ms = |r: &[ProcessRollup]| r.iter().map(|b| b.bucket_ms).collect::<Vec<_>>();
        assert_eq!(ms(contiguous_run(&b, 5_000)), vec![0, 10_000]);
        assert_eq!(ms(contiguous_run(&b, 145_000)), vec![130_000, 140_000]);
        assert_eq!(ms(contiguous_run(&b, 150_000)), vec![150_000]);
        assert!(contiguous_run(&[], 0).is_empty());
    }

    fn srollup(bucket_ms: u64, power: Option<u32>) -> SampleRollup {
        SampleRollup {
            device_id: gpuviewer_core::DeviceId("d".into()),
            bucket_ms,
            n: 10,
            util_min: None,
            util_avg: None,
            util_max: None,
            mem_avg: None,
            mem_max: None,
            power_avg_mw: power,
            power_max_mw: power,
            temp_avg_c: None,
            temp_max_c: None,
            fan_max_pct: None,
            sm_clock_min: None,
            sm_clock_avg: None,
            sm_clock_max: None,
            throttle_n: 0,
            throttle_thermal_n: 0,
            throttle_power_n: 0,
            throttle_hw_n: 0,
            throttle_observed_n: 0,
            extra: Default::default(),
        }
    }

    /// 360 W over three 10s buckets = 3 × 3600 J = 3 Wh; a bucket without power is
    /// unobserved time; with no power at all the energy stays `None`.
    #[test]
    fn replay_energy_integrates_bucket_means() {
        let run = vec![
            bucket(0, "a", 1),
            bucket(10_000, "a", 5),
            bucket(20_000, "a", 2),
            bucket(30_000, "a", 2),
        ];
        let samples = vec![
            srollup(0, Some(360_000)),
            srollup(10_000, Some(360_000)),
            srollup(20_000, Some(360_000)),
            srollup(30_000, None),
        ];
        let d = replay_detail(row(9, None, "a"), &run, &samples, 2);
        assert!((d.energy.wh().unwrap() - 3.0).abs() < 1e-9);
        assert_eq!(d.energy.unobserved_ms, 10_000);
        assert_eq!(d.others, 2);
        assert_eq!(d.peak_mem, Some(5));
        assert_eq!(d.first_seen_ms, Some(0));
        assert_eq!(d.series_span_ms, 40_000);
        let blind = replay_detail(row(9, None, "a"), &run, &[], 0);
        assert_eq!(blind.energy.mj, None);
    }
}
