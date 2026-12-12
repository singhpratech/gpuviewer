//! The setup screen (`F2` or `C`, like nvtop's F2): which process-table columns show and
//! in what order, and which chart panels the `v` key cycles through. Changes apply at
//! once (the dashboard behind the screen is the preview) and are written to the shared
//! `config.toml` as `process_columns` / `chart_panels` when the screen closes — edited in
//! place through `gpuviewer_ipc::config`, so every other key and comment survives.
//!
//! Honesty rules carried over from the table: a column the user turned ON still shows
//! only where it can carry data (the gpu column in the all-GPUs list, user/runtime in
//! live, host/enc/dec only when the source reports them — a column of guaranteed dashes
//! is noise), and the screen says so beside each such column. The process name is the
//! row's identity: it can be moved, never hidden. At least one chart panel stays on.

use crate::prefs::ChartPanel;

/// A process-table column the user can show, hide and move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProcCol {
    Pid,
    Gpu,
    Name,
    User,
    Kind,
    Mem,
    /// GPU buffers in system RAM (integrated GPUs) — never VRAM.
    SysMem,
    Util,
    Cpu,
    Enc,
    Dec,
    /// Memory-bandwidth share (NVML per-process memUtil — nvitop's %GMBW).
    MemBw,
    Host,
    Runtime,
}

impl ProcCol {
    /// Default order = the 0.2 table's display order.
    pub const ALL: [ProcCol; 14] = [
        ProcCol::Pid,
        ProcCol::Gpu,
        ProcCol::Name,
        ProcCol::User,
        ProcCol::Kind,
        ProcCol::Mem,
        ProcCol::SysMem,
        ProcCol::Util,
        ProcCol::Cpu,
        ProcCol::Enc,
        ProcCol::Dec,
        ProcCol::MemBw,
        ProcCol::Host,
        ProcCol::Runtime,
    ];

    /// The `process_columns` spelling.
    pub fn key(self) -> &'static str {
        match self {
            ProcCol::Pid => "pid",
            ProcCol::Gpu => "gpu",
            ProcCol::Name => "name",
            ProcCol::User => "user",
            ProcCol::Kind => "type",
            ProcCol::Mem => "mem",
            ProcCol::SysMem => "gpu_sysmem",
            ProcCol::Util => "util",
            ProcCol::Cpu => "cpu",
            ProcCol::Enc => "enc",
            ProcCol::Dec => "dec",
            ProcCol::MemBw => "mem_bw",
            ProcCol::Host => "host_mem",
            ProcCol::Runtime => "runtime",
        }
    }

    pub fn from_key(k: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.key() == k)
    }

    /// What the setup screen says about it.
    pub fn describe(self) -> &'static str {
        match self {
            ProcCol::Pid => "process id",
            ProcCol::Gpu => "device index (all-GPUs list only)",
            ProcCol::Name => "command line + container (always shown)",
            ProcCol::User => "owning user (live only)",
            ProcCol::Kind => "compute / graphics / both",
            ProcCol::Mem => "GPU memory",
            ProcCol::SysMem => "GPU memory in system RAM (integrated GPUs, live)",
            ProcCol::Util => "GPU utilization",
            ProcCol::Cpu => "CPU, % of one core",
            ProcCol::Enc => "video encoder (live, when reported)",
            ProcCol::Dec => "video decoder (live, when reported)",
            ProcCol::MemBw => "memory-bandwidth share (live, when reported)",
            ProcCol::Host => "host RAM (live, when reported)",
            ProcCol::Runtime => "time since start (live only)",
        }
    }
}

/// The `chart_panels` spelling of a panel.
pub fn panel_key(p: ChartPanel) -> &'static str {
    match p {
        ChartPanel::UtilVram => "util_vram",
        ChartPanel::PowerTemp => "power_temp",
        ChartPanel::ClocksFan => "clocks_fan",
        ChartPanel::Engines => "engines",
    }
}

pub fn panel_from_key(k: &str) -> Option<ChartPanel> {
    ChartPanel::ALL.into_iter().find(|p| panel_key(*p) == k)
}

/// Columns and panels, each `(item, shown)` in display / cycle order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewLayout {
    pub cols: Vec<(ProcCol, bool)>,
    pub panels: Vec<(ChartPanel, bool)>,
}

impl Default for ViewLayout {
    fn default() -> Self {
        Self {
            cols: ProcCol::ALL.into_iter().map(|c| (c, true)).collect(),
            panels: ChartPanel::ALL.into_iter().map(|p| (p, true)).collect(),
        }
    }
}

/// Parse an ordered comma list of `names` into `(item, shown)`: listed = shown, in the
/// listed order; every unlisted item follows, hidden, in its default order (so the setup
/// screen can still turn it on). Unknown and repeated names are reported, never fatal.
fn parse_list<T: Copy + PartialEq>(
    text: &str,
    all: &[T],
    from_key: impl Fn(&str) -> Option<T>,
) -> (Vec<(T, bool)>, Vec<String>) {
    let mut out: Vec<(T, bool)> = Vec::new();
    let mut bad = Vec::new();
    for name in text.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        match from_key(name) {
            Some(t) if out.iter().any(|(o, _)| *o == t) => bad.push(format!("{name} (repeated)")),
            Some(t) => out.push((t, true)),
            None => bad.push(name.to_string()),
        }
    }
    for t in all {
        if !out.iter().any(|(o, _)| o == t) {
            out.push((*t, false));
        }
    }
    (out, bad)
}

/// `process_columns = "pid,mem,name,…"`. The name column is always shown: left out, it
/// returns at its default place, with a warning.
pub fn parse_columns(text: &str) -> (Vec<(ProcCol, bool)>, Vec<String>) {
    let (mut cols, mut warn) = parse_list(text, &ProcCol::ALL, ProcCol::from_key);
    if let Some(i) = cols.iter().position(|(c, _)| *c == ProcCol::Name) {
        if !cols[i].1 {
            cols.remove(i);
            let at = cols.iter().take_while(|(_, on)| *on).count().min(2);
            cols.insert(at, (ProcCol::Name, true));
            warn.push("name (always shown — added back)".into());
        }
    }
    (cols, warn)
}

/// `chart_panels = "util_vram,engines"`. Listing none shown is refused (`None`): `v`
/// must always have a panel to show.
pub fn parse_panels(text: &str) -> (Option<Vec<(ChartPanel, bool)>>, Vec<String>) {
    let (panels, warn) = parse_list(text, &ChartPanel::ALL, panel_from_key);
    let any = panels.iter().any(|(_, on)| *on);
    (any.then_some(panels), warn)
}

fn render_list<T: Copy>(items: &[(T, bool)], key: impl Fn(T) -> &'static str) -> String {
    items
        .iter()
        .filter(|(_, on)| *on)
        .map(|(t, _)| key(*t))
        .collect::<Vec<_>>()
        .join(",")
}

impl ViewLayout {
    pub fn columns_value(&self) -> String {
        render_list(&self.cols, ProcCol::key)
    }

    pub fn panels_value(&self) -> String {
        render_list(&self.panels, panel_key)
    }

    pub fn col_shown(&self, c: ProcCol) -> bool {
        self.cols.iter().any(|&(x, on)| x == c && on)
    }

    /// Display position of `c` (hidden columns still have one — it is never drawn).
    pub fn col_pos(&self, c: ProcCol) -> usize {
        self.cols
            .iter()
            .position(|&(x, _)| x == c)
            .unwrap_or(usize::MAX)
    }

    /// The shown panels, in cycle order (never empty).
    pub fn shown_panels(&self) -> Vec<ChartPanel> {
        let v: Vec<ChartPanel> = self
            .panels
            .iter()
            .filter(|(_, on)| *on)
            .map(|(p, _)| *p)
            .collect();
        if v.is_empty() {
            vec![ChartPanel::UtilVram]
        } else {
            v
        }
    }

    /// `v`: the shown panel after `cur` (the first shown one when `cur` is hidden).
    pub fn next_panel(&self, cur: ChartPanel) -> ChartPanel {
        let shown = self.shown_panels();
        match shown.iter().position(|p| *p == cur) {
            Some(i) => shown[(i + 1) % shown.len()],
            None => shown[0],
        }
    }

    /// `cur` if it is shown, else the first shown panel.
    pub fn valid_panel(&self, cur: ChartPanel) -> ChartPanel {
        let shown = self.shown_panels();
        if shown.contains(&cur) {
            cur
        } else {
            shown[0]
        }
    }

    /// 1-based place of `p` in the shown cycle, and the cycle's length ("2/3").
    pub fn panel_ordinal(&self, p: ChartPanel) -> (usize, usize) {
        let shown = self.shown_panels();
        (
            shown.iter().position(|x| *x == p).map_or(1, |i| i + 1),
            shown.len(),
        )
    }

    /// Rows of the setup screen: every column, then every panel.
    pub fn row_count(&self) -> usize {
        self.cols.len() + self.panels.len()
    }

    /// Space on row `i`: toggle it — except the name column (never hidden) and the last
    /// shown panel (one always stays). Returns why nothing changed, if nothing did.
    pub fn toggle(&mut self, i: usize) -> Option<&'static str> {
        if let Some((c, on)) = self.cols.get_mut(i) {
            if *c == ProcCol::Name {
                return Some("the name column is always shown");
            }
            *on = !*on;
            return None;
        }
        let shown = self.panels.iter().filter(|(_, on)| *on).count();
        let (_, on) = self.panels.get_mut(i - self.cols.len())?;
        if *on && shown == 1 {
            return Some("at least one chart panel stays on");
        }
        *on = !*on;
        None
    }

    /// `[` / `]` on row `i`: move it up/down within its own list. Returns the row the
    /// item now sits on.
    pub fn move_row(&mut self, i: usize, up: bool) -> usize {
        fn mv<T>(v: &mut [T], i: usize, up: bool) -> usize {
            match (up, i) {
                (true, 0) => 0,
                (true, i) => {
                    v.swap(i, i - 1);
                    i - 1
                }
                (false, i) if i + 1 >= v.len() => i,
                (false, i) => {
                    v.swap(i, i + 1);
                    i + 1
                }
            }
        }
        let nc = self.cols.len();
        if i < nc {
            mv(&mut self.cols, i, up)
        } else if i - nc < self.panels.len() {
            nc + mv(&mut self.panels, i - nc, up)
        } else {
            i
        }
    }
}

/// The open setup screen: its cursor, and the layout it started from (to tell whether
/// closing has anything to save).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupState {
    pub cursor: usize,
    pub opened_with: ViewLayout,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_parse_in_order_and_unlisted_follow_hidden() {
        let (cols, warn) = parse_columns("mem, name ,pid");
        assert!(warn.is_empty(), "{warn:?}");
        assert_eq!(
            &cols[..4],
            &[
                (ProcCol::Mem, true),
                (ProcCol::Name, true),
                (ProcCol::Pid, true),
                (ProcCol::Gpu, false)
            ]
        );
        assert_eq!(cols.len(), ProcCol::ALL.len());
        let l = ViewLayout {
            cols,
            ..Default::default()
        };
        assert_eq!(l.columns_value(), "mem,name,pid");
        assert!(l.col_pos(ProcCol::Mem) < l.col_pos(ProcCol::Pid));
        assert!(!l.col_shown(ProcCol::Util));
    }

    #[test]
    fn name_cannot_be_hidden_and_junk_is_reported() {
        let (cols, warn) = parse_columns("pid,mem,bogus,pid");
        assert!(cols.contains(&(ProcCol::Name, true)), "{cols:?}");
        assert_eq!(cols[2], (ProcCol::Name, true), "back at its default place");
        assert_eq!(warn.len(), 3, "{warn:?}");
        let mut l = ViewLayout::default();
        let name_row = l.col_pos(ProcCol::Name);
        assert!(l.toggle(name_row).is_some());
        assert!(l.col_shown(ProcCol::Name));
    }

    #[test]
    fn panels_keep_one_on_and_cycle_only_the_shown() {
        assert_eq!(parse_panels("nope").0, None, "none shown is refused");
        let (p, _) = parse_panels("engines,util_vram");
        let l = ViewLayout {
            panels: p.unwrap(),
            ..Default::default()
        };
        assert_eq!(l.panels_value(), "engines,util_vram");
        assert_eq!(l.next_panel(ChartPanel::Engines), ChartPanel::UtilVram);
        assert_eq!(l.next_panel(ChartPanel::UtilVram), ChartPanel::Engines);
        assert_eq!(l.next_panel(ChartPanel::PowerTemp), ChartPanel::Engines);
        assert_eq!(l.valid_panel(ChartPanel::ClocksFan), ChartPanel::Engines);
        assert_eq!(l.panel_ordinal(ChartPanel::UtilVram), (2, 2));

        let mut l = ViewLayout::default();
        let first_panel = l.cols.len();
        for k in 0..3 {
            assert_eq!(l.toggle(first_panel + k), None);
        }
        assert!(l.toggle(first_panel + 3).is_some(), "the last one stays");
        assert_eq!(l.shown_panels(), vec![ChartPanel::Engines]);
    }

    #[test]
    fn moving_rows_stays_within_each_list() {
        let mut l = ViewLayout::default();
        assert_eq!(l.move_row(0, true), 0, "top stays");
        assert_eq!(l.move_row(0, false), 1);
        assert_eq!(l.cols[1].0, ProcCol::Pid);
        let last_col = l.cols.len() - 1;
        assert_eq!(
            l.move_row(last_col, false),
            last_col,
            "never crosses into panels"
        );
        let first_panel = l.cols.len();
        assert_eq!(l.move_row(first_panel, true), first_panel, "nor back");
        assert_eq!(l.move_row(first_panel, false), first_panel + 1);
        assert_eq!(l.panels[1].0, ChartPanel::UtilVram);
        assert_eq!(l.move_row(999, true), 999);
    }
}
