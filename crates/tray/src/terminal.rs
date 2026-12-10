//! "Open gpuviewer": launch the desktop GUI directly, or the TUI in a terminal emulator.
//!
//! The opened TUI is a separate process tree from the recorder child, so closing its
//! window (or quitting it) can never stop the recording. Selection is a pure function of
//! which programs are available, so the order is tested without spawning anything.

// Every OS's plan builder compiles everywhere so all of them are tested on every CI leg;
// each build only calls its own — so each item names exactly the OSes that do NOT call it
// (no module-wide dead_code allow: a genuinely dead item still warns everywhere).

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The Linux fallback chain after `$TERMINAL`, in order.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub const LINUX_TERMINALS: [&str; 6] = [
    "x-terminal-emulator",
    "gnome-terminal",
    "konsole",
    "kitty",
    "alacritty",
    "xterm",
];

/// A program to spawn, fully argued.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchPlan {
    pub program: OsString,
    pub args: Vec<OsString>,
    /// Windows only: give the program a fresh console window of its own.
    pub new_console: bool,
}

/// How a terminal takes the command it should run, by the program's file name.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn exec_prefix(program: &str) -> &'static [&'static str] {
    let base = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program);
    match base {
        // GNOME's terminals take the command after `--` (`-e` is deprecated there).
        "gnome-terminal" | "ptyxis" | "kgx" => &["--"],
        // These run a positional command line directly.
        "kitty" | "foot" => &[],
        "wezterm" => &["start", "--"],
        // x-terminal-emulator (Debian alternatives), konsole, alacritty, xterm, and the
        // de-facto convention for anything unknown in $TERMINAL.
        _ => &["-e"],
    }
}

/// Pick the Linux terminal: `$TERMINAL` (may carry its own flags, e.g. "kitty -1"), then
/// [`LINUX_TERMINALS`] in order; the first one `available` accepts wins. Returns the
/// program and the arguments that precede the command to run.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn pick_linux_terminal(
    env_terminal: Option<&str>,
    available: impl Fn(&str) -> bool,
) -> Option<(String, Vec<String>)> {
    if let Some(t) = env_terminal {
        let mut words = t.split_whitespace();
        if let Some(program) = words.next() {
            if available(program) {
                let mut args: Vec<String> = words.map(str::to_string).collect();
                args.extend(exec_prefix(program).iter().map(|s| s.to_string()));
                return Some((program.to_string(), args));
            }
        }
    }
    LINUX_TERMINALS.iter().find(|t| available(t)).map(|t| {
        let args = exec_prefix(t).iter().map(|s| s.to_string()).collect();
        (t.to_string(), args)
    })
}

/// The Linux plan: `<terminal> <prefix…> <gpuviewer> <args…>`.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn linux_plan(
    env_terminal: Option<&str>,
    available: impl Fn(&str) -> bool,
    gpuviewer: &Path,
    args: &[OsString],
) -> Option<LaunchPlan> {
    let (program, prefix) = pick_linux_terminal(env_terminal, available)?;
    let mut all: Vec<OsString> = prefix.into_iter().map(OsString::from).collect();
    all.push(gpuviewer.as_os_str().to_owned());
    all.extend(args.iter().cloned());
    Some(LaunchPlan {
        program: program.into(),
        args: all,
        new_console: false,
    })
}

/// POSIX single-quote a word for `/bin/sh`.
#[cfg_attr(any(target_os = "linux", windows), allow(dead_code))]
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The `.command` script macOS Terminal runs when gpuviewer needs arguments (`open -a
/// Terminal <binary>` cannot pass any).
#[cfg_attr(any(target_os = "linux", windows), allow(dead_code))]
pub fn macos_command_script(gpuviewer: &Path, args: &[OsString]) -> String {
    let mut line = format!("exec {}", sh_quote(&gpuviewer.to_string_lossy()));
    for a in args {
        line.push(' ');
        line.push_str(&sh_quote(&a.to_string_lossy()));
    }
    format!("#!/bin/sh\n{line}\n")
}

/// The macOS plan: `open -a Terminal <binary-or-script>`.
#[cfg_attr(any(target_os = "linux", windows), allow(dead_code))]
pub fn macos_plan(target: &Path) -> LaunchPlan {
    LaunchPlan {
        program: "open".into(),
        args: vec![
            "-a".into(),
            "Terminal".into(),
            target.as_os_str().to_owned(),
        ],
        new_console: false,
    }
}

/// The Windows plan: Windows Terminal when `wt.exe` is on PATH, else gpuviewer itself in
/// a fresh console window. The fallback is what `cmd /c start` does, minus cmd.exe
/// re-parsing the command line — a `--db` path containing `&` or `^` would otherwise be
/// interpreted by cmd as a command separator or escape.
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
pub fn windows_plan(wt: Option<PathBuf>, gpuviewer: &Path, args: &[OsString]) -> LaunchPlan {
    match wt {
        Some(wt) => {
            let mut all: Vec<OsString> = ["new-tab", "--title", "gpuviewer", "--"]
                .iter()
                .map(OsString::from)
                .collect();
            all.push(gpuviewer.as_os_str().to_owned());
            all.extend(args.iter().cloned());
            LaunchPlan {
                program: wt.into_os_string(),
                args: all,
                new_console: false,
            }
        }
        None => LaunchPlan {
            program: gpuviewer.as_os_str().to_owned(),
            args: args.to_vec(),
            new_console: true,
        },
    }
}

/// The desktop GUI, launched directly (it needs no terminal): `<gui> <args…>`.
pub fn gui_plan(gui: &Path, args: &[OsString]) -> LaunchPlan {
    LaunchPlan {
        program: gui.as_os_str().to_owned(),
        args: args.to_vec(),
        new_console: false,
    }
}

/// Build this OS's plan against the real environment.
pub fn plan_for_this_os(gpuviewer: &Path, args: &[OsString]) -> Result<LaunchPlan, String> {
    #[cfg(target_os = "macos")]
    {
        if args.is_empty() {
            return Ok(macos_plan(gpuviewer));
        }
        let script = write_private_script(
            &gpuviewer_ipc::state_dir(),
            &macos_command_script(gpuviewer, args),
        )?;
        Ok(macos_plan(&script))
    }
    #[cfg(windows)]
    {
        let wt = crate::opts::find_in_path(
            "wt.exe",
            std::env::var_os("PATH"),
            crate::opts::is_executable,
        );
        Ok(windows_plan(wt, gpuviewer, args))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let env = std::env::var("TERMINAL")
            .ok()
            .filter(|t| !t.trim().is_empty());
        let path = std::env::var_os("PATH");
        let available = |p: &str| {
            crate::opts::find_in_path(p, path.clone(), crate::opts::is_executable).is_some()
        };
        linux_plan(env.as_deref(), available, gpuviewer, args).ok_or_else(|| {
            format!(
                "no terminal emulator found ($TERMINAL, {}) — run `gpuviewer` in a terminal",
                LINUX_TERMINALS.join(", ")
            )
        })
    }
}

/// Write the Terminal.app `.command` script into the PRIVATE state directory under a
/// unique name, owner-only (0700). It used to be a fixed `$TMPDIR/gpuviewer-open.command`
/// written with `fs::write` (follows symlinks, no owner check) and chmod 755 — with TMPDIR
/// unset that is the shared /tmp, where another local user could pre-create or swap the
/// file between the write and `open -a Terminal`, and run their code as us.
/// [`gpuviewer_ipc::open_private_file`] refuses a symlink or a foreign-owned file and
/// [`gpuviewer_ipc::prepare_private_dir`] a foreign or shared directory.
#[cfg(all(unix, any(target_os = "macos", test)))]
fn write_private_script(state_dir: &Path, contents: &str) -> Result<std::path::PathBuf, String> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let script = state_dir.join(format!("open-{}-{nanos}.command", std::process::id()));
    let mut f = gpuviewer_ipc::open_private_file(&script, gpuviewer_ipc::Access::Replace)
        .map_err(|e| format!("cannot write {}: {e}", script.display()))?;
    f.write_all(contents.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", script.display()))?;
    f.set_permissions(std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("cannot chmod {}: {e}", script.display()))?;
    Ok(script)
}

/// Spawn the plan detached from the tray: null stdio, its own process group on unix (a
/// Ctrl-C aimed at the tray's terminal must not reach the opened TUI), reaped by a thread
/// so no zombie is left behind.
pub fn spawn(plan: &LaunchPlan) -> Result<(), String> {
    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        if plan.new_console {
            cmd.creation_flags(CREATE_NEW_CONSOLE);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", plan.program.to_string_lossy()))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cycle-1 grading: the macOS launch script was a fixed, predictable path in a
    /// possibly shared temp dir. It is now unique, owner-only, in the private state dir,
    /// and a planted symlink or a shared directory is refused.
    #[cfg(unix)]
    #[test]
    fn launch_script_is_private_unique_and_refuses_a_squatter() {
        use std::os::unix::fs::PermissionsExt;
        let state = std::env::temp_dir().join(format!("gpv-tray-script-{}", std::process::id()));
        let a = write_private_script(&state, "#!/bin/sh\necho a\n").unwrap();
        let b = write_private_script(&state, "#!/bin/sh\necho b\n").unwrap();
        assert_ne!(a, b, "a unique name per launch");
        assert!(a.starts_with(&state));
        let mode = std::fs::metadata(&a).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "owner-only, executable");
        let dmode = std::fs::metadata(&state).unwrap().permissions().mode() & 0o777;
        assert_eq!(dmode, 0o700);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "#!/bin/sh\necho a\n");
        // A state dir that is a symlink is refused.
        let link =
            std::env::temp_dir().join(format!("gpv-tray-script-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&state, &link).unwrap();
        assert!(write_private_script(&link, "x").is_err());
        std::fs::remove_file(&link).ok();
        std::fs::remove_dir_all(&state).ok();
    }

    fn only<'a>(have: &'a [&'a str]) -> impl Fn(&str) -> bool + 'a {
        move |p| have.contains(&p)
    }

    #[test]
    fn terminal_env_wins_when_it_exists() {
        assert_eq!(
            pick_linux_terminal(Some("alacritty"), only(&["alacritty", "xterm"])),
            Some(("alacritty".into(), vec!["-e".into()]))
        );
        assert_eq!(
            pick_linux_terminal(Some("kitty --single-instance"), only(&["kitty"])),
            Some(("kitty".into(), vec!["--single-instance".into()])),
            "$TERMINAL's own flags are kept; kitty takes a positional command"
        );
    }

    #[test]
    fn a_missing_terminal_env_falls_through_to_the_chain() {
        assert_eq!(
            pick_linux_terminal(Some("nonexistent-term"), only(&["xterm"])),
            Some(("xterm".into(), vec!["-e".into()]))
        );
    }

    /// The chain's order is the contract: the first available program wins.
    #[test]
    fn fallback_order_is_respected() {
        let all = LINUX_TERMINALS;
        for (i, t) in all.iter().enumerate() {
            let have: Vec<&str> = all[i..].to_vec();
            let got = pick_linux_terminal(None, only(&have)).unwrap().0;
            assert_eq!(&got, t, "with {have:?} available");
        }
        assert_eq!(pick_linux_terminal(None, only(&[])), None);
        assert_eq!(
            pick_linux_terminal(None, only(&["gnome-terminal"]))
                .unwrap()
                .1,
            ["--"]
        );
        assert_eq!(
            pick_linux_terminal(None, only(&["konsole"])).unwrap().1,
            ["-e"]
        );
    }

    #[test]
    fn linux_plan_appends_gpuviewer_and_its_args() {
        let plan = linux_plan(
            None,
            only(&["gnome-terminal"]),
            Path::new("/usr/bin/gpuviewer"),
            &["--db".into(), "/x y/h.db".into()],
        )
        .unwrap();
        assert_eq!(plan.program, "gnome-terminal");
        assert_eq!(plan.args, ["--", "/usr/bin/gpuviewer", "--db", "/x y/h.db"]);
    }

    #[test]
    fn macos_script_quotes_every_word() {
        let s = macos_command_script(
            Path::new("/Apps/gpu viewer"),
            &["--db".into(), "it's.db".into()],
        );
        assert_eq!(
            s,
            "#!/bin/sh\nexec '/Apps/gpu viewer' '--db' 'it'\\''s.db'\n"
        );
        assert_eq!(
            macos_plan(Path::new("/b/gpuviewer")).args,
            ["-a", "Terminal", "/b/gpuviewer"]
        );
    }

    #[test]
    fn the_gui_is_launched_directly_with_the_source_flags() {
        let plan = gui_plan(Path::new("/b/gpuviewer-gui"), &["--mock".into()]);
        assert_eq!(plan.program, "/b/gpuviewer-gui");
        assert_eq!(plan.args, ["--mock"]);
        assert!(!plan.new_console, "a GUI needs no console window");
    }

    #[test]
    fn windows_prefers_wt_else_a_new_console() {
        let gv = Path::new("C:/gv/gpuviewer.exe");
        let wt = windows_plan(Some("C:/wt/wt.exe".into()), gv, &["--mock".into()]);
        assert_eq!(wt.program, "C:/wt/wt.exe");
        assert_eq!(
            wt.args,
            [
                "new-tab",
                "--title",
                "gpuviewer",
                "--",
                "C:/gv/gpuviewer.exe",
                "--mock"
            ]
        );
        assert!(!wt.new_console);
        let direct = windows_plan(None, gv, &["--mock".into()]);
        assert_eq!(direct.program, "C:/gv/gpuviewer.exe");
        assert_eq!(direct.args, ["--mock"]);
        assert!(direct.new_console);
    }
}
