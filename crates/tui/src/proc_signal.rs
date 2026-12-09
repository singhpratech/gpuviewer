//! `K` on a selected live process: end it — after a confirm step, and only when it is
//! YOURS and still the same process the row showed.
//!
//! The guards, in order, each refusing with a plain reason rather than trying anyway:
//! - pid 0/1 and gpuviewer itself are never signalled;
//! - the pid must still exist (`Gone` otherwise);
//! - when the row knew the process's start time, the pid's CURRENT start time must match
//!   it — a pid recycled between the keypress and the confirm is a different process
//!   (`Recycled`), and signalling it would end something the user never chose;
//! - the target's real uid must equal our effective uid (`NotOwned`) — gpuviewer never
//!   leans on root or CAP_KILL to end another user's job, even when it has them.
//!
//! Linux only: the guards read `/proc`. Elsewhere the action reports `Unsupported`
//! instead of signalling unguarded.

/// Which signal the confirm step chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sig {
    /// SIGTERM — ask the process to exit (it may clean up, or ignore it).
    Term,
    /// SIGKILL — the kernel ends it; no cleanup.
    Kill,
}

impl Sig {
    pub fn name(self) -> &'static str {
        match self {
            Sig::Term => "SIGTERM",
            Sig::Kill => "SIGKILL",
        }
    }
}

/// What happened, phrased for the footer notice.
// Every variant but Unsupported is built only by the Linux signal path.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    Gone,
    Recycled,
    NotOwned,
    Protected,
    Failed(String),
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Unsupported,
}

impl Outcome {
    pub fn notice(&self, sig: Sig, pid: u32, name: &str) -> String {
        match self {
            Outcome::Sent => format!("sent {} to {name} (pid {pid})", sig.name()),
            Outcome::Gone => format!("pid {pid} already exited — nothing sent"),
            Outcome::Recycled => {
                format!("pid {pid} is now a different process — nothing sent")
            }
            Outcome::NotOwned => {
                format!("{name} (pid {pid}) is not your process — nothing sent")
            }
            Outcome::Protected => format!("pid {pid} is never signalled from here"),
            Outcome::Failed(e) => format!("{} to pid {pid} failed: {e}", sig.name()),
            Outcome::Unsupported => {
                "ending processes is Linux-only in this build — nothing sent".into()
            }
        }
    }
}

/// Send `sig` to `pid` if every guard in the module doc passes. `expected_start_ms` is
/// the start time the row showed (`None` = the row never knew it; then only the
/// existence and ownership guards apply).
pub fn send(pid: u32, expected_start_ms: Option<u64>, sig: Sig) -> Outcome {
    if pid <= 1 || pid == std::process::id() {
        return Outcome::Protected;
    }
    imp::send(pid, expected_start_ms, sig)
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{Outcome, Sig};
    use gpuviewer_core::proc_meta;

    pub(super) fn send(pid: u32, expected_start_ms: Option<u64>, sig: Sig) -> Outcome {
        let dir = format!("/proc/{pid}");
        let (Ok(stat), Ok(status)) = (
            std::fs::read_to_string(format!("{dir}/stat")),
            std::fs::read_to_string(format!("{dir}/status")),
        ) else {
            return Outcome::Gone;
        };
        if let Some(want) = expected_start_ms {
            let now = proc_meta::parse_stat_starttime(&stat).and_then(|t| {
                let btime = std::fs::read_to_string("/proc/stat")
                    .ok()
                    .as_deref()
                    .and_then(proc_meta::parse_btime)?;
                proc_meta::start_ms_from(t, btime, proc_meta::clk_tck()?)
            });
            // Unknown now but known then is NOT a match: refuse rather than guess.
            if now != Some(want) {
                return Outcome::Recycled;
            }
        }
        let real_uid = status
            .lines()
            .find_map(|l| l.strip_prefix("Uid:"))
            .and_then(|l| l.split_whitespace().next())
            .and_then(|u| u.parse::<u32>().ok());
        // SAFETY: geteuid takes no arguments, has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if real_uid != Some(me) {
            return Outcome::NotOwned;
        }
        let signo = match sig {
            Sig::Term => libc::SIGTERM,
            Sig::Kill => libc::SIGKILL,
        };
        let Ok(raw) = libc::pid_t::try_from(pid) else {
            return Outcome::Protected;
        };
        // SAFETY: kill takes two plain integers and no pointers; `raw` > 1 (checked by
        // the caller), so it can never address a process group or every process.
        let rc = unsafe { libc::kill(raw, signo) };
        if rc == 0 {
            Outcome::Sent
        } else {
            let e = std::io::Error::last_os_error();
            match e.raw_os_error() {
                Some(libc::ESRCH) => Outcome::Gone,
                _ => Outcome::Failed(e.to_string()),
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::{Outcome, Sig};

    pub(super) fn send(_pid: u32, _expected: Option<u64>, _sig: Sig) -> Outcome {
        Outcome::Unsupported
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn start_ms_of(pid: u32) -> Option<u64> {
        gpuviewer_core::proc_meta::ProcIdentity::new().lookup(pid).1
    }

    #[test]
    fn protected_pids_are_never_signalled() {
        assert_eq!(send(0, None, Sig::Term), Outcome::Protected);
        assert_eq!(send(1, None, Sig::Kill), Outcome::Protected);
        assert_eq!(
            send(std::process::id(), None, Sig::Kill),
            Outcome::Protected
        );
    }

    /// A recycled pid (start time no longer matches the row) is refused and the process
    /// survives; the matching identity is signalled and dies of exactly that signal.
    #[test]
    fn signals_only_the_same_owned_process() {
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .expect("spawn sleep");
        let pid = child.id();
        let start = start_ms_of(pid).expect("our own child's start time is readable");
        assert_eq!(
            send(pid, Some(start + 10_000), Sig::Term),
            Outcome::Recycled
        );
        assert!(
            child.try_wait().unwrap().is_none(),
            "refused means untouched"
        );
        assert_eq!(send(pid, Some(start), Sig::Term), Outcome::Sent);
        let st = child.wait().unwrap();
        assert_eq!(st.signal(), Some(libc::SIGTERM));
        // Reaped: the pid is gone now.
        assert_eq!(send(pid, None, Sig::Term), Outcome::Gone);
    }

    /// Another user's process is refused even when the kernel would allow the signal
    /// (a root test run): ownership is gpuviewer's own rule, not the kernel's.
    #[test]
    fn another_users_process_is_refused() {
        // Any live pid owned by someone else; init's children usually include one. If
        // the host has none visible (a container), there is nothing to assert.
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let foreign = std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse::<u32>().ok())
            .filter(|&p| p > 1)
            .find(|p| {
                std::fs::read_to_string(format!("/proc/{p}/status"))
                    .ok()
                    .and_then(|s| {
                        s.lines()
                            .find_map(|l| l.strip_prefix("Uid:"))?
                            .split_whitespace()
                            .next()?
                            .parse::<u32>()
                            .ok()
                    })
                    .is_some_and(|u| u != me)
            });
        if let Some(p) = foreign {
            assert_eq!(send(p, None, Sig::Term), Outcome::NotOwned);
        }
    }
}
