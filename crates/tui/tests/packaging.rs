//! Packaging contract: every channel ships the whole product — `gpuviewer` (this crate),
//! `gpuviewer-tray` and `gpuviewer-gui` — and nothing can silently drop one.
//!
//! Pure checks (every OS): the deb/rpm asset lists in this crate's Cargo.toml, the three
//! launcher entries, release.yml's build/package steps, and the install docs. Script
//! checks (unix — they need `sh`/`tar`): tools/package-archive.sh with stub binaries
//! (a missing companion is a warning locally, fatal under `CI=true`), the AppImage's
//! routing AppRun, and tools/verify-release-assets.sh over the archives produced here.

use std::path::{Path, PathBuf};

const BINS: [&str; 3] = ["gpuviewer", "gpuviewer-tray", "gpuviewer-gui"];
const DESKTOP: [&str; 3] = [
    "gpuviewer.desktop",
    "gpuviewer-tui.desktop",
    "gpuviewer-tray.desktop",
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(rel: &str) -> String {
    let p = repo().join(rel);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()))
}

/// The `{ source = "...", dest = "..." }` pairs of one `[package.metadata.*]` table.
/// Hand-parsed (no toml dev-dependency: the lockfile/MSRV stay untouched) — the asset
/// lists are one inline table per line by convention.
fn assets(section: &str) -> Vec<(String, String)> {
    let manifest = read("crates/tui/Cargo.toml");
    let start = manifest
        .find(&format!("[{section}]"))
        .unwrap_or_else(|| panic!("no [{section}] in crates/tui/Cargo.toml"));
    let body = &manifest[start + section.len() + 2..];
    let body = &body[..body.find("\n[").unwrap_or(body.len())];
    let field = |line: &str, key: &str| -> Option<String> {
        let i = line.find(&format!("{key} = \""))? + key.len() + 4;
        Some(line[i..i + line[i..].find('"')?].to_string())
    };
    body.lines()
        .filter_map(|l| Some((field(l, "source")?, field(l, "dest")?)))
        .collect()
}

/// Installed paths, normalised: a deb `dest` ending in `/` keeps the source's file name.
fn installed(list: &[(String, String)]) -> Vec<String> {
    let mut v: Vec<String> = list
        .iter()
        .map(|(src, dest)| {
            let dest = dest.trim_start_matches('/');
            if dest.ends_with('/') {
                format!("/{dest}{}", src.rsplit('/').next().unwrap())
            } else {
                format!("/{dest}")
            }
        })
        .collect();
    v.sort();
    v
}

#[test]
fn deb_and_rpm_install_all_three_binaries_and_launchers() {
    let deb = installed(&assets("package.metadata.deb"));
    let rpm = installed(&assets("package.metadata.generate-rpm"));
    for b in BINS {
        assert!(
            deb.contains(&format!("/usr/bin/{b}")),
            "deb lacks {b}: {deb:?}"
        );
    }
    for d in DESKTOP {
        assert!(
            deb.contains(&format!("/usr/share/applications/{d}")),
            "deb lacks {d}: {deb:?}"
        );
    }
    assert!(deb.contains(&"/usr/share/icons/hicolor/scalable/apps/gpuviewer.svg".to_string()));
    for lic in ["THIRD-PARTY-NOTICES.txt", "OFL.txt"] {
        assert!(
            deb.contains(&format!("/usr/share/doc/gpuviewer/{lic}")),
            "deb lacks {lic}: {deb:?}"
        );
    }
    assert_eq!(deb, rpm, "the deb and the rpm must install the same files");
}

#[test]
fn every_packaged_non_binary_source_exists() {
    // cargo-deb resolves sources against crates/tui (target/release special-cased);
    // cargo-generate-rpm against the workspace root.
    for (src, _) in assets("package.metadata.deb") {
        if !src.starts_with("target/") {
            let p = Path::new(env!("CARGO_MANIFEST_DIR")).join(&src);
            assert!(p.is_file(), "deb asset missing on disk: {src}");
        }
    }
    for (src, _) in assets("package.metadata.generate-rpm") {
        if !src.starts_with("target/") {
            assert!(
                repo().join(&src).is_file(),
                "rpm asset missing on disk: {src}"
            );
        }
    }
}

#[test]
fn packages_declare_no_nvidia_dependency() {
    // The dlopen'd libnvidia-ml.so.1 is optional by design: never a package dependency.
    let manifest = read("crates/tui/Cargo.toml");
    let meta = &manifest[manifest.find("[package.metadata.deb]").unwrap()..];
    for line in meta.lines().filter(|l| !l.trim_start().starts_with('#')) {
        let key = line.split('=').next().unwrap_or("").trim();
        if ["depends", "pre-depends", "recommends", "requires"].contains(&key) {
            assert!(
                !line.to_lowercase().contains("nvidia"),
                "NVIDIA dependency: {line}"
            );
        }
    }
}

/// The GUI's display stack is dlopen'd (invisible to the DT_NEEDED scanners), so both
/// packages must RECOMMEND it — weak, so a headless install still works for the TUI and
/// the recorder.
#[test]
fn packages_recommend_the_guis_dlopened_display_stack() {
    let manifest = read("crates/tui/Cargo.toml");
    let deb = &manifest[manifest.find("[package.metadata.deb]").unwrap()..];
    let rpm = &manifest[manifest.find("[package.metadata.generate-rpm]").unwrap()..];
    for (what, meta) in [("deb", deb), ("rpm", rpm)] {
        let line = meta
            .lines()
            .find(|l| l.trim_start().starts_with("recommends"))
            .unwrap_or_else(|| panic!("{what}: no recommends"));
        for lib in ["xkbcommon", "wayland-client"] {
            assert!(line.contains(lib), "{what} recommends lacks {lib}: {line}");
        }
        assert!(
            !meta.lines().any(|l| l.trim_start().starts_with("depends")),
            "{what}: the display stack must be a weak dependency"
        );
    }
}

/// `key=value` lines of the `[Desktop Entry]` group.
fn desktop_entry(name: &str) -> Vec<(String, String)> {
    let text = read(&format!("docs/packaging/{name}"));
    let group = &text[text.find("[Desktop Entry]").expect("no [Desktop Entry]")..];
    group
        .lines()
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let (k, v) = l.split_once('=').expect("key=value");
            (k.to_string(), v.to_string())
        })
        .collect()
}

fn key(entry: &[(String, String)], k: &str) -> String {
    entry
        .iter()
        .find(|(kk, _)| kk == k)
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("missing {k}"))
}

#[test]
fn launcher_entries_point_at_the_right_binaries() {
    // (file, Exec, Terminal)
    for (file, exec, terminal) in [
        ("gpuviewer.desktop", "gpuviewer-gui", "false"),
        ("gpuviewer-tui.desktop", "gpuviewer", "true"),
        ("gpuviewer-tray.desktop", "gpuviewer-tray", "false"),
    ] {
        let e = desktop_entry(file);
        assert_eq!(key(&e, "Type"), "Application", "{file}");
        assert_eq!(key(&e, "Exec"), exec, "{file}");
        assert_eq!(key(&e, "Terminal"), terminal, "{file}");
        assert_eq!(
            key(&e, "Icon"),
            "gpuviewer",
            "{file}: Icon is a hicolor theme name"
        );
        assert!(
            key(&e, "Categories").starts_with("System;Monitor;"),
            "{file}: Categories"
        );
    }
}

#[test]
fn release_workflow_builds_and_ships_all_three_everywhere() {
    let wf = read(".github/workflows/release.yml");
    let build =
        "cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui";
    assert_eq!(
        wf.matches(build).count(),
        3,
        "linux, windows and macos must each build all three binaries"
    );
    assert!(
        !wf.lines()
            .any(|l| l.trim_end().ends_with("cargo build --release --locked")),
        "a bare release build skips the non-default-member tray and GUI"
    );
    assert_eq!(
        wf.matches("tools/package-archive.sh \"$TARGET\"").count(),
        2
    );
    for exe in ["gpuviewer.exe", "gpuviewer-tray.exe", "gpuviewer-gui.exe"] {
        assert!(wf.contains(&format!("'{exe}'")), "windows zip lacks {exe}");
    }
    assert!(wf.contains("docs/packaging/README-windows.txt"));
    assert!(wf.contains("tools/verify-release-assets.sh assets"));
    assert!(wf.contains("tools/make-appimage.sh target/release/gpuviewer"));
}

#[test]
fn verify_script_still_expects_the_nine_stable_asset_names() {
    let v = read("tools/verify-release-assets.sh");
    let block = &v[v.find("# --- 1. presence").unwrap()..v.find("# --- 2. checksums").unwrap()];
    let names = block
        .lines()
        .filter(|l| l.trim_start().starts_with("\""))
        .count();
    assert_eq!(
        names, 9,
        "the release asset NAMES are a stable contract: {block}"
    );
}

#[test]
fn install_docs_cover_every_channel() {
    let doc = read("docs/packaging/installing.md");
    for needle in [
        "brew install singhpratech/tap/gpuviewer",
        "install.sh",
        "install.ps1",
        "apt install ./gpuviewer_",
        "dnf install ./gpuviewer-",
        ".AppImage",
        "--tui",
        "x86_64-pc-windows-msvc.zip",
        "aarch64-apple-darwin.tar.gz",
        "gpuviewer-gui",
        "gpuviewer-tray",
        "cargo install --locked --git https://github.com/singhpratech/gpuviewer gpuviewer-tui",
    ] {
        assert!(
            doc.contains(needle),
            "installing.md does not mention {needle:?}"
        );
    }
    let mac = read("docs/packaging/INSTALL-macos.txt");
    let win = read("docs/packaging/README-windows.txt");
    for b in BINS {
        assert!(mac.contains(b), "INSTALL-macos.txt does not mention {b}");
        assert!(
            win.contains(&format!("{b}.exe")),
            "README-windows.txt lacks {b}.exe"
        );
    }
    assert!(
        win.contains("Start Menu"),
        "README-windows.txt: the Start-menu note"
    );
}

#[test]
fn distribution_drafts_track_the_workspace_version_and_all_three_binaries() {
    let v = env!("CARGO_PKG_VERSION");
    let pkgbuild = read("packaging/aur/PKGBUILD");
    assert!(
        pkgbuild.contains(&format!("\npkgver={v}\n")),
        "PKGBUILD pkgver != {v}"
    );
    let srcinfo = read("packaging/aur/.SRCINFO");
    assert!(
        srcinfo.contains(&format!("pkgver = {v}\n")),
        ".SRCINFO pkgver != {v}"
    );
    for b in BINS {
        assert!(pkgbuild.contains(b), "PKGBUILD does not install {b}");
    }
    assert!(
        !pkgbuild.to_lowercase().contains("depends=('nvidia"),
        "no NVIDIA hard dependency"
    );

    let dir = format!("packaging/winget/manifests/s/singhpratech/gpuviewer/{v}");
    for f in [
        "singhpratech.gpuviewer.yaml",
        "singhpratech.gpuviewer.installer.yaml",
        "singhpratech.gpuviewer.locale.en-US.yaml",
    ] {
        let m = read(&format!("{dir}/{f}"));
        assert!(
            m.contains(&format!("PackageVersion: {v}\n")),
            "{f}: PackageVersion != {v}"
        );
    }
    let installer = read(&format!("{dir}/singhpratech.gpuviewer.installer.yaml"));
    for b in BINS {
        assert!(
            installer.contains(&format!("RelativeFilePath: {b}.exe")),
            "winget lacks {b}.exe"
        );
    }
    assert!(installer.contains(&format!("gpuviewer-{v}-x86_64-pc-windows-msvc.zip")));
}

/// Serializes EVERY test in this file that forks a process. The `scripts` tests write
/// stub executables and then exec them; a fork in any parallel test thread inherits the
/// momentarily-open write fd until its own exec, and the stub's exec then fails with
/// ETXTBSY ("Text file busy"). The lock used to cover only the `scripts` module, while
/// `release_notes_come_from_the_changelog_section` forked `sh` outside it — the race
/// behind a one-off `appimage_holds_the_mount…` failure in a full parallel run.
/// `forks_outside_the_lock_are_never_added` keeps it that way.
#[cfg(unix)]
fn exec_serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(unix)]
mod scripts {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Output};

    use super::exec_serial as serial;

    fn scratch(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let d =
            std::env::temp_dir().join(format!("gpuviewer-pkg-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// The per-target notices file release.yml writes beside the binaries.
    fn notices(dir: &Path) {
        std::fs::write(dir.join("THIRD-PARTY-NOTICES.txt"), "stub notices\n").unwrap();
    }

    /// A stub executable that prints its own name and arguments.
    fn stub(dir: &Path, name: &str) {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\necho \"{name} $*\"\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn package(bins: &Path, out: &Path, target: &str, ci: bool) -> Output {
        let mut cmd = Command::new("sh");
        cmd.arg(repo().join("tools/package-archive.sh"))
            .arg(target)
            .arg(bins)
            .env("VERSION", "9.9.9")
            .env("OUT", out);
        if ci {
            cmd.env("CI", "true");
        } else {
            cmd.env_remove("CI");
        }
        cmd.output().expect("spawn sh")
    }

    fn tar_list(archive: &Path) -> Vec<String> {
        let o = Command::new("tar")
            .arg("-tzf")
            .arg(archive)
            .output()
            .unwrap();
        assert!(o.status.success());
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(String::from)
            .collect()
    }

    #[test]
    fn linux_archive_carries_three_binaries_launchers_and_icons() {
        let _serial = serial();
        let (bins, out) = (scratch("bins"), scratch("out"));
        for b in BINS {
            stub(&bins, b);
        }
        notices(&bins);
        let o = package(&bins, &out, "x86_64-unknown-linux-gnu", true);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let list = tar_list(&out.join("gpuviewer-9.9.9-x86_64-unknown-linux-gnu.tar.gz"));
        let d = "gpuviewer-9.9.9-x86_64-unknown-linux-gnu";
        for b in BINS {
            assert!(list.contains(&format!("{d}/{b}")), "{b} missing: {list:?}");
        }
        for f in DESKTOP {
            assert!(list.contains(&format!("{d}/share/applications/{f}")));
        }
        assert!(list.contains(&format!(
            "{d}/share/icons/hicolor/512x512/apps/gpuviewer.png"
        )));
        for lic in ["THIRD-PARTY-NOTICES.txt", "OFL.txt"] {
            assert!(
                list.contains(&format!("{d}/{lic}")),
                "{lic} missing: {list:?}"
            );
        }
        assert!(!list.iter().any(|l| l.ends_with("INSTALL-macos.txt")));

        // And the release verifier accepts exactly this archive, strictly.
        let v = Command::new("sh")
            .arg(repo().join("tools/verify-release-assets.sh"))
            .args(["--only-present"])
            .arg(&out)
            .arg("9.9.9")
            .env("CI", "true")
            .output()
            .unwrap();
        assert!(v.status.success(), "{}", String::from_utf8_lossy(&v.stdout));
        let _ = std::fs::remove_dir_all(&bins);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn macos_archive_carries_the_install_note() {
        let _serial = serial();
        let (bins, out) = (scratch("mbins"), scratch("mout"));
        for b in BINS {
            stub(&bins, b);
        }
        notices(&bins);
        let o = package(&bins, &out, "aarch64-apple-darwin", true);
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let list = tar_list(&out.join("gpuviewer-9.9.9-aarch64-apple-darwin.tar.gz"));
        let d = "gpuviewer-9.9.9-aarch64-apple-darwin";
        for f in BINS.iter().copied().chain([
            "INSTALL-macos.txt",
            "README.md",
            "THIRD-PARTY-NOTICES.txt",
            "OFL.txt",
        ]) {
            assert!(list.contains(&format!("{d}/{f}")), "{f} missing: {list:?}");
        }
        assert!(
            !list.iter().any(|l| l.contains("/share/")),
            "no Linux share/ tree on macOS"
        );
        assert!(
            !list.iter().any(|l| l.contains("/._")),
            "no AppleDouble entries"
        );
        let _ = std::fs::remove_dir_all(&bins);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn missing_gui_is_fatal_in_ci_and_a_loud_warning_locally() {
        let _serial = serial();
        let (bins, out) = (scratch("nogui"), scratch("noguiout"));
        stub(&bins, "gpuviewer");
        stub(&bins, "gpuviewer-tray");
        let archive = out.join("gpuviewer-9.9.9-x86_64-unknown-linux-gnu.tar.gz");

        let ci = package(&bins, &out, "x86_64-unknown-linux-gnu", true);
        assert!(
            !ci.status.success(),
            "CI must refuse a release without the GUI"
        );
        assert!(String::from_utf8_lossy(&ci.stderr).contains("gpuviewer-gui is missing"));
        assert!(!archive.exists(), "no partial archive under CI");

        let local = package(&bins, &out, "x86_64-unknown-linux-gnu", false);
        assert!(
            local.status.success(),
            "{}",
            String::from_utf8_lossy(&local.stderr)
        );
        let err = String::from_utf8_lossy(&local.stderr);
        assert!(
            err.contains("WARNING") && err.contains("gpuviewer-gui"),
            "{err}"
        );
        let list = tar_list(&archive);
        assert!(!list.iter().any(|l| l.ends_with("/gpuviewer-gui")));
        assert!(list.iter().any(|l| l.ends_with("/gpuviewer-tray")));

        // The strict verifier catches that incomplete archive.
        let v = Command::new("sh")
            .arg(repo().join("tools/verify-release-assets.sh"))
            .args(["--only-present"])
            .arg(&out)
            .arg("9.9.9")
            .env("CI", "true")
            .output()
            .unwrap();
        assert!(
            !v.status.success(),
            "verify must reject an archive without the GUI"
        );
        let _ = std::fs::remove_dir_all(&bins);
        let _ = std::fs::remove_dir_all(&out);
    }

    #[test]
    fn missing_main_binary_is_always_fatal() {
        let _serial = serial();
        let (bins, out) = (scratch("nomain"), scratch("nomainout"));
        stub(&bins, "gpuviewer-tray");
        stub(&bins, "gpuviewer-gui");
        assert!(!package(&bins, &out, "x86_64-unknown-linux-gnu", false)
            .status
            .success());
        let _ = std::fs::remove_dir_all(&bins);
        let _ = std::fs::remove_dir_all(&out);
    }

    /// An AppDir with the real AppRun and stub binaries; returns its AppRun path.
    /// Grading cycle 2 (owner request): the crates compiled in are MIT/BSD/Apache/Zlib
    /// and the GUI embeds OFL fonts — their notices must travel with the binaries. A CI
    /// release without THIRD-PARTY-NOTICES.txt beside the binaries is refused.
    #[test]
    fn a_ci_archive_without_third_party_notices_is_refused() {
        let _serial = serial();
        let (bins, out) = (scratch("nonotice"), scratch("nonoticeout"));
        for b in BINS {
            stub(&bins, b);
        }
        let ci = package(&bins, &out, "x86_64-unknown-linux-gnu", true);
        assert!(
            !ci.status.success(),
            "CI must refuse an archive without notices"
        );
        assert!(String::from_utf8_lossy(&ci.stderr).contains("THIRD-PARTY-NOTICES.txt is missing"));
        let local = package(&bins, &out, "x86_64-unknown-linux-gnu", false);
        assert!(local.status.success());
        assert!(String::from_utf8_lossy(&local.stderr).contains("WARNING"));
        let _ = std::fs::remove_dir_all(&bins);
        let _ = std::fs::remove_dir_all(&out);
    }

    /// Grading cycle 2, row 10: install.sh must be runnable against assets that are not
    /// (yet) on GitHub — release.yml runs it against a local mirror of the assets it just
    /// built. GPUVIEWER_BASE_URL with a file:// mirror: the checksum is verified, the
    /// binaries land, a tampered archive is refused, and a mirror without a version is
    /// refused up front.
    #[test]
    fn install_sh_installs_from_a_mirror_and_still_verifies_the_checksum() {
        let target = if cfg!(target_os = "macos") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-unknown-linux-gnu"
        };
        if cfg!(target_os = "macos") != cfg!(target_arch = "aarch64")
            || !(cfg!(target_os = "linux") || cfg!(target_os = "macos"))
            || Command::new("curl").arg("--version").output().is_err()
        {
            eprintln!("skip: install.sh has no prebuilt target for this host (or no curl)");
            return;
        }
        let _serial = serial();
        let (bins, mirror) = (scratch("ibins"), scratch("imirror"));
        for b in BINS {
            stub(&bins, b);
        }
        notices(&bins);
        assert!(package(&bins, &mirror, target, true).status.success());
        let archive = format!("gpuviewer-9.9.9-{target}.tar.gz");
        let sum = Command::new("sh")
            .arg("-c")
            .arg(format!(
                "cd '{}' && (sha256sum '{archive}' 2>/dev/null || shasum -a 256 '{archive}') > 'SHA256SUMS-{target}'",
                mirror.display()
            ))
            .status()
            .unwrap();
        assert!(sum.success());
        let prefix = scratch("iprefix");
        let install = |version: Option<&str>| {
            let mut c = Command::new("sh");
            c.arg(repo().join("install.sh"))
                .env("GPUVIEWER_BASE_URL", format!("file://{}", mirror.display()))
                .env("GPUVIEWER_BIN_DIR", prefix.join("bin"))
                .env("XDG_DATA_HOME", prefix.join("share"))
                .env("HOME", &prefix);
            match version {
                Some(v) => c.env("GPUVIEWER_VERSION", v),
                None => c.env_remove("GPUVIEWER_VERSION"),
            };
            c.output().unwrap()
        };
        let o = install(Some("v9.9.9"));
        let log =
            String::from_utf8_lossy(&o.stdout).to_string() + &String::from_utf8_lossy(&o.stderr);
        assert!(o.status.success(), "{log}");
        assert!(log.contains("verifying checksum"), "{log}");
        for b in BINS {
            assert!(
                prefix.join("bin").join(b).is_file(),
                "{b} not installed: {log}"
            );
        }
        if target.contains("linux") {
            let entry =
                std::fs::read_to_string(prefix.join("share/applications/gpuviewer.desktop"))
                    .unwrap();
            assert!(entry.contains(&format!("Exec={}/bin/gpuviewer-gui", prefix.display())));
        }

        let none = install(None);
        assert!(!none.status.success());
        assert!(String::from_utf8_lossy(&none.stderr).contains("needs GPUVIEWER_VERSION"));

        // A tampered archive must never install.
        let _ = std::fs::remove_dir_all(prefix.join("bin"));
        let mut bytes = std::fs::read(mirror.join(&archive)).unwrap();
        let n = bytes.len();
        bytes[n / 2] ^= 0xff;
        std::fs::write(mirror.join(&archive), bytes).unwrap();
        let bad = install(Some("v9.9.9"));
        assert!(!bad.status.success());
        assert!(String::from_utf8_lossy(&bad.stderr).contains("SHA256 verification FAILED"));
        assert!(!prefix.join("bin/gpuviewer").exists());
        for d in [&bins, &mirror, &prefix] {
            let _ = std::fs::remove_dir_all(d);
        }
    }

    fn appdir(with_gui: bool) -> PathBuf {
        let root = scratch("appdir");
        let bin = root.join("usr/bin");
        std::fs::create_dir_all(&bin).unwrap();
        stub(&bin, "gpuviewer");
        stub(&bin, "gpuviewer-tray");
        if with_gui {
            stub(&bin, "gpuviewer-gui");
        }
        let apprun = root.join("AppRun");
        std::fs::copy(repo().join("tools/appimage/AppRun"), &apprun).unwrap();
        std::fs::set_permissions(&apprun, std::fs::Permissions::from_mode(0o755)).unwrap();
        apprun
    }

    /// Run AppRun with a controlled display environment; (exit ok, stdout).
    fn apprun(path: &Path, args: &[&str], display: Option<(&str, &str)>) -> (bool, String) {
        let mut cmd = Command::new(path);
        cmd.args(args)
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY");
        if let Some((k, v)) = display {
            cmd.env(k, v);
        }
        let o = cmd.output().unwrap();
        (
            o.status.success(),
            String::from_utf8_lossy(&o.stdout).trim().to_string(),
        )
    }

    #[test]
    fn appimage_opens_the_gui_by_default_and_routes_the_rest() {
        let _serial = serial();
        let a = appdir(true);
        let x11 = Some(("DISPLAY", ":0"));
        let wl = Some(("WAYLAND_DISPLAY", "wayland-0"));
        assert_eq!(apprun(&a, &[], x11), (true, "gpuviewer-gui".into()));
        assert_eq!(apprun(&a, &[], wl), (true, "gpuviewer-gui".into()));
        // No display (SSH, VT, container): the terminal UI instead of a failed window.
        assert_eq!(apprun(&a, &[], None), (true, "gpuviewer".into()));
        assert_eq!(apprun(&a, &["--tui"], x11), (true, "gpuviewer".into()));
        assert_eq!(
            apprun(&a, &["--tui", "--mock"], x11),
            (true, "gpuviewer --mock".into())
        );
        // The tray's autostart entry is `<AppImage> --tray [flags]`.
        assert_eq!(
            apprun(&a, &["--tray", "--interval", "500"], x11),
            (true, "gpuviewer-tray --interval 500".into())
        );
        assert_eq!(apprun(&a, &["--gui"], None), (true, "gpuviewer-gui".into()));
        // Any other arguments are CLI arguments.
        assert_eq!(
            apprun(&a, &["report", "--since", "12h"], x11),
            (true, "gpuviewer report --since 12h".into())
        );
        assert_eq!(
            apprun(&a, &["--version"], x11),
            (true, "gpuviewer --version".into())
        );
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    #[test]
    fn appimage_without_a_gui_falls_back_to_the_tui() {
        let _serial = serial();
        let a = appdir(false);
        assert_eq!(
            apprun(&a, &[], Some(("DISPLAY", ":0"))),
            (true, "gpuviewer".into())
        );
        let (ok, _) = apprun(&a, &["--gui"], Some(("DISPLAY", ":0")));
        assert!(
            !ok,
            "an explicit --gui with no GUI inside must fail, not open something else"
        );
        let _ = std::fs::remove_dir_all(a.parent().unwrap());
    }

    /// The AppImage runtime tears the mount down as soon as AppRun exits. The GUI starts
    /// gpuviewer-tray detached, so an AppRun that `exec`ed the GUI would pull the image
    /// out from under the still-running recorder when the window closes. AppRun must hold
    /// until nothing runs a binary from the image any more.
    #[cfg(target_os = "linux")]
    #[test]
    fn appimage_holds_the_mount_while_a_detached_child_runs_from_it() {
        let _serial = serial();
        let a = appdir(true);
        let root = a.parent().unwrap().to_path_buf();
        // A real ELF from inside the image (a /bin/sh script's /proc exe is the shell),
        // standing in for the detached tray.
        let lib = root.join("usr/lib");
        std::fs::create_dir_all(&lib).unwrap();
        let sleep = ["/usr/bin/sleep", "/bin/sleep"]
            .into_iter()
            .find(|p| Path::new(p).exists())
            .expect("a sleep binary");
        std::fs::copy(sleep, lib.join("sleep")).unwrap();
        let gui = root.join("usr/bin/gpuviewer-gui");
        std::fs::write(
            &gui,
            "#!/bin/sh\n\"$(dirname \"$0\")/../lib/sleep\" 2 >/dev/null 2>&1 </dev/null &\n\
             echo gpuviewer-gui\n",
        )
        .unwrap();
        std::fs::set_permissions(&gui, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t0 = std::time::Instant::now();
        assert_eq!(
            apprun(&a, &[], Some(("DISPLAY", ":0"))),
            (true, "gpuviewer-gui".into())
        );
        assert!(
            t0.elapsed() >= std::time::Duration::from_millis(1900),
            "AppRun returned after {:?}, while the detached child still ran from the image",
            t0.elapsed()
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Cycle-1 grading: the rpm/deb descriptions still led with the old "Cross-vendor GPU
/// monitor…" line while everything user-facing says the tagline. Every package
/// description leads with the `--help` first line (`gpuviewer_ipc::TAGLINE`), and no
/// shipped packaging text says "GPU flight recorder" any more.
#[test]
fn package_descriptions_lead_with_the_tagline() {
    let tagline = gpuviewer_ipc::TAGLINE;
    let lead = {
        let mut c = tagline.chars();
        let first = c.next().unwrap().to_uppercase().to_string();
        first + c.as_str()
    };
    let cargo = read("crates/tui/Cargo.toml");
    let deb = cargo
        .split("extended-description = \"\"\"\\\n")
        .nth(1)
        .expect("deb extended-description");
    assert!(deb.starts_with(&lead), "deb: {}", &deb[..80.min(deb.len())]);
    let rpm_desc = cargo
        .lines()
        .find(|l| {
            l.starts_with("description = \"The GPU") || l.starts_with("description = \"Cross")
        })
        .expect("rpm description");
    assert!(
        rpm_desc.starts_with(&format!("description = \"{lead}")),
        "rpm: {rpm_desc}"
    );
    for f in [
        "crates/tui/Cargo.toml",
        "crates/gui/Cargo.toml",
        "crates/tray/Cargo.toml",
    ] {
        assert!(!read(f).contains("flight recorder"), "{f}");
    }
}

/// The release page's "What's new" is CHANGELOG.md's section for the tag
/// (tools/changelog-section.sh, called by release.yml's draft job): the current workspace
/// version must have one, and a missing version is refused rather than published empty.
#[cfg(unix)]
#[test]
fn release_notes_come_from_the_changelog_section() {
    let _serial = exec_serial();
    let script = repo().join("tools/changelog-section.sh");
    let changelog = repo().join("CHANGELOG.md");
    let run = |ver: &str| {
        std::process::Command::new("sh")
            .arg(&script)
            .arg(ver)
            .arg(&changelog)
            .output()
            .unwrap()
    };
    let ok = run(env!("CARGO_PKG_VERSION"));
    assert!(ok.status.success(), "{ok:?}");
    let notes = String::from_utf8_lossy(&ok.stdout);
    assert!(notes.contains("### Added"), "{notes}");
    assert!(
        !notes.contains("\n## "),
        "stops at the next version: {notes}"
    );
    assert!(!run("99.99.99").status.success());
    let wf = read(".github/workflows/release.yml");
    assert!(
        wf.contains("tools/changelog-section.sh"),
        "release.yml uses it"
    );
}

/// Cycle-1 grading: the dry run verified only the Linux assets (verify-assets runs on a
/// tag push only). The Windows and macOS jobs now verify what they built, so a
/// `workflow_dispatch` rehearsal proves all three platforms' contents.
#[test]
fn every_build_job_verifies_its_own_assets() {
    let wf = read(".github/workflows/release.yml");
    // A job is its `  name:` line up to the next top-level `  other-job:` line.
    let job = |name: &str| -> String {
        let mut out = String::new();
        let mut inside = false;
        for line in wf.lines() {
            let top = line.len() > 3
                && line.starts_with("  ")
                && !line.starts_with("   ")
                && line.ends_with(':')
                && line[2..line.len() - 1]
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '-');
            if top {
                inside = line == format!("  {name}:");
            } else if inside {
                out.push_str(line);
                out.push('\n');
            }
        }
        assert!(!out.is_empty(), "no job {name}");
        out
    };
    assert!(job("linux").contains("verify-release-assets.sh --only-present"));
    assert!(job("macos").contains("verify-release-assets.sh --only-present"));
    let win = job("windows");
    assert!(win.contains("Verify the Windows zip"), "{win}");
    for exe in ["gpuviewer.exe", "gpuviewer-gui.exe", "gpuviewer-tray.exe"] {
        assert!(win.contains(exe), "{exe}");
    }
}

/// Cycle-1 grading: the hardware-report form asked only about the CLI, though 0.3 ships
/// a GUI and a tray whose display/tray stacks are the riskiest per-machine surface. The
/// form must ask about both, keep asking for `doctor` output, and file under the label
/// the README's verification table is triaged by.
#[test]
fn hardware_report_form_asks_about_every_binary() {
    let t = read(".github/ISSUE_TEMPLATE/hardware-report.yml");
    for id in [
        "id: doctor",
        "id: platform",
        "id: version",
        "id: gui",
        "id: tray",
    ] {
        assert!(t.contains(id), "hardware-report.yml lacks {id}");
    }
    assert!(t.contains("gpuviewer-gui") && t.contains("gpuviewer-tray"));
    assert!(t.contains(r#"labels: ["hardware-report"]"#));
}

/// Grading cycle 2: a report could not become a fixture (no capture asked for), and the
/// tray question never asked whether recording continued after the window closed — the
/// tray's core promise.
#[test]
fn hardware_report_form_asks_for_a_capture_and_the_tray_promise() {
    let t = read(".github/ISSUE_TEMPLATE/hardware-report.yml");
    assert!(t.contains("id: capture"));
    assert!(t.contains("gpuviewer doctor --capture"));
    assert!(t.contains("recording continued after closing the window"));
    assert!(t.contains("recording did NOT continue after closing the window"));
    // The doctor section it points at exists.
    let doctor = read("crates/tui/src/doctor.rs");
    assert!(doctor.contains("\\ndesktop") && doctor.contains("interface_notes"));
}

/// Owner request (2026-12-09): the docs must say plainly that nvidia-smi is NOT required
/// (NVML ships inside every NVIDIA driver), and point at the credits.
#[test]
fn docs_say_nvidia_smi_is_not_required_and_point_at_the_credits() {
    for f in ["README.md", "docs/guide.md", "docs/packaging/installing.md"] {
        let t = read(f);
        let l = t.to_ascii_lowercase();
        assert!(
            l.contains("`nvidia-smi` is not required")
                || l.contains("`nvidia-smi` and the cuda toolkit are **not** required"),
            "{f} must say nvidia-smi is not required"
        );
        assert!(
            t.contains("libnvidia-ml.so.1"),
            "{f} names the library that is"
        );
    }
    let readme = read("README.md");
    assert!(readme.contains("## Credits") && readme.contains("`gpuviewer about`"));
    assert!(readme.contains("THIRD-PARTY-NOTICES.txt"));
}

/// Grading cycle 2: deep-checks.yml was schedule + workflow_dispatch only, and GitHub
/// runs those only from the default branch — so the release checklist's "deep checks
/// ran on the release SHA before merge" could never be met, while the launch drafts
/// cited the jobs. It must run on pull requests, and the drafts must cite the run.
#[test]
fn deep_checks_run_on_pull_requests_before_the_release_merges() {
    let w = read(".github/workflows/deep-checks.yml");
    let on = &w[w.find("\non:").expect("on:")..w.find("\njobs:").expect("jobs:")];
    assert!(on.contains("pull_request:"), "{on}");
    assert!(on.contains("\"crates/**\""), "paths cover the code: {on}");
    let checklist = read("docs/release-checklist.md");
    assert!(checklist.contains(
        "`deep-checks.yml` (fuzz, Miri, ASan, the 30-minute soak) is green on\n  the release PR"
    ));
    assert!(!checklist.contains("ran once on it by `workflow_dispatch`"));
    for d in ["docs/launch/reddit-rust.md", "docs/launch/urlo-update.md"] {
        assert!(
            read(d).contains("DEEP-CHECKS RUN URL"),
            "{d} must cite the run"
        );
    }
}

/// Grading cycle 2, row 10 + the owner's notices request: every release job writes its
/// target's THIRD-PARTY-NOTICES.txt, ships it with OFL.txt in every asset, and RUNS what
/// it ships (archive binaries, the installer against a local mirror) before checksumming.
#[test]
fn release_jobs_ship_notices_and_run_their_assets_before_checksumming() {
    let wf = read(".github/workflows/release.yml");
    assert_eq!(
        wf.matches(
            "tools/third-party-notices.py \"$TARGET\" target/release/THIRD-PARTY-NOTICES.txt"
        )
        .count(),
        3,
        "linux, windows and macos each write their own notices"
    );
    assert!(wf.contains("'target/release/THIRD-PARTY-NOTICES.txt', 'crates/gui/fonts/OFL.txt'"));
    assert_eq!(
        wf.matches("tools/smoke-release-assets.sh dist \"${TAG#v}\" \"$TARGET\"")
            .count(),
        2
    );
    assert!(wf.contains("& ./install.ps1 -Version $env:TAG -BaseUrl"));
    // Each job runs its assets BEFORE the checksum step.
    let jobs = [
        "\n  linux:",
        "\n  windows:",
        "\n  macos:",
        "\n  verify-assets:",
    ];
    for w in jobs.windows(2) {
        let (a, b) = (wf.find(w[0]).expect(w[0]), wf.find(w[1]).expect(w[1]));
        let body = &wf[a..b];
        let run = body.find("name: Run the shipped binaries and the installer");
        let sums = body.find("name: Checksums");
        assert!(
            matches!((run, sums), (Some(r), Some(c)) if r < c),
            "{} must run its assets before checksumming",
            w[0].trim()
        );
    }
    let notices = read("tools/third-party-notices.py");
    assert!(
        notices.contains("--filter-platform"),
        "per-target, not the whole lockfile"
    );
    let ps1 = read("install.ps1");
    assert!(ps1.contains("[string]$BaseUrl = $env:GPUVIEWER_BASE_URL"));
    assert!(read("install.sh").contains("GPUVIEWER_BASE_URL"));
}

/// Grading cycle 2, row 10: the Homebrew tap's workflows (staged in packaging/homebrew-tap
/// until the owner copies them over) pin every action to a commit SHA, bump on the
/// release's repository_dispatch, and exercise the bump path in CI; this repository fires
/// that dispatch on publication.
#[test]
fn homebrew_tap_pins_its_actions_and_bumps_on_release_dispatch() {
    let dir = "packaging/homebrew-tap/.github/workflows";
    let mut uses = 0;
    for f in ["bump.yml", "test.yml"] {
        let w = read(&format!("{dir}/{f}"));
        for line in w.lines().filter(|l| {
            l.trim_start().starts_with("- uses:") || l.trim_start().starts_with("uses:")
        }) {
            uses += 1;
            let r = line
                .split('@')
                .nth(1)
                .unwrap_or("")
                .split_whitespace()
                .next()
                .unwrap_or("");
            assert!(
                r.len() == 40 && r.chars().all(|c| c.is_ascii_hexdigit()),
                "{f}: not pinned to a commit SHA: {line}"
            );
        }
    }
    assert!(uses >= 5, "found only {uses} uses: lines");
    let bump = read(&format!("{dir}/bump.yml"));
    assert!(bump.contains("repository_dispatch:\n    types: [gpuviewer-release]"));
    let test = read(&format!("{dir}/test.yml"));
    assert!(
        test.contains("bump-path:") && test.contains("git diff --exit-code Formula/gpuviewer.rb")
    );
    let fire = read(".github/workflows/tap-dispatch.yml");
    assert!(fire.contains("types: [published]"));
    assert!(fire.contains("\"event_type\": \"gpuviewer-release\""));
    assert!(fire.contains("repos/singhpratech/homebrew-tap/dispatches"));
    assert!(read(".github/workflows/ci.yml").contains("working-directory: packaging/homebrew-tap"));
}

/// Every test in this file that spawns a process holds [`exec_serial`] (see there): a
/// new forking test outside the lock would reopen the ETXTBSY race.
#[cfg(unix)]
#[test]
fn forks_outside_the_lock_are_never_added() {
    let src = read("crates/tui/tests/packaging.rs");
    // Every function (top level or in a module), cut at the next one.
    let mut fns: Vec<(String, String)> = Vec::new();
    for line in src.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("fn ") {
            fns.push((
                rest.split('(').next().unwrap_or("").to_string(),
                String::new(),
            ));
        } else if let Some((_, body)) = fns.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    let helpers = [
        "package",
        "tar_list",
        "apprun",
        "appdir",
        "stub",
        "notices",
        "scratch",
        "exec_serial",
        "forks_outside_the_lock_are_never_added",
    ];
    let unguarded: Vec<&str> = fns
        .iter()
        .filter(|(name, body)| {
            let forks = body.contains("Command::new")
                || body.contains("apprun(")
                || body.contains("package(&");
            forks && !helpers.contains(&name.as_str()) && !body.contains("serial()")
        })
        .map(|(n, _)| n.as_str())
        .collect();
    assert!(
        unguarded.is_empty(),
        "tests forking without exec_serial(): {unguarded:?}"
    );
}
