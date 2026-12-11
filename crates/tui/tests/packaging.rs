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
    // Grading cycle 3: the capture was Linux-only, so the Apple Silicon reporter (the
    // platform labeled "live but unverified") could hand back no fixture. The form asks
    // every OS, and the code behind each OS's line exists.
    let cap = &t[t.find("id: capture").unwrap()..];
    let cap = &cap[..cap.find("  - type:").unwrap_or(cap.len())];
    for os in ["Linux AMD / Intel", "macOS (Apple Silicon)", "Windows"] {
        assert!(cap.contains(os), "capture section lacks {os}");
    }
    assert!(read("crates/core/src/apple/capture.rs").contains("pub fn live_files()"));
    assert!(read("crates/core/src/wddm/capture.rs").contains("pub fn live_files()"));
    assert!(!read("crates/tui/src/subcommands.rs").contains("--capture copies Linux"));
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
        "`deep-checks.yml` (fuzz, Miri, ASan, the 75-minute soak) is green on\n  the release PR"
    ));
    assert!(!checklist.contains("ran once on it by `workflow_dispatch`"));
    // Grading cycle 3, row 16: the drafts carried an unfilled `<DEEP-CHECKS RUN URL — fill
    // in…>` citing a run that had never happened. A draft cites no run until one exists:
    // no angle-bracket placeholder survives in any launch draft.
    assert!(checklist.contains("CI run on the release SHA: <url>"));
    for e in std::fs::read_dir(repo().join("docs/launch")).unwrap() {
        let p = e.unwrap().path();
        let t = std::fs::read_to_string(&p).unwrap();
        for bad in ["RUN URL", "fill in", "<TODO", "TODO>"] {
            assert!(
                !t.contains(bad),
                "{} carries an unfilled placeholder ({bad})",
                p.display()
            );
        }
    }
}

/// Checklist cycle 3 (6.2): docs/performance.md still said CI soaked "for 30 minutes
/// daily" and judged "RSS growth past 25%" after deep-checks.yml had moved to a 75-minute
/// soak, on pull requests too, judged from minute 62. The docs that describe the CI soak
/// must quote the workflow's own length, threshold and baseline minute.
#[test]
fn docs_describe_the_ci_soak_the_workflow_runs() {
    let w = read(".github/workflows/deep-checks.yml");
    let job = &w[w.find("\n  soak:").expect("a soak job")..];
    let after = |key: &str| -> String {
        let at = job
            .find(key)
            .unwrap_or_else(|| panic!("{key} in the soak job"));
        job[at + key.len()..]
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(char::is_ascii_digit)
            .collect()
    };
    let minutes = after("tools/soak.sh ");
    let pct = after("GPV_SOAK_MAX_GROWTH_PCT:");
    let from = after("GPV_SOAK_GROWTH_FROM:");
    assert!(
        job.contains(&format!("tools/soak.sh {minutes} --mock")),
        "{job}"
    );
    let perf = read("docs/performance.md");
    for want in [
        format!("{minutes}-minute mock soak (`tools/soak.sh {minutes} --mock`"),
        format!("over {pct}% from minute {from} to the end"),
        format!("`GPV_SOAK_GROWTH_FROM={from}`"),
        "daily and on every pull request that touches code".to_string(),
    ] {
        assert!(perf.contains(&want), "docs/performance.md lacks {want:?}");
    }
    assert!(!perf.contains("30 minutes daily"), "the old soak claim");
    let arch = read("docs/architecture.md");
    for want in [
        format!("**{minutes}-minute soak** (`GPV_SOAK_GROWTH_FROM={from} tools/soak.sh {minutes} --mock`)"),
        format!(">{pct}% from minute {from} to the end"),
    ] {
        assert!(arch.contains(&want), "docs/architecture.md lacks {want:?}");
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

/// Grading cycle 3, rows 9 + 10: the desktop binaries are LAUNCHED as users get them.
/// launch-smoke built debug exes (console-subsystem on Windows — the shipped
/// `windows_subsystem = "windows"` + CREATE_NO_WINDOW path never ran), ended the Windows
/// window-started tray with `taskkill /F` (no stop mark checked), and the release jobs
/// only asked the packaged binaries for `--version` — never the rpm, the AppImage's GUI
/// and `--tray` routes, or a shipped window/tray.
#[test]
fn shipped_desktop_binaries_are_launched_in_release_builds() {
    let ci = read(".github/workflows/ci.yml");
    let at = ci.find("\n  launch-smoke:").expect("launch-smoke job");
    let smoke = &ci[at..];
    let smoke = &smoke[..smoke[1..].find("\n  # ").map_or(smoke.len(), |e| e + 1)];
    assert!(smoke.contains(
        "cargo build --release --locked -p gpuviewer-tui -p gpuviewer-tray -p gpuviewer-gui"
    ));
    assert!(
        !smoke.contains("target/debug"),
        "launch-smoke must run release builds"
    );
    assert!(smoke.contains("tools/smoke-launch.sh target/release"));
    assert!(smoke.contains("tools/smoke-launch-native.sh target/release"));
    assert!(
        !smoke.contains("taskkill"),
        "the tray must quit cleanly, not be killed"
    );

    let native = read("tools/smoke-launch-native.sh");
    assert!(native.contains("--smoke-tray-exit-after"));
    assert!(
        native.contains("[ \"$after\" -gt \"$before\" ]"),
        "stop marks are counted"
    );
    assert!(native.contains("grep \"tray icon created\""));
    assert!(native.contains("smoke OK: window opened: yes; live source: live via tray"));
    // The only taskkill is the cleanup after a FAILED clean quit.
    for line in native.lines().filter(|l| l.contains("taskkill")) {
        assert!(
            line.trim_start()
                .starts_with("[ \"$windows\" = 1 ] && taskkill"),
            "{line}"
        );
    }
    let gui_cli = read("crates/gui/src/cli.rs");
    assert!(gui_cli.contains("\"--smoke-tray-exit-after\" =>"));

    let rel = read(".github/workflows/release.yml");
    let jobs = [
        "\n  linux:",
        "\n  windows:",
        "\n  macos:",
        "\n  verify-assets:",
    ];
    for w in jobs.windows(2) {
        let (a, b) = (rel.find(w[0]).expect(w[0]), rel.find(w[1]).expect(w[1]));
        let body = &rel[a..b];
        let launch = body.find("name: Launch the shipped GUI and tray");
        let sums = body.find("name: Checksums");
        assert!(
            matches!((launch, sums), (Some(l), Some(c)) if l < c),
            "{} must launch its shipped GUI and tray before checksumming",
            w[0].trim()
        );
    }
    assert!(rel.contains("tools/smoke-launch.sh \"$x/gpuviewer-$v-$TARGET\""));
    assert!(rel.contains("tools/smoke-launch-appimage.sh \"dist/gpuviewer-$v-x86_64.AppImage\""));
    assert_eq!(rel.matches("tools/smoke-launch-native.sh ").count(), 2);

    let appimage = read("tools/smoke-launch-appimage.sh");
    assert!(appimage.contains("\"$img\" --tray --mock --smoke-exit-after"));
    assert!(appimage.contains("xdotool search --onlyvisible --class gpuviewer-gui"));
    assert!(
        !appimage.contains("pkill"),
        "stop only what the script started"
    );

    let assets = read("tools/smoke-release-assets.sh");
    assert!(assets.contains("rpm-ls.py\" --payload"));
    assert!(assets.contains("runs \"$work/rpm/usr/bin\""));
    let rpm_ls = read("tools/rpm-ls.py");
    assert!(rpm_ls.contains("--payload") && rpm_ls.contains("--compressor"));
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

/// Checklist cycle 2, row 10.4: tap-dispatch.yml promised the formula would move "within
/// minutes" and, without the secret, "at its next daily run" — but the live tap's
/// bump.yml had no `repository_dispatch` trigger (only staged here) and its schedule had
/// never fired: its only bump run was a manual dispatch. The workflow and the staging
/// README now say the dispatch is half the path, and every no-listener/no-secret message
/// names the manual dispatch the release checklist actually performs.
#[test]
fn tap_dispatch_promises_only_what_the_live_tap_does() {
    let manual = "gh workflow run bump.yml -R singhpratech/homebrew-tap";
    let fire = read(".github/workflows/tap-dispatch.yml");
    for stale in [
        "within minutes instead",
        "bumps at its next daily run",
        "still bumps the formula",
    ] {
        assert!(
            !fire.contains(stale),
            "tap-dispatch.yml still says {stale:?}"
        );
    }
    assert!(
        fire.contains("STAGED in\n# packaging/homebrew-tap/"),
        "the header must say the listener is only staged"
    );
    let warning = fire
        .lines()
        .find(|l| l.contains("::warning::HOMEBREW_TAP_DISPATCH_TOKEN"))
        .expect("the no-secret warning");
    assert!(warning.contains(manual), "{warning}");
    let notice = fire
        .lines()
        .find(|l| l.contains("::notice::"))
        .expect("a notice after a successful dispatch");
    assert!(
        notice.contains(manual) && notice.contains("packaging/homebrew-tap"),
        "{notice}"
    );
    let staged = read("packaging/homebrew-tap/README.md");
    assert!(!staged.contains("the tap bumps at its daily run"));
    assert!(staged.contains(manual.split(" -R").next().unwrap()));
    // The release checklist performs the manual dispatch these messages point at.
    assert!(read("docs/release-checklist.md").contains("dispatch the tap's `bump.yml` by hand"));
    // Checklist cycle 4, row 10.4: the contributor guide said the formula was bumped
    // "AUTOMATICALLY" and reached `brew upgrade` within a day. It now says what the user
    // docs say: run by hand on release day, the schedule only a backstop.
    let guide = read("CLAUDE.md");
    let tap = &guide[guide
        .find("The Homebrew tap is a separate repo")
        .expect("tap paragraph")..];
    let tap = &tap[..tap
        .find("`packaging/homebrew-tap/` stages")
        .expect("paragraph end")];
    let flat = tap.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        !flat.contains("AUTOMATICALLY") && !flat.contains("up to a day"),
        "{flat}"
    );
    assert!(
        flat.contains("run by hand on release day")
            && flat.contains("a backstop GitHub may delay or skip"),
        "{flat}"
    );
}

/// Checklist cycle 2: the 0.3.0 release notes (CHANGELOG.md's section is the GitHub
/// release's "What's new") said `K` → `m` offers SIGHUP/SIGUSR1/SIGUSR2/SIGSTOP/SIGCONT
/// after checklist cycle 1 had moved those to their own `!` prompt. The section for the
/// current version names `!` for them, never `K` → `m`, and the TUI really binds `!` to
/// the other-signals confirm and `K` to the ending one.
#[test]
fn changelog_names_the_signal_keys_the_tui_binds() {
    let log = read("CHANGELOG.md");
    let head = format!("## {}", env!("CARGO_PKG_VERSION"));
    let start = log
        .find(&head)
        .expect("a CHANGELOG section for this version");
    let rest = &log[start + head.len()..];
    let section = &rest[..rest.find("\n## ").unwrap_or(rest.len())];
    for stale in ["`K` → `m`", "K → m", "`K`→`m`"] {
        assert!(!section.contains(stale), "CHANGELOG still says {stale:?}");
    }
    let flat = section.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains("`!` sends SIGHUP/SIGUSR1/SIGUSR2/SIGSTOP/SIGCONT"),
        "the 0.3 notes must name `!` for the other signals"
    );
    let procs = read("crates/tui/src/app/procs.rs");
    assert!(procs.contains(
        "KeyCode::Char('!') if self.mode == Mode::Live => self.open_signal_confirm(true)"
    ));
    assert!(procs.contains(
        "KeyCode::Char('K') if self.mode == Mode::Live => self.open_signal_confirm(false)"
    ));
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

/// Grading cycle 3, row 8: the hardware-report form files under `hardware-report`, a
/// label the repository never had (`gh label list` showed only GitHub's defaults), so
/// every report from launch would have arrived unlabeled. Every template label is
/// declared in .github/labels.tsv, which labels.yml creates on push to main.
#[test]
fn every_issue_template_label_is_created_by_the_repo() {
    let declared: Vec<String> = read(".github/labels.tsv")
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            assert_eq!(f.len(), 3, "name<TAB>color<TAB>description: {l:?}");
            assert!(
                f[1].len() == 6 && f[1].chars().all(|c| c.is_ascii_hexdigit()),
                "{l:?}"
            );
            f[0].to_string()
        })
        .collect();
    let mut used = 0;
    for e in std::fs::read_dir(repo().join(".github/ISSUE_TEMPLATE")).unwrap() {
        let p = e.unwrap().path();
        let t = std::fs::read_to_string(&p).unwrap();
        for line in t.lines().filter(|l| l.starts_with("labels:")) {
            let list = line["labels:".len()..].trim().trim_matches(['[', ']']);
            for name in list.split(',').map(|s| s.trim().trim_matches('"')) {
                if name.is_empty() {
                    continue;
                }
                used += 1;
                assert!(
                    declared.iter().any(|d| d == name),
                    "{} files under {name:?}, which .github/labels.tsv does not create",
                    p.display()
                );
            }
        }
    }
    assert!(used >= 3, "found only {used} template labels");
    let wf = read(".github/workflows/labels.yml");
    assert!(wf.contains("< .github/labels.tsv") && wf.contains("gh label create"));
    assert!(wf.contains("issues: write") && wf.contains("branches: [main]"));
}

/// The six workspace crates, by directory — every one is published to crates.io.
const CRATES: [&str; 6] = ["core", "history", "ipc", "tui", "tray", "gui"];

/// Grading cycle 3, rows 10/11: `cargo install gpuviewer-tui` failed on Windows. A
/// crates.io tarball carries only the crate's own directory, so
/// `../../docs/assets/icon/gpuviewer.ico` does not exist there, and the tui build script
/// handed that path to rc.exe and `.expect()`ed — the README's "any platform" cargo line
/// was false on Windows (gui and tray already guarded it). Every build script that names
/// a repo-relative file checks `is_file()` first, and CI's `package` job builds the
/// packaged crates on windows-latest too.
#[test]
fn every_build_script_tolerates_the_missing_repo_icon() {
    let mut scripts = 0;
    for c in CRATES {
        let path = repo().join("crates").join(c).join("build.rs");
        let Ok(src) = std::fs::read_to_string(&path) else {
            continue;
        };
        scripts += 1;
        assert!(
            src.contains("../../"),
            "crates/{c}/build.rs: expected the icon path"
        );
        let guard = src
            .find("Path::new(&ico).is_file()")
            .unwrap_or_else(|| panic!("crates/{c}/build.rs uses a repo path without is_file()"));
        let call = src
            .find("embed_icon(&ico)")
            .unwrap_or_else(|| panic!("crates/{c}/build.rs: no embed_icon(&ico) call"));
        assert!(
            guard < call,
            "crates/{c}/build.rs checks the icon after using it"
        );
        assert_eq!(
            src.matches("embed_icon(&ico)").count(),
            1,
            "crates/{c}/build.rs: an unguarded second embed"
        );
        assert!(src.contains("building without the .exe icon"), "crates/{c}");
    }
    assert_eq!(scripts, 3, "tui, gui and tray embed the .exe icon");
    let ci = read(".github/workflows/ci.yml");
    let pkg = &ci[ci.find("\n  package:").expect("package job")..];
    let pkg = &pkg[..pkg[1..].find("\n  # ").map_or(pkg.len(), |i| i + 1)];
    // Every OS `cargo install` is offered on builds the packaged crates (grading cycle 4,
    // row 10.1: macOS, with its own objc2/tray-icon code, was never built from a tarball).
    let matrix = pkg
        .lines()
        .find(|l| l.trim_start().starts_with("os: ["))
        .expect("package job os matrix");
    for os in ["ubuntu-latest", "windows-latest", "macos-15"] {
        assert!(matrix.contains(os), "package job skips {os}: {matrix}");
    }
    assert!(
        pkg.contains("cargo package --workspace --locked\n"),
        "{pkg}"
    );
    assert!(
        !pkg.contains("--no-verify"),
        "verification builds the packaged crates"
    );
}

/// Grading cycle 3, row 10: no crate tarball carried the MIT/Apache license texts (the
/// project's own THIRD-PARTY-NOTICES insists those notices travel with copies), and a
/// merge leftover (`src/snapshot.rs.orig`) shipped inside gpuviewer-tui. Each crate
/// holds byte-identical copies of the root license files, and no merge/editor debris
/// sits in any crate's src/ or tests/.
#[test]
fn every_crate_ships_the_license_texts_and_no_merge_debris() {
    for lic in ["LICENSE-MIT", "LICENSE-APACHE"] {
        let root = std::fs::read(repo().join(lic)).unwrap();
        for c in CRATES {
            let p = repo().join("crates").join(c).join(lic);
            let copy = std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            assert!(copy == root, "{} differs from the root {lic}", p.display());
        }
    }
    fn walk(dir: &Path, bad: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                walk(&p, bad);
            } else if [".orig", ".rej", ".bak", ".swp"]
                .iter()
                .any(|s| name.ends_with(s))
                || name.ends_with('~')
            {
                bad.push(p);
            }
        }
    }
    let mut bad = Vec::new();
    for c in CRATES {
        for sub in ["src", "tests"] {
            let d = repo().join("crates").join(c).join(sub);
            if d.is_dir() {
                walk(&d, &mut bad);
            }
        }
    }
    assert!(bad.is_empty(), "merge/editor debris would ship: {bad:?}");
}

/// Shell-style match of one `/`-separated path against a pattern: `**` spans any number
/// of directories (zero included), `*` any run of characters inside one name.
fn glob(pat: &str, path: &str) -> bool {
    fn name(p: &str, s: &str) -> bool {
        match p.split_once('*') {
            None => p == s,
            Some((pre, post)) => {
                s.len() >= pre.len() + post.len() && s.starts_with(pre) && s.ends_with(post)
            }
        }
    }
    fn segs(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => segs(&p[1..], s) || (!s.is_empty() && segs(p, &s[1..])),
            (Some(a), Some(b)) => name(a, b) && segs(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let p: Vec<&str> = pat.split('/').collect();
    let s: Vec<&str> = path.split('/').collect();
    segs(&p, &s)
}

#[test]
fn the_package_allowlist_glob_matches_what_it_says() {
    assert!(glob("src/**/*.rs", "src/lib.rs"));
    assert!(glob("src/**/*.rs", "src/a/b/c.rs"));
    assert!(!glob("src/**/*.rs", "src/a/b/c.rs.orig"));
    assert!(!glob("tests/*.rs", "tests/common/schema.rs"));
    assert!(glob("tests/fixtures/**", "tests/fixtures/a/b"));
    assert!(!glob("tests/fixtures/**", "tests/other"));
    assert!(glob("Cargo.toml", "Cargo.toml"));
    assert!(!glob("Cargo.toml", "Cargo.toml.bak"));
}

/// Grading cycle 4, row 10.2: nothing checked what `cargo package` actually puts in a
/// tarball — the debris guard above walks only src/ and tests/ on disk, so a stray file
/// at a crate root, in fonts/ or examples/, or any file no build or test needs, would
/// ship to crates.io unseen. Every file `cargo package --list` names must match the
/// crate's allowlist below, no editor/merge debris may appear anywhere, every core
/// fixture tree must be one a packaged test reads, and the tui tarball carries none of
/// the repository-wide checks (this file, code_quality.rs) that need `../../` to run.
#[test]
fn every_crate_tarball_holds_only_allowlisted_files() {
    const COMMON: [&str; 8] = [
        ".cargo_vcs_info.json",
        "Cargo.lock",
        "Cargo.toml",
        "Cargo.toml.orig",
        "LICENSE-APACHE",
        "LICENSE-MIT",
        "README.md",
        "src/**/*.rs",
    ];
    let own: [(&str, &[&str]); 6] = [
        (
            "core",
            &[
                "examples/macos_probe.rs",
                "tests/*.rs",
                "tests/nvml_stub/stub.rs",
                "tests/fixtures/**",
            ],
        ),
        ("history", &["tests/*.rs"]),
        ("ipc", &[]),
        (
            "tui",
            &[
                "build.rs",
                "tests/*.rs",
                "tests/common/*.rs",
                // launch_artifacts.rs's submodules (`mod nvml_faulted;`): the target
                // does not compile from the tarball without them.
                "tests/launch_artifacts/*.rs",
                "tests/goldens/*.txt",
            ],
        ),
        ("tray", &["build.rs"]),
        (
            "gui",
            &[
                "build.rs",
                "fonts/*.ttf",
                "fonts/OFL.txt",
                "tests/*.rs",
                "tests/goldens/*.sha256",
                // The platform-independent golden fingerprints (goldens.rs).
                "tests/goldens/*.fingerprint",
            ],
        ),
    ];
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // A fork like every other in this file: held under the exec lock (the ETXTBSY race).
    #[cfg(unix)]
    let _serial = exec_serial();
    for (dir, extra) in own {
        let pkg = format!("gpuviewer-{dir}");
        // --offline: the workspace resolves from the cache the build just filled; a test
        // never touches the network. --allow-dirty: list what a publish from THIS tree
        // would carry, untracked files included — exactly where debris hides.
        let out = std::process::Command::new(&cargo)
            .current_dir(repo())
            .args([
                "package",
                "--list",
                "--allow-dirty",
                "--offline",
                "-p",
                &pkg,
            ])
            .output()
            .expect("spawn cargo package --list");
        assert!(
            out.status.success(),
            "cargo package --list -p {pkg} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let list: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().replace('\\', "/"))
            .filter(|l| !l.is_empty())
            .collect();
        assert!(
            list.iter().any(|f| f == "Cargo.toml") && list.iter().any(|f| f.starts_with("src/")),
            "{pkg}: implausible listing {list:?}"
        );
        for f in &list {
            assert!(
                COMMON.iter().chain(extra.iter()).any(|p| glob(p, f)),
                "{pkg} would ship {f}, which is on no allowlist — exclude it from the \
                 crate or add it here with a reason"
            );
            let name = f.rsplit('/').next().unwrap();
            let debris = [".orig", ".rej", ".bak", ".swp", ".tmp", ".DS_Store"]
                .iter()
                .any(|s| name.ends_with(s))
                || name.ends_with('~');
            assert!(
                !debris || f == "Cargo.toml.orig",
                "{pkg} would ship editor/merge debris: {f}"
            );
        }
        if dir == "core" {
            // Every fixture tree is read by a packaged source or test (by name).
            let sources: String = list
                .iter()
                .filter(|f| f.ends_with(".rs"))
                .map(|f| read(&format!("crates/core/{f}")))
                .collect();
            let mut trees: Vec<&str> = list
                .iter()
                .filter_map(|f| f.strip_prefix("tests/fixtures/"))
                .filter_map(|f| f.split_once('/').map(|(d, _)| d))
                .collect();
            trees.dedup();
            assert!(trees.len() >= 20, "{trees:?}");
            for t in trees {
                assert!(
                    sources.contains(t),
                    "core ships fixture tree {t}, which no packaged test reads"
                );
            }
        }
        if dir == "tui" {
            for repo_wide in ["tests/packaging.rs", "tests/code_quality.rs"] {
                assert!(
                    !list.iter().any(|f| f == repo_wide),
                    "{repo_wide} reads ../../ and cannot run from the tarball"
                );
            }
        }
    }
}

/// Grading cycle 4, rows 10.4/11.1/16.2. The tap's daily cron had never fired (its
/// Actions tab held only a manual run), yet the README and install guide promised a bump
/// "within a day" and a brew audit/install/test gate that runs only on Linux before the
/// commit; the site said checksums are verified "before anything lands on disk" (the
/// installers download into a temp dir first); the install guide sent GUI builders to
/// headers no build needs. The release checklist lacked the push, the CHANGELOG date and
/// the Pages check.
#[test]
fn install_claims_and_the_release_day_steps_match_what_happens() {
    for f in ["README.md", "docs/packaging/installing.md"] {
        let t = read(f);
        assert!(
            !t.contains("within a day") && !t.contains("up to a day"),
            "{f}: the tap's schedule has never fired; promise no delay"
        );
        assert!(
            t.contains("on Linux"),
            "{f}: the pre-commit gate is Linux-only"
        );
    }
    let install = read("docs/packaging/installing.md");
    assert!(install.contains("run by hand on release day"));
    assert!(install.contains("the macOS install and test (the\ntap's `test.yml`) run right after"));
    assert!(!install.contains("libxkbcommon-dev"));
    assert!(install.contains("no system packages or headers are needed to build any of the three"));
    assert!(install.contains("a C compiler (SQLite is bundled"));
    // ...which ci.yml proves: it installs no packages before building the GUI.
    let ci = read(".github/workflows/ci.yml");
    let test_job = &ci[ci.find("\n  test:").unwrap()..ci.find("\n  msrv:").unwrap()];
    assert!(!test_job.contains("libxkbcommon-dev") && !test_job.contains("libwayland-dev"));
    let site = read("docs/index.html");
    assert!(!site.contains("lands on disk"));
    assert!(site.contains("verify a SHA-256 checksum\n      before anything is installed"));
    for (sh, verify, install_step) in [
        ("install.sh", "\nsha_check \"$work\"", "install -m"),
        ("install.ps1", "Get-FileHash", "Copy-Item"),
    ] {
        let s = read(sh);
        let (v, i) = (s.find(verify), s.rfind(install_step));
        assert!(
            v.is_some() && i.is_some() && v < i,
            "{sh}: the checksum is checked before the install step"
        );
    }

    let c = read("docs/release-checklist.md");
    let launch = &c[c.find("## Release and launch").expect("release section")..];
    let order = [
        "- [ ] **Push** the release branch and open the release PR",
        "- [ ] **CHANGELOG** — replace \"0.3.0 — unreleased\" with the release date",
        "- [ ] **CI green on the release SHA**",
        "- [ ] **Merge to main**",
        "- [ ] **Pages** — after the merge, the `pages-build-deployment` run for `main` is green",
        "- [ ] **Tag**",
        "- [ ] **crates.io**",
        "- [ ] **Homebrew** — dispatch the tap's `bump.yml` by hand",
        "- [ ] **Repository metadata**",
        "- [ ] **Launch**",
    ];
    let mut at = 0;
    for step in order {
        let i = launch[at..]
            .find(step)
            .unwrap_or_else(|| panic!("release checklist lacks (or misorders) {step:?}"));
        at += i + step.len();
    }
    assert!(launch.contains(gpuviewer_ipc::about::SITE_URL));
}

/// Grading cycle 4, row 9.2: the Windows/macOS test floors came from macro expansion and
/// "cfg-reasoned increments", not from a real `--list` run. The floor comment now names
/// the CI run whose logs the columns were copied from, and no derivation wording is left.
#[test]
fn ci_floors_name_the_ci_run_they_were_copied_from() {
    let ci = read(".github/workflows/ci.yml");
    let step = ci.find("- name: Test-count floors").expect("floor step");
    let comment = &ci[ci[..step].rfind("\n\n").expect("comment start")..step];
    assert!(
        comment.contains("Floors = REAL `cargo test <target> -- --list` counts"),
        "{comment}"
    );
    let run = "https://github.com/singhpratech/gpuviewer/actions/runs/";
    let i = comment
        .find(run)
        .expect("the floor comment names a CI run URL")
        + run.len();
    assert!(
        comment[i..]
            .chars()
            .take_while(char::is_ascii_digit)
            .count()
            >= 8,
        "{comment}"
    );
    for derived in [
        "macro-expanding",
        "cfg-reasoned",
        "replace with the first CI run",
    ] {
        assert!(
            !comment.contains(derived),
            "floor comment still says {derived:?}"
        );
    }
    // The step itself enumerates with `--list` on every OS.
    assert!(ci[step..].contains("cargo test \"$@\" -- --list | grep -c ': test$'"));
}

/// Grading cycle 4, row 8.2: doctor prints the home directory as `~`, so the hardware
/// report form and the README no longer tell the reporter to edit the path out by hand.
#[test]
fn the_report_form_trusts_doctor_to_hide_the_home_directory() {
    for f in [".github/ISSUE_TEMPLATE/hardware-report.yml", "README.md"] {
        let t = read(f);
        assert!(
            !t.contains("edit that out") && !t.contains("which you can edit out"),
            "{f}"
        );
        assert!(t.contains("home directory shown as `~`"), "{f}");
    }
    assert!(read("crates/tui/src/doctor.rs").contains("home::scrub("));
}

/// Grading cycle 3, row 15: the terminal and tray launcher entries still said "GPU
/// flight recorder" in every desktop menu, beside the GUI entry's tagline. Every shipped
/// string a desktop shows — the three .desktop Comments, the AppImage's own entries, the
/// tray's autostart entry and the systemd unit — carries the tagline's "task manager
/// that remembers", and none of them (nor any crate description) the old pitch.
#[test]
fn shipped_launcher_text_carries_the_tagline_not_the_old_pitch() {
    let core = "task manager that remembers";
    assert!(gpuviewer_ipc::TAGLINE.contains(core));
    let mut lines: Vec<(String, String)> = Vec::new();
    for f in DESKTOP {
        lines.push((f.to_string(), key(&desktop_entry(f), "Comment")));
    }
    for (f, prefix) in [
        ("tools/make-appimage.sh", "Comment="),
        ("crates/tray/src/autostart.rs", "Comment="),
        ("docs/packaging/gpuviewer.service", "Description="),
    ] {
        let found: Vec<String> = read(f)
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with(prefix))
            .map(String::from)
            .collect();
        assert!(!found.is_empty(), "{f}: no {prefix} line");
        lines.extend(found.into_iter().map(|l| (f.to_string(), l)));
    }
    for (f, l) in &lines {
        assert!(l.contains(core), "{f}: {l}");
        assert!(
            !l.to_ascii_lowercase().contains("flight recorder"),
            "{f}: {l}"
        );
    }
    for c in CRATES {
        let m = read(&format!("crates/{c}/Cargo.toml"));
        for l in m.lines().filter(|l| l.starts_with("description")) {
            assert!(!l.contains("flight recorder"), "crates/{c}: {l}");
        }
    }
}

/// Checklist cycle 2 (A-checklist 6.2): docs/performance.md promises measured numbers
/// only, "except what is labeled extrapolated". It carried an unlabeled 16-GPU PCIe
/// projection and a before/after recorder CPU figure no run on the page produced. Every
/// paragraph that projects (`≈`, "would be", "at N GPUs") must say "extrapolated", and
/// the unsourced figure must not come back.
#[test]
fn performance_doc_labels_every_projection() {
    let doc = read("docs/performance.md");
    for para in doc.split("\n\n") {
        let lower = para.to_ascii_lowercase();
        let projects =
            para.contains('≈') || lower.contains(" would be ") || lower.contains("at 16 gpus");
        if projects {
            assert!(
                lower.contains("extrapolated"),
                "an unlabeled projection in docs/performance.md:\n{para}"
            );
        }
    }
    assert!(
        !doc.contains("4.6% to 1.9%"),
        "a CPU figure no command on the page measured"
    );
    assert!(doc.contains("labeled\n**extrapolated**") || doc.contains("labeled **extrapolated**"));
}

/// Checklist cycle 3 (A-checklist 11.1): the site said idle backoff means "polling does
/// not keep the GPU awake", the r/linux draft "monitoring doesn't keep them awake", and
/// docs/honesty.md, `--help` and the GUI's idle banner said the same or "to save power".
/// Only the cadence is measured; the wake state never was (and the project's own research
/// found polling keeping Optimus dGPUs awake). While docs/performance.md still says
/// "GPU sleep (not measured)", no shipped surface may claim a sleep/power effect — publish
/// the measurement there first, then retitle that section and this test with it.
#[test]
fn no_page_claims_the_idle_backoff_lets_the_gpu_sleep() {
    let perf = read("docs/performance.md");
    assert!(
        perf.contains("\n## GPU sleep (not measured)\n"),
        "performance.md must state the wake-state effect is unmeasured (or publish it)"
    );
    let mut surfaces: Vec<String> = [
        "README.md",
        "CHANGELOG.md",
        "docs/index.html",
        "docs/guide.md",
        "docs/honesty.md",
        "docs/architecture.md",
        "docs/packaging/installing.md",
        "crates/gui/README.md",
        "crates/tray/README.md",
        "crates/tui/src/cli.rs",
        "crates/tui/src/ui/footer.rs",
        "crates/gui/src/why.rs",
    ]
    .map(String::from)
    .to_vec();
    for e in std::fs::read_dir(repo().join("docs/launch")).unwrap() {
        let name = e.unwrap().file_name().into_string().unwrap();
        surfaces.push(format!("docs/launch/{name}"));
    }
    let claims = [
        "keep them awake",
        "keep the gpu awake",
        "keep gpus awake",
        "keeps gpus awake",
        "keeps the gpu awake",
        "keep it awake",
        "lets it sleep",
        "let it sleep",
        "lets the gpu sleep",
        "save power",
        "saves power",
        "saving power",
    ];
    for f in &surfaces {
        // Collapse wrapping (Markdown/HTML line breaks, Rust `\n\` continuations) so a
        // claim split across lines is still one phrase.
        let flat = read(f)
            .to_ascii_lowercase()
            .replace("\\n", " ")
            .replace('\\', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for c in claims {
            assert!(!flat.contains(c), "{f} claims an unmeasured effect: {c:?}");
        }
    }
}

/// One narration shape per alternative: `{}` is a value (one or more characters, never a
/// line break, an em dash, a parenthesis or a `;` — so a hole cannot swallow an invented
/// aside), `|` marks where two separate `format!` pieces of the source are joined. Every
/// literal piece of 3+ characters must appear in one of `src` (string-continuation
/// folded), so a narration reworded in the code fails here until the docs follow it.
struct Shape {
    kind: &'static str,
    src: &'static [&'static str],
    title: &'static [&'static str],
    evidence: &'static [&'static str],
}

const SHAPES: &[Shape] = &[
    Shape {
        kind: "throttle_start",
        src: &["crates/core/src/events/throttle.rs"],
        title: &[
            "{} began throttling ({})| — clocks {}→{} MHz",
            "{} began throttling ({})",
        ],
        evidence: &[
            "throttle bits: [{}]|; driver reasons: {}|; {}°C vs {}°C slowdown threshold",
            "throttle bits: [{}]|; {}°C vs {}°C slowdown threshold",
            "throttle bits: [{}]|; driver reasons: {}",
            "throttle bits: [{}]",
        ],
    },
    Shape {
        kind: "throttle_end",
        src: &["crates/core/src/events/throttle.rs"],
        title: &["{} stopped throttling| after {}", "{} stopped throttling"],
        evidence: &[
            "throttle bits cleared|; clocks recovered to {} MHz under load",
            "throttle bits cleared|; clocks now {} MHz with the GPU idle ({}% util)",
            "throttle bits cleared|; clocks now {} MHz ({} MHz at the episode's peak)",
            "throttle bits cleared|; clocks now {} MHz",
            "throttle bits cleared",
        ],
    },
    Shape {
        kind: "power_limit_changed",
        src: &["crates/core/src/events/device.rs"],
        title: &[
            "{} power limit |lowered| {}→{} W",
            "{} power limit |raised| {}→{} W",
        ],
        evidence: &[
            "enforced power limit read {} mW, now {} mW|; drawing {} W at the change",
            "enforced power limit read {} mW, now {} mW",
        ],
    },
    Shape {
        kind: "ecc_error",
        src: &["crates/core/src/events/device.rs"],
        title: &[
            "{} reported {} new uncorrectable ECC memory error|s| ({} since driver load)",
            "{} reported {} new uncorrectable ECC memory error| ({} since driver load)",
        ],
        evidence: &[],
    },
    Shape {
        kind: "pcie_link_degraded",
        src: &["crates/core/src/events/device.rs"],
        title: &[
            "{} PCIe link likely degraded — Gen{}| x{}| under load for {} (supports Gen{})",
            "{} PCIe link likely degraded — Gen{} under load for {} (supports Gen{})",
        ],
        evidence: &[
            "link generation at or below Gen{} for {} while device util averaged \
                     {}% (≥{}% every tick); reported maximum Gen{} (width x{} reported max, \
                     not judged). Links slow down at idle by design, so only a busy GPU is \
                     judged; a riser, a loose seat, or signal integrity are common causes",
        ],
    },
    Shape {
        kind: "process_attached",
        src: &["crates/core/src/events/process.rs"],
        title: &[
            "{} (pid {}) attached to {}|, using {}",
            "{} (pid {}) attached to {}",
        ],
        evidence: &["new {} client in process list"],
    },
    Shape {
        kind: "process_exited",
        src: &["crates/core/src/events/process.rs"],
        title: &["{} (pid {}) left {}|, freeing {}", "{} (pid {}) left {}"],
        evidence: &["pid {} no longer in process list; last seen holding {}"],
    },
    Shape {
        kind: "vram_pressure",
        src: &["crates/core/src/events/vram.rs"],
        title: &[
            "{} VRAM {}% and climbing ~{}/min — likely full in ~{} min| (largest holder: {} \
             pid {})",
            "{} VRAM {}% and climbing ~{}/min — likely full in ~{} min",
        ],
        evidence: &["used {}/{} ({}%); slope +{}/min over last {} min (linear extrapolation)"],
    },
    Shape {
        kind: "idle_gap",
        src: &[
            "crates/core/src/events/idle.rs",
            "crates/core/src/events/process.rs",
        ],
        title: &[
            "{} sat idle {} while |{} (pid {}) stayed attached| — likely a dataloader \
                  or checkpoint stall",
        ],
        evidence: &[
            "util {}% → mean {}% over {} ({}..{} ms); |{} (pid {}) held {}| (its own util \
             peaked at {}% before the gap)| for the whole gap",
            "util {}% → mean {}% over {} ({}..{} ms); |{} (pid {}) held {}| for the whole gap",
        ],
    },
    Shape {
        kind: "hang_suspected",
        src: &["crates/core/src/events/hang.rs"],
        title: &[
            "{}: {} (pid {}) likely hung — held {} for {} with zero GPU activity, \
                  process still alive",
        ],
        evidence: &[],
    },
    Shape {
        kind: "cpu_spillover",
        src: &["crates/core/src/events/spillover.rs"],
        title: &[
            "{} (pid {}) loaded {} but {} is ~idle while its CPU runs hot — likely \
                  partial CPU offload (model may not fit in VRAM)",
        ],
        evidence: &[],
    },
    Shape {
        kind: "xid_error",
        src: &["crates/tui/src/collector/narrate.rs"],
        title: &[
            "GPU{}| driver reported Xid {}|: {}| ({} pid {})",
            "GPU{}| driver reported Xid {}|: {}",
            "GPU{}| driver reported Xid {}| ({} pid {})",
            "GPU{}| driver reported Xid {}",
        ],
        evidence: &[],
    },
    Shape {
        kind: "host_suspended",
        src: &["crates/tui/src/collector/narrate.rs"],
        title: &[
            "host likely asleep for {} ({}–{}) — nothing was recorded; the gap is the \
                  machine suspended, not the GPU idle",
        ],
        evidence: &[],
    },
    Shape {
        kind: "recording_started",
        src: &["crates/tui/src/collector/narrate.rs"],
        title: &["recording started — gpuviewer {}"],
        evidence: &["gpuviewer {}; interval {}; backends: {} ({} {}); db {}"],
    },
    Shape {
        kind: "collector_stall",
        src: &["crates/tui/src/collector.rs"],
        title: &[
            "collection stalled {} — no frames were taken; the data gap is recorded, \
                  last good frame at {}",
        ],
        evidence: &[],
    },
];

enum Tok {
    Lit(String),
    Hole,
}

fn shape_tokens(shape: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    for (i, lit) in shape.replace('|', "").split("{}").enumerate() {
        if i > 0 {
            out.push(Tok::Hole);
        }
        if !lit.is_empty() {
            out.push(Tok::Lit(lit.to_string()));
        }
    }
    out
}

fn shape_matches(toks: &[Tok], s: &str) -> bool {
    match toks.first() {
        None => s.is_empty(),
        Some(Tok::Lit(l)) => s
            .strip_prefix(l.as_str())
            .is_some_and(|r| shape_matches(&toks[1..], r)),
        Some(Tok::Hole) => {
            for (i, c) in s.char_indices() {
                if matches!(c, '—' | '\n' | '(' | ')' | ';') {
                    return false;
                }
                if shape_matches(&toks[1..], &s[i + c.len_utf8()..]) {
                    return true;
                }
            }
            false
        }
    }
}

fn matches_any(shapes: &[&str], s: &str) -> bool {
    shapes.iter().any(|t| shape_matches(&shape_tokens(t), s))
}

/// Rust source with `\`-newline string continuations folded the way the compiler does.
fn folded_source(rel: &str) -> String {
    let src = read(rel).replace("\r\n", "\n");
    let mut out = String::with_capacity(src.len());
    let mut rest = src.as_str();
    while let Some(i) = rest.find("\\\n") {
        out.push_str(&rest[..i]);
        rest = rest[i + 2..].trim_start();
    }
    out.push_str(rest);
    out
}

/// Every ``- `[fact]` …`` / ``- `[likely]` …`` bullet (continuation lines joined) and
/// every `report`-style `HH:MM:SS  LEVEL  [tier]  …` line of a Markdown page.
fn quoted_narrations(md: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lines: Vec<&str> = md.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        let bullet = ["- `[fact]` ", "- `[likely]` "]
            .iter()
            .find_map(|p| l.strip_prefix(p));
        if let Some(first) = bullet {
            let mut q = first.trim().to_string();
            while i + 1 < lines.len() && lines[i + 1].starts_with("  ") {
                i += 1;
                q.push(' ');
                q.push_str(lines[i].trim());
            }
            out.push(q);
        } else if l.len() > 10 && l.as_bytes()[2] == b':' && l.as_bytes()[5] == b':' {
            for tier in ["[fact]", "[likely]"] {
                if let Some(at) = l.find(tier) {
                    out.push(l[at + tier.len()..].trim().to_string());
                }
            }
        }
        i += 1;
    }
    out
}

/// "21.4 GiB" / "41 MiB" in MiB.
fn mib(s: &str) -> f64 {
    let (n, unit) = s
        .trim()
        .split_once(' ')
        .unwrap_or_else(|| panic!("size {s:?}"));
    let n: f64 = n.parse().unwrap_or_else(|_| panic!("size {s:?}"));
    match unit {
        "GiB" => n * 1024.0,
        "MiB" => n,
        _ => panic!("unit {s:?}"),
    }
}

fn between<'a>(s: &'a str, a: &str, b: &str) -> &'a str {
    let i = s.find(a).unwrap_or_else(|| panic!("{a:?} in {s:?}")) + a.len();
    let j = s[i..]
        .find(b)
        .unwrap_or_else(|| panic!("{b:?} after {a:?} in {s:?}"))
        + i;
    &s[i..j]
}

/// A vram_pressure title + evidence whose numbers agree the way the product computes them
/// (`session::VramTrend::pressure`: eta = (total − used) / slope, frac = used / total),
/// allowing only the rounding the narration itself applies.
fn vram_numbers_agree(title: &str, evidence: &str) -> Result<(), String> {
    let pct: f64 = between(title, "VRAM ", "% and").parse().unwrap();
    let slope_t = mib(between(title, "climbing ~", "/min"));
    let eta: f64 = between(title, "likely full in ~", " min").parse().unwrap();
    let used = mib(between(evidence, "used ", "/"));
    let total = mib(between(evidence, "/", " ("));
    let pct_e: f64 = between(evidence, " (", "%)").parse().unwrap();
    let slope = mib(between(evidence, "slope +", "/min"));
    if slope != slope_t {
        return Err(format!("title slope {slope_t} vs evidence {slope}"));
    }
    // used/total are printed to 0.1 GiB (±51.2 MiB each), the slope to 1 MiB (±0.5).
    let (r_val, r_slope) = (51.2, 0.5);
    let frac_lo = (used - r_val) / (total + r_val) * 100.0;
    let frac_hi = (used + r_val) / (total - r_val) * 100.0;
    if pct_e < frac_lo - 0.05 || pct_e > frac_hi + 0.05 || (pct - pct_e).abs() > 0.5 {
        return Err(format!("{pct}% / {pct_e}% vs {used}/{total} MiB"));
    }
    let eta_lo = (total - used - 2.0 * r_val) / (slope + r_slope);
    let eta_hi = (total - used + 2.0 * r_val) / (slope - r_slope);
    if eta < eta_lo - 0.5 || eta > eta_hi + 0.5 {
        return Err(format!(
            "ETA ~{eta} min, but (total − used) / slope is {eta_lo:.1}..{eta_hi:.1} min"
        ));
    }
    Ok(())
}

#[test]
fn the_vram_check_rejects_the_old_hero_numbers() {
    // The pre-fix hero: 2.6 GiB free at 41 MiB/min is ~65 min, not ~26.
    let ev = "used 21.4 GiB/24.0 GiB (89.2%); slope +41 MiB/min over last 3.0 min (linear \
              extrapolation)";
    let bad = "GPU0 VRAM 89% and climbing ~41 MiB/min — likely full in ~26 min";
    assert!(vram_numbers_agree(bad, ev).is_err());
    let good = "GPU0 VRAM 89% and climbing ~41 MiB/min — likely full in ~65 min";
    assert_eq!(vram_numbers_agree(good, ev), Ok(()));
    // ...and the old wording is not a shape gpuviewer emits.
    let titles = SHAPES.iter().flat_map(|s| s.title.iter().copied());
    let all: Vec<&str> = titles.collect();
    for old in [
        "GPU0 throttling — thermal",
        "Throttling ended — clocks recovered",
        "VRAM likely to run out in ~26 min",
        "GPU likely starved for 4m12s — dataloader stall",
        "GPU0 PCIe link likely degraded — Gen1 x16 under load (supports Gen4)",
        "GPU0 driver reported Xid 79 (Linux, from the kernel log)",
    ] {
        assert!(
            !matches_any(&all, old),
            "{old:?} must not pass as a narration"
        );
    }
}

/// Checklist row 11.1: the site's hero tape was hand-written, unlabeled data that called
/// itself "a night that actually happened … because it is a recording", with narrations
/// gpuviewer never emits ("GPU0 throttling — thermal") and a VRAM ETA of ~26 min where
/// its own evidence (2.6 GiB free at 41 MiB/min) gives ~65. Now the hero says it is an
/// illustration; every narration quoted on the site, in the README/guide and in the
/// launch drafts has a shape the code emits (and those shapes are found in the code); and
/// the site's numbers agree with each other the way the product computes them.
#[test]
fn site_and_draft_narrations_are_gpuviewers_own_words() {
    // The shapes are the code's: every literal piece is in the cited source.
    for s in SHAPES {
        let src: String = s.src.iter().map(|f| folded_source(f)).collect();
        for shape in s.title.iter().chain(s.evidence) {
            for piece in shape.split('|').flat_map(|p| p.split("{}")) {
                if piece.chars().count() >= 3 {
                    assert!(
                        src.contains(piece),
                        "{}: {piece:?} (of {shape:?}) is not in {:?}",
                        s.kind,
                        s.src
                    );
                }
            }
        }
    }

    // --- the site's hero ----------------------------------------------------------
    let site = read("docs/index.html").replace("\r\n", "\n");
    let head = between(&site, "<div class=\"rec-head\">", "</div>");
    assert!(
        head.contains("Illustration — a simulated night, not a recording"),
        "the hero tape must say it is an illustration: {head}"
    );
    assert!(
        !head.contains("Recording<") && !head.contains("recorded<"),
        "{head}"
    );
    for lie in [
        "actually happened",
        "because it is a recording",
        "class=\"live\"",
    ] {
        assert!(!site.contains(lie), "site still says {lie:?}");
    }
    let script = between(&site, "var EVENTS = [", "\n  ];");
    let mut events: Vec<(u32, String, String, String)> = Vec::new();
    for entry in script.split("{ t:").skip(1) {
        let t: u32 = entry[..entry.find(',').unwrap()].trim().parse().unwrap();
        let kind = between(entry, "kind: '", "'").to_string();
        let title = between(entry, "title: '", "'").to_string();
        let ev = between(entry, "ev: '", "'").to_string();
        events.push((t, kind, title, ev));
    }
    assert!(events.len() >= 6, "{events:?}");
    for (_, kind, title, ev) in &events {
        let shape = SHAPES
            .iter()
            .find(|s| s.kind == kind.as_str())
            .unwrap_or_else(|| panic!("site event kind {kind:?} has no shape here"));
        assert!(
            matches_any(shape.title, title),
            "site {kind} title is not gpuviewer's wording: {title:?}"
        );
        assert!(
            matches_any(shape.evidence, ev),
            "site {kind} evidence is not gpuviewer's wording: {ev:?}"
        );
        if kind == "vram_pressure" {
            vram_numbers_agree(title, ev).unwrap_or_else(|e| panic!("site: {e}"));
        }
        if kind == "idle_gap" {
            // The gap's own span (ms) is the duration both sentences state.
            let dur = between(title, "sat idle ", " while");
            assert_eq!(between(ev, " over ", " ("), dur);
            let (a, b) = between(ev, " (", " ms)").split_once("..").unwrap();
            let span_s = (b.parse::<u64>().unwrap() - a.parse::<u64>().unwrap()) / 1000;
            assert_eq!(format!("{}m {}s", span_s / 60, span_s % 60), dur);
        }
    }
    // A throttle episode's stated length is the distance between its two ticks.
    let at = |k: &str| events.iter().find(|e| e.1 == k).unwrap();
    let (start, end) = (at("throttle_start"), at("throttle_end"));
    let held = &end.2[end.2.find(" after ").unwrap() + " after ".len()..];
    assert_eq!(held, format!("{}m 0s", end.0 - start.0));
    // The card's static (no-JS) read-back is the event the playhead opens on.
    let opens: u32 = between(&site, "var at = ", ";").trim().parse().unwrap();
    let first = events.iter().rev().find(|e| e.0 <= opens).unwrap();
    assert!(site.contains(&format!("id=\"r-kind\">{}<", first.1)));
    assert!(site.contains(&format!("id=\"r-title\">{}<", first.2)));
    assert!(site.contains(&format!("id=\"r-ev\">{}<", first.3)));

    // --- every quoted narration in the docs and the launch drafts -----------------
    let mut pages: Vec<String> = [
        "README.md",
        "docs/guide.md",
        "crates/gui/README.md",
        "crates/tray/README.md",
    ]
    .map(String::from)
    .to_vec();
    for e in std::fs::read_dir(repo().join("docs/launch")).unwrap() {
        let name = e.unwrap().file_name().into_string().unwrap();
        pages.push(format!("docs/launch/{name}"));
    }
    let titles: Vec<&str> = SHAPES
        .iter()
        .flat_map(|s| s.title.iter().copied())
        .collect();
    let mut checked = 0;
    for page in &pages {
        let md = read(page).replace("\r\n", "\n");
        let mut quotes = quoted_narrations(&md);
        if page.starts_with("docs/launch/") {
            // Prose quotes in the drafts: any "…" holding an em dash is a narration.
            for q in md.split('"').skip(1).step_by(2) {
                if q.contains(" — ") && !q.contains('<') {
                    quotes.push(q.split_whitespace().collect::<Vec<_>>().join(" "));
                }
            }
        }
        for q in quotes {
            assert!(
                matches_any(&titles, &q),
                "{page}: {q:?} is not a narration gpuviewer emits"
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 20,
        "only {checked} quoted narrations found — extraction broke?"
    );
}

/// Files a user reads to decide what to install or to learn the product: the README, the
/// install guide and the text shipped inside the archives, the site, the long-form guides,
/// the launch drafts and the release notes' source.
const USER_FACING_DOCS: &[&str] = &[
    "README.md",
    "CHANGELOG.md",
    "crates/gui/README.md",
    "crates/tray/README.md",
    "docs/guide.md",
    "docs/honesty.md",
    "docs/performance.md",
    "docs/index.html",
    "docs/manual/README.md",
    "docs/packaging/installing.md",
    "docs/packaging/INSTALL-macos.txt",
    "docs/packaging/README-windows.txt",
    "docs/launch/README.md",
    "docs/launch/show-hn.md",
    "docs/launch/reddit-rust.md",
    "docs/launch/reddit-linux.md",
    "docs/launch/reddit-localllama.md",
    "docs/launch/reddit-nvidia.md",
    "docs/launch/this-week-in-rust.md",
    "docs/launch/urlo-update.md",
    "packaging/README.md",
];

/// Every bare `v1` / `v1.5` / `v2` word in `text` that is not the NDJSON stream's own
/// version (`ndjson-v1`, `NDJSON v1`, "additive fields only within v1"). Version-like
/// words with more digits (`v1.0`, `v3.0`, `v0.2.2`) are not roadmap labels.
fn roadmap_labels(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut hits = Vec::new();
    for (i, _) in text.match_indices('v') {
        if i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_') {
            continue;
        }
        let rest = &text[i + 1..];
        let label = if rest.starts_with("1.5") {
            "v1.5"
        } else if rest.starts_with('1') {
            "v1"
        } else if rest.starts_with('2') {
            "v2"
        } else {
            continue;
        };
        let after = &text[i + label.len()..];
        let mut it = after.chars();
        let next = it.next();
        let next_digit = it.next().is_some_and(|c| c.is_ascii_digit());
        if next.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            || (next == Some('.') && next_digit)
        {
            continue; // v1.0, v20, v2x: a different token
        }
        let before = &text[..i];
        if label == "v1"
            && ["ndjson-", "NDJSON ", "within "]
                .iter()
                .any(|p| before.ends_with(p))
        {
            continue;
        }
        let line = text[..i].matches('\n').count() + 1;
        hits.push(format!("line {line}: {label}"));
    }
    hits
}

/// Checklist row 11 (cycle 5): installing.md said "Linux from v1, Windows from v1.5, macOS
/// Apple Silicon from v2" and titled its sections "Windows (x86_64), from v1.5" / "macOS
/// (Apple Silicon), from v2". Those are internal roadmap milestones, not product versions:
/// the product is 0.3.0 and its Windows and macOS assets ship today, so a reader took them
/// to mean "not supported in the version I am installing". User-facing docs state the
/// platforms plainly, and every in-page link in the install guide still lands on a heading.
#[test]
fn user_docs_name_platforms_not_roadmap_milestones() {
    assert_eq!(
        roadmap_labels("Linux from v1, Windows from v1.5, macOS from v2."),
        ["line 1: v1", "line 1: v1.5", "line 1: v2"]
    );
    assert!(
        roadmap_labels("ndjson-v1.md, NDJSON v1, within v1, gpu_metrics v1.0, v0.3.0").is_empty()
    );
    for f in USER_FACING_DOCS {
        let hits = roadmap_labels(&read(f));
        assert!(
            hits.is_empty(),
            "{f} presents roadmap labels as versions (the product is {}): {hits:?}",
            env!("CARGO_PKG_VERSION")
        );
    }

    let install = read("docs/packaging/installing.md");
    let flat = install.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(
        flat.contains(
            "Prebuilt binaries cover Linux x86_64, Windows x86_64 and macOS on Apple Silicon"
        ),
        "the install guide states the shipped platforms plainly"
    );
    assert!(flat.contains("[platform table](../../README.md#platform-support)"));
    assert!(read("README.md").contains("\n## Platform support\n"));
    // GitHub's heading slug: lowercase, keep alphanumerics, '-' and '_', spaces become '-'.
    let slug = |h: &str| -> String {
        h.trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '-' || *c == '_')
            .map(|c| if c == ' ' { '-' } else { c })
            .collect()
    };
    let mut in_code = false;
    let mut anchors = Vec::new();
    for line in install.lines() {
        if line.starts_with("```") {
            in_code = !in_code;
        } else if !in_code && line.starts_with('#') {
            anchors.push(slug(line.trim_start_matches('#')));
        }
    }
    for heading in ["windows-x86_64", "macos-apple-silicon"] {
        assert!(anchors.iter().any(|a| a == heading), "{anchors:?}");
    }
    let mut links = 0;
    for (i, _) in install.match_indices("](#") {
        let target = &install[i + 3..];
        let target = &target[..target.find(')').expect("closed link")];
        assert!(
            anchors.iter().any(|a| a == target),
            "installing.md links to #{target}, which no heading produces ({anchors:?})"
        );
        links += 1;
    }
    assert!(links >= 8, "only {links} in-page links checked");
}

/// Checklist rows 10.4/11.1 (cycle 5): the tap's formula moves only when its `bump.yml` is
/// run by hand (or its daily schedule fires) — the release-dispatch listener is staged, not
/// live. packaging/README.md said the tap "bumps itself", the README said the workflow was
/// "run on release day" without saying by whom, and the release notes told people to `brew
/// install` the moment a release was published, before any bump. Every doc that describes
/// the bump now says it is manual and that a release does not trigger it by itself.
#[test]
fn every_doc_describes_the_homebrew_bump_as_it_works_today() {
    let flat = |f: &str| read(f).split_whitespace().collect::<Vec<_>>().join(" ");
    for (f, manual, not_automatic) in [
        (
            "README.md",
            "run by hand on release day with a daily schedule as a backstop",
            "publishing a release does not trigger it yet",
        ),
        (
            "docs/packaging/installing.md",
            "it is run by hand on release day",
            "Publishing a release does not bump the formula by itself yet",
        ),
        (
            "packaging/README.md",
            "when it is run by hand on release day",
            "Until then a release does not bump the formula by itself",
        ),
        (
            "docs/launch/README.md",
            "is run by hand on release day",
            "the release does not bump it by itself yet",
        ),
        (
            ".github/workflows/release.yml",
            "its `bump.yml` is run by hand after publishing",
            "once the tap's formula has been bumped to this release",
        ),
    ] {
        let t = flat(f);
        assert!(t.contains(manual), "{f} must say the bump is run by hand");
        assert!(
            t.contains(not_automatic),
            "{f} must say a release does not bump it"
        );
    }
    for f in USER_FACING_DOCS
        .iter()
        .chain([&".github/workflows/release.yml"])
    {
        let t = flat(f).to_lowercase();
        for stale in [
            "bumps itself",
            "bumped automatically",
            "automatically bumped",
            "auto-bump",
            "within a day",
            "within minutes",
        ] {
            assert!(!t.contains(stale), "{f} still says {stale:?}");
        }
    }
}
