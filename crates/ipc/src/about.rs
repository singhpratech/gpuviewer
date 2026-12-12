//! About gpuviewer: who made it, its license, and credit to every third-party project
//! it is built on — one table shared by the GUI's About screen, `gpuviewer about` and
//! the tray, so the three can never disagree. A test pins [`CREDITS`] against every
//! workspace crate's direct dependencies, so a new dependency cannot ship uncredited.

/// The author, as the About box and `gpuviewer about` credit him.
pub const AUTHOR: &str = "Prateek Singh";
/// The author's page (the About box links his name here).
pub const AUTHOR_URL: &str = "https://theaivibe.org/about";
/// gpuviewer's own license (every crate in the workspace).
pub const LICENSE: &str = "MIT OR Apache-2.0";
/// Source, issues and releases.
pub const REPO_URL: &str = "https://github.com/singhpratech/gpuviewer";
/// The project site.
pub const SITE_URL: &str = "https://singhpratech.github.io/gpuviewer/";
/// Where a hardware result is reported (the issue form asks for `gpuviewer doctor`).
pub const HARDWARE_REPORT_URL: &str =
    "https://github.com/singhpratech/gpuviewer/issues/new?template=hardware-report.yml";

/// One credited project.
#[derive(Clone, Copy, Debug)]
pub struct Credit {
    /// Crate (or project) name.
    pub name: &'static str,
    /// What gpuviewer uses it for.
    pub what: &'static str,
    /// Its license, as its authors state it.
    pub license: &'static str,
    /// Its home.
    pub url: &'static str,
}

const fn c(
    name: &'static str,
    what: &'static str,
    license: &'static str,
    url: &'static str,
) -> Credit {
    Credit {
        name,
        what,
        license,
        url,
    }
}

/// Every third-party project gpuviewer builds on: each workspace crate's direct
/// dependencies (pinned by a test), plus what ships inside them or beside them.
pub const CREDITS: &[Credit] = &[
    c(
        "iced",
        "the desktop window (gpuviewer-gui)",
        "MIT",
        "https://github.com/iced-rs/iced",
    ),
    c(
        "wgpu",
        "the desktop window's GPU drawing (and spotting a software-only adapter)",
        "MIT OR Apache-2.0",
        "https://github.com/gfx-rs/wgpu",
    ),
    c(
        "ratatui",
        "the terminal interface",
        "MIT",
        "https://github.com/ratatui/ratatui",
    ),
    c(
        "crossterm",
        "terminal input and output (through ratatui)",
        "MIT",
        "https://github.com/crossterm-rs/crossterm",
    ),
    c(
        "rusqlite",
        "the history database",
        "MIT",
        "https://github.com/rusqlite/rusqlite",
    ),
    c(
        "SQLite",
        "the database engine (bundled)",
        "Public domain",
        "https://sqlite.org",
    ),
    c(
        "nvml-wrapper",
        "NVIDIA readings through the driver's NVML library",
        "MIT OR Apache-2.0",
        "https://github.com/Cldfire/nvml-wrapper",
    ),
    c(
        "windows / windows-sys",
        "Windows GPU, process and security APIs",
        "MIT OR Apache-2.0",
        "https://github.com/microsoft/windows-rs",
    ),
    c(
        "objc2, objc2-foundation, objc2-metal",
        "Apple Metal readings on macOS",
        "MIT (objc2-metal: Zlib OR Apache-2.0 OR MIT)",
        "https://github.com/madsmtm/objc2",
    ),
    c(
        "core-foundation",
        "macOS IOKit / IOReport data types",
        "MIT OR Apache-2.0",
        "https://github.com/servo/core-foundation-rs",
    ),
    c(
        "dlopen2",
        "loading optional system libraries at run time",
        "MIT",
        "https://github.com/OpenByteDev/dlopen2",
    ),
    c(
        "ksni",
        "the Linux tray icon (StatusNotifierItem)",
        "Unlicense",
        "https://github.com/iovxw/ksni",
    ),
    c(
        "tray-icon",
        "the Windows and macOS tray icon",
        "MIT OR Apache-2.0",
        "https://github.com/tauri-apps/tray-icon",
    ),
    c(
        "tao",
        "the Windows and macOS tray event loop",
        "Apache-2.0",
        "https://github.com/tauri-apps/tao",
    ),
    c(
        "serde",
        "data model serialization",
        "MIT OR Apache-2.0",
        "https://github.com/serde-rs/serde",
    ),
    c(
        "serde_json",
        "the NDJSON stream and reports",
        "MIT OR Apache-2.0",
        "https://github.com/serde-rs/json",
    ),
    c(
        "chrono",
        "local-time formatting",
        "MIT OR Apache-2.0",
        "https://github.com/chronotope/chrono",
    ),
    c(
        "anyhow",
        "error reporting in the command line",
        "MIT OR Apache-2.0",
        "https://github.com/dtolnay/anyhow",
    ),
    c(
        "signal-hook",
        "clean shutdown on signals",
        "Apache-2.0 OR MIT",
        "https://github.com/vorner/signal-hook",
    ),
    c(
        "libc",
        "operating-system calls",
        "MIT OR Apache-2.0",
        "https://github.com/rust-lang/libc",
    ),
    c(
        "Fira Sans, Fira Mono",
        "the interface fonts (bundled; OFL.txt ships with them)",
        "SIL Open Font License 1.1",
        "https://github.com/mozilla/Fira",
    ),
    c(
        "Rust",
        "the language and standard library",
        "MIT OR Apache-2.0",
        "https://www.rust-lang.org",
    ),
];

/// NVIDIA's NVML is not bundled: gpuviewer loads the driver's own `libnvidia-ml.so.1` /
/// `nvml.dll` at run time, so `nvidia-smi` is not needed.
pub const NVML_NOTE: &str = "NVIDIA readings come from NVML, the library inside the NVIDIA driver \
(loaded at run time, never bundled) — nvidia-smi is not needed.";

/// The plain-text About + credits (`gpuviewer about`, the tray), for `version`.
pub fn about_text(version: &str) -> String {
    let mut s = format!(
        "gpuviewer {version} — {}\n\nCreated by {AUTHOR} ({AUTHOR_URL}) · license {LICENSE}\n{REPO_URL}\n{SITE_URL}\n\
         Report how it runs on your hardware: {HARDWARE_REPORT_URL}\n\n{NVML_NOTE}\n\n\
         Built on these open-source projects — thank you:\n",
        crate::TAGLINE
    );
    let w = CREDITS
        .iter()
        .map(|c| c.name.chars().count())
        .max()
        .unwrap_or(0);
    for c in CREDITS {
        s.push_str(&format!(
            "  {:<w$}  {} — {}\n  {:<w$}  {}\n",
            c.name, c.what, c.license, "", c.url
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every direct (normal, non-dev, non-build) dependency of every workspace crate is
    /// credited. Skipped outside the workspace (a packaged ipc crate has no siblings).
    #[test]
    fn every_direct_dependency_is_credited() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let crates = ["core", "history", "ipc", "tui", "gui", "tray"];
        if !root.join("crates/gui/Cargo.toml").exists() {
            return;
        }
        let credited: String = CREDITS.iter().map(|c| format!("{} ", c.name)).collect();
        let mut missing = Vec::new();
        for k in crates {
            let toml =
                std::fs::read_to_string(root.join(format!("crates/{k}/Cargo.toml"))).unwrap();
            let mut in_deps = false;
            for line in toml.lines() {
                let l = line.trim();
                if l.starts_with('[') {
                    // [dependencies] and [target.'cfg(..)'.dependencies], never dev/build.
                    in_deps = l.ends_with("dependencies]")
                        && !l.contains("dev-dependencies")
                        && !l.contains("build-dependencies");
                    continue;
                }
                if !in_deps || l.is_empty() || l.starts_with('#') {
                    continue;
                }
                let Some((name, _)) = l.split_once('=') else {
                    continue;
                };
                let name = name.trim().trim_end_matches(".workspace").trim();
                if name.is_empty() || name.starts_with('"') || name.starts_with("gpuviewer-") {
                    continue;
                }
                let found = credited.split([' ', ',', '/']).any(|w| w == name);
                if !found {
                    missing.push(format!("{name} (crates/{k})"));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "uncredited dependencies: {missing:?} — add them to CREDITS"
        );
    }

    #[test]
    fn about_text_carries_the_essentials() {
        let s = about_text("9.9.9");
        for needle in [
            "gpuviewer 9.9.9",
            AUTHOR,
            AUTHOR_URL,
            LICENSE,
            REPO_URL,
            "iced",
            "SQLite",
            "Fira",
            "nvidia-smi is not needed",
        ] {
            assert!(s.contains(needle), "{needle} missing from:\n{s}");
        }
        assert!(CREDITS
            .iter()
            .all(|c| !c.license.is_empty() && c.url.starts_with("https://")));
    }
}
