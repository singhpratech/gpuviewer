//! The tray's re-broadcast handshake (`gpuviewer_ipc::Hello::parse`) — the first line
//! every GUI subscriber reads from the local socket/pipe.
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Some(h) = gpuviewer_ipc::Hello::parse(data) {
        assert_eq!((h.v, h.kind.as_str()), (1, "hello"));
    }
});
