//! The ONE per-user config file, `config.toml`, shared by the TUI (`gpuviewer`) and the
//! window app (`gpuviewer-gui`). Before 0.3 the GUI kept its own `gui.conf` in a second
//! format beside it; now both read and write this file, the GUI's keys carrying a
//! [`GUI_PREFIX`] (`gui_theme = dark`) so the flat `key = value` grammar both parsers
//! accept stays flat — no `[sections]` an older TUI would reject as malformed.
//!
//! What lives here is the part both sides must agree on:
//! - **where** — [`config_dir_from`] / [`config_path`]: env-var-only resolution (no
//!   `dirs` crate, so tests and CI can redirect it; an EMPTY variable counts as unset):
//!   Linux/other unix `$XDG_CONFIG_HOME/gpuviewer/` else `~/.config/gpuviewer/`; macOS
//!   `~/Library/Application Support/gpuviewer/`; Windows `%APPDATA%\gpuviewer\` else
//!   `%USERPROFILE%\AppData\Roaming\gpuviewer\`.
//! - **the lexical layer** — [`strip_comment`], [`parse_value`], [`render_value`].
//! - **editing without clobbering** — [`Doc`] keeps every line it did not edit byte for
//!   byte (comments, blank lines, the other program's keys, keys a newer build added),
//!   and an edit keeps the edited line's trailing comment. [`update_file`] writes through
//!   a temporary file and a rename, so a crash mid-write never leaves half a file.
//!
//! What each key MEANS stays with its program: the TUI validates its keys (and warns on
//! unknown ones, except `gui_*`, which it knows to be the GUI's), the GUI its own.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// The file name inside the config directory.
pub const CONFIG_FILE: &str = "config.toml";
/// The GUI's pre-0.3 settings file, migrated into [`CONFIG_FILE`] once.
pub const LEGACY_GUI_FILE: &str = "gui.conf";
/// What a migrated legacy file is renamed to (kept, not deleted: a user can still read it).
pub const LEGACY_GUI_MIGRATED: &str = "gui.conf.migrated";
/// Every GUI key in [`CONFIG_FILE`] starts with this.
pub const GUI_PREFIX: &str = "gui_";

/// The per-OS config directory, resolved through `get` (the process environment in
/// production; a map in tests). `None` when none of the variables are set.
pub fn config_dir_from(get: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let var = |k: &str| get(k).filter(|v| !v.is_empty());
    if cfg!(windows) {
        var("APPDATA")
            .map(|v| PathBuf::from(v).join("gpuviewer"))
            .or_else(|| {
                var("USERPROFILE").map(|v| {
                    PathBuf::from(v)
                        .join("AppData")
                        .join("Roaming")
                        .join("gpuviewer")
                })
            })
    } else if cfg!(target_os = "macos") {
        // XDG is deliberately not consulted on macOS, matching the data dir.
        var("HOME").map(|v| PathBuf::from(v).join("Library/Application Support/gpuviewer"))
    } else {
        var("XDG_CONFIG_HOME")
            .map(|v| PathBuf::from(v).join("gpuviewer"))
            .or_else(|| var("HOME").map(|v| PathBuf::from(v).join(".config/gpuviewer")))
    }
}

/// `config.toml` for this process's environment.
pub fn config_path() -> Option<PathBuf> {
    config_dir_from(|k| std::env::var_os(k)).map(|d| d.join(CONFIG_FILE))
}

/// One value of the flat grammar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Int(u64),
    Bool(bool),
    Str(String),
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
}

/// Parse one value: `"quoted"` / `'quoted'` strings, `true`/`false`, integers (with `_`
/// separators), and — not strict TOML, but rejecting it would turn the likeliest typo
/// into "ignore the whole file" — bare identifier-ish words as strings.
pub fn parse_value(v: &str) -> Result<Value, &'static str> {
    if v.is_empty() {
        return Err("missing value after `=`");
    }
    for q in ['"', '\''] {
        if let Some(rest) = v.strip_prefix(q) {
            return match rest.strip_suffix(q) {
                Some(inner) if !inner.contains(q) => Ok(Value::Str(inner.to_string())),
                _ => Err("unterminated string"),
            };
        }
    }
    match v {
        "true" => return Ok(Value::Bool(true)),
        "false" => return Ok(Value::Bool(false)),
        _ => {}
    }
    if let Ok(n) = v.replace('_', "").parse::<u64>() {
        return Ok(Value::Int(n));
    }
    if v.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Ok(Value::Str(v.to_string()));
    }
    Err("unrecognized value (use a number, true/false, or a \"string\")")
}

/// Render `s` so [`parse_value`] reads back the same text: bare when it already parses
/// as itself (a number, a boolean, an identifier-ish word), quoted otherwise. A value
/// holding both quote kinds loses its single quotes — the grammar has no escapes.
pub fn render_value(s: &str) -> String {
    let bare_ok = match parse_value(s) {
        Ok(Value::Str(t)) => t == s,
        Ok(Value::Int(_)) => !s.contains('_'),
        Ok(Value::Bool(_)) => true,
        Err(_) => false,
    };
    if bare_ok && !s.is_empty() {
        return s.to_string();
    }
    if !s.contains('"') {
        format!("\"{s}\"")
    } else if !s.contains('\'') {
        format!("'{s}'")
    } else {
        format!("\"{}\"", s.replace('"', "'"))
    }
}

/// Drop a trailing `# comment`, ignoring `#` inside quotes.
pub fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (i, c) in line.char_indices() {
        match (quote, c) {
            (None, '#') => return &line[..i],
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            _ => {}
        }
    }
    line
}

/// `(key, raw value)` of a `key = value` line, comments stripped and both sides trimmed;
/// `None` for blank/comment/malformed lines.
fn split_line(line: &str) -> Option<(&str, &str)> {
    let (k, v) = strip_comment(line).split_once('=')?;
    let k = k.trim();
    (!k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then(|| (k, v.trim()))
}

/// A config file as lines, edited in place: everything not edited survives byte for
/// byte, so the TUI saving its columns never drops the GUI's keys (or a user's comment),
/// and the reverse.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Doc {
    lines: Vec<String>,
}

impl Doc {
    pub fn parse(text: &str) -> Doc {
        Doc {
            lines: text.lines().map(str::to_string).collect(),
        }
    }

    /// The raw value text of `key` (the LAST assignment wins, as both parsers read it).
    pub fn get(&self, key: &str) -> Option<&str> {
        self.lines
            .iter()
            .rev()
            .find_map(|l| split_line(l).filter(|(k, _)| *k == key).map(|(_, v)| v))
    }

    /// Every `(key, raw value)` whose key starts with `prefix`, in file order (a key
    /// assigned twice appears twice; consumers apply them in order, so the last wins).
    pub fn entries_with_prefix(&self, prefix: &str) -> Vec<(&str, &str)> {
        self.lines
            .iter()
            .filter_map(|l| split_line(l))
            .filter(|(k, _)| k.starts_with(prefix))
            .collect()
    }

    /// Set `key` to the already-rendered `value` ([`render_value`]): rewrites the value
    /// of its LAST assignment in place — indentation, key spelling and a trailing
    /// comment kept — or appends `key = value` when the key is absent.
    pub fn set(&mut self, key: &str, value: &str) {
        let at = self
            .lines
            .iter()
            .rposition(|l| split_line(l).is_some_and(|(k, _)| k == key));
        match at {
            Some(i) => {
                let line = &self.lines[i];
                let comment = &line[strip_comment(line).len()..];
                // `split_line` found this line's '=' before any comment, so it exists.
                let eq = line.find('=').unwrap_or(line.len());
                let gap = if comment.is_empty() { "" } else { "  " };
                self.lines[i] = format!("{} = {value}{gap}{comment}", line[..eq].trim_end());
            }
            None => self.lines.push(format!("{key} = {value}")),
        }
    }

    /// The text, every line newline-terminated.
    pub fn to_text(&self) -> String {
        self.lines.iter().map(|l| format!("{l}\n")).collect()
    }
}

/// Read `path` (missing = empty), let `edit` change it, and write it back atomically
/// (temporary file in the same directory, then rename), creating the directory first.
/// The file is not private — it holds preferences, never secrets — so it keeps the
/// user's umask like any dotfile.
pub fn update_file(path: &Path, edit: impl FnOnce(&mut Doc)) -> io::Result<()> {
    let text = match std::fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: not valid UTF-8 — not rewriting it", path.display()),
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut doc = Doc::parse(&text);
    edit(&mut doc);
    let out = doc.to_text();
    if out == text {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("toml.tmp-{}", std::process::id()));
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// The GUI's settings as `key = value` text WITHOUT the [`GUI_PREFIX`] — the shape the
/// GUI's own parser reads — from `config.toml`'s `gui_*` lines.
pub fn gui_section(doc: &Doc) -> String {
    doc.entries_with_prefix(GUI_PREFIX)
        .into_iter()
        .map(|(k, v)| format!("{} = {v}\n", &k[GUI_PREFIX.len()..]))
        .collect()
}

/// Write the GUI's `key = value` lines (unprefixed, as its renderer makes them; comment
/// and malformed lines skipped) into `doc` as `gui_<key>` entries.
pub fn set_gui_section(doc: &mut Doc, gui_text: &str) {
    for (k, v) in gui_text.lines().filter_map(split_line) {
        let raw = match parse_value(v) {
            Ok(Value::Str(s)) => render_value(&s),
            _ => v.to_string(),
        };
        doc.set(&format!("{GUI_PREFIX}{k}"), &raw);
    }
}

/// Read the GUI's settings text from `config.toml` in `dir`, migrating the pre-0.3
/// `gui.conf` beside it ONCE: when the config file carries no `gui_*` key yet and the
/// legacy file exists, its keys are copied in (as `gui_*`) and it is renamed to
/// [`LEGACY_GUI_MIGRATED`]. Every failure degrades to "use what could be read" — a config
/// problem never stops the window from opening — and is reported in the second value.
pub fn load_gui_text(dir: &Path) -> (String, Option<String>) {
    let path = dir.join(CONFIG_FILE);
    let doc = std::fs::read_to_string(&path)
        .map(|t| Doc::parse(&t))
        .unwrap_or_default();
    let current = gui_section(&doc);
    let legacy = dir.join(LEGACY_GUI_FILE);
    if !current.is_empty() || !legacy.exists() {
        return (current, None);
    }
    let Ok(old) = std::fs::read_to_string(&legacy) else {
        return (current, Some(format!("{}: unreadable", legacy.display())));
    };
    if let Err(e) = update_file(&path, |d| set_gui_section(d, &old)) {
        // Still honor the old settings this session; the migration retries next start.
        return (old, Some(format!("migrating {}: {e}", legacy.display())));
    }
    let note = std::fs::rename(&legacy, dir.join(LEGACY_GUI_MIGRATED))
        .err()
        .map(|e| format!("{}: copied, but not renamed ({e})", legacy.display()));
    (old, note)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "gpv-ipc-config-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn set_keeps_comments_order_and_other_keys() {
        let text = "# my config\ninterval_ms = 500   # fast\n\n  mouse=false\ngui_theme = dark\n";
        let mut d = Doc::parse(text);
        d.set("interval_ms", "2000");
        d.set("mouse", "true");
        d.set("process_columns", &render_value("pid,mem,name"));
        assert_eq!(
            d.to_text(),
            "# my config\ninterval_ms = 2000  # fast\n\n  mouse = true\ngui_theme = dark\n\
             process_columns = \"pid,mem,name\"\n"
        );
        assert_eq!(d.get("interval_ms"), Some("2000"));
        assert_eq!(d.get("gui_theme"), Some("dark"));
        assert_eq!(d.get("nope"), None);
    }

    #[test]
    fn render_value_round_trips_through_parse_value() {
        for s in [
            "dark",
            "pid,mem,name",
            "1000",
            "true",
            "a b",
            "x#y",
            "",
            "say \"hi\"",
            "1_0",
        ] {
            let r = render_value(s);
            let back = parse_value(&r).unwrap();
            let text = match back {
                Value::Str(t) => t,
                Value::Int(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
            };
            assert_eq!(text, s, "{s:?} rendered {r:?}");
            assert_eq!(
                strip_comment(&r),
                r,
                "a rendered value never reads as a comment"
            );
        }
    }

    /// The legacy gui.conf moves into config.toml once — beside the TUI's keys and
    /// comments, which survive — and a second load reads the migrated keys, not the file.
    #[test]
    fn legacy_gui_conf_is_migrated_once() {
        let dir = scratch("migrate");
        std::fs::write(dir.join(CONFIG_FILE), "# tui\ncolor = \"never\"\n").unwrap();
        std::fs::write(
            dir.join(LEGACY_GUI_FILE),
            "# gpuviewer-gui settings\ntheme = light\ninterval_ms = 2000\ndrawer = closed\n",
        )
        .unwrap();
        let (text, note) = load_gui_text(&dir);
        assert_eq!(note, None);
        assert!(text.contains("theme = light"), "{text}");
        let cfg = std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap();
        assert!(cfg.starts_with("# tui\ncolor = \"never\"\n"), "{cfg}");
        assert!(cfg.contains("gui_theme = light\n"), "{cfg}");
        assert!(cfg.contains("gui_interval_ms = 2000\n"), "{cfg}");
        assert!(cfg.contains("gui_drawer = closed\n"), "{cfg}");
        assert!(!dir.join(LEGACY_GUI_FILE).exists());
        assert!(dir.join(LEGACY_GUI_MIGRATED).exists());

        // Later saves edit config.toml; a re-created legacy file is ignored.
        update_file(&dir.join(CONFIG_FILE), |d| {
            set_gui_section(d, "theme = dark\n")
        })
        .unwrap();
        std::fs::write(dir.join(LEGACY_GUI_FILE), "theme = light\n").unwrap();
        let (text, _) = load_gui_text(&dir);
        assert!(
            text.contains("theme = dark") && !text.contains("light"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_file_creates_dir_and_refuses_non_utf8() {
        let dir = scratch("update");
        let p = dir.join("sub").join(CONFIG_FILE);
        update_file(&p, |d| d.set("mouse", "false")).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "mouse = false\n");
        std::fs::write(&p, [0xff, 0xfe, b'\n']).unwrap();
        assert!(update_file(&p, |d| d.set("mouse", "true")).is_err());
        assert_eq!(
            std::fs::read(&p).unwrap(),
            vec![0xff, 0xfe, b'\n'],
            "untouched"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_dir_honors_env_and_treats_empty_as_unset() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| OsString::from(*v))
            }
        };
        if cfg!(all(unix, not(target_os = "macos"))) {
            assert_eq!(
                config_dir_from(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")])),
                Some(PathBuf::from("/x/gpuviewer"))
            );
            assert_eq!(
                config_dir_from(env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")])),
                Some(PathBuf::from("/h/.config/gpuviewer"))
            );
        }
        assert_eq!(
            config_dir_from(env(&[("HOME", ""), ("APPDATA", ""), ("USERPROFILE", "")])),
            None
        );
    }

    /// Break-it: mutated documents never panic on get/set, and a set key reads back.
    #[test]
    fn doc_edits_survive_garbage() {
        let base = "# c\na = 1\nb = \"x # y\"\n\n  c=bare # t\n";
        let tokens = ["=", "\"", "#", "\n", "'", "日本", "\0", "\r", " "];
        let mut x: u64 = 0xD0C5;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for _ in 0..5_000 {
            let mut t: Vec<char> = base.chars().collect();
            for _ in 0..=(next() % 5) {
                let at = if t.is_empty() {
                    0
                } else {
                    (next() as usize) % t.len()
                };
                if next() % 2 == 0 && !t.is_empty() {
                    t.remove(at);
                } else {
                    for (k, c) in tokens[(next() as usize) % tokens.len()].chars().enumerate() {
                        t.insert(at + k, c);
                    }
                }
            }
            let text: String = t.into_iter().collect();
            let mut d = Doc::parse(&text);
            let _ = d.get("a");
            d.set("gui_theme", "dark");
            let back = Doc::parse(&d.to_text());
            assert_eq!(back.get("gui_theme"), Some("dark"), "{text:?}");
        }
    }
}
