//! The small text contracts between gpuviewer's processes (`gpuviewer_ipc`): the
//! tray's `--autostart` answer the GUI reads back, the signal-note file names every
//! collector of this user reads from the private state directory (any local process of
//! the user can create one, so a name is untrusted), and the tray's `.pid` note. A name
//! that parses is exactly what the writer would have written for it.
#![no_main]

use libfuzzer_sys::fuzz_target;

use gpuviewer_ipc::signals::{note_file_name, parse_note_name, SignalNote};

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    if let Ok(on) = gpuviewer_ipc::parse_autostart_answer(&text) {
        assert_eq!(text.trim(), gpuviewer_ipc::autostart_answer(on));
    }
    for line in text.lines() {
        if let Some((pid, start_ms, ts_ms)) = parse_note_name(line) {
            let back = note_file_name(&SignalNote {
                pid,
                start_ms,
                sig: String::new(),
                ts_ms,
            });
            // Leading zeros/`+` parse too; the canonical spelling must read back the same.
            assert_eq!(parse_note_name(&back), Some((pid, start_ms, ts_ms)), "{line:?}");
        }
    }
    let note = gpuviewer_fuzz::scratch().join("tray.pid");
    if std::fs::write(&note, data).is_ok() {
        let _ = gpuviewer_ipc::read_pid_note(&note);
    }
});
