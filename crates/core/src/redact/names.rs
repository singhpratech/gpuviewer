//! Process NAMES (as opposed to command lines): the capture-time rules every backend's
//! name goes through, and the home-directory rule `export` re-applies to old recordings.

use super::*;

/// A process NAME made safe to record and show. A process that rewrites its argv[0]
/// (setproctitle, `exec -a`, prctl) can make its "name" its whole command line —
/// `train --api-key=… hf_…` — and the name reaches history, NDJSON viewers and every
/// `.gpvr` (where `export` strips only the cmdline). The name goes through exactly the
/// command-line rules ([`parse_cmdline`]; a name has no argv-element boundaries, so a
/// quoted value — `--password 'a b c'` — is what marks a multi-word secret), plus:
/// - a first word that is an ABSOLUTE path is reduced to its basename
///   (`/home/alice/bin/train` → `train`; a relative `kworker/0:1` is a name, not a path);
/// - the user segment of a home-directory path anywhere in it is redacted
///   ([`redact_home_paths`]: `/home/***/…`), so no user name is recorded or exported.
///
/// Words that are not secrets stay, so `Web Content` and `GPU Process` still read as
/// themselves; tabs/newlines collapse to single spaces. Empty or all-whitespace in →
/// empty out. `export` re-applies this to every name it copies (idempotent).
pub fn redact_process_name(raw: &str) -> String {
    let mut words = words_of(raw);
    if words.is_empty() {
        return String::new();
    }
    if is_absolute_path(&words[0]) {
        // Home part first: a bare `/home/alice` must not basename to `alice`.
        words[0] = path_basename(&redact_home_paths(&words[0])).to_string();
    }
    let elems = vec![0; words.len()];
    redact_args(&mut words, &elems);
    redact_home_paths(&join_capped(&words))
}

/// A Linux argv[0] as a process name (NVML's process name is argv[0]): redacted like
/// [`redact_process_name`], then its FIRST word reduced to a basename — a later
/// argument's '/' must not pick the cut (`/usr/bin/python3 /x/y --k=…` once read
/// `y --k=…`). A trailing '/' never leaves the whole path standing: NVML cuts the name
/// at 127 bytes, and a cut just after a '/' once kept `/home/<user>/…/` as the "name".
pub fn argv0_process_name(raw: &str) -> String {
    let name = redact_process_name(raw);
    let (first, rest) = name.split_once(' ').unwrap_or((&name, ""));
    let base = path_basename(first);
    if rest.is_empty() {
        base.to_string()
    } else {
        format!("{base} {rest}")
    }
}

/// The byte length at which NVML's Linux process name is cut (`nvmlSystemGetProcessName`
/// with the 128-byte buffer gpuviewer passes: 127 bytes + NUL). A name this long may be
/// a cut path, so the caller prefers the untruncated argv[0] ([`nvml_process_name`]).
pub const NVML_NAME_CUT_BYTES: usize = 127;

/// NVML's Linux process name (argv[0], cut at [`NVML_NAME_CUT_BYTES`]) made safe:
/// when it reached the cut, the untruncated argv[0] from `/proc/<pid>/cmdline`
/// (`full_cmdline`, the raw NUL-separated bytes) is used instead when readable — a cut
/// path has no reliable basename. Either way it goes through [`argv0_process_name`].
pub fn nvml_process_name(nvml_name: &str, full_cmdline: Option<&[u8]>) -> String {
    if nvml_name.len() >= NVML_NAME_CUT_BYTES {
        let argv0 = full_cmdline
            .and_then(|raw| raw.split(|b| *b == 0).next())
            .map(String::from_utf8_lossy);
        if let Some(argv0) = argv0 {
            let name = argv0_process_name(&argv0);
            if !name.is_empty() {
                return name;
            }
        }
    }
    argv0_process_name(nvml_name)
}

/// An executable IMAGE path as a process name (NVML on Windows, the OS process query):
/// its basename by either separator (`C:\…\foo.exe` → `foo.exe`; spaces are legal in a
/// path, so it is not split into words), trailing separators ignored. The home part is
/// redacted FIRST ([`redact_home_paths`]), so a cut `C:\Users\alice` reads `***`, never
/// `alice`; a path with no component left keeps its (redacted) text.
pub fn image_name(path: &str) -> String {
    let path = redact_home_paths(path);
    match path
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
    {
        Some(base) if !base.is_empty() => base.to_string(),
        _ => path,
    }
}

/// `word`'s last path component, ignoring trailing '/' (`/a/b/` → `b`); `/` for a word
/// of slashes only, so the result never holds a directory path.
pub(super) fn path_basename(word: &str) -> &str {
    let trimmed = word.trim_end_matches('/');
    match trimmed.rsplit('/').next() {
        Some(base) if !base.is_empty() => base,
        _ if word.is_empty() => "",
        _ => "/",
    }
}

/// An absolute Unix path (`/usr/bin/x`) or a Windows one (`C:\…`, `C:/…`, `\\server\…`).
fn is_absolute_path(word: &str) -> bool {
    let b = word.as_bytes();
    word.starts_with('/')
        || word.starts_with("\\\\")
        || (b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && matches!(b[2], b'\\' | b'/'))
}

/// `text` with the USER segment of every home-directory path replaced by `***`:
/// `/home/<user>/` (Linux, also `/var/home/…`), `/Users/<user>/` (macOS) and
/// `C:\Users\<user>\` (Windows; either separator, any case). A user name is personal
/// data, and process names and event texts are exported in every `.gpvr`.
pub fn redact_home_paths(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut at = 0;
    while at < text.len() {
        let hit = ["home", "users"].iter().find_map(|dir| {
            let b = lower.as_bytes();
            let sep = *b.get(at)?;
            if sep != b'/' && sep != b'\\' {
                return None;
            }
            let end = at + 1 + dir.len();
            (lower.get(at + 1..end) == Some(dir) && b.get(end) == Some(&sep)).then_some(end + 1)
        });
        let Some(user_at) = hit else {
            at += text[at..].chars().next().map_or(1, char::len_utf8);
            continue;
        };
        let user_len = text[user_at..]
            .find(|c: char| {
                c == '/'
                    || c == '\\'
                    || c.is_whitespace()
                    || c.is_control()
                    || "'\"`,;:)]}>".contains(c)
            })
            .unwrap_or(text.len() - user_at);
        let user = &text[user_at..user_at + user_len];
        if !user.is_empty() && user != "***" {
            out.push_str(&text[copied..user_at]);
            out.push_str("***");
            copied = user_at + user_len;
        }
        at = user_at + user_len;
    }
    out.push_str(&text[copied..]);
    out
}
