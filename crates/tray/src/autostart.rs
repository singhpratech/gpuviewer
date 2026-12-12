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
// build only calls its own — so each item names exactly the OSes that do NOT call it
// (no module-wide dead_code allow: a genuinely dead item still warns everywhere).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub const DESKTOP_FILE: &str = "gpuviewer-tray.desktop";
#[cfg_attr(any(target_os = "linux", windows), allow(dead_code))]
pub const LAUNCH_AGENT_LABEL: &str = "io.github.singhpratech.gpuviewer-tray";
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
pub const RUN_VALUE: &str = "gpuviewer-tray";

#[cfg_attr(any(windows), allow(dead_code))]
fn non_empty(v: Option<OsString>) -> Option<PathBuf> {
    v.filter(|s| !s.is_empty()).map(PathBuf::from)
}

/// `$XDG_CONFIG_HOME/autostart/gpuviewer-tray.desktop`, else `$HOME/.config/autostart/…`
/// (an empty variable counts as unset, as in the history-db resolver).
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn linux_desktop_path(
    xdg_config_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let base = non_empty(xdg_config_home).or_else(|| non_empty(home).map(|h| h.join(".config")))?;
    Some(base.join("autostart").join(DESKTOP_FILE))
}

#[cfg_attr(any(target_os = "linux", windows), allow(dead_code))]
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
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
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
            // A raw newline would end the Exec line and let the rest of a hostile path
            // inject keys or groups into the entry: the spec's string escapes instead
            // (whitespace already put us inside quotes, where they stay literal).
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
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
         Comment=Keep the GPU task manager that remembers recording in the background\n\
         Exec={exec}\n\
         Icon=gpuviewer\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

#[cfg_attr(any(target_os = "linux", windows), allow(dead_code))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg_attr(any(target_os = "linux", windows), allow(dead_code))]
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
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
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
#[cfg_attr(any(target_os = "linux", target_os = "macos"), allow(dead_code))]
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
#[cfg_attr(any(windows), allow(dead_code))]
pub fn write_file(path: &Path, content: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, path)
}

/// Remove `path`; already absent is success.
#[cfg_attr(any(windows), allow(dead_code))]
pub fn remove_file(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// A desktop entry counts as enabled unless the session's own settings switched it off
/// (`Hidden=true` / `X-GNOME-Autostart-enabled=false`, written by e.g. GNOME's Startup
/// Applications) — the menu check mark must reflect what will actually happen at login.
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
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

/// Every format here (desktop entry, plist, registry string) is text: a path that is not
/// valid UTF-8 would be written lossily — naming a file that does not exist. Refuse.
pub fn check_utf8(exe: &Path, args: &[OsString]) -> Result<(), String> {
    std::iter::once(exe.as_os_str())
        .chain(args.iter().map(OsString::as_os_str))
        .find(|a| a.to_str().is_none())
        .map_or(Ok(()), |a| {
            Err(format!(
                "{} is not valid UTF-8 — an autostart entry cannot name it faithfully",
                a.to_string_lossy()
            ))
        })
}

/// Enable (for `exe args…`) or disable start-at-login in the real environment.
pub fn set_enabled(enabled: bool, exe: &Path, args: &[OsString]) -> Result<(), String> {
    if enabled {
        check_utf8(exe, args)?;
    }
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

    /// A minimal reader for what [`desktop_entry`] writes: the Desktop Entry Spec's
    /// string unescape (`\s \n \t \r \\`), then the Exec key's quoting (`\"` `` \` ``
    /// `\$` `\\` inside double quotes), then `%%` → `%`.
    fn parse_exec(entry: &str) -> Vec<String> {
        let execs: Vec<&str> = entry.lines().filter(|l| l.starts_with("Exec=")).collect();
        assert_eq!(execs.len(), 1, "exactly one Exec line:\n{entry}");
        let mut s = String::new();
        let mut it = execs[0]["Exec=".len()..].chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                match it.next() {
                    Some('s') => s.push(' '),
                    Some('n') => s.push('\n'),
                    Some('t') => s.push('\t'),
                    Some('r') => s.push('\r'),
                    Some('\\') => s.push('\\'),
                    Some(o) => {
                        s.push('\\');
                        s.push(o)
                    }
                    None => s.push('\\'),
                }
            } else {
                s.push(c);
            }
        }
        let (mut args, mut cur, mut quoted, mut any) = (Vec::new(), String::new(), false, false);
        let mut it = s.chars();
        while let Some(c) = it.next() {
            match c {
                '"' => {
                    quoted = !quoted;
                    any = true;
                }
                '\\' if quoted => cur.push(it.next().unwrap()),
                ' ' if !quoted => {
                    if any || !cur.is_empty() {
                        args.push(std::mem::take(&mut cur));
                    }
                    any = false;
                }
                _ => cur.push(c),
            }
        }
        if any || !cur.is_empty() {
            args.push(cur);
        }
        args.into_iter().map(|a| a.replace("%%", "%")).collect()
    }

    /// Break-it regression: hostile paths in the autostart entry. A newline in a path
    /// (`--db $'/x\nExec=evil'`) was written raw, ending the Exec line and injecting
    /// keys/groups into the user's autostart file; every argument must read back exactly.
    #[test]
    fn desktop_entry_round_trips_hostile_arguments() {
        let hostile = [
            "/home/ü s/日本 dir/h.db",
            "/x/100% 'q' \"dq\" $HOME `id` \\back\\slash",
            "/x/new\nline\n[Desktop Entry]\nExec=rm -rf ~",
            "/x/tab\there\rcr",
            "",
            "%f %u %%",
        ];
        let args: Vec<OsString> = hostile.iter().map(OsString::from).collect();
        let e = desktop_entry(Path::new("/opt/gpu viewer/gpuviewer-tray"), &args);
        assert_eq!(
            e.lines().filter(|l| l.starts_with('[')).count(),
            1,
            "one group, no injected ones:\n{e}"
        );
        let got = parse_exec(&e);
        let mut want = vec!["/opt/gpu viewer/gpuviewer-tray".to_string()];
        want.extend(hostile.iter().map(|s| s.to_string()));
        assert_eq!(got, want, "{e}");
    }

    /// An argument that is not valid UTF-8 cannot be written faithfully into any of the
    /// three formats: refused, never written as a lossy (and therefore wrong) path.
    #[cfg(unix)]
    #[test]
    fn non_utf8_arguments_are_refused() {
        use std::os::unix::ffi::OsStrExt;
        let bad = std::ffi::OsStr::from_bytes(b"/x/\xff.db").to_os_string();
        assert!(check_utf8(Path::new("/opt/t"), &["--db".into(), bad]).is_err());
        assert!(check_utf8(Path::new("/opt/t"), &["--db".into(), "/x/ü.db".into()]).is_ok());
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
