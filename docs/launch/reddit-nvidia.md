# r/nvidia draft

**Title:**

> Free, open-source GPU monitor that keeps a history: scroll back to see when and why your card throttled

**Body:**

---

I'm the author of gpuviewer, an open-source (MIT/Apache) GPU monitor. Its one trick: it
remembers. While it's open — or from the system tray — it records your GPU and the
processes using it, and writes down what happened in plain English:

- `[fact]` GPU0 began throttling (thermal) — clocks 2520→1815 MHz
- `[fact]` GPU0 stopped throttling after 1m 31s
- `[fact]` GPU0 power limit lowered 450→350 W
- `[likely]` GPU0 PCIe link likely degraded — Gen1 x16 under load for 1m 0s (supports Gen4)
- `[fact]` GPU0 driver reported Xid 79: GPU has fallen off the bus (python pid 4521)

Throttle causes come straight from the driver's throttle-reason bits, and they're marked
as facts. Xid errors are read from the kernel log, so that one is Linux-only. Anything gpuviewer infers is marked "likely" and shows the numbers behind it.
Readings the driver doesn't provide show as "—", never as 0.

Screenshot (simulated data):
https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png

Try it: `gpuviewer demo` opens 8 hours of simulated history at a throttle event, so you can
look around first.

Honest status:

- I've run it on an RTX 4090 Laptop GPU on Linux, and that's the setup I trust most.
- Windows (NVML plus the Windows GPU counters) builds and passes CI, but hasn't been run on
  a real Windows PC yet. If you try it there, please tell me what you see — `gpuviewer
  doctor` prints a report you can paste into an issue.
- It's a monitor only: no overclocking, fan curves or driver settings.
- "Utilization" is NVIDIA's duty-cycle measure (some kernel was running), not how much of
  the GPU was used, and the app labels it that way.

Install: .zip for Windows, .deb/.rpm/AppImage for Linux, or Homebrew/cargo — all on the
repo: https://github.com/singhpratech/gpuviewer
