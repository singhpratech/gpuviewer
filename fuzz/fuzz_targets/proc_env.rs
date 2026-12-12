//! A process's `/proc/<pid>/environ` (`gpuviewer_core::proc_env::redact_environ`), what
//! the TUI's and the GUI's environment view shows: NUL-separated `KEY=value` bytes from
//! another program, so anything goes. Linux only (the reader is).
//!
//! Invariants: never a panic; no control character in any line (a row must not drive
//! the terminal); one line per non-empty entry, sorted by key; a value under a key that
//! names a secret is always `***`; and a second pass over the output finds no new
//! secret (otherwise the first one left it visible).
//! The first input byte picks a secret-named key to plant in front of the rest.
#![no_main]
use libfuzzer_sys::fuzz_target;

#[cfg(target_os = "linux")]
const SECRET_KEYS: [&str; 6] = [
    "HF_TOKEN",
    "AWS_SECRET_ACCESS_KEY",
    "MY_API_KEY",
    "DB_PASSWORD",
    "GITHUB_TOKEN",
    "OPENAI_API_KEY",
];

#[cfg(target_os = "linux")]
fuzz_target!(|data: &[u8]| {
    use gpuviewer_core::proc_env::redact_environ;
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let mut raw = rest.to_vec();
    let planted = usize::from(pick) < SECRET_KEYS.len() * 16;
    let key = SECRET_KEYS[usize::from(pick) % SECRET_KEYS.len()];
    if planted {
        // `KEY=<the input's first entry>` as an entry of its own, ahead of the rest.
        let mut p = format!("{key}=").into_bytes();
        p.extend(rest.split(|&b| b == 0).next().unwrap_or(&[]));
        p.push(0);
        p.extend_from_slice(rest);
        raw = p;
    }
    let out = redact_environ(&raw);
    let entries = raw.split(|&b| b == 0).filter(|e| !e.is_empty()).count();
    assert_eq!(out.len(), entries, "one line per entry");
    for l in &out {
        assert!(!l.chars().any(char::is_control), "{l:?}");
    }
    let keys: Vec<&str> = out
        .iter()
        .map(|l| l.split('=').next().unwrap_or(""))
        .collect();
    assert!(
        keys.windows(2).all(|w| w[0] <= w[1]),
        "sorted by key: {keys:?}"
    );
    if planted {
        assert!(
            out.iter().any(|l| l == &format!("{key}=***")),
            "{key}'s value is hidden: {out:?}"
        );
        assert!(
            !out.iter()
                .any(|l| l.starts_with(&format!("{key}=")) && l != &format!("{key}=***")),
            "{key}'s value is hidden: {out:?}"
        );
    }
    // A second pass over the output finds no NEW secret: no line gains a `***`. (Not
    // byte-for-byte idempotence: in `://u:?w@host` the URL rule ends the authority at the
    // raw `?`, so the DSN rule hides the password and keeps the user (`u:***@host`); a
    // second pass reads that as URL userinfo and hides the user too — still one `***`.
    // Committed as
    // fuzz/regressions/proc_env/dsn-then-url-userinfo.)
    let joined = out.join("\0");
    let again = redact_environ(joined.as_bytes());
    assert_eq!(again.len(), out.len());
    for (a, b) in out.iter().zip(&again) {
        assert!(
            b.matches("***").count() <= a.matches("***").count(),
            "a second pass found a secret the first left visible: {a:?} -> {b:?}"
        );
    }
});

#[cfg(not(target_os = "linux"))]
fuzz_target!(|_data: &[u8]| {});
