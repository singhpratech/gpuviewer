//! The doctor's readers of OS text (`gpuviewer_tui::doctor_parse`): os-release's
//! `PRETTY_NAME`, macOS's SystemVersion.plist, Windows' `reg query` of the CurrentVersion
//! key, and the D-Bus `NameHasOwner` answer. Never a panic (byte slicing across a
//! multi-byte char is the risk), and whatever comes back is bounded, printable text — a
//! hardware report pastes it verbatim.
#![no_main]

use libfuzzer_sys::fuzz_target;

use gpuviewer_tui::doctor_parse::{
    macos_version, os_release_pretty, parse_name_has_owner, windows_version,
};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Some(v) = os_release_pretty(&text) {
        assert!(
            !v.is_empty() && v.len() <= 80 && !v.chars().any(char::is_control),
            "{v:?}"
        );
    }
    if let Some(v) = windows_version(&text) {
        assert!(
            v.len() <= 220 && v.is_ascii() && !v.chars().any(|c| c.is_control()),
            "{v:?}"
        );
        assert!(v.contains("(build "), "{v:?}");
    }
    if let Some(v) = macos_version(&text) {
        assert!(
            v.starts_with("macOS ")
                && v.len() <= 90
                && v.is_ascii()
                && !v.chars().any(|c| c.is_control()),
            "{v:?}"
        );
    }
    let _ = parse_name_has_owner(&text);
});
