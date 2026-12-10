use std::ffi::c_void;

use core_foundation::array::{
    CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFArrayRef,
};
use core_foundation::base::{CFGetTypeID, CFTypeID, TCFType};
use core_foundation::dictionary::{
    CFDictionaryGetCount, CFDictionaryGetKeysAndValues, CFDictionaryGetTypeID,
    CFDictionaryGetValue, CFDictionaryRef,
};
use core_foundation::number::{CFNumber, CFNumberGetTypeID, CFNumberIsFloatType, CFNumberRef};
use core_foundation::string::{CFString, CFStringGetTypeID, CFStringRef};

/// SAFETY (all fns): callers pass either NULL or a live CF object pointer.
pub(super) unsafe fn is_type(p: *const c_void, type_id: CFTypeID) -> bool {
    !p.is_null() && CFGetTypeID(p) == type_id
}

/// CFStringRef (Get rule) → String; NULL or a non-string → empty (the channel
/// fixture format treats empty fields as legitimate, e.g. unit-less channels).
pub(super) unsafe fn string(s: CFStringRef) -> String {
    if !is_type(s.cast(), CFStringGetTypeID()) {
        return String::new();
    }
    CFString::wrap_under_get_rule(s).to_string()
}

/// `dict[key]` (Get rule — not owned), NULL when absent or `dict` is not a dict.
pub(super) unsafe fn dict_get(dict: CFDictionaryRef, key: &str) -> *const c_void {
    if !is_type(dict.cast(), CFDictionaryGetTypeID()) {
        return std::ptr::null();
    }
    let k = CFString::new(key);
    CFDictionaryGetValue(dict, k.as_concrete_TypeRef().cast())
}

/// The elements of a CFArray (Get rule — not owned); empty when not an array.
pub(super) unsafe fn array_items(arr: *const c_void) -> Vec<*const c_void> {
    if !is_type(arr, CFArrayGetTypeID()) {
        return Vec::new();
    }
    let arr = arr as CFArrayRef;
    // Indexed reads (no buffer the callee fills), so a clamp is memory-safe here.
    let n = CFArrayGetCount(arr).clamp(0, super::parse::MAX_CF_ITEMS as isize);
    (0..n)
        .map(|i| CFArrayGetValueAtIndex(arr, i))
        .filter(|p| !p.is_null())
        .collect()
}

/// Every `string → number` entry of a CFDictionary, as f64. Integer CFNumbers are
/// read as i64 first (exact for byte counts below 2^53 once widened), float ones as
/// f64; non-string keys and non-number values (nested dicts, data, bools) are
/// skipped — the parse layer's key set is an open, exact-match one.
pub(super) unsafe fn number_pairs(dict: CFDictionaryRef) -> Option<Vec<(String, f64)>> {
    if !is_type(dict.cast(), CFDictionaryGetTypeID()) {
        return None;
    }
    // Buffers sized from the dictionary's real count — CFDictionaryGetKeysAndValues
    // fills exactly that many slots — and a dictionary above the bound is refused
    // outright (see `parse::cf_copy_len`), never copied into clamped buffers.
    let n = super::parse::cf_copy_len(CFDictionaryGetCount(dict))?;
    let mut keys = vec![std::ptr::null(); n];
    let mut vals = vec![std::ptr::null(); n];
    if n > 0 {
        CFDictionaryGetKeysAndValues(dict, keys.as_mut_ptr(), vals.as_mut_ptr());
    }
    let mut out = Vec::with_capacity(n);
    for (k, v) in keys.into_iter().zip(vals) {
        if !is_type(k, CFStringGetTypeID()) || !is_type(v, CFNumberGetTypeID()) {
            continue;
        }
        let key = string(k as CFStringRef);
        let num = CFNumber::wrap_under_get_rule(v as CFNumberRef);
        let val = if CFNumberIsFloatType(v as CFNumberRef) != 0 {
            num.to_f64()
        } else {
            num.to_i64().map(|i| i as f64)
        };
        if let Some(val) = val {
            out.push((key, val));
        }
    }
    Some(out)
}
