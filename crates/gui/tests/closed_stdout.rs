//! The real binary printing into a reader that already went away
//! (`gpuviewer-gui --version | true`, `--help | head -1`): it ends quietly with exit 0,
//! like gpuviewer and gpuviewer-tray. `println!` panicked there (exit 101, "failed
//! printing to stdout: Broken pipe"). Every OS: an anonymous pipe whose read end is
//! closed before the child starts fails the write with EPIPE (unix) / ERROR_NO_DATA
//! (Windows) — both `ErrorKind::BrokenPipe`.

use std::process::Command;

fn run_into_closed_stdout(arg: &str) -> std::process::Output {
    let (reader, writer) = std::io::pipe().expect("a pipe");
    drop(reader);
    let scratch = std::env::temp_dir().join(format!(
        "gpuviewer-gui-closed-stdout-{}-{}",
        std::process::id(),
        arg.trim_start_matches('-')
    ));
    std::fs::create_dir_all(&scratch).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_gpuviewer-gui"))
        .arg(arg)
        .stdout(writer)
        .stderr(std::process::Stdio::piped())
        // Hermetic: --help/--version read nothing, but never let a regression touch
        // the user's dirs.
        .env("HOME", &scratch)
        .env("XDG_DATA_HOME", &scratch)
        .env("XDG_CONFIG_HOME", &scratch)
        .env("XDG_RUNTIME_DIR", &scratch)
        .env("APPDATA", &scratch)
        .env("LOCALAPPDATA", &scratch)
        .output()
        .expect("run gpuviewer-gui");
    let _ = std::fs::remove_dir_all(&scratch);
    out
}

fn assert_quiet_exit_0(arg: &str) {
    let out = run_into_closed_stdout(arg);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "{arg} into a closed pipe: {err}"
    );
    assert!(!err.contains("panicked"), "{arg}: {err}");
}

#[test]
fn help_into_a_closed_reader_exits_0() {
    assert_quiet_exit_0("--help");
}

#[test]
fn version_into_a_closed_reader_exits_0() {
    assert_quiet_exit_0("--version");
}
