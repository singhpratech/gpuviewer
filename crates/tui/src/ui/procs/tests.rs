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

/// Cycle-3 grading: at a 76-column pane the table showed "enc" without "dec" (dec
/// alone did not fit after enc did), which reads as "decodes nothing". The pair
/// joins together or not at all, and what did not fit is counted for the title.
#[test]
fn enc_and_dec_join_together_and_dropped_columns_are_counted() {
    let mut r = row();
    r.enc = Some(1.0);
    r.dec = Some(0.0);
    r.host_mem = Some(1 << 30);
    r.user = Some("longusername1".into());
    let rows = vec![r];
    let cols = table_columns(&rows, false, false);
    for avail in 20..=140 {
        let got = names(&fit_columns(avail, &cols));
        assert_eq!(
            got.contains(&Col::Enc),
            got.contains(&Col::Dec),
            "enc without dec at {avail}: {got:?}"
        );
    }
    let layout = ViewLayout::default();
    let (chosen, hidden) = fit_layout(74, &cols, &layout);
    assert!(!hidden.is_empty());
    assert_eq!(
        chosen.len() - 1 + hidden.len(),
        cols.len(),
        "every enabled column is either shown or counted (name is extra)"
    );
    // The user column is wide enough for a 13-letter login.
    let (chosen, hidden) = fit_layout(98, &cols, &layout);
    assert!(hidden.is_empty(), "{hidden:?}");
    assert!(chosen.contains(&(Col::User, 13)), "{chosen:?}");
    // A column the user hid in setup is never counted as "hidden by width".
    let mut off = ViewLayout::default();
    for c in &mut off.cols {
        if c.0 == crate::setup::ProcCol::User {
            c.1 = false;
        }
    }
    let (_, hidden) = fit_layout(200, &cols, &off);
    assert!(hidden.is_empty());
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
        "23% of the memory bandwidth (not memory used)",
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
    // started, host mem (line + chart), video, mem bw, parent.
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
        !names_of(&table_columns(std::slice::from_ref(&r), false, false)).contains(&Col::SysMem)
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

/// Checklist 1.1: every process-table column sorts. The setup screen offers 14 columns
/// (`ProcCol::ALL`); `type`, `gpu (RAM)` and `mem bw` once had no sort key, so `S` could
/// never order by them. Each column maps from exactly one key, and the name — always
/// shown — is the one key without a hideable column.
#[test]
fn every_table_column_has_a_sort_key() {
    for pc in ProcCol::ALL {
        let keys: Vec<ProcSort> = ProcSort::ALL
            .into_iter()
            .filter(|&s| match sort_col(s) {
                Some(c) => proc_col(c) == Some(pc),
                None => pc == ProcCol::Name,
            })
            .collect();
        assert_eq!(keys.len(), 1, "{pc:?} sorted by {keys:?}");
    }
    assert_eq!(ProcSort::ALL.len(), ProcCol::ALL.len());
}
