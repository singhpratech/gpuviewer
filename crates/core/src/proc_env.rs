//! A process's environment, for the TUI's opt-in view (`e` inside the process detail
//! popup) — nvitop's "environment" screen, with gpuviewer's privacy rules:
//!
//! - **your processes only**: the target's REAL uid must be the caller's effective uid,
//!   even when root or CAP_SYS_PTRACE would let us read another user's (the same rule as
//!   ending a process);
//! - **the process the row showed**: the start time is checked before and after the read,
//!   so a recycled pid's environment is never shown under the old row;
//! - **secrets redacted**: by the same redactor as command lines (`redact`) — a value
//!   whose NAME looks secret (`HF_TOKEN`, `AWS_SECRET_ACCESS_KEY`, `*_PASSWORD`), vendor
//!   tokens anywhere in a value (`hf_…`, `ghp_…`, `sk-…`, JWTs), URL credentials and
//!   webhook paths, secret `key=value` pairs and DSN `user:pw@host` inside a value;
//! - **on screen only**: read when asked, held by the open popup, never recorded,
//!   streamed or exported.
//!
//! `/proc/<pid>/environ` is the environment the process STARTED with (a later `setenv`
//! inside it is not visible); the view says so. Linux only: other OSes report it plainly.

/// The environment of `pid` as `KEY=value` lines, secrets redacted, or why it cannot be
/// shown. `expected_start_ms` is the start time the row showed (`None` = unknown; then
/// only the ownership rule applies).
pub fn environ_of(pid: u32, expected_start_ms: Option<u64>) -> Result<Vec<String>, String> {
    imp::environ_of(pid, expected_start_ms)
}

/// Lines from a raw NUL-separated `environ`: every `KEY=value`, sorted by key, with
/// secret-looking values replaced by `***`. Pure, so it is tested and fuzzed directly.
#[cfg(target_os = "linux")]
pub fn redact_environ(raw: &[u8]) -> Vec<String> {
    use crate::redact::{is_secret_identifier, looks_secret, redact_value_word};
    let text = String::from_utf8_lossy(raw);
    let mut out: Vec<String> = text
        .split('\0')
        .filter(|kv| !kv.is_empty())
        .map(|kv| {
            // Control characters would break the row (and could drive the terminal).
            let kv: String = kv
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let Some((k, v)) = kv.split_once('=') else {
                return kv;
            };
            if looks_secret(k) || is_secret_identifier(k) {
                return format!("{k}=***");
            }
            let v: Vec<String> = v.split(' ').map(redact_value_word).collect();
            format!("{k}={}", v.join(" "))
        })
        .collect();
    out.sort_by_key(|l| l.split('=').next().unwrap_or("").to_string());
    out
}

#[cfg(target_os = "linux")]
mod imp {
    pub(super) fn environ_of(pid: u32, expected: Option<u64>) -> Result<Vec<String>, String> {
        let gone = || format!("pid {pid} has exited");
        let recycled = || format!("pid {pid} is now a different process — not shown");
        let same = |now: Option<u64>| expected.is_none() || now == expected;
        if !same(crate::proc_signal::start_ms(pid)) {
            return Err(recycled());
        }
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).map_err(|_| gone())?;
        // The REAL uid (first field): who started it, as for ending a process.
        let ruid = status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|u| u.parse::<u32>().ok());
        // SAFETY: geteuid takes no arguments, has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if ruid != Some(me) {
            return Err(
                "not your process — gpuviewer shows only your own processes' environment".into(),
            );
        }
        let raw = std::fs::read(format!("/proc/{pid}/environ"))
            .map_err(|e| format!("environment unreadable: {e}"))?;
        // Read the identity again: the bytes above belong to the row's process only if it
        // still owns the pid now.
        if !same(crate::proc_signal::start_ms(pid)) {
            return Err(recycled());
        }
        Ok(super::redact_environ(&raw))
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    pub(super) fn environ_of(_pid: u32, _expected: Option<u64>) -> Result<Vec<String>, String> {
        Err("the environment view is Linux-only in this build".into())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_redacted_by_name_and_by_shape() {
        let raw = b"PATH=/usr/bin\0HF_TOKEN=hf_abcdefghijklmnopqrstuvwxyz0123\0\
AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI\0DB_PASSWORD=hunter2\0\
NOTE=see ghp_0123456789abcdefghijklmnopqrstuvwxyz here\0\
HOOK=https://hooks.slack.com/services/T0/B0/XYZ\0\
PROXY=http://alice:pw@proxy:3128\0CUDA_VISIBLE_DEVICES=0,1\0\
AZ_CONN=DefaultEndpointsProtocol=https;AccountKey=LEAKAZ1;EndpointSuffix=x\0\
DSN=app:LEAKDSN2@tcp(db:3306)/x\0";
        let lines = redact_environ(raw);
        let text = lines.join("\n");
        for leaked in [
            "hunter2",
            "wJalr",
            "abcdefghijklmnop",
            "0123456789abcdef",
            "XYZ",
            ":pw@",
            // Merge of the redact-module and env-view lanes: values go through the
            // command-line word passes too (inner `key=value`, DSN userinfo).
            "LEAKAZ1",
            "LEAKDSN2",
        ] {
            assert!(!text.contains(leaked), "{leaked} leaked:\n{text}");
        }
        for kept in [
            "PATH=/usr/bin",
            "CUDA_VISIBLE_DEVICES=0,1",
            "HF_TOKEN=***",
            "DB_PASSWORD=***",
            "NOTE=see ghp_***",
            "HOOK=https://hooks.slack.com/***",
            "AccountKey=***;EndpointSuffix=x",
            "DSN=app:***@tcp(db:3306)/x",
        ] {
            assert!(text.contains(kept), "{kept} missing:\n{text}");
        }
        // Sorted by name.
        let keys: Vec<&str> = lines.iter().map(|l| l.split('=').next().unwrap()).collect();
        let mut sorted = keys.clone();
        sorted.sort_unstable();
        assert_eq!(keys, sorted);
    }

    /// `spawn` returns when exec closes the CLOEXEC pipe, which can be before the kernel
    /// has set the new image's environ range: until then the file reads empty.
    fn wait_for_environ(pid: u32) {
        for _ in 0..200 {
            if std::fs::read(format!("/proc/{pid}/environ")).is_ok_and(|b| !b.is_empty()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Own child: shown (with a planted secret redacted); a recycled identity refused.
    #[test]
    fn own_process_is_shown_and_a_recycled_pid_refused() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .env("GPV_TEST_VISIBLE", "yes")
            .env("GPV_TEST_TOKEN", "s3cr3t")
            .spawn()
            .unwrap();
        let pid = child.id();
        wait_for_environ(pid);
        let start = crate::proc_signal::start_ms(pid);
        let lines = environ_of(pid, start).expect("own child");
        assert!(lines.iter().any(|l| l == "GPV_TEST_VISIBLE=yes"));
        assert!(lines.iter().any(|l| l == "GPV_TEST_TOKEN=***"));
        assert!(!lines.iter().any(|l| l.contains("s3cr3t")));
        let err = environ_of(pid, start.map(|s| s + 10_000)).unwrap_err();
        assert!(err.contains("different process"), "{err}");
        let _ = child.kill();
        let _ = child.wait();
        assert!(environ_of(pid, start).is_err(), "reaped: gone");
    }

    /// Another user's process is refused even when readable (a root test run).
    #[test]
    fn another_users_process_is_refused() {
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let foreign = std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .find(|p| {
                std::fs::read_to_string(format!("/proc/{p}/status"))
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .find_map(|l| l.strip_prefix("Uid:"))
                            .and_then(|l| l.split_whitespace().next()?.parse::<u32>().ok())
                    })
                    .is_some_and(|u| u != me)
            });
        if let Some(p) = foreign {
            let err = environ_of(p, None).unwrap_err();
            assert!(err.contains("not your process"), "{err}");
        }
    }

    /// Never panics; nothing that looks like a planted token survives.
    #[test]
    fn fuzz_redact_environ() {
        let mut rng = crate::fuzz::Rng::new(0x0e17_7a11);
        for _ in 0..3_000 {
            let mut raw = rng.bytes(200);
            if rng.chance(3) {
                raw.extend_from_slice(b"\0MY_API_KEY=zzSECRETzz\0");
            }
            let out = redact_environ(&raw);
            assert!(out.iter().all(|l| !l.contains("zzSECRETzz")), "{out:?}");
            assert!(out.iter().all(|l| !l.chars().any(char::is_control)));
        }
    }
}
