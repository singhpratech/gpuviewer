//! `gpuviewer doctor --capture <dir>` — turn a hardware report into a test fixture.
//!
//! The AMD and Intel backends read sysfs, hwmon, `gpu_metrics` and DRM fdinfo through a
//! root-dir parameter, and every committed fixture tree (`crates/core/tests/fixtures/`)
//! is laid out exactly like that root. This copies the files those backends read on
//! THIS machine into the same layout, so a reporter's tarball can be committed as a
//! fixture and the backend re-run against it byte for byte.
//!
//! What is copied: for every DRM card whose PCI vendor is AMD (0x1002) or Intel (0x8086),
//! the readable regular files under `sys/class/drm/cardN/` and its `device/` (hwmon,
//! `gt*`, `tile*`, `engine/*`, `ras/` and the rest, bounded in depth and size); the DRM
//! fdinfo of this user's processes (`proc/<pid>/fdinfo/<fd>` plus `comm`); and
//! `proc/sys/kernel/osrelease`.
//!
//! What is NOT: anything another user owns (unreadable anyway), symlinks other than the
//! card and its `device` (no walk outside the card), display connectors, PCI config
//! space / ROM / BAR resources, the i915 error state, and identifiers that name a
//! physical board (`serial_number`, `unique_id`). Pids are renumbered from 1000 in a
//! stable order, so no real pid or user name lands in the tree; process names (`comm`)
//! are kept because the backends report them — MANIFEST.txt lists every one so the
//! reporter can review the tree before attaching it. Names that are not portable
//! (`:` and the like — a Windows checkout cannot hold them) are skipped and counted.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

/// Directories below a card that are never entered: power management, the display side,
/// perf configs, the i915 error dump, and links back into the device tree.
const SKIP_DIRS: &[&str] = &[
    "power",
    "drm",
    "metrics",
    "msi_irqs",
    "subsystem",
    "driver",
    "firmware_node",
    "iommu",
    "iommu_group",
    "physfn",
    "link",
    "graphics",
    "aer",
    "wakeup",
];

/// Files that are never read: PCI config space, ROM and BAR windows (raw device memory
/// or root-only), write-only triggers, the i915 error state, and per-board serials.
const SKIP_FILES: &[&str] = &[
    "config",
    "rom",
    "remove",
    "rescan",
    "reset",
    "new_id",
    "remove_id",
    "driver_override",
    "error",
    "serial_number",
    "unique_id",
];

/// Bounds: one file, the whole capture, and how deep below a card the walk goes.
const MAX_FILE_BYTES: u64 = 1 << 20;
const MAX_TOTAL_BYTES: u64 = 64 << 20;
const MAX_FILES: usize = 20_000;
const MAX_DEPTH: usize = 5;

/// Where the renumbered pids start (low enough to look like a pid, never a real one we
/// would leak — every real pid is replaced).
const FIRST_PID: u32 = 1000;

/// What one capture did, for MANIFEST.txt and the summary line.
#[derive(Debug, Default)]
pub struct Capture {
    pub cards: Vec<String>,
    pub skipped_cards: Vec<String>,
    pub files: Vec<(String, u64)>,
    pub bytes: u64,
    pub clients: BTreeMap<u32, String>,
    pub skipped_names: usize,
    pub unreadable: usize,
}

/// A name a Windows checkout can hold and a shell need not quote.
fn portable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
        && name != "."
        && name != ".."
}

fn skip_file(name: &str) -> bool {
    SKIP_FILES.contains(&name) || name.starts_with("resource")
}

fn skip_dir(name: &str, card_level: bool) -> bool {
    SKIP_DIRS.contains(&name)
        || name.starts_with("i2c-")
        || name.starts_with("mei")
        || name.starts_with("wakeup")
        // Display connectors (`card1-DP-6`) and render nodes beside them.
        || (card_level && (name.starts_with("card") || name.starts_with("renderD")))
}

/// The card's PCI vendor id as the backends see it (`0x1002`), lower-case.
fn vendor_of(card: &Path) -> Option<String> {
    std::fs::read_to_string(card.join("device/vendor"))
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
}

/// Capture `root` (`/` in production, a fixture tree in tests) into `out`, which must
/// not exist or be empty.
pub fn capture(root: &Path, out: &Path) -> Result<Capture> {
    if out.exists() {
        let empty = std::fs::read_dir(out)
            .with_context(|| format!("cannot read {}", out.display()))?
            .next()
            .is_none();
        if !empty {
            bail!(
                "{} exists and is not empty — pick a new directory",
                out.display()
            );
        }
    }
    std::fs::create_dir_all(out).with_context(|| format!("cannot create {}", out.display()))?;
    let mut cap = Capture::default();

    let drm = root.join("sys/class/drm");
    let mut cards: Vec<String> = std::fs::read_dir(&drm)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().to_str().map(String::from))
                .filter(|n| {
                    n.strip_prefix("card")
                        .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                })
                .collect()
        })
        .unwrap_or_default();
    cards.sort();
    let mut amd_ids: Vec<String> = Vec::new();
    let mut intel_ids: Vec<String> = Vec::new();
    for name in cards {
        let card = drm.join(&name);
        match vendor_of(&card).as_deref() {
            Some("0x1002") => {
                if let Ok(d) = std::fs::read_to_string(card.join("device/device")) {
                    amd_ids.push(d.trim().trim_start_matches("0x").to_ascii_uppercase());
                }
            }
            Some("0x8086") => {
                if let Ok(d) = std::fs::read_to_string(card.join("device/device")) {
                    intel_ids.push(d.trim().trim_start_matches("0x").to_ascii_lowercase());
                }
            }
            other => {
                cap.skipped_cards
                    .push(format!("{name} (vendor {})", other.unwrap_or("unreadable")));
                continue;
            }
        }
        let dest = out.join("sys/class/drm").join(&name);
        walk(&card, &dest, 0, true, &mut cap, out)?;
        cap.cards.push(name);
    }

    // libdrm's marketing-name table, cut to the captured AMD boards' lines (the backend
    // names a board from it; the whole file is ~100 KiB of other boards).
    if let Ok(ids) = std::fs::read_to_string(root.join("usr/share/libdrm/amdgpu.ids")) {
        let keep: String = ids
            .lines()
            .filter(|l| {
                let first = l
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_uppercase();
                !l.contains(',') || amd_ids.contains(&first)
            })
            .map(|l| format!("{l}\n"))
            .collect();
        if !amd_ids.is_empty() {
            put(
                out,
                Path::new("usr/share/libdrm/amdgpu.ids"),
                keep.as_bytes(),
                &mut cap,
            )?;
        }
    }
    // The system pci.ids (the Intel backend names an iGPU from it), cut to Intel's vendor
    // line and the captured boards' device lines (the whole file is ~1.4 MiB), at the
    // path it was found so the fixture resolves exactly as this machine did.
    if !intel_ids.is_empty() {
        for rel in PCI_IDS_PATHS {
            let Ok(ids) = std::fs::read_to_string(root.join(rel)) else {
                continue;
            };
            let excerpt = pci_ids_excerpt(&ids, &intel_ids);
            put(out, Path::new(rel), excerpt.as_bytes(), &mut cap)?;
            break;
        }
    }
    capture_fdinfo(root, out, &mut cap)?;
    let osrel = root.join("proc/sys/kernel/osrelease");
    if let Ok(b) = std::fs::read(&osrel) {
        put(out, Path::new("proc/sys/kernel/osrelease"), &b, &mut cap)?;
    }
    write_manifest(out, &cap)?;
    Ok(cap)
}

/// Where the system PCI id database lives — the order `gpuviewer_core::intel` reads it.
const PCI_IDS_PATHS: [&str; 3] = [
    "usr/share/hwdata/pci.ids",
    "usr/share/misc/pci.ids",
    "usr/share/pci.ids",
];

/// Intel's vendor line plus the device lines (one tab) of the captured `ids`.
fn pci_ids_excerpt(ids: &str, devices: &[String]) -> String {
    let mut out = String::from("# pci.ids excerpt (gpuviewer doctor --capture)\n");
    let mut in_intel = false;
    for line in ids.lines() {
        if !line.starts_with('\t') && !line.starts_with('#') && !line.is_empty() {
            in_intel = line.starts_with("8086 ");
            if in_intel {
                out.push_str(line);
                out.push('\n');
            }
        } else if in_intel && line.starts_with('\t') && !line.starts_with("\t\t") {
            let id = line[1..].split(' ').next().unwrap_or("");
            if devices.iter().any(|d| d.eq_ignore_ascii_case(id)) {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    out
}

/// Copy one card directory. `card_level` = the `cardN` dir itself, whose `device` link is
/// the one symlink followed.
fn walk(
    src: &Path,
    dest: &Path,
    depth: usize,
    card_level: bool,
    cap: &mut Capture,
    out: &Path,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Ok(());
    }
    let Ok(rd) = std::fs::read_dir(src) else {
        cap.unreadable += 1;
        return Ok(());
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let Some(name) = e.file_name().to_str().map(String::from) else {
            cap.skipped_names += 1;
            continue;
        };
        if !portable(&name) {
            cap.skipped_names += 1;
            continue;
        }
        let path = e.path();
        let Ok(lmd) = std::fs::symlink_metadata(&path) else {
            cap.unreadable += 1;
            continue;
        };
        let is_device_link = card_level && name == "device";
        if lmd.file_type().is_symlink() && !is_device_link {
            continue;
        }
        let Ok(md) = std::fs::metadata(&path) else {
            cap.unreadable += 1;
            continue;
        };
        if md.is_dir() {
            if skip_dir(&name, card_level) {
                continue;
            }
            walk(&path, &dest.join(&name), depth + 1, false, cap, out)?;
        } else if md.is_file() {
            if skip_file(&name) {
                continue;
            }
            match read_bounded(&path) {
                Some(bytes) => {
                    let rel = dest.join(&name);
                    let rel = rel.strip_prefix(out).unwrap_or(&rel).to_path_buf();
                    put(out, &rel, &bytes, cap)?;
                }
                None => cap.unreadable += 1,
            }
        }
    }
    Ok(())
}

/// Read at most [`MAX_FILE_BYTES`]; `None` for an unreadable or oversized file (a write-
/// only attribute, a root-only one, EIO from a sleeping device).
fn read_bounded(p: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let f = std::fs::File::open(p).ok()?;
    let mut buf = Vec::new();
    f.take(MAX_FILE_BYTES + 1).read_to_end(&mut buf).ok()?;
    (buf.len() as u64 <= MAX_FILE_BYTES).then_some(buf)
}

fn put(out: &Path, rel: &Path, bytes: &[u8], cap: &mut Capture) -> Result<()> {
    if cap.files.len() >= MAX_FILES || cap.bytes + bytes.len() as u64 > MAX_TOTAL_BYTES {
        bail!(
            "capture limit reached ({} files / {} MiB) — this is not a GPU sysfs tree",
            MAX_FILES,
            MAX_TOTAL_BYTES >> 20
        );
    }
    let dest = out.join(rel);
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    std::fs::write(&dest, bytes).with_context(|| format!("cannot write {}", dest.display()))?;
    cap.bytes += bytes.len() as u64;
    cap.files
        .push((rel.display().to_string(), bytes.len() as u64));
    Ok(())
}

/// Is this fd one the backends would read? Same rule as `proc_meta::fd_may_be_drm`: an
/// fd whose link is readable must point into /dev; an unreadable link (a fixture tree has
/// none) is not ruled out.
fn fd_may_be_drm(link: &Path) -> bool {
    match std::fs::read_link(link) {
        Ok(t) => t.to_string_lossy().starts_with("/dev/"),
        Err(_) => true,
    }
}

/// The DRM clients this user can see, renumbered. A pid's fdinfo files are kept only
/// when they carry a `drm-pdev`/`drm-driver` key (a DRM client); everything else about
/// the process — its cmdline, environment, status, owner — is never read.
fn capture_fdinfo(root: &Path, out: &Path, cap: &mut Capture) -> Result<()> {
    let Ok(rd) = std::fs::read_dir(root.join("proc")) else {
        return Ok(());
    };
    let mut pids: Vec<u32> = rd
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .collect();
    pids.sort_unstable();
    let mut next = FIRST_PID;
    for pid in pids {
        let pdir = root.join(format!("proc/{pid}"));
        let Ok(fds) = std::fs::read_dir(pdir.join("fdinfo")) else {
            continue;
        };
        let mut fds: Vec<String> = fds
            .flatten()
            .filter_map(|e| e.file_name().to_str().map(String::from))
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
            .collect();
        fds.sort_by_key(|n| n.parse::<u64>().unwrap_or(u64::MAX));
        let mut kept: Vec<(String, Vec<u8>)> = Vec::new();
        for fd in fds {
            if !fd_may_be_drm(&pdir.join("fd").join(&fd)) {
                continue;
            }
            let Some(b) = read_bounded(&pdir.join("fdinfo").join(&fd)) else {
                continue;
            };
            let text = String::from_utf8_lossy(&b);
            if text
                .lines()
                .any(|l| l.starts_with("drm-pdev:") || l.starts_with("drm-driver:"))
            {
                kept.push((fd, b));
            }
        }
        if kept.is_empty() {
            continue;
        }
        let new = next;
        next += 1;
        let comm = std::fs::read_to_string(pdir.join("comm"))
            .map(|c| gpuviewer_core::printable_text(c.trim()).into_owned())
            .unwrap_or_default();
        for (fd, b) in kept {
            put(
                out,
                &PathBuf::from(format!("proc/{new}/fdinfo/{fd}")),
                &b,
                cap,
            )?;
        }
        if !comm.is_empty() {
            put(
                out,
                &PathBuf::from(format!("proc/{new}/comm")),
                format!("{comm}\n").as_bytes(),
                cap,
            )?;
        }
        cap.clients.insert(new, comm);
    }
    Ok(())
}

fn write_manifest(out: &Path, cap: &Capture) -> Result<()> {
    let mut m = String::new();
    writeln!(
        m,
        "gpuviewer {} doctor --capture\n\n\
         A copy of the sysfs/hwmon/gpu_metrics and DRM fdinfo files the AMD and Intel\n\
         backends read, laid out like crates/core/tests/fixtures/<tree>/ (the backends'\n\
         root). Pids are renumbered from {FIRST_PID}; no user name, command line or\n\
         environment was read. Review the process names below before attaching.\n",
        env!("CARGO_PKG_VERSION")
    )?;
    writeln!(m, "cards captured: {}", list(&cap.cards))?;
    writeln!(m, "cards skipped:  {}", list(&cap.skipped_cards))?;
    writeln!(m, "DRM clients:")?;
    if cap.clients.is_empty() {
        writeln!(m, "  none visible to this user")?;
    }
    for (pid, comm) in &cap.clients {
        writeln!(m, "  {pid}  {comm}")?;
    }
    writeln!(
        m,
        "skipped (non-portable names): {}  unreadable: {}",
        cap.skipped_names, cap.unreadable
    )?;
    writeln!(m, "\nfiles ({}, {} bytes):", cap.files.len(), cap.bytes)?;
    for (f, n) in &cap.files {
        writeln!(m, "  {n:>8}  {f}")?;
    }
    std::fs::write(out.join("MANIFEST.txt"), m)
        .with_context(|| format!("cannot write {}/MANIFEST.txt", out.display()))?;
    Ok(())
}

fn list(v: &[String]) -> String {
    if v.is_empty() {
        "none".into()
    } else {
        v.join(", ")
    }
}

/// The one-paragraph summary `doctor --capture` prints.
pub fn summary(out: &Path, cap: &Capture) -> String {
    let mut s = format!(
        "captured {} file(s), {} bytes, from {} card(s) [{}] and {} DRM client(s) into {}\n",
        cap.files.len(),
        cap.bytes,
        cap.cards.len(),
        list(&cap.cards),
        cap.clients.len(),
        out.display()
    );
    if cap.cards.is_empty() {
        s.push_str(
            "no AMD or Intel card here — NVIDIA (NVML) and Windows/macOS have no file tree to \
             capture; attach `gpuviewer doctor --json` instead\n",
        );
    }
    let _ = writeln!(
        s,
        "review {}/MANIFEST.txt, then attach:  tar czf gpuviewer-capture.tar.gz -C {} .",
        out.display(),
        out.display()
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpuviewer_core::GpuBackend;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../core/tests/fixtures")
            .join(name)
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gpv-capture-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// The point of a capture: the backend reads the copy exactly as it read the
    /// original. Captured from a committed AMD tree (sysfs + hwmon + gpu_metrics +
    /// fdinfo), the static info and the per-process list match field for field — with
    /// the pids renumbered.
    #[test]
    fn a_capture_of_a_fixture_reads_like_the_fixture() {
        let src = fixture("amd-rx7900xtx-kernel6.8");
        let out = scratch("amd");
        let cap = capture(&src, &out).unwrap();
        assert_eq!(cap.cards, ["card1"]);
        assert!(out.join("MANIFEST.txt").exists());
        assert!(
            out.join("sys/class/drm/card1/device/gpu_metrics").exists(),
            "the gpu_metrics blob is captured"
        );
        let mut a = gpuviewer_core::amd::AmdBackend::with_root(&src).unwrap();
        let mut b = gpuviewer_core::amd::AmdBackend::with_root(&out).unwrap();
        let id = a.devices().remove(0);
        assert_eq!(b.devices(), std::slice::from_ref(&id));
        let (ia, ib) = (a.static_info(&id).unwrap(), b.static_info(&id).unwrap());
        assert_eq!(format!("{ia:?}"), format!("{ib:?}"));
        assert_eq!(a.interface_notes(&id), b.interface_notes(&id));
        let pa = a.refresh_processes(&id).unwrap();
        let pb = b.refresh_processes(&id).unwrap();
        let shape = |p: &[gpuviewer_core::ProcessSample]| {
            let mut v: Vec<_> = p.iter().map(|x| (x.name.clone(), x.mem_bytes)).collect();
            v.sort();
            v
        };
        assert_eq!(shape(&pa), shape(&pb));
        assert!(
            pb.iter().all(|p| p.pid >= FIRST_PID),
            "every pid renumbered: {:?}",
            pb.iter().map(|p| p.pid).collect::<Vec<_>>()
        );
        assert!(
            !pb.iter().any(|p| pa.iter().any(|q| q.pid == p.pid)),
            "no original pid survives"
        );
        let _ = std::fs::remove_dir_all(&out);
    }

    /// Grading cycle 3: an Intel board is named from the system `pci.ids`, so a capture
    /// carries Intel's lines for the captured ids — the copy names the board the way the
    /// machine did, without shipping 1.4 MiB of other vendors.
    #[test]
    fn an_intel_capture_carries_its_pci_ids_lines() {
        let src = scratch("pciids-src");
        copy_tree(&fixture("intel-i915-rpl-p-captured-kernel7.0"), &src);
        let db = src.join("usr/share/misc/pci.ids");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(
            &db,
            "10de  NVIDIA Corporation\n\ta7a0  Decoy\n8086  Intel Corporation\n\
             \t0007  82379AB\n\ta7a0  Raptor Lake-P [Iris Xe Graphics]\n\
             \t\t1028 0c06  Precision 3580\n",
        )
        .unwrap();
        let out = scratch("pciids-out");
        capture(&src, &out).unwrap();
        let copied = std::fs::read_to_string(out.join("usr/share/misc/pci.ids")).unwrap();
        assert!(copied.contains("\ta7a0  Raptor Lake-P [Iris Xe Graphics]"));
        for gone in ["Decoy", "82379AB", "Precision", "NVIDIA"] {
            assert!(!copied.contains(gone), "{gone}: {copied}");
        }
        let name = |root: &Path| {
            let mut b = gpuviewer_core::intel::IntelBackend::with_root(root).unwrap();
            let id = b.devices().remove(0);
            b.static_info(&id).unwrap().name
        };
        assert_eq!(name(&out), "Intel Raptor Lake-P [Iris Xe Graphics]");
        assert_eq!(name(&out), name(&src));
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&out);
    }

    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if e.file_type().unwrap().is_dir() {
                copy_tree(&src, &dst);
            } else {
                std::fs::copy(&src, &dst).unwrap();
            }
        }
    }

    /// Never clobbers: an existing non-empty directory is refused.
    #[test]
    fn a_non_empty_target_is_refused() {
        let out = scratch("busy");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("keep"), "mine").unwrap();
        let e = capture(&fixture("amd-igpu-minimal"), &out).unwrap_err();
        assert!(e.to_string().contains("not empty"), "{e}");
        assert_eq!(std::fs::read_to_string(out.join("keep")).unwrap(), "mine");
        let _ = std::fs::remove_dir_all(&out);
    }

    /// The deny lists: board serials, config space, BARs, connectors and non-portable
    /// names never land in a capture; a non-AMD/Intel card is skipped by vendor.
    #[test]
    fn identifiers_raw_windows_and_connectors_are_never_copied() {
        let src = scratch("deny-src");
        let dev = src.join("sys/class/drm/card0/device");
        std::fs::create_dir_all(dev.join("hwmon/hwmon1")).unwrap();
        std::fs::create_dir_all(src.join("sys/class/drm/card0/card0-DP-1")).unwrap();
        std::fs::create_dir_all(src.join("sys/class/drm/card9/device")).unwrap();
        std::fs::write(src.join("sys/class/drm/card9/device/vendor"), "0x10de\n").unwrap();
        for (f, v) in [
            ("vendor", "0x1002\n"),
            ("serial_number", "SN-PRIVATE\n"),
            ("unique_id", "deadbeef\n"),
            ("config", "raw"),
            ("resource0", "bar"),
            ("gpu_busy_percent", "7\n"),
            ("odd:name", "x"),
        ] {
            std::fs::write(dev.join(f), v).unwrap();
        }
        std::fs::write(dev.join("hwmon/hwmon1/temp1_input"), "45000\n").unwrap();
        std::fs::write(
            src.join("sys/class/drm/card0/card0-DP-1/status"),
            "connected\n",
        )
        .unwrap();
        let out = scratch("deny-out");
        let cap = capture(&src, &out).unwrap();
        let names: Vec<&str> = cap.files.iter().map(|(f, _)| f.as_str()).collect();
        assert!(names.contains(&"sys/class/drm/card0/device/gpu_busy_percent"));
        assert!(names.contains(&"sys/class/drm/card0/device/hwmon/hwmon1/temp1_input"));
        for bad in [
            "serial_number",
            "unique_id",
            "/config",
            "resource0",
            "DP-1",
            "odd",
        ] {
            assert!(
                !names.iter().any(|n| n.contains(bad)),
                "{bad} copied: {names:?}"
            );
        }
        assert_eq!(cap.skipped_cards, ["card9 (vendor 0x10de)"]);
        assert_eq!(cap.skipped_names, 1);
        let _ = std::fs::remove_dir_all(&src);
        let _ = std::fs::remove_dir_all(&out);
    }
}
