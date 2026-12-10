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

// Every function here takes raw CF pointers. Each is `unsafe fn` for ONE shared caller
// contract (the `# Safety` sections), and every unsafe operation inside sits in its own
// `unsafe {}` block with the reason it holds (`#![deny(unsafe_op_in_unsafe_fn)]`).

/// Whether `p` is a non-NULL CF object of `type_id`.
///
/// # Safety
/// `p` is NULL or points to a live CF object (any type).
pub(super) unsafe fn is_type(p: *const c_void, type_id: CFTypeID) -> bool {
    // SAFETY: `p` is non-NULL here and, per the contract, a live CF object;
    // CFGetTypeID only reads its isa/type field.
    !p.is_null() && unsafe { CFGetTypeID(p) } == type_id
}

/// CFStringRef (Get rule) → String; NULL or a non-string → empty (the channel
/// fixture format treats empty fields as legitimate, e.g. unit-less channels).
///
/// # Safety
/// `s` is NULL or a live CF object the caller does not own (Get rule).
pub(super) unsafe fn string(s: CFStringRef) -> String {
    // SAFETY: caller contract — NULL or a live CF object.
    if !unsafe { is_type(s.cast(), CFStringGetTypeID()) } {
        return String::new();
    }
    // SAFETY: `s` is a live CFString (checked above); the Get rule retains it for the
    // wrapper's lifetime and releases on drop, balancing exactly.
    unsafe { CFString::wrap_under_get_rule(s) }.to_string()
}

/// `dict[key]` (Get rule — not owned), NULL when absent or `dict` is not a dict.
///
/// # Safety
/// `dict` is NULL or a live CF object. The returned pointer is borrowed from `dict`
/// and valid only while `dict` is.
pub(super) unsafe fn dict_get(dict: CFDictionaryRef, key: &str) -> *const c_void {
    // SAFETY: caller contract — NULL or a live CF object.
    if !unsafe { is_type(dict.cast(), CFDictionaryGetTypeID()) } {
        return std::ptr::null();
    }
    let k = CFString::new(key);
    // SAFETY: `dict` is a live CFDictionary (checked above) and `k` a live CFString for
    // the duration of the call; the lookup only reads.
    unsafe { CFDictionaryGetValue(dict, k.as_concrete_TypeRef().cast()) }
}

/// The elements of a CFArray (Get rule — not owned); empty when not an array.
///
/// # Safety
/// `arr` is NULL or a live CF object. The returned pointers are borrowed from `arr` and
/// valid only while `arr` is.
pub(super) unsafe fn array_items(arr: *const c_void) -> Vec<*const c_void> {
    // SAFETY: caller contract — NULL or a live CF object.
    if !unsafe { is_type(arr, CFArrayGetTypeID()) } {
        return Vec::new();
    }
    let arr = arr as CFArrayRef;
    // Indexed reads (no buffer the callee fills), so a clamp is memory-safe here.
    // SAFETY: `arr` is a live CFArray (checked above).
    let n = unsafe { CFArrayGetCount(arr) }.clamp(0, super::parse::MAX_CF_ITEMS as isize);
    (0..n)
        // SAFETY: `arr` is a live CFArray and `0 <= i < n <= CFArrayGetCount(arr)`.
        .map(|i| unsafe { CFArrayGetValueAtIndex(arr, i) })
        .filter(|p| !p.is_null())
        .collect()
}

/// Every `string → number` entry of a CFDictionary, as f64. Integer CFNumbers are
/// read as i64 first (exact for byte counts below 2^53 once widened), float ones as
/// f64; non-string keys and non-number values (nested dicts, data, bools) are
/// skipped — the parse layer's key set is an open, exact-match one.
///
/// # Safety
/// `dict` is NULL or a live CF object.
pub(super) unsafe fn number_pairs(dict: CFDictionaryRef) -> Option<Vec<(String, f64)>> {
    // SAFETY: caller contract — NULL or a live CF object.
    if !unsafe { is_type(dict.cast(), CFDictionaryGetTypeID()) } {
        return None;
    }
    // Buffers sized from the dictionary's real count — CFDictionaryGetKeysAndValues
    // fills exactly that many slots — and a dictionary above the bound is refused
    // outright (see `parse::cf_copy_len`), never copied into clamped buffers.
    // SAFETY: `dict` is a live CFDictionary (checked above).
    let n = super::parse::cf_copy_len(unsafe { CFDictionaryGetCount(dict) })?;
    let mut keys = vec![std::ptr::null(); n];
    let mut vals = vec![std::ptr::null(); n];
    if n > 0 {
        // SAFETY: both buffers hold exactly `n` = CFDictionaryGetCount(dict) slots, the
        // number the call writes; `dict` is live and not mutated concurrently (it is a
        // private copy from IORegistryEntryCreateCFProperties / a test literal).
        unsafe { CFDictionaryGetKeysAndValues(dict, keys.as_mut_ptr(), vals.as_mut_ptr()) };
    }
    let mut out = Vec::with_capacity(n);
    for (k, v) in keys.into_iter().zip(vals) {
        // SAFETY: `k`/`v` were just read out of the live `dict` (borrowed, Get rule).
        let typed = unsafe { is_type(k, CFStringGetTypeID()) && is_type(v, CFNumberGetTypeID()) };
        if !typed {
            continue;
        }
        // SAFETY: `k` is a live CFString owned by `dict` (checked above).
        let key = unsafe { string(k as CFStringRef) };
        // SAFETY: `v` is a live CFNumber (checked above); the Get rule retains it for the
        // wrapper's lifetime and releases on drop.
        let num = unsafe { CFNumber::wrap_under_get_rule(v as CFNumberRef) };
        // SAFETY: `v` is a live CFNumber (checked above); the call only reads its type.
        let is_float = unsafe { CFNumberIsFloatType(v as CFNumberRef) } != 0;
        let val = if is_float {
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
