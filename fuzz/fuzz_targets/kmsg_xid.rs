//! NVIDIA Xid lines from `/dev/kmsg` (`parse_xid`) and the PCI matching that attributes
//! one to a device.
#![no_main]
use gpuviewer_core::kmsg::{parse_xid, xid_matches_device};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    for line in text.lines() {
        if let Some(x) = parse_xid(line) {
            let _ = xid_matches_device(&x.pci, "0000:01:00.0");
            let _ = xid_matches_device(&x.pci, line);
        }
    }
});
