# r/linux draft

**Title:**

> gpuviewer: a GPU task manager for Linux that remembers — NVIDIA, AMD and Intel, terminal UI, desktop app and tray

**Body:**

---

gpuviewer is an open-source GPU monitor (MIT/Apache-2.0, written in Rust) whose point is
history: while it's open it records your GPUs and their processes to a local SQLite file,
narrates events (throttling and its cause, VRAM running out, a process exiting), and lets
you scroll back to any recorded moment.

Screenshot (simulated data):
https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png

On Linux:

- **NVIDIA** through NVML, loaded at runtime (`libnvidia-ml.so.1`), so it doesn't need the
  CUDA toolkit and runs fine without the driver.
- **AMD** and **Intel** straight from sysfs, hwmon and DRM fdinfo — both the i915 and xe
  dialects for Intel. No ROCm library is linked.
- Per-process GPU use from fdinfo. Without root it can only see your own processes, and it
  says "your processes only" instead of pretending the list is complete.
- No daemon and no root. After a minute idle, GPUs are read 5× less often (every 5 s at the
  default interval) to cut the wakeups polling causes.
- Packages: .deb, .rpm, AppImage, tar.gz, plus Homebrew and cargo. The tray uses
  StatusNotifierItem (KDE, Cinnamon, or GNOME with the AppIndicator extension), with no GTK
  dependency.

Try it with no GPU: `gpuviewer demo`.

Status: run on an NVIDIA RTX 4090 laptop and an Intel iGPU (i915). AMD support is tested
against synthetic sysfs fixtures and `gpu_metrics` blobs, not yet a real card — if you
have an AMD GPU or an Arc card on the xe driver, the output of `gpuviewer doctor` in an
issue would help me a lot.

I'm the author. Repo: https://github.com/singhpratech/gpuviewer
