//! "Start at login", per OS — every operation idempotent:
//!
//! - Linux: an XDG autostart entry, `$XDG_CONFIG_HOME/autostart/gpuviewer-tray.desktop`
//!   (else `~/.config/autostart/…`).
//! - macOS: a LaunchAgent, `~/Library/LaunchAgents/io.github.singhpratech.gpuviewer-tray.plist`
//!   (RunAtLoad; loaded by launchd at the next login — enabling never starts a second
//!   instance now).
//! - Windows: a `gpuviewer-tray` value under `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
//!
//! Path and content builders are pure so tests cover them on every OS.

// Every OS's builders compile everywhere so all of them are tested on every CI leg; each
// build only calls its own.
#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub const DESKTOP_FILE: &str = "gpuviewer-tray.desktop";
pub const LAUNCH_AGENT_LABEL: &str = "io.github.singhpratech.gpuviewer-tray";
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub const RUN_VALUE: &str = "gpuviewer-tray";

fn non_empty(v: Option<OsString>) -> Option<PathBuf> {
    v.filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// `$XDG_CONFIG_HOME/autostart/gpuviewer-tray.desktop`, else `$HOME/.config/autostart/…`
/// (an empty variable counts as unset, as in the history-db resolver).
pub fn linux_desktop_path(
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let base = non_empty(xdg_config_home).or_else(|| non_empty(home).map(|h| h.join(".config")))?;
    Some(base.join("autostart").join(DESKTOP_FILE))
}

pub fn macos_plist_path(home: Option<OsString>) -> Option<PathBuf> {
    Some(
        non_empty(home)?
            .join("Library/LaunchAgents")
            .join(format!("{LAUNCH_AGENT_LABEL}.plist")),
    )
}

/// Quote one argument for a desktop entry's `Exec=` key (Desktop Entry Spec, "The Exec
/// key"): double-quote when needed, backslash-escape `"` `` ` `` `$` `\` inside, and
/// double every `%` (field codes). The `.desktop` reader then unescapes `\\` once more,
/// hence the doubled backslashes.
pub fn desktop_exec_quote(arg: &str) -> String {
    let arg = arg.replace('%', "%%");
    let reserved = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '\\'
                    | '>'
                    | '<'
                    | '~'
                    | '|'
                    | '&'
                    | ';'
                    | '$'
                    | '*'
                    | '?'
                    | '#'
                    | '('
                    | ')'
                    | '`'
            )
    };
    if !arg.chars().any(reserved) && !arg.is_empty() {
        return arg;
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(c);
            }
            '\\' => out.push_str("\\\\\\\\"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn desktop_entry(exe: &Path, args: &[OsString]) -> String {
    let mut exec = desktop_exec_quote(&exe.to_string_lossy());
    for a in args {
        exec.push(' ');
        exec.push_str(&desktop_exec_quote(&a.to_string_lossy()));
    }
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=gpuviewer tray\n\
         Comment=Keep the gpuviewer flight recorder running in the background\n\
         Exec={exec}\n\
         Icon=gpuviewer\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn launch_agent_plist(exe: &Path, args: &[OsString]) -> String {
    let mut program = format!(
        "\t\t<string>{}</string>\n",
        xml_escape(&exe.to_string_lossy())
    );
    for a in args {
        program.push_str(&format!(
            "\t\t<string>{}</string>\n",
            xml_escape(&a.to_string_lossy())
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \t<key>Label</key>\n\
         \t<string>{LAUNCH_AGENT_LABEL}</string>\n\
         \t<key>ProgramArguments</key>\n\
         \t<array>\n\
         {program}\
         \t</array>\n\
         \t<key>RunAtLoad</key>\n\
         \t<true/>\n\
         \t<key>KeepAlive</key>\n\
         \t<false/>\n\
         \t<key>ProcessType</key>\n\
         \t<string>Interactive</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

/// Quote one argument by the MSVC command-line rules `CommandLineToArgvW` parses: quote
/// when it has whitespace or `"`, backslash-escape quotes, and double the backslashes
/// that precede a quote (including the closing one).
pub fn windows_quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

/// The `Run` value: the executable (always quoted — `C:\Program Files\…` has spaces)
/// followed by its arguments.
pub fn windows_run_value(exe: &Path, args: &[OsString]) -> String {
    let exe = exe.to_string_lossy();
    let mut v = format!("\"{exe}\"");
    for a in args {
        v.push(' ');
        v.push_str(&windows_quote(&a.to_string_lossy()));
    }
    v
}

/// Write `content` to `path` (creating parents), replacing whatever was there:
/// enabling twice leaves exactly one, current entry.
pub fn write_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

/// Remove `path`; already absent is success.
pub fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// A desktop entry counts as enabled unless the session's own settings switched it off
/// (`Hidden=true` / `X-GNOME-Autostart-enabled=false`, written by e.g. GNOME's Startup
/// Applications) — the menu check mark must reflect what will actually happen at login.
pub fn desktop_file_enabled(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    !text.lines().any(|l| {
        let l = l.trim();
        l.eq_ignore_ascii_case("Hidden=true")
            || l.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
    })
}

/// The real environment's current state.
pub fn is_enabled() -> bool {
    #[cfg(windows)]
    {
        win::get(RUN_KEY, RUN_VALUE).is_some()
    }
    #[cfg(target_os = "macos")]
    {
        macos_plist_path(std::env::var_os("HOME")).is_some_and(|p| p.exists())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        linux_desktop_path(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        )
        .is_some_and(|p| desktop_file_enabled(&p))
    }
}

/// Enable (for `exe args…`) or disable start-at-login in the real environment.
pub fn set_enabled(enabled: bool, exe: &Path, args: &[OsString]) -> Result<(), String> {
    #[cfg(windows)]
    {
        let r = if enabled {
            win::set(RUN_KEY, RUN_VALUE, &windows_run_value(exe, args))
        } else {
            win::delete(RUN_KEY, RUN_VALUE)
        };
        r.map_err(|code| format!("registry {RUN_KEY}\\{RUN_VALUE}: error {code}"))
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        let (path, content) = (
            macos_plist_path(std::env::var_os("HOME")),
            launch_agent_plist(exe, args),
        );
        #[cfg(not(target_os = "macos"))]
        let (path, content) = (
            linux_desktop_path(
                std::env::var_os("XDG_CONFIG_HOME"),
                std::env::var_os("HOME"),
            ),
            desktop_entry(exe, args),
        );
        let path = path.ok_or("no home directory ($HOME unset)")?;
        let r = if enabled {
            write_file(&path, &content)
        } else {
            remove_file(&path)
        };
        r.map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// HKCU registry values via the OS's advapi32 (a system library, not a vendor SDK).
#[cfg(windows)]
pub mod win {
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Create-or-replace a REG_SZ value (the subkey is created when missing).
    pub fn set(subkey: &str, name: &str, value: &str) -> Result<(), u32> {
        let (k, n, v) = (wide(subkey), wide(name), wide(value));
        // SAFETY: all three buffers are NUL-terminated UTF-16 that outlive the call, and
        // the byte count covers exactly `v` including its terminator.
        let rc = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                k.as_ptr(),
                n.as_ptr(),
                REG_SZ,
                v.as_ptr().cast(),
                (v.len() * 2) as u32,
            )
        };
        if rc == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(rc)
        }
    }

    pub fn get(subkey: &str, name: &str) -> Option<String> {
        let (k, n) = (wide(subkey), wide(name));
        let mut buf = vec![0u16; 2048];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: `buf` is writable for `bytes` bytes; the strings are NUL-terminated.
        let rc = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                k.as_ptr(),
                n.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        let len = (bytes as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..len.min(buf.len())]))
    }

    /// Delete a value; already absent is success.
    pub fn delete(subkey: &str, name: &str) -> Result<(), u32> {
        let (k, n) = (wide(subkey), wide(name));
        // SAFETY: NUL-terminated UTF-16 buffers that outlive the call.
        let rc = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, k.as_ptr(), n.as_ptr()) };
        if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(rc)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("gpuviewer-tray-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn linux_path_prefers_xdg_config_home() {
        assert_eq!(
            linux_desktop_path(Some("/cfg".into()), Some("/home/u".into())),
            Some(PathBuf::from("/cfg/autostart/gpuviewer-tray.desktop"))
        );
        assert_eq!(
            linux_desktop_path(Some("".into()), Some("/home/u".into())),
            Some(PathBuf::from(
                "/home/u/.config/autostart/gpuviewer-tray.desktop"
            )),
            "an empty XDG_CONFIG_HOME counts as unset"
        );
        assert_eq!(linux_desktop_path(None, None), None);
        assert_eq!(
            macos_plist_path(Some("/Users/u".into())),
            Some(PathBuf::from(
                "/Users/u/Library/LaunchAgents/io.github.singhpratech.gpuviewer-tray.plist"
            ))
        );
    }

    #[test]
    fn desktop_entry_quotes_exec_per_spec() {
        let e = desktop_entry(
            Path::new("/opt/gpu viewer/gpuviewer-tray"),
            &["--db".into(), "/data/100%.db".into(), "--mock".into()],
        );
        assert!(
            e.contains("\nExec=\"/opt/gpu viewer/gpuviewer-tray\" --db /data/100%%.db --mock\n"),
            "{e}"
        );
        assert!(e.starts_with("[Desktop Entry]\nType=Application\n"));
        assert!(e.contains("\nTerminal=false\n"));
        assert_eq!(desktop_exec_quote("a$b"), "\"a\\\\$b\"");
        assert_eq!(desktop_exec_quote(""), "\"\"");
    }

    #[test]
    fn plist_lists_every_argument_escaped() {
        let p = launch_agent_plist(Path::new("/A&B/gpuviewer-tray"), &["--mock".into()]);
        assert!(p.contains("<string>io.github.singhpratech.gpuviewer-tray</string>"));
        assert!(p.contains(
            "\t\t<string>/A&amp;B/gpuviewer-tray</string>\n\t\t<string>--mock</string>\n"
        ));
        assert!(p.contains("<key>RunAtLoad</key>\n\t<true/>"));
    }

    #[test]
    fn windows_run_value_quoting() {
        assert_eq!(
            windows_run_value(
                Path::new(r"C:\Program Files\gpuviewer\gpuviewer-tray.exe"),
                &[
                    "--db".into(),
                    r"C:\my data\h.db".into(),
                    r#"a"b"#.into(),
                    r"C:\dir\".into()
                ]
            ),
            r#""C:\Program Files\gpuviewer\gpuviewer-tray.exe" --db "C:\my data\h.db" "a\"b" C:\dir\"#
        );
        assert_eq!(windows_quote(r"C:\x y\"), r#""C:\x y\\""#);
    }

    /// Enable/disable are idempotent: twice-enabled is one current file, twice-disabled
    /// is no error.
    #[test]
    fn file_enable_disable_is_idempotent() {
        let dir = scratch("autostart");
        let path = dir.join("autostart").join(DESKTOP_FILE);
        assert!(!desktop_file_enabled(&path));
        write_file(&path, "old").unwrap();
        let content = desktop_entry(Path::new("/bin/gpuviewer-tray"), &[]);
        write_file(&path, &content).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
        assert!(desktop_file_enabled(&path));
        assert_eq!(
            std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
            1,
            "no temp left"
        );
        write_file(&path, &format!("{content}Hidden=true\n")).unwrap();
        assert!(!desktop_file_enabled(&path), "the session switched it off");
        remove_file(&path).unwrap();
        remove_file(&path).unwrap();
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The real registry round trip, against a scratch key (never the live Run key).
    #[cfg(windows)]
    #[test]
    fn registry_round_trip_on_a_scratch_key() {
        let key = format!(r"Software\gpuviewer-tray-test-{}", std::process::id());
        assert_eq!(win::get(&key, RUN_VALUE), None);
        win::set(&key, RUN_VALUE, r#""C:\x\gpuviewer-tray.exe" --mock"#).unwrap();
        win::set(&key, RUN_VALUE, r#""C:\x\gpuviewer-tray.exe""#).unwrap();
        assert_eq!(
            win::get(&key, RUN_VALUE).as_deref(),
            Some(r#""C:\x\gpuviewer-tray.exe""#)
        );
        win::delete(&key, RUN_VALUE).unwrap();
        win::delete(&key, RUN_VALUE).unwrap();
        assert_eq!(win::get(&key, RUN_VALUE), None);
        let wkey: Vec<u16> = key.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: NUL-terminated UTF-16 key name; deletes only the empty scratch key.
        unsafe {
            windows_sys::Win32::System::Registry::RegDeleteKeyW(
                windows_sys::Win32::System::Registry::HKEY_CURRENT_USER,
                wkey.as_ptr(),
            );
        }
    }
}
