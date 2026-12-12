//! Device names from the system's PCI ID database (`pci.ids`, the world-readable file
//! `lspci` names devices from), for GPUs whose driver gives no marketing name — an Intel
//! iGPU reads `Raptor Lake-P [Iris Xe Graphics]` there instead of a bare `8086:a7a0`.
//!
//! Every path derives from a root-dir parameter (fixtures carry their own small file).
//! The database is a community-maintained NAME list, not a driver reading: a name found
//! here is shown with the `[vvvv:dddd]` id beside it, so the id a hardware report needs
//! is never replaced by the friendlier string.

use std::path::Path;

/// Where distributions install it: hwdata (Fedora, Arch, Ubuntu's symlink), then the
/// pciutils/Debian location, then the old flat one.
pub const PATHS: [&str; 3] = [
    "usr/share/hwdata/pci.ids",
    "usr/share/misc/pci.ids",
    "usr/share/pci.ids",
];

/// The device name `vendor:device` (lowercase hex, no `0x`) has in the first readable
/// database under `root`, or `None` when no database exists or it lists no such device.
pub fn device_name(root: &Path, vendor: &str, device: &str) -> Option<String> {
    PATHS
        .iter()
        .find_map(|p| std::fs::read(root.join(p)).ok())
        .and_then(|bytes| lookup(&String::from_utf8_lossy(&bytes), vendor, device))
}

/// Find `device` under `vendor` in pci.ids text. The format: a vendor line is
/// `vvvv  Name` at column 0, its devices are `\tdddd  Name`, subsystems `\t\t…`;
/// comments start with `#`, and the class section (`C xx  …`) ends the vendor list.
/// Matching is case-insensitive on the hex ids; a malformed line is skipped, never
/// guessed at.
pub fn lookup(text: &str, vendor: &str, device: &str) -> Option<String> {
    let mut in_vendor = false;
    for line in text.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('\t') {
            if !in_vendor || rest.starts_with('\t') {
                continue;
            }
            let Some((id, name)) = split_entry(rest) else {
                continue;
            };
            if id.eq_ignore_ascii_case(device) {
                return Some(name.to_string()).filter(|n| !n.is_empty());
            }
            continue;
        }
        if line.starts_with("C ") {
            return None; // the class section: no more vendors
        }
        // A new vendor line: leaving the matched vendor means the device is not listed.
        if in_vendor {
            return None;
        }
        in_vendor = split_entry(line).is_some_and(|(id, _)| id.eq_ignore_ascii_case(vendor));
    }
    None
}

/// The lines of `ids` that [`lookup`] reads for the `wanted` `(vendor, devices)` pairs:
/// each wanted vendor's FIRST block (its vendor line, then its device lines whose id is
/// wanted, case-insensitive), up to the class section — never subsystem lines, other
/// vendors or other boards. `doctor --capture` writes this excerpt (the whole file is
/// ~1.4 MiB) so a fixture resolves every captured id exactly as the machine did:
/// `lookup(&excerpt(..), v, d) == lookup(ids, v, d)` for every wanted pair (the
/// `pci_ids` cargo-fuzz target holds it to that). Lines are classified by `lookup`'s own
/// rules (`split_entry`), never re-parsed another way.
pub fn excerpt(ids: &str, wanted: &[(&str, &[String])]) -> String {
    let mut out = String::from("# pci.ids excerpt (gpuviewer doctor --capture)\n");
    // The devices wanted under the vendor block being read, if it is a wanted one.
    let mut devices: Option<&[String]> = None;
    let mut seen: Vec<usize> = Vec::new();
    for line in ids.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('\t') {
            let Some(devs) = devices else {
                continue;
            };
            if rest.starts_with('\t') {
                continue;
            }
            if split_entry(rest)
                .is_some_and(|(id, _)| devs.iter().any(|d| id.eq_ignore_ascii_case(d)))
            {
                out.push_str(line);
                out.push('\n');
            }
            continue;
        }
        if line.starts_with("C ") {
            break; // `lookup` reads no vendor past the class section
        }
        // `lookup` reads only a vendor's first block: a repeated one is never consulted.
        devices = split_entry(line)
            .and_then(|(id, _)| {
                wanted
                    .iter()
                    .position(|(v, d)| !d.is_empty() && v.eq_ignore_ascii_case(id))
            })
            .filter(|i| !seen.contains(i))
            .map(|i| {
                seen.push(i);
                wanted[i].1
            });
        if devices.is_some() {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The longest name accepted (the longest real `pci.ids` device name is well under 100
/// bytes); anything longer is a corrupt or hostile file, printed into terminals and
/// reports — refused, and the caller keeps the PCI-id form.
pub const MAX_NAME_LEN: usize = 120;

/// `"a7a0  Raptor Lake-P"` → `("a7a0", "Raptor Lake-P")`: a 4-hex-digit id, then
/// whitespace, then the (trimmed, printable- and length-checked) name.
fn split_entry(s: &str) -> Option<(&str, &str)> {
    let id = s.get(..4)?;
    if !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rest = s.get(4..)?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    let name = rest.trim();
    // A control character in a "name" is a corrupt or hostile file, not a device name.
    (name.len() <= MAX_NAME_LEN && !name.chars().any(char::is_control)).then_some((id, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DB: &str = "\
# comment
10de  NVIDIA Corporation
\t2684  AD102 [GeForce RTX 4090]
8086  Intel Corporation
\t56a0  DG2 [Arc A770]
\ta7a0  Raptor Lake-P [Iris Xe Graphics]
\t\t1043 1e5f  subsystem decoy
\ta7a1  decoy after
1002  Advanced Micro Devices, Inc. [AMD/ATI]
\t744c  Navi 31 [Radeon RX 7900 XT/7900 XTX/7900 GRE/7900M]
C 03  Display controller
\t00  VGA compatible controller
";

    #[test]
    fn finds_the_device_under_its_own_vendor_only() {
        assert_eq!(
            lookup(DB, "8086", "a7a0").as_deref(),
            Some("Raptor Lake-P [Iris Xe Graphics]")
        );
        assert_eq!(
            lookup(DB, "8086", "A7A0").as_deref(),
            Some("Raptor Lake-P [Iris Xe Graphics]")
        );
        assert_eq!(
            lookup(DB, "1002", "744c").as_deref(),
            Some("Navi 31 [Radeon RX 7900 XT/7900 XTX/7900 GRE/7900M]")
        );
        // A device id of ANOTHER vendor never matches; subsystem lines are not devices.
        assert_eq!(lookup(DB, "10de", "a7a0"), None);
        assert_eq!(lookup(DB, "8086", "1043"), None);
        assert_eq!(lookup(DB, "8086", "ffff"), None);
        // The class section's "00" lines are not devices of the last vendor.
        assert_eq!(lookup(DB, "1002", "00"), None);
        assert_eq!(lookup("", "8086", "a7a0"), None);
    }

    /// Hostile input: never panics, never returns a name with control characters.
    #[test]
    fn hostile_text_never_panics_or_leaks_controls() {
        let evil = "8086  x\n\ta7a0  evil\u{1b}[2Jname\n\ta7\n\t\u{00e9}\u{00e9}\u{00e9}\u{00e9}  y\n\ta7a1  ok\n";
        assert_eq!(lookup(evil, "8086", "a7a0"), None);
        assert_eq!(
            lookup(evil, "8086", "a7a1").as_deref(),
            Some("ok"),
            "a malformed line is skipped, not the end of the vendor"
        );
        let mut rng = crate::fuzz::Rng::new(0x9c1d5);
        for _ in 0..2_000 {
            let len = rng.below(200) as usize;
            let s: String = (0..len)
                .map(|_| *rng.pick(&['8', '0', '6', '\t', ' ', '\n', '\u{1b}', 'é']))
                .collect();
            if let Some(n) = lookup(&s, "8086", "8086") {
                assert!(!n.chars().any(char::is_control), "{n:?}");
            }
            let _ = lookup(&rng.text(300), "8086", "a7a0");
        }
    }

    /// `doctor --capture` promises the excerpt resolves "exactly as this machine did":
    /// for every captured id, `lookup` over the excerpt must answer what it answers over
    /// the whole database. The first `excerpt` classified lines its own way (split on a
    /// space, every block of a vendor, past the class section), so a database with a tab
    /// after the id, a repeated vendor block or a vendor after `C` lines named the board
    /// in the fixture and not on the machine (or the other way round) — found by the
    /// `pci_ids` cargo-fuzz target's equivalence check.
    #[test]
    fn an_excerpt_resolves_every_captured_id_as_the_whole_database_does() {
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let cases: [(&str, &str, &str); 6] = [
            (DB, "8086", "a7a0"),
            // A tab between id and name is a device line to `lookup`.
            ("8086\tIntel\n\ta7a0\tRaptor Lake-P\n", "8086", "a7a0"),
            ("8086  Intel\n\ta7a0\tRaptor Lake-P\n", "8086", "a7a0"),
            // A repeated vendor block: `lookup` reads only the first one.
            (
                "8086  Intel\n\t0007  x\n1234  Other\n\t9999  y\n8086  Intel again\n\ta7a0  late\n",
                "8086",
                "a7a0",
            ),
            // A vendor line after the class section is never read by `lookup`.
            (
                "1002  AMD\nC 03  Display\n\t00  VGA\n8086  Intel\n\ta7a0  after classes\n",
                "8086",
                "a7a0",
            ),
            // A vendor line `lookup` refuses (control character in its name) is no vendor.
            ("8086  Int\u{7}el\n\ta7a0  hidden\n", "8086", "a7a0"),
        ];
        for (db, v, d) in cases {
            let want = ids(&[d]);
            let cut = excerpt(db, &[(v, &want)]);
            assert_eq!(lookup(&cut, v, d), lookup(db, v, d), "{db:?} → {cut:?}");
        }
        // Both vendors at once, decoys under each other's id.
        let (intel, amd) = (ids(&["A7A0"]), ids(&["744c"]));
        let cut = excerpt(DB, &[("8086", &intel), ("1002", &amd)]);
        assert_eq!(lookup(&cut, "8086", "a7a0"), lookup(DB, "8086", "a7a0"));
        assert_eq!(lookup(&cut, "1002", "744c"), lookup(DB, "1002", "744c"));
        for gone in ["subsystem", "decoy after", "NVIDIA", "Arc", "VGA"] {
            assert!(!cut.contains(gone), "{gone}: {cut}");
        }
    }

    #[test]
    fn reads_the_first_database_under_the_root() {
        let dir = std::env::temp_dir().join(format!("gpv-pciids-{}", std::process::id()));
        let misc = dir.join("usr/share/misc");
        std::fs::create_dir_all(&misc).unwrap();
        assert_eq!(device_name(&dir, "8086", "a7a0"), None, "no database");
        std::fs::write(misc.join("pci.ids"), DB).unwrap();
        assert_eq!(
            device_name(&dir, "8086", "a7a0").as_deref(),
            Some("Raptor Lake-P [Iris Xe Graphics]")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
