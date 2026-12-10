use std::ffi::{c_char, CStr, CString};

use core_foundation::base::{kCFAllocatorDefault, CFAllocatorRef, CFType, CFTypeRef, TCFType};
use core_foundation::data::{CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef};
use core_foundation::dictionary::{CFDictionaryRef, CFMutableDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};

use super::cf;

/// `io_object_t` is a `mach_port_t` (u32 on every Apple target).
type IoObject = u32;
/// `kIOMainPortDefault` (née `kIOMasterPortDefault`) is `MACH_PORT_NULL`.
const MAIN_PORT_DEFAULT: u32 = 0;
const KERN_SUCCESS: i32 = 0;
/// No machine has anywhere near this many entries of one class; a broken iterator
/// must not spin forever.
const MAX_ENTRIES: usize = 4096;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOServiceMatching(name: *const c_char) -> CFMutableDictionaryRef;
    fn IOServiceGetMatchingServices(
        main_port: u32,
        matching: CFDictionaryRef,
        existing: *mut IoObject,
    ) -> i32;
    fn IOIteratorNext(iterator: IoObject) -> IoObject;
    fn IOObjectRelease(object: IoObject) -> i32;
    /// `name` is an `io_name_t` (`char[128]`).
    fn IORegistryEntryGetName(entry: IoObject, name: *mut c_char) -> i32;
    fn IORegistryEntryCreateCFProperty(
        entry: IoObject,
        key: CFStringRef,
        allocator: CFAllocatorRef,
        options: u32,
    ) -> CFTypeRef;
}

/// An owned registry entry; released on drop.
pub(super) struct Entry(IoObject);

impl Drop for Entry {
    fn drop(&mut self) {
        // SAFETY: we own exactly one reference (from IOIteratorNext).
        unsafe {
            IOObjectRelease(self.0);
        }
    }
}

impl Entry {
    fn name(&self) -> Option<String> {
        let mut buf = [0 as c_char; 128];
        // SAFETY: io_name_t is char[128]; IOKit NUL-terminates within it.
        unsafe {
            if IORegistryEntryGetName(self.0, buf.as_mut_ptr()) != KERN_SUCCESS {
                return None;
            }
            buf[127] = 0;
            Some(CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned())
        }
    }

    /// One property (Create rule — owned by the returned CFType, released on drop).
    fn property(&self, key: &str) -> Option<CFType> {
        let k = CFString::new(key);
        // SAFETY: valid entry + CFString; result is NULL or an owned CF object.
        let p = unsafe {
            IORegistryEntryCreateCFProperty(self.0, k.as_concrete_TypeRef(), kCFAllocatorDefault, 0)
        };
        // SAFETY: non-NULL Create-rule reference; CFType takes ownership.
        (!p.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(p) })
    }

    /// The raw `PerformanceStatistics` number pairs; `None` when the property is
    /// absent or not a dictionary (the caller then re-matches later).
    pub(super) fn perf_stat_pairs(&self) -> Option<Vec<(String, f64)>> {
        let dict = self.property("PerformanceStatistics")?;
        // SAFETY: `dict` is alive for the call; number_pairs type-checks it.
        unsafe { cf::number_pairs(dict.as_CFTypeRef() as CFDictionaryRef) }
    }
}

/// Every registry entry matching an IOService class; empty on any failure.
fn matching(class: &str) -> Vec<Entry> {
    let Ok(c) = CString::new(class) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // SAFETY: documented IOKit sequence. IOServiceGetMatchingServices consumes one
    // reference to `dict` whatever it returns, so it is never released here.
    unsafe {
        let dict = IOServiceMatching(c.as_ptr());
        if dict.is_null() {
            return out;
        }
        let mut iter: IoObject = 0;
        if IOServiceGetMatchingServices(MAIN_PORT_DEFAULT, dict as CFDictionaryRef, &mut iter)
            != KERN_SUCCESS
            || iter == 0
        {
            return out;
        }
        while out.len() < MAX_ENTRIES {
            let e = IOIteratorNext(iter);
            if e == 0 {
                break;
            }
            out.push(Entry(e));
        }
        IOObjectRelease(iter);
    }
    out
}

/// The first IOAccelerator entry that publishes a `PerformanceStatistics` dict
/// (AGXAccelerator on Apple Silicon; AppleParavirtDevice on the CI guest). Apple
/// Silicon has one GPU, so "first with stats" is the device — no index guessing.
pub(super) fn find_accelerator() -> Option<Entry> {
    matching("IOAccelerator")
        .into_iter()
        .find(|e| e.perf_stat_pairs().is_some())
}

/// The GPU DVFS table from the `pmgr` AppleARMIODevice's `voltage-states9` blob,
/// decoded by [`super::parse::parse_voltage_states`]. Empty when any step is missing
/// (paravirt guest, Intel Mac, renamed property) — the clock then stays `None`.
pub(super) fn gpu_dvfs_mhz() -> Vec<u32> {
    gpu_dvfs_raw()
        .map(|bytes| super::parse::parse_voltage_states(&bytes))
        .unwrap_or_default()
}

/// The raw `voltage-states9` bytes [`gpu_dvfs_mhz`] decodes — also what `doctor
/// --capture` writes as the DVFS fixture. `None` when any step is missing.
pub(super) fn gpu_dvfs_raw() -> Option<Vec<u8>> {
    let pmgr = matching("AppleARMIODevice")
        .into_iter()
        .find(|e| e.name().as_deref() == Some("pmgr"))?;
    let data = pmgr.property("voltage-states9")?;
    let p = data.as_CFTypeRef();
    // SAFETY: type-checked as CFData before reading; the byte pointer is valid for
    // `len` bytes while `data` is alive, and we copy out before it drops.
    unsafe {
        if !cf::is_type(p, CFDataGetTypeID()) {
            return None;
        }
        let d = p as CFDataRef;
        let len = CFDataGetLength(d);
        let ptr = CFDataGetBytePtr(d);
        if ptr.is_null() || !(1..=65_536).contains(&len) {
            return None;
        }
        Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
    }
}
