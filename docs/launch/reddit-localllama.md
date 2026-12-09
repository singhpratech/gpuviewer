# r/LocalLLaMA draft

**Title:**

> I built a GPU monitor that remembers: scroll back and see why your model run or server slowed down

**Body:**

---

If you run models locally, you've probably had this: generation got slow, or a fine-tune
stalled overnight, and by the time you look, nvtop just shows a GPU that looks fine now.

gpuviewer records your GPUs and the processes on them while it's open (or from the tray),
and narrates what happened. A few of the events it can raise, in the shape it writes them:

- `[fact]` GPU0 began throttling (thermal) — clocks 2520→1815 MHz
- `[likely]` GPU0 VRAM 92% and climbing ~270 MiB/min — likely full in ~8 min (largest
  holder: python pid 4521)
- `[likely]` ollama (pid 7777) loaded 11.3 GiB but GPU1 is ~idle while its CPU runs hot —
  likely partial CPU offload (model may not fit in VRAM)
- `[likely]` GPU0 sat idle 47s while python (pid 4521) stayed attached — likely a
  dataloader or checkpoint stall
- `[fact]` python (pid 4521) left GPU0, freeing 21.3 GiB

"likely" means it's an inference, and it always shows the numbers behind it. Processes
that exited stay in the list with their peak VRAM, so you can see what was on the GPU
before it went quiet.

Screenshot (simulated data):
https://raw.githubusercontent.com/singhpratech/gpuviewer/main/docs/assets/gui-dashboard.png

Try it without touching your real setup: `gpuviewer demo` uses simulated GPUs and its own
database file.

Install: `brew install singhpratech/tap/gpuviewer`, `cargo install gpuviewer-tui
gpuviewer-gui gpuviewer-tray`, or a .deb/.rpm/AppImage/zip from the releases page.

What it isn't: it doesn't control fans or clocks, and it isn't a profiler. Per-process
GPU numbers aren't available on macOS (the OS doesn't allow it) or under WSL2 (the driver
doesn't expose them), and it says so instead of showing zeros.

Hardware status: run on an RTX 4090 laptop and an Intel iGPU on Linux. AMD is tested
against synthetic data only, and Windows and Apple Silicon haven't run on real machines
yet — if you're on a 7900 XTX, an Arc card, Windows or a Mac, a `gpuviewer doctor` report
would really help.

I'm the author. Repo: https://github.com/singhpratech/gpuviewer
