//! Ending a process the user picked (the TUI's `K`, the GUI's process actions).
//!
//! STUB: the real module (guards, pidfd on Linux) is written in the tui-ux lane; this
//! placeholder only fixes the API the GUI is written against —
//! [`send`]`(pid, expected_start_ms, sig) -> `[`Outcome`] — and never signals anything.
//! The integrating merge replaces this file with the real one.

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

/// What happened, phrased for a notice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    Gone,
    Recycled,
    NotOwned,
    Protected,
    Failed(String),
    Unsupported,
}

impl Outcome {
    pub fn notice(&self, sig: Sig, pid: u32, name: &str) -> String {
        match self {
            Outcome::Sent => format!("sent {} to {name} (pid {pid})", sig.name()),
            Outcome::Gone => format!("pid {pid} already exited — nothing sent"),
            Outcome::Recycled => format!("pid {pid} is now a different process — nothing sent"),
            Outcome::NotOwned => format!("{name} (pid {pid}) is not your process — nothing sent"),
            Outcome::Protected => format!("pid {pid} is never signalled from here"),
            Outcome::Failed(e) => format!("{} to pid {pid} failed: {e}", sig.name()),
            Outcome::Unsupported => {
                "ending processes is not available in this build — nothing sent".into()
            }
        }
    }
}

/// Send `sig` to `pid` if every guard passes. `expected_start_ms` is the start time the
/// row showed (`None` = the row never knew it). The stub refuses everything.
pub fn send(pid: u32, _expected_start_ms: Option<u64>, _sig: Sig) -> Outcome {
    if pid <= 1 || pid == std::process::id() {
        return Outcome::Protected;
    }
    Outcome::Unsupported
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stub_never_signals() {
        assert_eq!(send(1, None, Sig::Kill), Outcome::Protected);
        assert_eq!(
            send(std::process::id(), None, Sig::Kill),
            Outcome::Protected
        );
        assert_eq!(send(u32::MAX, Some(1), Sig::Term), Outcome::Unsupported);
    }
}
