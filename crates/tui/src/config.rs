//! `config.toml` — persistent defaults for the flags people retype every launch.
//!
//! Location (env-var-only resolution, the same philosophy as
//! `gpuviewer_history::store::default_data_dir`: no `dirs` crate, so tests and CI can
//! redirect it, and an EMPTY variable counts as unset):
//! - Linux/other unix: `$XDG_CONFIG_HOME/gpuviewer/config.toml`, else
//!   `~/.config/gpuviewer/config.toml`
//! - macOS: `~/Library/Application Support/gpuviewer/config.toml`
//! - Windows: `%APPDATA%\gpuviewer\config.toml`, else
//!   `%USERPROFILE%\AppData\Roaming\gpuviewer\config.toml`
//!
//! The format is the flat subset of TOML (`key = value`, `#` comments, quoted or bare
//! strings, integers, booleans) parsed by hand: a few scalar keys do not justify a parser
//! dependency, and the hand parser cannot move the MSRV. The file is SHARED with the
//! window app (`gpuviewer-gui`), whose keys are `gui_*` — this parser skips them without
//! a warning; the location and the lexical layer come from `gpuviewer_ipc::config`, the
//! one copy both programs compile. Precedence is CLI flag > config
//! file > environment (`NO_COLOR`) > built-in default.
//!
//! A config file can never stop the monitor from starting: an unknown key is a stderr
//! warning (the other keys still apply), a bad value is a warning and that key keeps its
//! default, and a file that does not parse at all (or cannot be read) is a warning and
//! every key keeps its default.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::prefs::{ChartPanel, ChartStyle, StoryFilter};
use crate::setup::{parse_columns, parse_panels, ProcCol};

pub use gpuviewer_ipc::config::{config_dir_from, CONFIG_FILE};
use gpuviewer_ipc::config::{parse_value, strip_comment, Value, GUI_PREFIX};

/// `--color` / `color =`: whether the TUI paints colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    /// Colors unless `NO_COLOR` is set to a non-empty value (no-color.org).
    Auto,
    Always,
    Never,
}

impl ColorMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(ColorMode::Auto),
            "always" => Some(ColorMode::Always),
            "never" => Some(ColorMode::Never),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ColorMode::Auto => "auto",
            ColorMode::Always => "always",
            ColorMode::Never => "never",
        }
    }

    /// Resolve to "paint colors?" given the `NO_COLOR` value. Only `auto` consults the
    /// environment: per no-color.org, an explicit flag or config setting outranks it.
    pub fn enabled(self, no_color_env: Option<&OsString>) -> bool {
        match self {
            ColorMode::Always => true,
            ColorMode::Never => false,
            ColorMode::Auto => !no_color_env.is_some_and(|v| !v.is_empty()),
        }
    }
}

/// What the config file set. Every key is `Option`: `None` = the file did not set it (or
/// set it to something invalid), so the built-in default — or a CLI flag — applies.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub interval_ms: Option<u64>,
    pub chart_style: Option<ChartStyle>,
    pub story_filter: Option<StoryFilter>,
    pub mouse: Option<bool>,
    pub color: Option<ColorMode>,
    pub no_backoff: Option<bool>,
    /// Opt-in NVML PCIe throughput sampling (`--pcie-throughput`): ~40 ms blocking per
    /// NVIDIA GPU per tick, so off unless asked for.
    pub pcie_throughput: Option<bool>,
    /// The process table's columns, `(column, shown)` in display order (the setup
    /// screen, F2/C, writes it).
    pub process_columns: Option<Vec<(ProcCol, bool)>>,
    /// Which chart panels `v` cycles, `(panel, shown)` in cycle order.
    pub chart_panels: Option<Vec<(ChartPanel, bool)>>,
}

/// The keys this build understands, in the order `gpuviewer config` prints them.
pub const KEYS: [&str; 9] = [
    "interval_ms",
    "chart_style",
    "story_filter",
    "mouse",
    "color",
    "no_backoff",
    "pcie_throughput",
    "process_columns",
    "chart_panels",
];

/// The config file path for this process's environment.
pub fn config_path() -> Option<PathBuf> {
    config_dir_from(|k| std::env::var_os(k)).map(|d| d.join(CONFIG_FILE))
}

/// Load the config at `path`. A missing file is silently the defaults; anything else
/// that goes wrong comes back as warnings (the caller prints them to stderr).
pub fn load(path: &Path) -> (Config, Vec<String>) {
    match std::fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => {
                let (cfg, mut warnings) = parse(&text);
                for w in &mut warnings {
                    *w = format!("{}: {w}", path.display());
                }
                (cfg, warnings)
            }
            Err(_) => (
                Config::default(),
                vec![format!(
                    "{}: not valid UTF-8 — ignoring the file, using defaults",
                    path.display()
                )],
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Config::default(), Vec::new()),
        Err(e) => (
            Config::default(),
            vec![format!(
                "{}: cannot read ({e}) — using defaults",
                path.display()
            )],
        ),
    }
}

/// Load from the resolved default path (no path resolvable = defaults, silently), and
/// print every warning to stderr. Returns the config plus the path it came from.
pub fn load_default_reporting() -> (Config, Option<PathBuf>) {
    let Some(path) = config_path() else {
        return (Config::default(), None);
    };
    let (cfg, warnings) = load(&path);
    for w in warnings {
        eprintln!("gpuviewer: config: {w}");
    }
    (cfg, Some(path))
}

/// Parse the flat `key = value` subset. Syntax errors anywhere make the WHOLE file fall
/// back to defaults (a half-applied file is harder to reason about than an ignored one);
/// unknown keys and bad values only drop that key.
pub fn parse(text: &str) -> (Config, Vec<String>) {
    let mut cfg = Config::default();
    let mut warnings = Vec::new();
    for (n, raw) in text.lines().enumerate() {
        let lineno = n + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            return malformed(lineno, "expected `key = value`");
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return malformed(lineno, "expected a bare key before `=`");
        }
        let value = match parse_value(value.trim()) {
            Ok(v) => v,
            Err(why) => return malformed(lineno, why),
        };
        let bad = |want: &str| format!("line {lineno}: {key} must be {want} — ignoring it");
        match key {
            "interval_ms" => match value {
                Value::Int(ms) if ms >= 100 => cfg.interval_ms = Some(ms),
                Value::Int(ms) => {
                    warnings.push(format!(
                        "line {lineno}: interval_ms {ms} clamped to 100 (the minimum)"
                    ));
                    cfg.interval_ms = Some(100);
                }
                _ => warnings.push(bad("an integer number of milliseconds")),
            },
            "chart_style" => match value.as_str() {
                Some("braille") => cfg.chart_style = Some(ChartStyle::Braille),
                Some("solid") => cfg.chart_style = Some(ChartStyle::Solid),
                _ => warnings.push(bad("\"braille\" or \"solid\"")),
            },
            "story_filter" => match value.as_str() {
                Some("all") => cfg.story_filter = Some(StoryFilter::All),
                Some("warnings") => cfg.story_filter = Some(StoryFilter::Warnings),
                Some("facts") => cfg.story_filter = Some(StoryFilter::Facts),
                _ => warnings.push(bad("\"all\", \"warnings\" or \"facts\"")),
            },
            "mouse" => match value {
                Value::Bool(b) => cfg.mouse = Some(b),
                _ => warnings.push(bad("true or false")),
            },
            "color" => match value.as_str().and_then(ColorMode::parse) {
                Some(m) => cfg.color = Some(m),
                None => warnings.push(bad("\"auto\", \"always\" or \"never\"")),
            },
            "no_backoff" => match value {
                Value::Bool(b) => cfg.no_backoff = Some(b),
                _ => warnings.push(bad("true or false")),
            },
            "pcie_throughput" => match value {
                Value::Bool(b) => cfg.pcie_throughput = Some(b),
                _ => warnings.push(bad("true or false")),
            },
            "process_columns" => match value.as_str() {
                Some(list) => {
                    let (cols, unknown) = parse_columns(list);
                    if !unknown.is_empty() {
                        warnings.push(format!(
                            "line {lineno}: process_columns: ignoring {} (known: {})",
                            unknown.join(", "),
                            ProcCol::ALL.map(ProcCol::key).join(", ")
                        ));
                    }
                    cfg.process_columns = Some(cols);
                }
                None => warnings.push(bad("a \"comma,separated\" list of columns")),
            },
            "chart_panels" => match value.as_str().map(parse_panels) {
                Some((Some(panels), unknown)) => {
                    if !unknown.is_empty() {
                        warnings.push(format!(
                            "line {lineno}: chart_panels: ignoring {}",
                            unknown.join(", ")
                        ));
                    }
                    cfg.chart_panels = Some(panels);
                }
                _ => warnings.push(bad(
                    "a \"comma,separated\" list naming at least one of util_vram, \
                     power_temp, clocks_fan, engines",
                )),
            },
            // The window app's settings share this file (`gpuviewer_ipc::config`); they
            // are its keys to validate, not unknown ones.
            k if k.starts_with(GUI_PREFIX) => {}
            other => warnings.push(format!(
                "line {lineno}: unknown key {other:?} — ignoring it (known: {})",
                KEYS.join(", ")
            )),
        }
    }
    (cfg, warnings)
}

fn malformed(lineno: usize, why: &str) -> (Config, Vec<String>) {
    (
        Config::default(),
        vec![format!(
            "line {lineno}: {why} — ignoring the whole file, using defaults"
        )],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seeded-fuzz iterations: the full run natively, a slice under Miri (an
    /// interpreter ~1000x slower), where the point is UB in the parse, not volume.
    const MIRI_SCALED_ITERS: u32 = if cfg!(miri) { 200 } else { 20_000 };

    #[test]
    fn parses_every_key_with_comments_and_quotes() {
        let text = "# gpuviewer config\n\
                    interval_ms = 2_000   # two seconds\n\
                    chart_style = \"solid\"\n\
                    story_filter = 'warnings'\n\
                    mouse = false\n\
                    color = never\n\
                    no_backoff = true\n\
                    pcie_throughput = true\n";
        let (cfg, warnings) = parse(text);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(
            cfg,
            Config {
                interval_ms: Some(2000),
                chart_style: Some(ChartStyle::Solid),
                story_filter: Some(StoryFilter::Warnings),
                mouse: Some(false),
                color: Some(ColorMode::Never),
                no_backoff: Some(true),
                pcie_throughput: Some(true),
                process_columns: None,
                chart_panels: None,
            }
        );
        let (cfg, warnings) = parse("pcie_throughput = 1\n");
        assert_eq!(cfg.pcie_throughput, None, "only a real bool turns it on");
        assert!(warnings[0].contains("pcie_throughput must be true or false"));
    }

    /// The setup screen's keys: ordered lists, junk names warned about (never fatal),
    /// and a panel list that shows nothing refused outright.
    #[test]
    fn column_and_panel_lists_parse_with_warnings_for_junk() {
        let (cfg, warnings) =
            parse("process_columns = \"mem,name,bogus\"\nchart_panels = \"engines,util_vram\"\n");
        let cols = cfg.process_columns.expect("columns set");
        assert_eq!(cols[0], (ProcCol::Mem, true));
        assert_eq!(cols[1], (ProcCol::Name, true));
        assert!(cols.contains(&(ProcCol::Pid, false)));
        let panels = cfg.chart_panels.expect("panels set");
        assert_eq!(panels[0], (ChartPanel::Engines, true));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("bogus"), "{warnings:?}");
        let (cfg, warnings) = parse("chart_panels = \"\"\n");
        assert_eq!(cfg.chart_panels, None);
        assert!(warnings[0].contains("at least one"), "{warnings:?}");
    }

    #[test]
    fn unknown_keys_and_bad_values_warn_but_keep_the_rest() {
        let (cfg, warnings) = parse("theme = \"dark\"\nmouse = maybe\ncolor = \"always\"\n");
        assert_eq!(cfg.color, Some(ColorMode::Always), "valid keys still apply");
        assert_eq!(cfg.mouse, None, "a bad value keeps the default");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("unknown key \"theme\""));
        assert!(warnings[1].contains("mouse must be true or false"));
    }

    /// One file for both programs: the GUI's `gui_*` keys are not "unknown" to the TUI.
    #[test]
    fn gui_keys_in_the_shared_file_are_not_warned_about() {
        let (cfg, warnings) = parse(
            "color = \"never\"\ngui_theme = dark\ngui_ui_scale = 125\ngui_keep_recording_in_tray = true\n",
        );
        assert_eq!(cfg.color, Some(ColorMode::Never));
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn malformed_file_falls_back_to_defaults_entirely() {
        for text in [
            "color = \"never\"\nthis is not toml\n",
            "[section]\ncolor = never\n",
            "chart_style = \"solid\n",
            "mouse =\n",
        ] {
            let (cfg, warnings) = parse(text);
            assert_eq!(cfg, Config::default(), "{text:?} must yield defaults");
            assert_eq!(warnings.len(), 1, "{text:?}: {warnings:?}");
            assert!(warnings[0].contains("using defaults"), "{warnings:?}");
        }
    }

    #[test]
    fn interval_below_minimum_is_clamped_with_a_warning() {
        let (cfg, warnings) = parse("interval_ms = 5\n");
        assert_eq!(cfg.interval_ms, Some(100));
        assert!(warnings[0].contains("clamped"));
    }

    #[test]
    fn hash_inside_quotes_is_not_a_comment() {
        assert_eq!(strip_comment("a = \"x#y\" # c"), "a = \"x#y\" ");
    }

    #[test]
    fn color_mode_honors_no_color_only_in_auto() {
        let set = OsString::from("1");
        let empty = OsString::new();
        assert!(ColorMode::Auto.enabled(None));
        assert!(!ColorMode::Auto.enabled(Some(&set)));
        assert!(
            ColorMode::Auto.enabled(Some(&empty)),
            "an empty NO_COLOR is unset (no-color.org)"
        );
        assert!(ColorMode::Always.enabled(Some(&set)), "explicit beats env");
        assert!(!ColorMode::Never.enabled(None));
    }

    #[test]
    fn missing_file_is_silent_defaults() {
        let p = std::env::temp_dir().join(format!(
            "gpuviewer-no-such-config-{}.toml",
            std::process::id()
        ));
        let (cfg, warnings) = load(&p);
        assert_eq!(cfg, Config::default());
        assert!(warnings.is_empty());
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    #[test]
    fn linux_dir_prefers_xdg_and_treats_empty_as_unset() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| OsString::from(*v))
            }
        };
        assert_eq!(
            config_dir_from(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")])),
            Some(PathBuf::from("/x/gpuviewer"))
        );
        assert_eq!(
            config_dir_from(env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")])),
            Some(PathBuf::from("/h/.config/gpuviewer"))
        );
        assert_eq!(config_dir_from(env(&[("HOME", "")])), None);
    }

    /// Break-it: fixed-seed mutations of a valid config.toml (and raw garbage). Never
    /// panic; a parsed interval is never below the 100 ms floor; a malformed file is all
    /// defaults with exactly one warning.
    #[test]
    fn config_parser_survives_mutated_and_garbage_files() {
        let base = "# gpuviewer\ninterval_ms = 500\nchart_style = \"braille\"\n\
                    story_filter = \"facts\" # inline\nmouse = true\ncolor = \"never\"\n\
                    no_backoff = false\n";
        let tokens = [
            "=",
            "\"",
            "#",
            "\n",
            " ",
            "18446744073709551616",
            "-1",
            "0x10",
            "日本",
            "\0",
            "'",
            "[table]",
            "\\",
            "true",
            "interval_ms",
            "\r",
        ];
        let mut x: u64 = 0xC0F1;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        for i in 0..MIRI_SCALED_ITERS {
            let mut t: Vec<char> = base.chars().collect();
            if i % 5 == 0 {
                t.clear();
            }
            for _ in 0..=(next() % 6) {
                let at = if t.is_empty() {
                    0
                } else {
                    (next() as usize) % t.len()
                };
                match next() % 3 {
                    0 if !t.is_empty() => {
                        t.remove(at);
                    }
                    1 => t.truncate(at),
                    _ => {
                        for (k, c) in tokens[(next() as usize) % tokens.len()].chars().enumerate() {
                            t.insert(at + k, c);
                        }
                    }
                }
            }
            let text: String = t.into_iter().collect();
            let (cfg, warnings) = parse(&text);
            if let Some(ms) = cfg.interval_ms {
                assert!(ms >= 100, "{text:?}");
            }
            if warnings
                .iter()
                .any(|w| w.contains("ignoring the whole file"))
            {
                assert_eq!(warnings.len(), 1, "{text:?}");
            }
        }
    }
}
