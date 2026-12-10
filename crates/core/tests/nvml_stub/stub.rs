//! Stub `libnvidia-ml.so.1` for the loader-plumbing test (`tests/nvml_stub_loader.rs`).
//!
//! NOT a cargo target: this file is compiled at test time by the test itself
//! (`rustc --crate-type cdylib`, no dependencies) into `CARGO_TARGET_TMPDIR`, so plain
//! `cargo test` on the GPU-less Linux CI leg builds and exercises it with no extra
//! workflow step and no new deps.
//!
//! It deliberately exports only a SUBSET of NVML so the test can pin both degradation
//! modes the nvidia backend relies on (CLAUDE.md domain rules):
//! - an exported symbol returning `NVML_ERROR_NOT_SUPPORTED` (`nvmlDeviceGetFanSpeed_v2`)
//!   → the per-metric NOT_SUPPORTED-is-normal path;
//! - a MISSING symbol (`nvmlDeviceGetTemperature`, `nvmlDeviceGetMemoryInfo_v2` — the
//!   latter is the documented pre-R510 driver floor) → `FailedToLoadSymbol`, which the
//!   backend's `opt()` must map to `None`, never a failure.
//! - value pass-through for the 0.3 metrics (`nvmlDeviceGetTotalEnergyConsumption`,
//!   `nvmlDeviceGetPerformanceState`) and a per-FIELD NOT_SUPPORTED inside a successful
//!   `nvmlDeviceGetFieldValues` batch (the GeForce memory-temperature outcome).
//!
//! `nvmlShutdown` is load-bearing: nvml-wrapper's `Drop for Nvml` calls it through a
//! generated binding that panics if the symbol is absent.

use core::ffi::{c_char, c_uint, c_void};

const NVML_SUCCESS: c_uint = 0;
const NVML_ERROR_INVALID_ARGUMENT: c_uint = 2;
const NVML_ERROR_NOT_SUPPORTED: c_uint = 3;

/// Backing storage for the one fake device handle — any stable non-null pointer; the
/// stub never dereferences handles it hands out.
static DEVICE_HANDLE_ANCHOR: u8 = 0;

/// NUL-terminated copy of `s` into a caller buffer of `len` bytes (NVML string ABI).
///
/// # Safety
/// `buf` must point to at least `len` writable bytes.
unsafe fn write_c_string(s: &str, buf: *mut c_char, len: c_uint) -> c_uint {
    if buf.is_null() || len == 0 {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    let n = s.len().min(len as usize - 1);
    for (i, b) in s.as_bytes()[..n].iter().enumerate() {
        unsafe { *buf.add(i) = *b as c_char };
    }
    unsafe { *buf.add(n) = 0 };
    NVML_SUCCESS
}

#[no_mangle]
pub extern "C" fn nvmlInit_v2() -> c_uint {
    NVML_SUCCESS
}

#[no_mangle]
pub extern "C" fn nvmlShutdown() -> c_uint {
    NVML_SUCCESS
}

/// # Safety
/// `count` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetCount_v2(count: *mut c_uint) -> c_uint {
    if count.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe { *count = 1 };
    NVML_SUCCESS
}

/// # Safety
/// `device` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetHandleByIndex_v2(
    index: c_uint,
    device: *mut *mut c_void,
) -> c_uint {
    if device.is_null() || index != 0 {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe { *device = &DEVICE_HANDLE_ANCHOR as *const u8 as *mut c_void };
    NVML_SUCCESS
}

/// # Safety
/// `buf` must point to at least `len` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn nvmlSystemGetDriverVersion(buf: *mut c_char, len: c_uint) -> c_uint {
    unsafe { write_c_string("999.99-gpv-stub", buf, len) }
}

/// # Safety
/// `buf` must point to at least `len` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetName(
    _device: *mut c_void,
    buf: *mut c_char,
    len: c_uint,
) -> c_uint {
    unsafe { write_c_string("GPV-STUB", buf, len) }
}

/// The board's fan count: 0 (a laptop part) — the backend must record the observed
/// `no_fan` cause and skip both fan reads.
///
/// # Safety
/// `count` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetNumFans(_device: *mut c_void, count: *mut c_uint) -> c_uint {
    if count.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    // SAFETY: checked non-null above; the caller passes a valid out-pointer.
    unsafe { *count = 0 };
    NVML_SUCCESS
}

/// Exported but unsupported: the per-metric NOT_SUPPORTED-is-normal path.
#[no_mangle]
pub extern "C" fn nvmlDeviceGetFanSpeed_v2(
    _device: *mut c_void,
    _fan: c_uint,
    _speed: *mut c_uint,
) -> c_uint {
    NVML_ERROR_NOT_SUPPORTED
}

/// The cumulative energy counter (mJ) the backend's `energy_mj` must pass through.
pub const STUB_ENERGY_MJ: u64 = 123_456_789;

/// # Safety
/// `energy` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetTotalEnergyConsumption(
    _device: *mut c_void,
    energy: *mut u64,
) -> c_uint {
    if energy.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe { *energy = STUB_ENERGY_MJ };
    NVML_SUCCESS
}

/// # Safety
/// `pstate` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetPerformanceState(
    _device: *mut c_void,
    pstate: *mut c_uint,
) -> c_uint {
    if pstate.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe { *pstate = 2 }; // NVML_PSTATE_2
    NVML_SUCCESS
}

/// `nvmlFieldValue_t`, laid out as nvml.h declares it (40 bytes on LP64).
#[repr(C)]
pub struct FieldValue {
    pub field_id: c_uint,
    pub scope_id: c_uint,
    pub timestamp: i64,
    pub latency_usec: i64,
    pub value_type: c_uint,
    pub nvml_return: c_uint,
    pub value: u64,
}

/// The batch call succeeds while every requested field answers NOT_SUPPORTED — the
/// per-FIELD outcome consumer GeForce boards give for `NVML_FI_DEV_MEMORY_TEMP`.
///
/// # Safety
/// `values` must point to `count` writable `nvmlFieldValue_t`s, or be null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetFieldValues(
    _device: *mut c_void,
    count: i32,
    values: *mut FieldValue,
) -> c_uint {
    if values.is_null() || count <= 0 {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    for i in 0..count as usize {
        unsafe { (*values.add(i)).nvml_return = NVML_ERROR_NOT_SUPPORTED };
    }
    NVML_SUCCESS
}

// ---- 0.3.0 metrics ----

/// Row remapping (Ampere+ datacenter) — a call nvml-wrapper 0.12 does not wrap: the
/// backend reaches it through the wrapper's own symbol table, and this proves the raw
/// call's argument order (correctable, uncorrectable, pending, failure).
///
/// # Safety
/// The four out-pointers must be valid or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetRemappedRows(
    _device: *mut c_void,
    corr: *mut c_uint,
    unc: *mut c_uint,
    pending: *mut c_uint,
    failure: *mut c_uint,
) -> c_uint {
    if corr.is_null() || unc.is_null() || pending.is_null() || failure.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe {
        *corr = 3;
        *unc = 1;
        *pending = 1;
        *failure = 0;
    }
    NVML_SUCCESS
}

/// A datacenter-style ECC counter: uncorrected (type 1) = 0, corrected (type 0) = 7 —
/// distinct so a swapped error type shows. Row remapping is only reported beside it.
///
/// Not exported under `--cfg geforce` (a consumer board without ECC).
///
/// # Safety
/// `count` must be a valid pointer or null.
#[cfg(not(geforce))]
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetTotalEccErrors(
    _device: *mut c_void,
    error_type: c_uint,
    _counter_type: c_uint,
    count: *mut u64,
) -> c_uint {
    if count.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe { *count = if error_type == 0 { 7 } else { 0 } };
    NVML_SUCCESS
}

/// `nvmlBAR1Memory_t`: total, free, used — in that order.
#[repr(C)]
pub struct Bar1Memory {
    pub total: u64,
    pub free: u64,
    pub used: u64,
}

/// # Safety
/// `mem` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetBAR1MemoryInfo(
    _device: *mut c_void,
    mem: *mut Bar1Memory,
) -> c_uint {
    if mem.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe {
        *mem = Bar1Memory {
            total: 256 << 20,
            free: 214 << 20,
            used: 42 << 20,
        };
    }
    NVML_SUCCESS
}

/// Per-domain clocks: GRAPHICS 0 → 1500, SM 1 → 1495, MEM 2 → 9001, VIDEO 3 → 1305 —
/// distinct so a swapped domain shows.
///
/// # Safety
/// `clock` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetClockInfo(
    _device: *mut c_void,
    kind: c_uint,
    clock: *mut c_uint,
) -> c_uint {
    if clock.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    let mhz = match kind {
        0 => 1500,
        1 => 1495,
        2 => 9001,
        3 => 1305,
        _ => return NVML_ERROR_INVALID_ARGUMENT,
    };
    unsafe { *clock = mhz };
    NVML_SUCCESS
}

/// A GeForce-class board: no MIG.
#[no_mangle]
pub extern "C" fn nvmlDeviceGetMigMode(
    _device: *mut c_void,
    _current: *mut c_uint,
    _pending: *mut c_uint,
) -> c_uint {
    NVML_ERROR_NOT_SUPPORTED
}

const NVML_ERROR_INSUFFICIENT_SIZE: c_uint = 7;
/// The one process the stub reports.
const STUB_PID: c_uint = 4242;

/// `nvmlProcessInfo_t` (the _v3 list's element: pid, used memory, GI/CI ids).
#[repr(C)]
pub struct ProcessInfo {
    pid: c_uint,
    used_gpu_memory: u64,
    gpu_instance_id: c_uint,
    compute_instance_id: c_uint,
}

/// `nvmlProcessUtilizationSample_t`.
#[repr(C)]
pub struct ProcessUtilizationSample {
    pid: c_uint,
    time_stamp: u64,
    sm_util: c_uint,
    mem_util: c_uint,
    enc_util: c_uint,
    dec_util: c_uint,
}

/// One compute process, 512 MiB — the NVML count-then-fill protocol (a short buffer is
/// INSUFFICIENT_SIZE with the needed count).
///
/// # Safety
/// `count` must be valid; `infos` null or valid for `*count` elements.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetComputeRunningProcesses_v3(
    _device: *mut c_void,
    count: *mut c_uint,
    infos: *mut ProcessInfo,
) -> c_uint {
    if count.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    if infos.is_null() || unsafe { *count } < 1 {
        unsafe { *count = 1 };
        return NVML_ERROR_INSUFFICIENT_SIZE;
    }
    unsafe {
        *infos = ProcessInfo {
            pid: STUB_PID,
            used_gpu_memory: 512 << 20,
            gpu_instance_id: u32::MAX,
            compute_instance_id: u32::MAX,
        };
        *count = 1;
    }
    NVML_SUCCESS
}

/// One utilization sample for that process: SM 61%, MEMORY (bandwidth) 37%, encoder
/// 4%, decoder 2% — four distinct values, so a field read from the wrong slot shows.
///
/// # Safety
/// `count` must be valid; `samples` null or valid for `*count` elements.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetProcessUtilization(
    _device: *mut c_void,
    samples: *mut ProcessUtilizationSample,
    count: *mut c_uint,
    _last_seen: u64,
) -> c_uint {
    if count.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    if samples.is_null() || unsafe { *count } < 1 {
        unsafe { *count = 1 };
        return NVML_ERROR_INSUFFICIENT_SIZE;
    }
    unsafe {
        *samples = ProcessUtilizationSample {
            pid: STUB_PID,
            time_stamp: 1_000_000,
            sm_util: 61,
            mem_util: 37,
            enc_util: 4,
            dec_util: 2,
        };
        *count = 1;
    }
    NVML_SUCCESS
}

// Deliberately NOT exported (do not add without updating the loader test's
// FailedToLoadSymbol assertions): nvmlDeviceGetTemperature, nvmlDeviceGetMemoryInfo_v2,
// nvmlDeviceGetUtilizationRates, nvmlDeviceGetFanSpeedRPM, nvmlDeviceGetPciInfo_v3,
// nvmlDeviceGetPcieThroughput, nvmlDeviceGetNvLinkState, and everything else.
