//! The system PCI ID database (`gpuviewer_core::pci_ids`): `lookup` over hostile
//! `pci.ids` text, `device_name` reading it from a root dir, and the `doctor --capture`
//! `excerpt`. Input: 4 bytes = two `(vendor, device)` u16 pairs (LE, formatted as the
//! backends pass them: lowercase hex, no `0x`), one flag byte, then the database text.
//!
//! Invariants: never a panic; a name is non-empty, at most `MAX_NAME_LEN` bytes and
//! free of control characters (it is printed into terminals and pasted into reports);
//! upper-case ids answer like lower-case ones; and the excerpt resolves every wanted id
//! exactly as the whole database does (what `doctor --capture` promises a fixture).
#![no_main]
use std::sync::OnceLock;

use gpuviewer_core::pci_ids::{device_name, excerpt, lookup, MAX_NAME_LEN, PATHS};
use gpuviewer_fuzz::scratch;
use libfuzzer_sys::fuzz_target;

fn check_name(n: &Option<String>) {
    if let Some(n) = n {
        assert!(
            !n.is_empty() && n.len() <= MAX_NAME_LEN && !n.chars().any(char::is_control),
            "{n:?}"
        );
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() < 5 {
        return;
    }
    let hex = |i: usize| format!("{:04x}", u16::from_le_bytes([data[i], data[i + 1]]));
    let (vendor, device) = (hex(0), hex(2));
    let flags = data[4];
    let text = String::from_utf8_lossy(&data[5..]);

    // The ids from the input, plus the real ones the fixtures name (a seed's database
    // lists them, so the matching paths are reached from the first run).
    let pairs = [
        (vendor.as_str(), device.as_str()),
        ("8086", "a7a0"),
        ("1002", "744c"),
    ];
    for (v, d) in pairs {
        let n = lookup(&text, v, d);
        check_name(&n);
        assert_eq!(
            lookup(&text, &v.to_uppercase(), &d.to_uppercase()),
            n,
            "hex ids match case-insensitively"
        );
    }

    // doctor --capture: one or two vendors, each with its wanted devices.
    let first = vec![device.clone(), "a7a0".to_string()];
    let second = vec!["744c".to_string()];
    let mut wanted: Vec<(&str, &[String])> = vec![(vendor.as_str(), &first)];
    if flags & 2 != 0 && !vendor.eq_ignore_ascii_case("1002") {
        wanted.push(("1002", &second));
    }
    let cut = excerpt(&text, &wanted);
    assert!(
        cut.len() <= text.len() + 64 + wanted.len(),
        "an excerpt only drops lines"
    );
    for (v, devs) in &wanted {
        for d in devs.iter() {
            assert_eq!(
                lookup(&cut, v, d),
                lookup(&text, v, d),
                "the excerpt resolves {v}:{d} as the whole database does"
            );
        }
    }

    // The file path: the same text read from one of the three database locations.
    if flags & 1 != 0 {
        static ROOT: OnceLock<std::path::PathBuf> = OnceLock::new();
        let root = ROOT.get_or_init(|| scratch().join("pci-ids-root"));
        let rel = PATHS[usize::from(flags >> 2) % PATHS.len()];
        let db = root.join(rel);
        let _ = std::fs::remove_dir_all(root);
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, &data[5..]).unwrap();
        let n = device_name(root, &vendor, &device);
        check_name(&n);
        assert_eq!(n, lookup(&text, &vendor, &device), "file and text agree");
    }
});
