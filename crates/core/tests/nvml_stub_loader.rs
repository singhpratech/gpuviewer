//! NVML loader-plumbing test against a stub `.so` (CLAUDE.md testing strategy, research
//! 07 §P1-11). The stub source lives in `tests/nvml_stub/stub.rs` and is compiled HERE,
//! at test time, with a bare `rustc --crate-type cdylib` (no deps, no build.rs) into
//! `CARGO_TARGET_TMPDIR` — so the GPU-less Linux CI leg builds and runs this with plain
//! `cargo test`.
//!
//! What this pins is the contract `nvidia.rs` is built on, without a GPU or driver:
//! - `Nvml::builder().lib_path(...)` loads a library that is not on the default loader
//!   path — the exact mechanism `NvidiaBackend::init` uses for `libnvidia-ml.so.1`;
//! - a partial library still initializes: per-symbol lookups are lazy, and a MISSING
//!   symbol surfaces per call as `FailedToLoadSymbol` (the documented pre-R510 floor for
//!   `memory_info`), which `opt()` maps to `None` — never an init failure;
//! - an exported symbol returning `NVML_ERROR_NOT_SUPPORTED` surfaces as
//!   `NvmlError::NotSupported` — the normal per-metric outcome, also `None` via `opt()`;
//! - dropping `Nvml` calls `nvmlShutdown` and must not panic.
//!
//! Linux-only: the stub is an ELF cdylib and the lib_path-first loading contract is the
//! Linux half of the per-OS decision (Windows relies on the System32 default search).

#![cfg(all(target_os = "linux", feature = "nvidia"))]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::error::NvmlError;
use nvml_wrapper::Nvml;

/// Compile the stub cdylib once per test binary. `RUSTC` (set by cargo for the running
/// toolchain) keeps the spawn hermetic under rustup; plain `rustc` is the fallback.
fn stub_so() -> &'static Path {
    static STUB: OnceLock<PathBuf> = OnceLock::new();
    STUB.get_or_init(|| build_stub("libgpv_nvml_stub.so", &[]))
}

/// The same stub built with `--cfg geforce`: no ECC counter exported (a consumer board),
/// everything else identical — including a remapped-rows call that answers SUCCESS with
/// zeros, as the real RTX 4090 Laptop driver did.
fn geforce_stub_so() -> &'static Path {
    static STUB: OnceLock<PathBuf> = OnceLock::new();
    STUB.get_or_init(|| build_stub("libgpv_nvml_stub_geforce.so", &["geforce"]))
}

fn build_stub(name: &str, cfgs: &[&str]) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/nvml_stub/stub.rs");
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let mut cmd = Command::new(rustc);
    cmd.arg("--edition=2021").arg("--crate-type=cdylib");
    for c in cfgs {
        cmd.arg("--cfg").arg(c);
    }
    let output = cmd
        .arg("-o")
        .arg(&out)
        .arg(&src)
        .output()
        .expect("spawn rustc to build the NVML stub cdylib");
    assert!(
        output.status.success(),
        "rustc failed to build the NVML stub:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    out
}

/// The real RTX 4090 Laptop (no ECC) answers nvmlDeviceGetRemappedRows with SUCCESS and
/// all zeros, and `nvidia-smi -q -d ROW_REMAPPER` shows its remapper (bank histogram,
/// 128 banks at Max) to an unprivileged user. Cycle 3 hid that answer behind an ECC gate
/// and doctor then claimed "row remapping needs ECC memory" — a false cause (ship review
/// cycle 4, rows 3.1/3.2/5.4). The remapper's answer is collected; with no readable ECC
/// counter its note says a zero is not a memory-health check. Page retirement stays
/// ECC-gated: its two causes are ECC error classes.
#[test]
fn remapped_rows_are_read_without_ecc_and_retired_pages_still_need_it() {
    use gpuviewer_core::absence::why_absent_in;
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::readings::{vendor_rows, REMAP_NOTE_NO_ECC};
    use gpuviewer_core::{GpuBackend, RemappedRows};

    let mut b = NvidiaBackend::init_from_lib_path(geforce_stub_so().as_os_str()).unwrap();
    let dev = b.devices().remove(0);
    let s = b.refresh_dynamic(&dev).unwrap();
    assert_eq!((s.ecc_uncorrected, s.ecc_corrected), (None, None));
    assert_eq!(
        s.remapped_rows,
        Some(RemappedRows::default()),
        "the remapper answered: its zeros are the driver's observation"
    );
    let row = vendor_rows("nvidia", &s, &|n: u64| n.to_string())
        .into_iter()
        .find(|r| r.key == "remapped rows")
        .unwrap();
    assert_eq!(row.value.as_deref(), Some("corr 0 · uncorr 0"));
    assert_eq!(row.note, REMAP_NOTE_NO_ECC);
    assert_eq!((s.retired_pages, s.retired_pages_pending), (None, None));
    assert!(why_absent_in("nvidia", "retired pages", &s).contains("needs ECC"));
    assert!(!why_absent_in("nvidia", "remapped rows", &s).contains("ECC"));
    // The ECC-equipped stub still reports them (see the 0.3.0 mapping test).
    let mut b = NvidiaBackend::init_from_lib_path(stub_so().as_os_str()).unwrap();
    let dev = b.devices().remove(0);
    assert!(b.refresh_dynamic(&dev).unwrap().remapped_rows.is_some());
}

/// The backend's per-metric rule (`nvidia.rs::opt`): any error is absence, never failure.
fn opt<T, E>(r: Result<T, E>) -> Option<T> {
    r.ok()
}

#[test]
fn stub_init_via_lib_path_and_graceful_per_symbol_degradation() {
    // The lib_path mechanism NvidiaBackend::init uses for `libnvidia-ml.so.1`, pointed
    // at a library the default loader search would never find.
    let nvml = Nvml::builder()
        .lib_path(stub_so().as_os_str())
        .init()
        .expect("stub must initialize through the lib_path plumbing");

    // String plumbing through the NVML buffer ABI.
    assert_eq!(nvml.sys_driver_version().unwrap(), "999.99-gpv-stub");

    // Device enumeration: exactly the init-time sequence of NvidiaBackend.
    assert_eq!(nvml.device_count().unwrap(), 1);
    let dev = nvml.device_by_index(0).unwrap();
    assert_eq!(dev.name().unwrap(), "GPV-STUB");

    // Error-code mapping through the FFI: stub returns NVML_ERROR_INVALID_ARGUMENT (2)
    // for any index but 0.
    assert!(matches!(
        nvml.device_by_index(7),
        Err(NvmlError::InvalidArg)
    ));

    // Degradation mode 1 — exported symbol, NOT_SUPPORTED return: the normal per-metric
    // outcome. Must surface as NotSupported and map to None via opt(), never a failure.
    assert!(matches!(dev.fan_speed(0), Err(NvmlError::NotSupported)));
    assert_eq!(opt(dev.fan_speed(0)).map(|f| f as f32), None);

    // Degradation mode 2 — MISSING symbol: per-symbol lookups are lazy, so a partial
    // library fails per call with FailedToLoadSymbol, not at init.
    assert!(matches!(
        dev.temperature(TemperatureSensor::Gpu),
        Err(NvmlError::FailedToLoadSymbol(_))
    ));
    assert_eq!(opt(dev.temperature(TemperatureSensor::Gpu)), None);

    // memory_info binds nvmlDeviceGetMemoryInfo_v2 — the documented pre-R510 driver
    // floor renders as "unavailable" through this exact error, never an error path.
    assert!(matches!(
        dev.memory_info(),
        Err(NvmlError::FailedToLoadSymbol(_))
    ));
    assert!(opt(dev.memory_info()).map(|m| m.total).is_none());

    // Drop calls nvmlShutdown through the loaded library — must not panic. (`dev`
    // borrows `nvml`, so it falls out of scope first; `nvml`'s Drop is the assertion.)
    drop(nvml);
}

/// The real `NvidiaBackend::refresh_dynamic` against the partial stub: every 0.3 metric
/// maps exactly — a passed-through value where the stub answers (energy counter, P2), a
/// per-FIELD NOT_SUPPORTED inside a successful batch call (memory temp), and missing
/// symbols (utilization → mem-bandwidth busy, fan RPM) — all `None`, never an `Err` and
/// never a fabricated 0.
#[test]
fn backend_maps_new_metrics_through_a_partial_nvml() {
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::GpuBackend;

    let mut b = NvidiaBackend::init_from_lib_path(stub_so().as_os_str())
        .expect("the backend initializes on the stub");
    let devs = b.devices();
    // No nvmlDeviceGetPciInfo in the stub → the honest non-PCI fallback id.
    assert_eq!(devs.len(), 1);
    assert_eq!(devs[0].0, "nvml:0");

    let s = b
        .refresh_dynamic(&devs[0])
        .expect("a partial NVML is a sample with gaps, never an error");
    assert_eq!(
        s.energy_mj,
        Some(123_456_789),
        "counter passes through in mJ"
    );
    assert_eq!(s.pstate, Some(2), "NVML_PSTATE_2 → P2");
    assert_eq!(s.temp_mem_c, None, "per-field NOT_SUPPORTED → None");
    assert_eq!(s.fan_rpm, None, "missing nvmlDeviceGetFanSpeedRPM → None");
    assert_eq!(
        s.mem_bw_util_pct, None,
        "missing nvmlDeviceGetUtilizationRates → None for util AND memory busy"
    );
    assert_eq!(s.util_pct, None);
    // NVML has no public junction/voltage source at all.
    assert_eq!((s.temp_junction_c, s.voltage_mv), (None, None));
    // The pre-existing metrics degrade the same way.
    assert_eq!((s.temp_c, s.fan_pct, s.mem_used_bytes), (None, None, None));
    assert_eq!(s.throttle, None, "unobservable, never asserted quiet");
}

/// The 0.3.0 NVML readings and their observed absence causes against the stub: the raw
/// (unwrapped) remapped-rows call, BAR1, per-domain clocks, MIG NOT_SUPPORTED, missing
/// NVLink and PCIe-throughput symbols, and the opt-in switch.
#[test]
fn backend_maps_031_metrics_and_names_why_the_rest_are_absent() {
    use gpuviewer_core::absence::{cause, why_absent_in};
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::{GpuBackend, RemappedRows};

    let mut b = NvidiaBackend::init_from_lib_path(stub_so().as_os_str()).unwrap();
    let dev = b.devices().remove(0);
    gpuviewer_core::set_pcie_throughput(false);
    let s = b.refresh_dynamic(&dev).unwrap();
    assert_eq!(
        s.remapped_rows,
        Some(RemappedRows {
            correctable: 3,
            uncorrectable: 1,
            pending: true,
            failed: false,
        })
    );
    // ECC present (0 uncorrected is an observation here), corrected from its own type.
    assert_eq!((s.ecc_uncorrected, s.ecc_corrected), (Some(0), Some(7)));
    assert_eq!(
        (s.bar1_used_bytes, s.bar1_total_bytes),
        (Some(42 << 20), Some(256 << 20))
    );
    // Each clock domain from its own NVML domain — never the SM clock re-labeled.
    assert_eq!(
        (
            s.graphics_clock_mhz,
            s.sm_clock_mhz,
            s.mem_clock_mhz,
            s.video_clock_mhz
        ),
        (Some(1500), Some(1495), Some(9001), Some(1305))
    );
    // MIG NOT_SUPPORTED (a GeForce answer) and no NVLink symbol at all: None, not [].
    assert_eq!((s.mig.clone(), s.nvlink.clone()), (None, None));
    // Opt-in off: no blocking sample taken, and the cause says how to turn it on.
    assert_eq!((s.pcie_tx_kb_s, s.pcie_rx_kb_s), (None, None));
    assert_eq!(s.absence_cause("pcie_tx_kb_s"), Some(cause::OPT_IN));
    assert!(why_absent_in("nvidia", "pcie throughput", &s).contains("--pcie-throughput"));
    // NVML counts 0 fans: an OBSERVED cause, for both fan fields.
    assert_eq!(s.absence_cause("fan_pct"), Some(cause::NO_FAN));
    assert_eq!(s.absence_cause("fan_rpm"), Some(cause::NO_FAN));
    assert!(why_absent_in("nvidia", "fan", &s).contains("0 fans"));
    // A missing entry point is an older driver, not "this board".
    assert_eq!(s.absence_cause("util_pct"), Some(cause::DRIVER_TOO_OLD));
    assert!(why_absent_in("nvidia", "util", &s).contains("older driver"));

    // Opted in, against a driver without the call: still None, now for that reason.
    gpuviewer_core::set_pcie_throughput(true);
    let s = b.refresh_dynamic(&dev).unwrap();
    gpuviewer_core::set_pcie_throughput(false);
    assert_eq!(s.pcie_tx_kb_s, None);
    assert_eq!(s.absence_cause("pcie_tx_kb_s"), Some(cause::DRIVER_TOO_OLD));
}

/// Cycle-3 grading (row 1): nvitop's %GMBW — the per-process memory-BANDWIDTH share —
/// was in every NVML utilization sample (`memUtil`) and never read. The real
/// `refresh_processes` against the stub (the variant that exports a process list) reads
/// each of the sample's four values into its own field (distinct values, so a slot
/// mix-up fails).
#[test]
fn per_process_memory_bandwidth_is_read_from_the_utilization_sample() {
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::GpuBackend;

    let mut b = NvidiaBackend::init_from_lib_path(geforce_stub_so().as_os_str()).unwrap();
    let dev = b.devices().remove(0);
    let procs = b.refresh_processes(&dev).expect("a process list");
    let p = procs
        .iter()
        .find(|p| p.pid == 4_000_042)
        .unwrap_or_else(|| panic!("the stub's process: {procs:?}"));
    assert_eq!(p.mem_bytes, Some(1 << 30));
    assert_eq!(
        (p.util_pct, p.mem_bw_util_pct, p.enc_pct, p.dec_pct),
        (Some(55.0), Some(23.0), Some(4.0), Some(2.0))
    );
}

#[test]
fn missing_library_is_an_error_not_a_panic() {
    // The no-driver case: load failure is a normal, reportable outcome (the backend maps
    // it to BackendError::Unavailable), never a crash.
    let missing = std::ffi::OsStr::new("/nonexistent/libgpv-no-such-nvml.so.1");
    let r = Nvml::builder().lib_path(missing).init();
    assert!(r.is_err(), "a missing library must be Err, got Ok");
}

/// Cycle-3 grading: the NVML readings that need no root but were never collected. The
/// default stub answers JPEG (17%), the thermal margin (21 °C, only with the right struct
/// version) and the PCIe replay counter (5); OFA returns NOT_SUPPORTED (so it is simply
/// not listed); FBC statistics and memory_info_v2 are MISSING symbols — an older driver,
/// named as such, never a 0.
#[test]
fn cycle3_readings_pass_through_and_missing_symbols_name_the_driver() {
    use gpuviewer_core::absence::{cause, why_absent_in};
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::{EngineUtil, GpuBackend};

    let mut b = NvidiaBackend::init_from_lib_path(stub_so().as_os_str()).unwrap();
    let dev = b.devices().remove(0);
    let s = b.refresh_dynamic(&dev).unwrap();
    assert_eq!(
        s.engines,
        Some(vec![EngineUtil {
            name: "JPEG".into(),
            pct: 17.0
        }]),
        "JPEG read; OFA NOT_SUPPORTED is not listed as 0%"
    );
    assert_eq!(
        s.temp_margin_c,
        Some(21.0),
        "struct version accepted by the stub"
    );
    assert_eq!(s.pcie_replay_count, Some(5));
    assert_eq!(
        (s.fbc_sessions, s.fbc_fps, s.fbc_latency_us),
        (None, None, None)
    );
    assert_eq!(s.absence_cause("fbc_sessions"), Some(cause::DRIVER_TOO_OLD));
    assert_eq!(s.mem_reserved_bytes, None);
    assert_eq!(
        s.absence_cause("mem_reserved_bytes"),
        Some(cause::DRIVER_TOO_OLD)
    );
    assert!(why_absent_in("nvidia", "frame capture", &s).contains("older driver"));
}

/// Cycle-3 regression (false reason): "engines" was explained as "NVML has no per-engine
/// busy breakdown beyond util/enc/dec" — but NVML has JPEG and OFA calls. Now the reason
/// is keyed on what the driver returned: both NOT_SUPPORTED (this geforce stub) says
/// exactly that. The same variant flips the rest: margin NOT_SUPPORTED, replay counter
/// MISSING, and FBC, memory_info_v2 and per-process memory-controller share answering.
#[test]
fn cycle3_engines_reason_follows_the_nvml_return_code() {
    use gpuviewer_core::absence::{cause, why_absent_in};
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::GpuBackend;

    let mut b = NvidiaBackend::init_from_lib_path(geforce_stub_so().as_os_str()).unwrap();
    let dev = b.devices().remove(0);
    let s = b.refresh_dynamic(&dev).unwrap();
    assert_eq!(s.engines, None);
    assert_eq!(s.absence_cause("engines"), Some(cause::NOT_SUPPORTED));
    let why = why_absent_in("nvidia", "engines", &s);
    assert!(
        why.contains("NOT_SUPPORTED for the JPEG and OFA engines"),
        "{why}"
    );
    assert!(!why.contains("no per-engine"), "{why}");

    assert_eq!(s.temp_margin_c, None);
    // NOT_SUPPORTED is the structural reason (no observed code is noted for it).
    assert_eq!(s.absence_cause("temp_margin_c"), None);
    assert!(why_absent_in("nvidia", "thermal margin", &s).contains("NOT_SUPPORTED"));
    assert_eq!(s.pcie_replay_count, None);
    assert_eq!(
        s.absence_cause("pcie_replay_count"),
        Some(cause::DRIVER_TOO_OLD)
    );
    assert_eq!(
        (s.fbc_sessions, s.fbc_fps, s.fbc_latency_us),
        (Some(1), Some(30), Some(1_500))
    );
    assert_eq!(s.mem_reserved_bytes, Some(433 << 20));
    assert_eq!(s.mem_used_bytes, Some(1 << 30), "used is not reserved");

    let procs = b.refresh_processes(&dev).unwrap();
    let p = procs
        .iter()
        .find(|p| p.pid == 4_000_042)
        .expect("the stub's compute process");
    assert_eq!(p.util_pct, Some(55.0));
    assert_eq!(p.mem_bw_util_pct, Some(23.0), "memUtil, not smUtil");
}

/// The stub answering like the faulted RTX 4090 Laptop (2026-12-10): count 1, and
/// nvmlDeviceGetHandleByIndex_v2(0) = 999 "Unknown Error".
fn faulted_stub_so() -> &'static Path {
    static STUB: OnceLock<PathBuf> = OnceLock::new();
    STUB.get_or_init(|| build_stub("libgpv_nvml_stub_faulted.so", &["faulted"]))
}

/// Count 2: index 0 opens, index 1 answers 999.
fn partly_faulted_stub_so() -> &'static Path {
    static STUB: OnceLock<PathBuf> = OnceLock::new();
    STUB.get_or_init(|| build_stub("libgpv_nvml_stub_partly.so", &["partly_faulted"]))
}

/// Checklist 3.1/3.2/5.4: a board NVML COUNTS but cannot open was swallowed by the
/// handle loop and reported as "NVML loaded but no devices" — the silent-at-launch
/// class, so the faulted GPU vanished from every surface without a word. It is now a
/// launch-visible failure naming the observed NVML error.
#[test]
fn a_counted_board_whose_handle_fails_is_a_named_failure_not_no_devices() {
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::{launch_warnings, BackendError};

    let e = match NvidiaBackend::init_from_lib_path(faulted_stub_so().as_os_str()) {
        Ok(_) => panic!("a backend with no openable device must not initialize"),
        Err(e) => e,
    };
    let BackendError::Unavailable(why) = &e else {
        panic!("must be a failure (printed at launch), got {e:?}")
    };
    assert!(
        why.contains("NVML counts 1 NVIDIA GPU but could not open it"),
        "{why}"
    );
    assert!(
        why.contains("index 0: Unknown Error"),
        "the observed NVML error: {why}"
    );
    assert!(!why.contains("no devices"), "{why}");
    let lines = launch_warnings(&[("nvidia", e)]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("gpuviewer: nvidia backend skipped: unavailable: NVML counts"),
        "{lines:?}"
    );
}

/// One board opens, one does not: the good one is served and the other is named — at
/// launch and in doctor — never silently dropped.
#[test]
fn a_board_that_fails_beside_a_working_one_is_named_as_unserved() {
    use gpuviewer_core::nvidia::NvidiaBackend;
    use gpuviewer_core::{unserved_warnings, GpuBackend};

    let mut b = NvidiaBackend::init_from_lib_path(partly_faulted_stub_so().as_os_str())
        .unwrap_or_else(|e| panic!("index 0 opens: {e}"));
    assert_eq!(b.devices().len(), 1, "only the board that opened is served");
    let notes = b.unserved();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains("index 1 (of 2 NVML counts) could not be opened: Unknown Error"),
        "{notes:?}"
    );
    let backends: Vec<Box<dyn GpuBackend>> = vec![Box::new(b)];
    let lines = unserved_warnings(&backends);
    assert_eq!(lines.len(), 1);
    assert!(gpuviewer_core::is_launch_warning(&lines[0]), "{lines:?}");
    // The healthy stub serves its board with nothing to name.
    let ok = NvidiaBackend::init_from_lib_path(stub_so().as_os_str()).unwrap();
    assert!(ok.unserved().is_empty());
}
