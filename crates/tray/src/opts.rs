//! Command-line options, and the argument lists derived from them for the supervised
//! `gpuviewer --json` child, the TUI launched in a terminal, and the autostart entry.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Record simulated GPUs (into `history-mock.db`, as `gpuviewer --mock` does).
    pub mock: bool,
    /// Explicit history database, passed through to the child and the TUI.
    pub db: Option<PathBuf>,
    /// Tick interval (ms) for the child; `None` = gpuviewer's default.
    pub interval_ms: Option<u64>,
    /// Explicit path to the `gpuviewer` binary.
    pub gpuviewer: Option<PathBuf>,
    /// `--smoke-exit-after <secs>`: quit cleanly (as the menu's Quit) after this long.
    /// For CI launch smoke tests on real desktops; never forwarded to the child, the
    /// viewer or the autostart entry.
    pub smoke_exit_after_s: Option<u64>,
}

impl Options {
    /// Must the tray icon exist for this run to count? Normally no: the recorder runs
    /// with or without an icon host (one may appear later, e.g. a panel that starts
    /// after login). Under `--smoke-exit-after` the icon IS what the run proves, so a
    /// failed icon makes the run fail (exit 1) instead of logging and passing.
    pub fn icon_required(&self) -> bool {
        self.smoke_exit_after_s.is_some()
    }
}

pub enum Parsed {
    Run(Options),
    /// `--autostart on|off|status`: set (or, with `None`, report) start-at-login for a
    /// tray launched with these options, then exit — no tray, no recorder. The GUI's
    /// "Start at login" setting delegates here so one implementation owns the entry.
    Autostart(Option<bool>, Options),
    Help,
    Version,
}

pub fn help_text() -> String {
    format!(
        "gpuviewer-tray {} — {}\n\n\
         Keeps gpuviewer recording in the background.\n\n\
         Runs `gpuviewer --json` as a supervised child (it holds the recording) and shows a\n\
         tray icon with per-GPU utilization/VRAM/temperature. Closing a gpuviewer window\n\
         never stops it; only the tray menu's Quit does (a clean stop: the recording's\n\
         tail and stop mark are written, exactly like SIGTERM).\n\n\
         USAGE: gpuviewer-tray [--mock] [--db <path>] [--interval <ms>] [--gpuviewer <path>]\n\n\
         \x20 --mock              simulated GPUs, recorded into history-mock.db\n\
         \x20 --db <path>         history database for the recorder and the opened TUI\n\
         \x20 --interval <ms>     collector tick interval (gpuviewer's default otherwise)\n\
         \x20 --gpuviewer <path>  the gpuviewer binary (default: $GPUVIEWER_BIN, then the\n\
         \x20                     one next to this executable, then PATH)\n\
         \x20 --smoke-exit-after <secs>\n\
         \x20                     quit cleanly after <secs> (CI launch smoke tests)\n\
         \x20 --autostart <on|off|status>\n\
         \x20                     set or print start-at-login for a tray launched with\n\
         \x20                     these flags, then exit (no tray is started)\n\
         \x20 --version, -V       print version and exit\n\
         \x20 --help, -h          show this help",
        env!("CARGO_PKG_VERSION"),
        gpuviewer_ipc::TAGLINE,
    )
}

pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Parsed, String> {
    let mut o = Options::default();
    let mut autostart: Option<Option<bool>> = None;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        // A missing value, an empty one, or the NEXT FLAG swallowed as the value
        // (`--db --mock` recorded into a file named "--mock") are all refused.
        let mut value = |flag: &str| match it.next() {
            Some(v) if v.is_empty() => Err(format!("{flag} needs a value (got an empty one)")),
            Some(v) if v.starts_with("--") => {
                Err(format!("{flag} needs a value (got the flag {v:?} instead)"))
            }
            Some(v) => Ok(v),
            None => Err(format!("{flag} needs a value")),
        };
        match a.as_str() {
            "--mock" => o.mock = true,
            "--db" => o.db = Some(PathBuf::from(value("--db")?)),
            "--gpuviewer" => o.gpuviewer = Some(PathBuf::from(value("--gpuviewer")?)),
            "--interval" => {
                let v = value("--interval")?;
                let ms = v
                    .parse::<u64>()
                    .map_err(|e| format!("--interval: invalid value {v:?}: {e}"))?;
                o.interval_ms = Some(ms);
            }
            "--smoke-exit-after" => {
                let v = value("--smoke-exit-after")?;
                let secs = v
                    .parse::<u64>()
                    .map_err(|e| format!("--smoke-exit-after: invalid value {v:?}: {e}"))?;
                o.smoke_exit_after_s = Some(secs);
            }
            "--autostart" => {
                autostart = Some(match value("--autostart")?.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    "status" => None,
                    v => return Err(format!("--autostart: expected on|off|status, got {v:?}")),
                });
            }
            "--help" | "-h" => return Ok(Parsed::Help),
            "--version" | "-V" => return Ok(Parsed::Version),
            other => return Err(format!("unknown flag: {other} (see --help)")),
        }
    }
    Ok(match autostart {
        Some(want) => Parsed::Autostart(want, o),
        None => Parsed::Run(o),
    })
}

/// `p` made absolute against `cwd` (unchanged when already absolute).
fn absolute(p: &Path, cwd: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

impl Options {
    /// Resolve the path-valued flags against the tray's own working directory, once, at
    /// startup. Everything downstream — the child, the TUI opened in a terminal (which
    /// starts in the HOME directory, not ours), and above all the autostart entry (run at
    /// login from yet another cwd) — must name the SAME files, or a relative `--db`
    /// silently splits the recording across files. A bare `--gpuviewer` program name
    /// (no directory part) stays a PATH lookup, which resolves the same anywhere.
    pub fn absolutized(mut self, cwd: &Path) -> Self {
        if let Some(db) = &self.db {
            self.db = Some(absolute(db, cwd));
        }
        if let Some(g) = &self.gpuviewer {
            if g.components().count() > 1 || g.starts_with(".") {
                self.gpuviewer = Some(absolute(g, cwd));
            }
        }
        self
    }

    /// Flags shared by the child and the TUI: the same data source and database, so the
    /// TUI's replay reads exactly what the tray records.
    fn source_args(&self) -> Vec<OsString> {
        let mut v = Vec::new();
        if self.mock {
            v.push("--mock".into());
        }
        if let Some(db) = &self.db {
            v.push("--db".into());
            v.push(db.clone().into_os_string());
        }
        v
    }

    /// The supervised recorder: `gpuviewer --json …`, with `--no-persist` while paused.
    pub fn child_args(&self, paused: bool) -> Vec<OsString> {
        let mut v: Vec<OsString> = vec!["--json".into()];
        v.extend(self.source_args());
        if let Some(ms) = self.interval_ms {
            v.push("--interval".into());
            v.push(ms.to_string().into());
        }
        if paused {
            v.push("--no-persist".into());
        }
        v
    }

    /// The interactive TUI. It finds the database lock held by the tray's child, runs as
    /// the live-only lock loser, and replays the same file read-only.
    pub fn tui_args(&self) -> Vec<OsString> {
        self.source_args()
    }

    /// This tray's own flags, for the autostart entry: the login launch must behave
    /// exactly like this one.
    pub fn self_args(&self) -> Vec<OsString> {
        let mut v = self.source_args();
        if let Some(ms) = self.interval_ms {
            v.push("--interval".into());
            v.push(ms.to_string().into());
        }
        if let Some(g) = &self.gpuviewer {
            v.push("--gpuviewer".into());
            v.push(g.clone().into_os_string());
        }
        v
    }
}

pub const GPUVIEWER_EXE: &str = if cfg!(windows) {
    "gpuviewer.exe"
} else {
    "gpuviewer"
};

/// Resolve the gpuviewer binary: `--gpuviewer`, then `$GPUVIEWER_BIN`, then a sibling of
/// this executable (the packaged layout), then the first `PATH` hit. `exists` is the
/// filesystem probe, injectable for tests.
pub fn resolve_gpuviewer(
    flag: Option<&Path>,
    env: Option<OsString>,
    self_exe: Option<&Path>,
    path_var: Option<OsString>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(f) = flag {
        return Some(f.to_path_buf());
    }
    if let Some(e) = env.filter(|e| !e.is_empty()) {
        return Some(PathBuf::from(e));
    }
    if let Some(sibling) = self_exe
        .and_then(Path::parent)
        .map(|d| d.join(GPUVIEWER_EXE))
    {
        if exists(&sibling) {
            return Some(sibling);
        }
    }
    find_in_path(GPUVIEWER_EXE, path_var, exists)
}

pub const GUI_EXE: &str = if cfg!(windows) {
    "gpuviewer-gui.exe"
} else {
    "gpuviewer-gui"
};

/// Resolve the desktop GUI for "Open gpuviewer": a sibling of this executable (the
/// packaged layout), then the first `PATH` hit. `None` = no GUI installed — the caller
/// falls back to the TUI in a terminal.
pub fn resolve_gui(
    self_exe: Option<&Path>,
    path_var: Option<OsString>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(sibling) = self_exe.and_then(Path::parent).map(|d| d.join(GUI_EXE)) {
        if exists(&sibling) {
            return Some(sibling);
        }
    }
    find_in_path(GUI_EXE, path_var, exists)
}

/// First `PATH` entry containing `program`.
pub fn find_in_path(
    program: &str,
    path_var: Option<OsString>,
    exists: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let p = Path::new(program);
    if p.is_absolute() {
        return exists(p).then(|| p.to_path_buf());
    }
    std::env::split_paths(&path_var?)
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| d.join(program))
        .find(|c| exists(c))
}

/// The real filesystem probe: an existing regular file (executable bit on unix).
pub fn is_executable(p: &Path) -> bool {
    let Ok(md) = std::fs::metadata(p) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        md.is_file() && md.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        md.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every gpuviewer binary leads with the same one-sentence identity.
    #[test]
    fn help_leads_with_the_shared_tagline() {
        let first = help_text().lines().next().unwrap().to_string();
        assert!(first.starts_with("gpuviewer-tray "), "{first}");
        assert!(first.ends_with(gpuviewer_ipc::TAGLINE), "{first}");
    }

    fn opts(args: &[&str]) -> Options {
        match parse(args.iter().map(|s| s.to_string())).unwrap() {
            Parsed::Run(o) => o,
            _ => panic!("expected Run"),
        }
    }

    fn strs(v: Vec<OsString>) -> Vec<String> {
        v.into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn child_args_carry_source_and_pause() {
        let o = opts(&["--mock", "--db", "/x/h.db", "--interval", "500"]);
        assert_eq!(
            strs(o.child_args(false)),
            ["--json", "--mock", "--db", "/x/h.db", "--interval", "500"]
        );
        assert_eq!(
            strs(o.child_args(true)).last().map(String::as_str),
            Some("--no-persist")
        );
        assert_eq!(strs(Options::default().child_args(false)), ["--json"]);
    }

    /// The TUI must point at the same database (and data source) as the recorder, or its
    /// replay would read a different file than the one being recorded.
    #[test]
    fn tui_args_match_the_recorders_source() {
        let o = opts(&["--db", "/x/h.db", "--interval", "500"]);
        assert_eq!(strs(o.tui_args()), ["--db", "/x/h.db"]);
        assert!(strs(Options::default().tui_args()).is_empty());
        let o = opts(&["--mock", "--gpuviewer", "/opt/gv"]);
        assert_eq!(strs(o.self_args()), ["--mock", "--gpuviewer", "/opt/gv"]);
    }

    /// Round-1 regression: a relative `--db`/`--gpuviewer` was written into the autostart
    /// entry as typed, so the login launch (another cwd) recorded into a different file.
    #[test]
    fn relative_paths_are_made_absolute_before_reaching_autostart() {
        let cwd = if cfg!(windows) {
            PathBuf::from(r"C:\work")
        } else {
            PathBuf::from("/work")
        };
        let o = opts(&["--db", "h.db", "--gpuviewer", "bin/gv"]).absolutized(&cwd);
        let args = o.self_args();
        assert_eq!(
            args,
            vec![
                OsString::from("--db"),
                cwd.join("h.db").into_os_string(),
                OsString::from("--gpuviewer"),
                cwd.join("bin/gv").into_os_string(),
            ]
        );
        for a in [&args[1], &args[3]] {
            assert!(Path::new(a).is_absolute(), "{a:?}");
        }
        // The child and the opened TUI get the same absolute file.
        assert!(o
            .child_args(false)
            .contains(&cwd.join("h.db").into_os_string()));
        assert!(o.tui_args().contains(&cwd.join("h.db").into_os_string()));
        // Absolute paths and a bare program name (a PATH lookup) are left alone.
        let abs = cwd.join("x.db");
        let o =
            opts(&["--db", abs.to_str().unwrap(), "--gpuviewer", "gpuviewer"]).absolutized(&cwd);
        assert_eq!(o.db, Some(abs));
        assert_eq!(o.gpuviewer, Some(PathBuf::from("gpuviewer")));
        let o = opts(&["--gpuviewer", "./gv"]).absolutized(&cwd);
        assert_eq!(o.gpuviewer, Some(cwd.join("./gv")));
    }

    /// "Open gpuviewer" prefers the GUI next to the tray, then on PATH; none → None (the
    /// caller falls back to the terminal TUI).
    #[test]
    fn gui_resolution_prefers_the_sibling_then_path() {
        let exe = Path::new("/opt/gv/gpuviewer-tray");
        let sibling = Path::new("/opt/gv").join(GUI_EXE);
        let in_path = Path::new("/usr/bin").join(GUI_EXE);
        let path_var = std::env::join_paths(["/usr/local/bin", "/usr/bin"]).ok();
        assert_eq!(
            resolve_gui(Some(exe), path_var.clone(), |_| true),
            Some(sibling)
        );
        let only = |want: PathBuf| move |p: &Path| p == want;
        assert_eq!(
            resolve_gui(Some(exe), path_var.clone(), only(in_path.clone())),
            Some(in_path)
        );
        assert_eq!(resolve_gui(Some(exe), path_var, |_| false), None);
        assert_eq!(resolve_gui(None, None, |_| true), None);
    }

    #[test]
    fn parse_rejects_unknown_and_valueless_flags() {
        assert!(parse(["--json".to_string()]).is_err());
        assert!(parse(["--db".to_string()]).is_err());
        assert!(parse(["--interval".to_string(), "x".to_string()]).is_err());
        assert!(matches!(parse(["-h".to_string()]), Ok(Parsed::Help)));
        assert!(matches!(parse(["-V".to_string()]), Ok(Parsed::Version)));
    }

    /// `--smoke-exit-after` (CI launch smoke tests) parses, refuses junk, and is never
    /// handed on: not to the recorder child, the viewer, or the autostart entry (a
    /// login-launched tray that quit after 10 s would be a silent recording gap).
    #[test]
    fn smoke_exit_after_parses_and_is_never_forwarded() {
        let o = opts(&["--mock", "--smoke-exit-after", "10"]);
        assert_eq!(o.smoke_exit_after_s, Some(10));
        for args in [o.child_args(false), o.tui_args(), o.self_args()] {
            assert!(
                !strs(args).iter().any(|a| a.contains("smoke")),
                "--smoke-exit-after leaked"
            );
        }
        let p = |a: &[&str]| parse(a.iter().map(|s| s.to_string()));
        assert!(o.icon_required(), "a smoke run must prove the icon exists");
        assert!(
            !opts(&["--mock"]).icon_required(),
            "a normal tray records without one"
        );
        assert!(p(&["--smoke-exit-after", "soon"]).is_err());
        assert!(p(&["--smoke-exit-after"]).is_err());
        assert!(help_text().contains("--smoke-exit-after"));
    }

    #[test]
    fn autostart_flag_parses_and_keeps_the_launch_flags() {
        let p = |a: &[&str]| parse(a.iter().map(|s| s.to_string()));
        match p(&["--mock", "--autostart", "on"]) {
            Ok(Parsed::Autostart(Some(true), o)) => assert!(o.mock),
            _ => panic!("--autostart on"),
        }
        assert!(matches!(
            p(&["--autostart", "off"]),
            Ok(Parsed::Autostart(Some(false), _))
        ));
        assert!(matches!(
            p(&["--autostart", "status"]),
            Ok(Parsed::Autostart(None, _))
        ));
        assert!(p(&["--autostart", "maybe"]).is_err());
        assert!(p(&["--autostart"]).is_err());
    }

    /// Break-it regression: `--db --mock` took "--mock" as the database (the child then
    /// recorded REAL GPUs into `<cwd>/--mock`, and an autostart entry named it), and
    /// `--gpuviewer --mock` / `--db ""` were accepted the same way.
    #[test]
    fn value_flags_refuse_flags_and_empty_values() {
        let p = |a: &[&str]| parse(a.iter().map(|s| s.to_string()));
        for bad in [
            &["--db", "--mock"][..],
            &["--db", ""],
            &["--gpuviewer", "--mock"],
            &["--gpuviewer", ""],
            &["--interval", "--mock"],
            &["--autostart", "--mock"],
        ] {
            let err = p(bad).err().unwrap_or_else(|| panic!("{bad:?} accepted"));
            assert!(err.contains("needs a value"), "{bad:?}: {err}");
        }
        // A path that merely contains dashes is fine.
        assert!(matches!(p(&["--db", "./--x.db"]), Ok(Parsed::Run(_))));
    }

    #[test]
    fn gpuviewer_resolution_order() {
        let exe = Path::new("/opt/gv/gpuviewer-tray");
        let sibling = Path::new("/opt/gv").join(GPUVIEWER_EXE);
        let path_var = std::env::join_paths(["/usr/local/bin", "/usr/bin"]).ok();
        let in_path = Path::new("/usr/bin").join(GPUVIEWER_EXE);
        let all = |_: &Path| true;
        assert_eq!(
            resolve_gpuviewer(
                Some(Path::new("/f")),
                Some("/e".into()),
                Some(exe),
                None,
                all
            ),
            Some(PathBuf::from("/f"))
        );
        assert_eq!(
            resolve_gpuviewer(None, Some("/e".into()), Some(exe), None, all),
            Some(PathBuf::from("/e"))
        );
        assert_eq!(
            resolve_gpuviewer(None, Some("".into()), Some(exe), None, all),
            Some(sibling.clone()),
            "an empty env var counts as unset"
        );
        let only = |want: PathBuf| move |p: &Path| p == want;
        assert_eq!(
            resolve_gpuviewer(
                None,
                None,
                Some(exe),
                path_var.clone(),
                only(in_path.clone())
            ),
            Some(in_path)
        );
        assert_eq!(
            resolve_gpuviewer(None, None, Some(exe), path_var, |_| false),
            None
        );
    }
}
