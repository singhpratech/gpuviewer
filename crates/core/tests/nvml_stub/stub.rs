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
    // `--cfg partly_faulted`: a second board that will not open (see the handle below).
    unsafe { *count = if cfg!(partly_faulted) { 2 } else { 1 } };
    NVML_SUCCESS
}

/// What the real faulted RTX 4090 Laptop answered (2026-12-10, after an NVRM RPC
/// failure in the kernel log): NVML_ERROR_UNKNOWN for the handle of a counted board.
const NVML_ERROR_UNKNOWN: c_uint = 999;

/// `--cfg faulted`: the counted board's handle fails with 999 "Unknown Error".
/// `--cfg partly_faulted`: index 0 opens, index 1 fails the same way.
///
/// # Safety
/// `device` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetHandleByIndex_v2(
    index: c_uint,
    device: *mut *mut c_void,
) -> c_uint {
    if cfg!(faulted) || (cfg!(partly_faulted) && index == 1) {
        return NVML_ERROR_UNKNOWN;
    }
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

/// Row remapping (Ampere+; GeForce boards answer it too) — a call nvml-wrapper 0.12 does not wrap: the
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
    // geforce: what the real RTX 4090 Laptop (no ECC) answers — SUCCESS, all zeros.
    let (c, u, p) = if cfg!(geforce) { (0, 0, 0) } else { (3, 1, 1) };
    unsafe {
        *corr = c;
        *unc = u;
        *pending = p;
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

// ---- cycle-3 readings: JPEG/OFA engines, thermal margin, PCIe replays, FB reserved
// memory, NvFBC statistics, and the per-process memory-controller share. The default
// stub answers some and returns NOT_SUPPORTED for others; the `geforce` variant flips
// them, and exports what the default leaves MISSING (FBC, memory_info_v2, processes). ----

const NVML_ERROR_INSUFFICIENT_SIZE: c_uint = 7;
const NVML_ERROR_ARGUMENT_VERSION_MISMATCH: c_uint = 25;

/// Shared shape of nvmlDeviceGetJpgUtilization / nvmlDeviceGetOfaUtilization.
///
/// # Safety
/// `util` and `period` must be valid pointers or null.
unsafe fn engine_util(pct: Option<c_uint>, util: *mut c_uint, period: *mut c_uint) -> c_uint {
    let Some(pct) = pct else {
        return NVML_ERROR_NOT_SUPPORTED;
    };
    if util.is_null() || period.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe {
        *util = pct;
        *period = 166_667;
    }
    NVML_SUCCESS
}

/// Default: JPEG 17% (a reading). geforce: NOT_SUPPORTED.
///
/// # Safety
/// `util` and `period` must be valid pointers or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetJpgUtilization(
    _device: *mut c_void,
    util: *mut c_uint,
    period: *mut c_uint,
) -> c_uint {
    let pct = if cfg!(geforce) { None } else { Some(17) };
    unsafe { engine_util(pct, util, period) }
}

/// NOT_SUPPORTED in both variants (OFA is a data-center / Ampere+ engine).
///
/// # Safety
/// `util` and `period` must be valid pointers or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetOfaUtilization(
    _device: *mut c_void,
    util: *mut c_uint,
    period: *mut c_uint,
) -> c_uint {
    unsafe { engine_util(None, util, period) }
}

#[repr(C)]
pub struct MarginTemperatureV1 {
    pub version: c_uint,
    pub margin: i32,
}

/// Default: 21 °C to slowdown, ONLY when the caller passes NVML_STRUCT_VERSION(…, 1) —
/// a wrong version is NVML's ARGUMENT_VERSION_MISMATCH. geforce: NOT_SUPPORTED.
///
/// # Safety
/// `m` must be a valid pointer or null.
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetMarginTemperature(
    _device: *mut c_void,
    m: *mut MarginTemperatureV1,
) -> c_uint {
    if cfg!(geforce) {
        return NVML_ERROR_NOT_SUPPORTED;
    }
    if m.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    let want = (core::mem::size_of::<MarginTemperatureV1>() as c_uint) | (1 << 24);
    unsafe {
        if (*m).version != want {
            return NVML_ERROR_ARGUMENT_VERSION_MISMATCH;
        }
        (*m).margin = 21;
    }
    NVML_SUCCESS
}

/// Default only (the geforce variant leaves it MISSING): 5 replays since load.
///
/// # Safety
/// `value` must be a valid pointer or null.
#[cfg(not(geforce))]
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetPcieReplayCounter(
    _device: *mut c_void,
    value: *mut c_uint,
) -> c_uint {
    if value.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe { *value = 5 };
    NVML_SUCCESS
}

#[repr(C)]
pub struct FbcStats {
    pub sessions: c_uint,
    pub fps: c_uint,
    pub latency_us: c_uint,
}

/// geforce only: one capture session at 30 fps / 1500 µs.
///
/// # Safety
/// `stats` must be a valid pointer or null.
#[cfg(geforce)]
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetFBCStats(_device: *mut c_void, stats: *mut FbcStats) -> c_uint {
    if stats.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe {
        *stats = FbcStats {
            sessions: 1,
            fps: 30,
            latency_us: 1_500,
        };
    }
    NVML_SUCCESS
}

/// `nvmlMemory_v2_t`.
#[repr(C)]
pub struct MemoryV2 {
    pub version: c_uint,
    pub total: u64,
    pub reserved: u64,
    pub free: u64,
    pub used: u64,
}

/// geforce only: 16 GiB with 433 MiB reserved by the driver and 1 GiB used.
///
/// # Safety
/// `mem` must be a valid pointer or null.
#[cfg(geforce)]
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetMemoryInfo_v2(_device: *mut c_void, mem: *mut MemoryV2) -> c_uint {
    if mem.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    let (total, reserved, used) = (16u64 << 30, 433u64 << 20, 1u64 << 30);
    unsafe {
        (*mem).total = total;
        (*mem).reserved = reserved;
        (*mem).used = used;
        (*mem).free = total - reserved - used;
    }
    NVML_SUCCESS
}

/// `nvmlProcessInfo_t` (the _v3 list entry).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProcessInfo {
    pub pid: c_uint,
    pub used_gpu_memory: u64,
    pub gpu_instance_id: c_uint,
    pub compute_instance_id: c_uint,
}

/// The one compute process the geforce variant reports.
pub const STUB_PID: c_uint = 4_000_042;

/// geforce only: one compute process, `STUB_PID`, holding 1 GiB.
///
/// # Safety
/// `count` must be a valid pointer or null; `infos` null or room for `*count` entries.
#[cfg(geforce)]
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetComputeRunningProcesses_v3(
    _device: *mut c_void,
    count: *mut c_uint,
    infos: *mut ProcessInfo,
) -> c_uint {
    if count.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe {
        if infos.is_null() || *count < 1 {
            *count = 1;
            return NVML_ERROR_INSUFFICIENT_SIZE;
        }
        *infos = ProcessInfo {
            pid: STUB_PID,
            used_gpu_memory: 1 << 30,
            gpu_instance_id: u32::MAX,
            compute_instance_id: u32::MAX,
        };
        *count = 1;
    }
    NVML_SUCCESS
}

/// geforce only: no graphics clients.
///
/// # Safety
/// `count` must be a valid pointer or null.
#[cfg(geforce)]
#[no_mangle]
pub unsafe extern "C" fn nvmlDeviceGetGraphicsRunningProcesses_v3(
    _device: *mut c_void,
    count: *mut c_uint,
    _infos: *mut ProcessInfo,
) -> c_uint {
    if count.is_null() {
        return NVML_ERROR_INVALID_ARGUMENT;
    }
    unsafe { *count = 0 };
    NVML_SUCCESS
}

/// `nvmlProcessUtilizationSample_t`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProcessUtilizationSample {
    pub pid: c_uint,
    pub timestamp: u64,
    pub sm_util: c_uint,
    pub mem_util: c_uint,
    pub enc_util: c_uint,
    pub dec_util: c_uint,
}

/// geforce only: one sample for `STUB_PID` — SM 55%, memory controller 23%, encoder 4%,
/// decoder 2%: four distinct values, so a field read from the wrong slot shows.
///
/// # Safety
/// `count` must be a valid pointer or null; `samples` null or room for `*count`.
#[cfg(geforce)]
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
    unsafe {
        if samples.is_null() || *count < 1 {
            *count = 1;
            return NVML_ERROR_INSUFFICIENT_SIZE;
        }
        *samples = ProcessUtilizationSample {
            pid: STUB_PID,
            timestamp: 1_000,
            sm_util: 55,
            mem_util: 23,
            enc_util: 4,
            dec_util: 2,
        };
        *count = 1;
    }
    NVML_SUCCESS
}

// Deliberately NOT exported (do not add without updating the loader test's
// FailedToLoadSymbol assertions): nvmlDeviceGetTemperature, nvmlDeviceGetMemoryInfo_v2
// (default variant — geforce exports it),
// nvmlDeviceGetUtilizationRates, nvmlDeviceGetFanSpeedRPM, nvmlDeviceGetPciInfo_v3,
// nvmlDeviceGetPcieThroughput, nvmlDeviceGetNvLinkState, and everything else.
