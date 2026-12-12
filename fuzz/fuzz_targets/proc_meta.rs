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
    // Must-not-survive: whatever junk surrounds them, these credential shapes never
    // reach the output (positional secret name, wandb login, JWT, vendor prefixes).
    for (shape, secret) in [
        (&b"\0aws_secret_access_key\0ZZSECRETZZ\0"[..], "ZZSECRETZZ"),
        (b"\0--hf-token=ZZSECRETZZ\0", "ZZSECRETZZ"),
        (b"\0sk_live_ZZSECRETZZabcdefgh\0", "ZZSECRETZZ"),
        (
            b"\0eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ1ZZSECRETZZ.c2lnbmF0dXJl\0",
            "ZZSECRETZZ",
        ),
    ] {
        // The input itself may spell the marker (libFuzzer learns it from the compare):
        // then it is data, not the secret under test.
        if data.windows(secret.len()).any(|w| w == secret.as_bytes()) {
            continue;
        }
        // A program word first: argv0 is a program name, never a secret's name.
        let mut raw = b"prog\0".to_vec();
        raw.extend_from_slice(data);
        raw.extend_from_slice(shape);
        if let Some(c) = parse_cmdline(&raw) {
            // A cap can cut the line before the secret; a SURVIVING secret is a leak.
            assert!(!c.contains(secret), "secret survived in {c:?}");
        }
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
