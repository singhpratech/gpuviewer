//! `gpuviewer doctor --capture` on macOS ([`crate::os_capture`]): the three Apple fixture
//! kinds under `crates/core/tests/fixtures/ioreport/`, written from what THIS Mac's
//! interfaces answered — before this, only `examples/macos_probe.rs` (not shipped) could
//! produce the `channel|` form, and nothing produced `stat|` or the DVFS hex outside CI.
//!
//! The writers are pure (tested on every OS: what they write, `apple::parse` reads back
//! to the same values); [`live_files`] only extracts through the Tier B/C plumbing. A
//! source that did not answer still gets its file, holding a `# absent: …` line — a
//! capture that says "IOReport had no GPU channels here" is the finding, not a gap.

use super::parse::ChannelDesc;
use crate::os_capture::CaptureFile;

/// Fixture file names (the README's `<kind>-<chip>-<macos>` names are the committer's
/// rename; the reporter's machine does not know its fixture name).
pub const CHANNELS_FILE: &str = "ioreport/channels.txt";
pub const PERFSTATS_FILE: &str = "ioreport/perfstats.txt";
pub const DVFS_FILE: &str = "ioreport/voltage-states9.hex";

/// A field as one line can hold it: a control character (newline above all) would split
/// the line, so it becomes `?` — the only rewrite; everything else is verbatim.
fn field(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

/// `channel|<group>|<subgroup>|<name>|<unit>` per channel ([`super::parse::parse_channels`]).
pub fn channels_text(header: &str, channels: Option<&[ChannelDesc]>) -> String {
    let mut out = format!("# {header}\n# IOReport channel inventory (IOReportCopyAllChannels)\n");
    match channels {
        None => out.push_str("# absent: libIOReport or its enumeration symbols did not load\n"),
        Some([]) => out.push_str("# absent: IOReport enumerated no channels\n"),
        Some(chans) => {
            for c in chans {
                let c = ChannelDesc {
                    group: field(&c.group),
                    subgroup: field(&c.subgroup),
                    channel: field(&c.channel),
                    unit: field(&c.unit),
                };
                out.push_str(&c.to_line());
                out.push('\n');
            }
        }
    }
    out
}

/// `stat|<key>|<value>` per number ([`super::parse::parse_perf_stat_lines`]).
pub fn perfstats_text(header: &str, pairs: Option<&[(String, f64)]>) -> String {
    let mut out = format!(
        "# {header}\n# IOAccelerator PerformanceStatistics (numbers only; the value is the \
         last | field)\n"
    );
    match pairs {
        None => out.push_str(
            "# absent: no IOAccelerator entry publishes a PerformanceStatistics dictionary\n",
        ),
        Some(pairs) => {
            for (k, v) in pairs {
                out.push_str(&format!("stat|{}|{v}\n", field(k)));
            }
        }
    }
    out
}

/// The `voltage-states9` blob as hex, 8 bytes (one `(u32 freq, u32 voltage)` row) per
/// line ([`super::parse::parse_hex`]).
pub fn dvfs_hex_text(header: &str, raw: Option<&[u8]>) -> String {
    let mut out =
        format!("# {header}\n# pmgr voltage-states9: little-endian (u32 freq, u32 voltage) rows\n");
    match raw {
        None => out.push_str("# absent: no pmgr voltage-states9 property on this Mac\n"),
        Some(bytes) => {
            for row in bytes.chunks(8) {
                let hex: Vec<String> = row.iter().map(|b| format!("{b:02x}")).collect();
                out.push_str(&hex.join(" "));
                out.push('\n');
            }
        }
    }
    out
}

/// The three files, from whatever each source answered.
pub fn files_from(
    header: &str,
    channels: Option<&[ChannelDesc]>,
    stats: Option<&[(String, f64)]>,
    dvfs: Option<&[u8]>,
) -> Vec<CaptureFile> {
    vec![
        CaptureFile {
            path: CHANNELS_FILE.into(),
            contents: channels_text(header, channels),
        },
        CaptureFile {
            path: PERFSTATS_FILE.into(),
            contents: perfstats_text(header, stats),
        },
        CaptureFile {
            path: DVFS_FILE.into(),
            contents: dvfs_hex_text(header, dvfs),
        },
    ]
}

/// This Mac's answers (Tier B IOKit, Tier C IOReport), as fixture files.
#[cfg(all(feature = "apple", target_os = "macos"))]
pub fn live_files() -> Vec<CaptureFile> {
    let header = format!(
        "captured by gpuviewer {} doctor --capture",
        env!("CARGO_PKG_VERSION")
    );
    let channels = super::ioreport::all_channels();
    let stats = super::iokit::find_accelerator().and_then(|e| e.perf_stat_pairs());
    let dvfs = super::iokit::gpu_dvfs_raw();
    files_from(
        &header,
        channels.as_deref(),
        stats.as_deref(),
        dvfs.as_deref(),
    )
}
