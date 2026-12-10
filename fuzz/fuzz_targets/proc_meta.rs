//! `/proc/<pid>/{cmdline,cgroup,status,stat,statm}`, `/proc/stat` btime and
//! `/etc/passwd`: every Linux process-metadata parser. A command line never carries a
//! NUL out; a container label is never empty (never a fabricated id).
#![no_main]
use gpuviewer_core::proc_meta::*;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Some(c) = parse_cmdline(data) {
        assert!(!c.contains('\0'), "NUL survived in {c:?}");
    }
    let text = String::from_utf8_lossy(data);
    if let Some(label) = parse_cgroup(&text) {
        assert!(!label.is_empty());
    }
    let _ = parse_status_uid(&text);
    let _ = parse_passwd(&text);
    let _ = parse_stat_starttime(&text);
    let _ = parse_stat_ppid(&text);
    let _ = parse_stat_ticks(&text);
    let _ = parse_statm_resident_pages(&text);
    let _ = parse_btime(&text);
});
