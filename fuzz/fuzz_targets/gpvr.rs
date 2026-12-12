//! A `.gpvr` is made to be shared, so `gpuviewer view` opens files someone else wrote.
//! The input is written as a whole SQLite file and driven through every public read
//! the UIs use (`gpuviewer_fuzz::read_gpvr`). Seed with real exports
//! (`fuzz/seed-corpora.sh`): raw bytes alone rarely get past SQLite's header check.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let dir = gpuviewer_fuzz::scratch();
    let path = dir.join("input.gpvr");
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", path.display()));
    }
    if std::fs::write(&path, data).is_err() {
        return;
    }
    gpuviewer_fuzz::read_gpvr(&path);
});
