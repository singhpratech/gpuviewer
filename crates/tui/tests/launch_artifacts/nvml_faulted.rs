//! Linux-only (the stub is an ELF cdylib found through LD_LIBRARY_PATH): see the test.

use super::*;

/// Checklist 3.1/3.2/5.4 end to end, on the real binary: the dev RTX 4090 Laptop in a
/// driver fault made NVML count 1 GPU and answer 999 for its handle; doctor printed
/// "nvidia skipped — NVML loaded but no devices" and every live surface hid the board
/// in silence. The stub `libnvidia-ml.so.1` answering exactly that (built from
/// core's `tests/nvml_stub`, found first through LD_LIBRARY_PATH — the same soname the
/// backend dlopens) must be named, with the observed error, by doctor (text and JSON)
/// and as a launch warning.
#[test]
fn a_gpu_nvml_counts_but_cannot_open_is_named_by_doctor_and_at_launch() {
    let dir = scratch_dir("nvml-faulted");
    let lib = dir.join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../core/tests/nvml_stub/stub.rs");
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let built = Command::new(rustc)
        .args([
            "--edition=2021",
            "--crate-type=cdylib",
            "--cfg",
            "faulted",
            "-o",
        ])
        .arg(lib.join("libnvidia-ml.so.1"))
        .arg(&src)
        .output()
        .expect("spawn rustc for the NVML stub");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let run = |args: &[&str]| {
        bin_hermetic(&dir)
            .args(args)
            .env("LD_LIBRARY_PATH", &lib)
            .output()
            .expect("spawn")
    };
    let error = "NVML counts 1 NVIDIA GPU but could not open it (index 0: Unknown Error \
                 (NVML_ERROR_UNKNOWN = 999))";

    let out = run(&["doctor"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(
        stdout.contains(&format!("nvidia  skipped — unavailable: {error}")),
        "doctor names the observed error:\n{stdout}"
    );
    assert!(!stdout.contains("no devices"), "{stdout}");

    let out = run(&["doctor", "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("one JSON object");
    let nvidia = v["backends"]
        .as_array()
        .and_then(|b| b.iter().find(|b| b["name"] == "nvidia"))
        .unwrap_or_else(|| panic!("an nvidia backend row: {v}"));
    assert_eq!(nvidia["status"], "skipped");
    assert!(
        nvidia["reason"].as_str().is_some_and(|r| r.contains(error)),
        "{nvidia}"
    );

    // A live surface: the human snapshot (records nothing) warns on stderr at launch.
    let out = run(&["--once"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!(
            "gpuviewer: nvidia backend skipped: unavailable: {error}"
        )),
        "the launch warning:\n{stderr}"
    );

    // Checklist cycle 2: the GUI fed by the tray's re-broadcast never sees the child's
    // stderr, so the board vanished from it. Every `--json` frame carries it.
    let out = run(&["--json", "--once", "--no-persist"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let frame: serde_json::Value = stdout
        .lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("NDJSON"))
        .find(|v| v["type"] == "frame")
        .unwrap_or_else(|| panic!("a frame line:\n{stdout}"));
    let unmon = frame["unmonitored"].as_array().expect("unmonitored array");
    let nv = unmon
        .iter()
        .find(|u| u["backend"] == "nvidia")
        .unwrap_or_else(|| panic!("the faulted board on the wire: {unmon:?}"));
    assert_eq!(nv["backend_failed"], true, "{nv}");
    assert!(
        nv["reason"].as_str().is_some_and(|r| r.contains(error)),
        "{nv}"
    );
    std::fs::remove_dir_all(&dir).ok();
}
