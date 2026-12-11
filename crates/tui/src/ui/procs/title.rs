//! The process pane's title: what the list shows (filter, all GPUs, tree, marks, sort,
//! hidden columns), fitted to the pane's width.

use super::*;

/// " ▸ processes · filter "py" · hides 3 · all GPUs · tree · 2 marked · mem↓ · +9 cols
/// hidden (z widens) " — fitted to the pane: at 80 columns the title used to run past
/// the border and lose every state word (the filter being typed, tree, all GPUs), so the
/// parts go in PRIORITY order and the least important shortens, then drops, first (see
/// `clip::fit_parts`). The filter — typed or active — is never dropped: a filtered list
/// that does not say so reads as the whole list. `sort_shown` = the sorted column is on
/// screen; when it is not the title says so instead of ordering rows by an invisible
/// value without a word.
pub(super) fn proc_title(v: &ProcView, mark: &str, fit: &PaneFit) -> String {
    use crate::ui::clip::{fit_parts, Part};
    let mut parts = vec![Part(vec![
        format!("{mark}processes"),
        format!("{mark}procs"),
    ])];
    let f = &v.filter;
    if v.filter_editing && v.filter_fresh {
        // The old needle is selected: say that typing replaces it.
        parts.push(Part(vec![
            format!("/[{f}]▏ typing replaces · → keeps"),
            format!("/[{f}]▏"),
        ]));
    } else if v.filter_editing {
        parts.push(Part(vec![format!("/{f}▏")]));
    } else if !f.is_empty() {
        parts.push(Part(vec![format!("filter \"{f}\""), format!("/{f}")]));
    }
    // How many rows the filter hides: its own part, right after the filter, so it is
    // the last thing dropped — after every other state word.
    if (v.filter_editing || !f.is_empty()) && fit.filtered > 0 {
        parts.push(Part::droppable([format!("hides {}", fit.filtered)]));
    }
    if v.all_gpus {
        parts.push(Part::droppable(["all GPUs".to_string()]));
    }
    if v.tree {
        parts.push(Part::droppable(["tree".to_string()]));
    }
    if !v.marks.is_empty() {
        let n = v.marks.len();
        parts.push(Part::droppable([format!("{n} marked"), format!("{n}●")]));
    }
    let sort = v.sort.label(v.reverse);
    parts.push(Part::droppable(if fit.sort_shown {
        vec![sort]
    } else {
        vec![
            format!("{sort} (column off-screen · S)"),
            format!("{sort} (off-screen)"),
        ]
    }));
    // Enabled columns the width dropped: counted, with the way to get them back.
    let n = fit.hidden;
    if n > 0 {
        let s = if n == 1 { "" } else { "s" };
        let how = if v.maximized {
            "widen the terminal"
        } else {
            "z widens"
        };
        parts.push(Part::droppable([
            format!("+{n} col{s} hidden ({how})"),
            format!("+{n} col{s} ({})", if v.maximized { "widen" } else { "z" }),
            format!("+{n} col{s}"),
        ]));
    } else if v.maximized {
        parts.push(Part::droppable(["full width (z)".to_string()]));
    }
    format!(" {} ", fit_parts(&parts, " · ", fit.title_w))
}

/// What the title says about the columns at this pane width.
pub(super) struct PaneFit {
    /// The active sort's column is on screen.
    pub(super) sort_shown: bool,
    /// Enabled columns that did not fit (the gpu column, when the rows carry it as a
    /// tag instead, is not hidden — see [`gpu_tagged`]).
    pub(super) hidden: usize,
    /// Rows the filter hides.
    pub(super) filtered: usize,
    /// Columns the title text may take (the pane minus borders and padding).
    pub(super) title_w: usize,
}

pub(super) fn pane_fit(app: &App, rows: &ProcRows, pane_w: u16, replay: bool) -> PaneFit {
    let (chosen, hidden) = fit_layout(
        pane_w.saturating_sub(2),
        &table_columns(&rows.live, app.procs.all_gpus, replay),
        &app.layout,
    );
    let tagged = gpu_tagged(app.procs.all_gpus, &chosen);
    PaneFit {
        sort_shown: sort_col(app.procs.sort).is_none_or(|c| chosen.iter().any(|&(x, _)| x == c)),
        hidden: hidden
            .iter()
            .filter(|&&c| !(tagged && c == Col::Gpu))
            .count(),
        filtered: rows.filtered_out,
        title_w: pane_w.saturating_sub(4) as usize,
    }
}

/// Whether the rows carry their GPU as a name tag ("[1] python"): the all-GPUs list at
/// a width that dropped the gpu column. Rows from several GPUs with nothing saying which
/// is which once read as one GPU's list (checklist 1.1).
pub(super) fn gpu_tagged(all_gpus: bool, cols: &[(Col, u16)]) -> bool {
    all_gpus && !cols.iter().any(|&(c, _)| c == Col::Gpu)
}
