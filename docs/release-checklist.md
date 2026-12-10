# Release checklist — manual real-hardware smoke tests

CI has no GPUs by design; these items can only be validated on real hardware. Run before
each release on whatever hardware is available; check off with hardware + kernel + driver
versions noted. Items here are the **[HW-VERIFY]** set from
`docs/research/07-non-nvidia-coverage.md` (§6 and inline marks) — no fixture can prove
them. For several items, **graceful absence ("unavailable"/None with a stated reason) IS
the pass criterion** — a fabricated value or a crash is the failure.

Tip: smoke tests on real GPUs record to the default `history.db`. Use
`--db /tmp/smoke.db` (or `--no-persist`) so test runs don't pollute real history.

## Kernel-version gate quick reference

| Gate | Driver | Min kernel |
|---|---|---|
| AMD fdinfo node exists | amdgpu | 5.14 |
| AMD fdinfo parseable (standardized keys; 5.14–5.18 dialect → empty list, no crash) | amdgpu | 5.19 |
| i915 per-client engine busy-ns | i915 | 5.19 |
| i915 per-client memory | i915 | 6.8 |
| xe fdinfo engine cycles | xe | 6.11 |
| xe PMU | xe | 6.15 |
| — additional gates (07-non-nvidia-coverage.md) — | | |
| AMD hwmon `power1_input` (input/average split) | amdgpu | 6.6 |
| i915 dGPU temp/fan hwmon | i915 | 6.12 |
| xe default for Lunar Lake + Battlemage | xe | 6.12 |
| xe hwmon temp2 (pkg) / temp3 (VRAM) | xe | 6.15 |
| xe PMU gt-actual/requested-frequency | xe | 6.16 |
| Panther Lake without force_probe | xe | 6.17 |

## NVIDIA

- [ ] **Driver-only install (`.so.1`-only)** — Precondition: NVIDIA dGPU, proprietary
  driver, **no CUDA toolkit** (only `libnvidia-ml.so.1` exists; the `.so` symlink does not).
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: NVML backend initializes via `lib_path("libnvidia-ml.so.1")`; real device frame
  emitted; no fallback to mock, no panic.
- [ ] **MIG-enabled GPU** — Precondition: MIG-enabled A100/H100.
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: device-level utilization queries returning `NVML_ERROR_NOT_SUPPORTED` render as
  unavailable/`null` — never an error, never a fabricated 0. TUI shows "unavailable".
- [ ] **WSL2 process-list absence** — Precondition: WSL2 with NVIDIA driver.
  Run: `cargo run --release -- --db /tmp/smoke.db` (TUI) and `--json --once`.
  Pass: WSL2 detected; process list empty **with the in-UI hint** explaining per-process
  GPU info is N/A at the driver level; no crash (nvtop #432 class).
- [ ] **Per-metric NOT_SUPPORTED spread** — Precondition: any consumer GeForce (many
  fields unsupported vs datacenter parts).
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: unsupported per-metric fields are `null`, supported ones real; no all-or-nothing
  failure.

## AMD

- [ ] **Real `gpu_metrics` blob captures** — Precondition: each reachable ASIC family
  (Strix-class APU 6.7+, Steam Deck, Cyan Skillfish/BC-250, MI300 6.7+, Vega20, Phoenix).
  Run: `cat /sys/class/drm/card*/device/gpu_metrics > capture-<asic>-<kernel>-<fw>.bin`.
  Pass: capture committed as fixture replacing/augmenting the hand-built synthetic blob;
  record exact PCI ids for the Strix Point (0x150e assumed) and Cyan Skillfish trees.
- [ ] **Steam Deck v2_2/v2_3/v2_4 decode** — Precondition: Steam Deck (Van Gogh); current
  firmware = program-6 → v2_4 size-168 on kernel 6.6+; older fw → v2_2/v2_3.
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: throttle is Some (observed), blob accepted at its real size; GTT (not the ~1 GiB
  UMA carve-out) reflects real memory use once GTT support lands.
- [ ] **Strix-class residency-delta semantics** — Precondition: Strix Point/Halo/Krackan,
  kernel 6.7+ (v3_0), idle desktop.
  Run: `cargo run --release -- --db /tmp/smoke.db`, watch ~5 min idle, then
  `cargo run --release -- report --since 10m --db /tmp/smoke.db`.
  Pass: **no** throttle events at idle (static residency counters → observed quiet); the
  0xFF padding never yields `hw_slowdown`. Under sustained load, only window-active
  reasons fire.
- [ ] **Cyan Skillfish all-FF sentinel** — Precondition: BC-250-class board (v2_2,
  `indep_throttle_status` never written → 0xFF…FF).
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: no permanent all-reasons-throttling; sentinel treated as not-available, falls
  through indep → legacy → none.
- [ ] **MI300: junction temp + XCP partitions** — Precondition: MI300/MI325, kernel 6.7+.
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: temp_c = Some(junction via temp2, sensor surfaced) — not None-despite-data (no
  temp1/edge exists); partitioned XCP topology does not collapse wrongly under
  dedupe-by-PCI-address. Do not claim MI300 support before this passes.
- [ ] **v3_0 PM_TIMER cycle length** — Precondition: Strix hardware + sourced SMU docs.
  Pass: residency-delta → percentage conversion stays unshipped until quantified;
  delta>0 = "engaged during window" is the only claim made meanwhile.
- [ ] **v1_4/v1_6 backports; v1_9 serialization** — Precondition: distro stable kernels;
  any kernel ≥ 6.17 (v1_9 attr-vector).
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: unknown/unhandled versions rejected cleanly — throttle None with reason, no crash,
  other metrics unaffected.
- [ ] **v2_x `average_gfx_activity` units per APU generation** — Precondition: each APU
  generation. Capture blob + a known-load reference before the field is ever surfaced
  (centi-percent vs percent is unconfirmed; currently unread — keep it unread until then).
- [ ] **GFXOFF polling side effect** — Precondition: AMD APU/dGPU that enters GFXOFF.
  Run: `cargo run --release -- --db /tmp/smoke.db` at idle; compare package power /
  GFXOFF residency with and without gpuviewer running (and with `--no-backoff`).
  Pass: adaptive cadence does not hold the GPU out of GFXOFF at idle.

## Intel

- [ ] **RC6/gtidle wakeref measurement (blocks GT-awake%)** — Precondition: i915 dGPU or
  iGPU and an xe GPU.
  Run: poll `gt_act_freq_mhz` / `rc6_residency_ms` / `gtidle/idle_residency_ms` at 1 Hz
  for 5 min at idle; compare C6/RC6 residency slope and package power vs an unpolled run.
  Pass: reading takes no runtime-PM wakeref (residency keeps climbing). If it does, the
  GT-awake% feature stays gated off.
- [ ] **xe act_freq during C6** — Precondition: idle xe GPU.
  Run: `cat /sys/class/drm/card*/device/tile0/gt0/freq0/act_freq` while idle.
  Pass: confirm whether it reads 0 during C6 like i915 (the code assumes same semantics);
  record the answer either way.
- [ ] **xe hwmon channel visibility** — Precondition: B580 on 6.15/6.16 AND an A770
  forced onto xe (DG2-on-xe is a real user config).
  Run: `ls -l /sys/class/drm/card*/device/hwmon/hwmon*/` then
  `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: temp_c = Some(pkg °C via temp2_input) — never None-with-data, never temp3 (VRAM)
  as device temp; power prefers card (index 1), falls back to pkg (index 2), None only
  when both absent; record whether `power1_max` exists per SKU.
- [ ] **Real sysfs/fdinfo captures** — Precondition: A770/i915 6.12+, B580/xe 6.15+, MTL
  laptop (i915 iGPU).
  Run: tar the relevant `/sys/class/drm/cardN` + `/proc/<pid>/fdinfo` subtrees under load.
  Pass: captures committed to replace/augment the synthetic fixture trees.
- [ ] **iGPU graceful absence** — Precondition: MTL (i915) or LNL (xe) laptop.
  Run: `cargo run --release -- --json --once --db /tmp/smoke.db`.
  Pass: no hwmon (iGPU) → temp/power unavailable, not error; no vram region → mem None;
  per-process util still works from fdinfo; util_pct stays None with the PMU-privilege
  rationale.
- [ ] **DG1 force_probe drop release** — Doc-only: find the exact kernel release that
  dropped DG1's force_probe requirement; record in the driver matrix.

## Apple Silicon (v2 — macOS; §4.6 gate outcome in the design doc's 2026-12-08 addendum)

- [ ] **Tier B/C live readings on a real Apple Silicon Mac** — Precondition: the owner's
  MacBook, a GPU load (a Metal game/benchmark or `mlx_lm`) and idle.
  Run: `cargo test -p gpuviewer-core --lib apple_backend_real -- --nocapture`, then
  `gpuviewer doctor` and the TUI, beside `sudo powermetrics --samplers gpu_power -i 1000`
  and Activity Monitor's GPU History.
  Pass: util/engines track Activity Monitor; power and clock track powermetrics' GPU
  power / active frequency within reason; idle reads idle; nothing panics. Commit the
  printed `stat|` lines as `perfstats-<chip>-<macos>.txt`. **Only then** remove
  `apple::UNVERIFIED_NOTE` and doctor's `APPLE_UNVERIFIED` wording together.

- [ ] **`In use` vs `Alloc system memory` vs wired budget** — Precondition: Apple Silicon
  Mac + mlx_lm.
  Run: serve a model with `mlx_lm`, log `mlx.core.get_active_memory()`/`get_peak_memory()`
  alongside both IOAccelerator PerformanceStatistics keys; vary
  `sudo sysctl iogpu.wired_limit_mb=N`.
  Pass: identified which key tracks the OOM-relevant wired budget; capture committed as
  fixture. **Blocks the §1.3 budget-pressure narration's final copy.**
- [ ] **Pressure-API blindness to wired growth** — Precondition: one real machine,
  `mx.set_wired_limit()` workload (mlx-lm#883 is a single report).
  Pass: confirmed whether memory-pressure APIs stay false during unbounded wired growth
  before the "pressure APIs are blind to wired memory" copy ships.
- [ ] **Per-chip IOReport channel inventories** — Precondition: M1→M5 spread (M5 renamed
  ECPU→MCPU; M5 ANE channel names unpublished) on macOS 26/27.
  Pass: `GPU Energy`/`ANE*` channel names + unit labels captured per chip/OS into
  `crates/core/tests/fixtures/ioreport/`.
- [ ] **`Device Utilization %` presence matrix** — Precondition: per chip/macOS release.
  Run: `ioreg -r -c AGXAccelerator -d 2 | grep -A3 PerformanceStatistics`.
  Pass: presence/absence recorded; absent → util falls to Tier C GPUPH with the
  DVFS-residency label, never a fabricated number.
- [ ] **Thermal pressure level mapping** — Precondition: a Mac driven to throttle.
  Pass: reproduce that `com.apple.system.thermalpressurelevel` *Heavy* = actually
  throttling while both *Moderate* variants collapse to thermalState `fair`; confirm
  across releases. **`fair` must never be narrated as throttling.**
- [ ] **Fanless-Mac throttle timing** — Precondition: fanless Mac (Air), sustained MLX
  inference. Pass: reproduce (or correct) the third-party ~8–15 min onset / 30–50 %
  tokens/s degradation figures before they appear in any narration copy.

## Cross-cutting

- [ ] **Polling side effects (NVIDIA)** — Precondition: NVIDIA dGPU that idles to low
  power. Run: idle with gpuviewer running vs not; also time per-tick cost (PCIe-throughput
  NVML calls block ~20 ms each).
  Pass: adaptive backoff keeps idle power flat; `--no-backoff` documents the difference.
- [ ] **eGPU hot-unplug → device_lost** — Precondition: Thunderbolt eGPU.
  Run: `cargo run --release -- --db /tmp/smoke.db`, unplug under load, then
  `cargo run --release -- report --since 10m --db /tmp/smoke.db`.
  Pass: device-lost narrated as a Fact event; app keeps running; recording continues for
  surviving devices.
- [ ] **Shutdown grace on a wedged probe** — Precondition: a genuinely hung driver/GPU
  (e.g. wedged after reset failure).
  Run: start the TUI, hit `q`/Ctrl-C while the probe is blocked.
  Pass: exits within the grace window instead of hanging on the stuck probe thread.
- [ ] **Inter-tick CollectorStall on real stalls** — No clock seam exists in tests (G8);
  this is the explicit manual home for it. Precondition: any machine.
  Run: `cargo run --release -- --db /tmp/smoke.db`, then `kill -STOP <pid>`, wait 30 s,
  `kill -CONT <pid>`, then `cargo run --release -- report --since 10m --db /tmp/smoke.db`.
  Pass: a CollectorStall self-honesty event records the gap with its duration (and does NOT
  blame a blocked probe); charts show the gap rather than interpolating through it. With
  backoff active on an idle machine, NO stall is narrated for the stretched cadence itself.
- [ ] **Suspend → host_suspended** — Precondition: a laptop. Run the TUI with
  `--db /tmp/smoke.db`, suspend for ≥1 min, resume, check `report --since 10m`.
  Pass (Linux/macOS): one `[likely] host likely asleep …` event with both clocks in its
  evidence, no collector_stall for the same gap. Windows: record what happens — if
  `Instant` counts suspend there, a collector_stall (no blocked-probe claim) is the
  expected, honest outcome.
- [ ] **SIGTERM under systemd** — Precondition: the shipped user unit installed.
  Run: `systemctl --user start gpuviewer`, wait 30 s, `systemctl --user stop gpuviewer`,
  start again, `report --since 5m`.
  Pass: a `recording_stopped` mark at the stop, and the next `recording_started` does NOT
  say the previous session ended uncleanly.
- [ ] **Power-limit change** — Precondition: NVIDIA dGPU with a settable limit.
  Run: gpuviewer running, then `sudo nvidia-smi -pl <lower W>`, then restore.
  Pass: `power limit lowered A→B W` (Warning) then `raised` (Info); the power gauge's
  denominator follows the live limit.
- [ ] **PCIe generation under load** — Precondition: any NVIDIA dGPU; ideally also one
  behind a riser or in a slot known to train below its max.
  Run: a sustained ≥50% load for >60 s; compare `nvidia-smi --query-gpu=pcie.link.gen.current,pcie.link.gen.max --format=csv`.
  Pass: a healthy link stays silent (verified 2026-11-08 on an RTX 4090 Laptop: Gen4 under
  load, x8 against a reported x16 max — width is never judged); a link stuck below its max
  generation under load narrates `pcie_link_degraded` once.
- [ ] **Xid errors** — Precondition: an NVIDIA box where an Xid can be provoked or has
  occurred (a datacenter part is likeliest); kernel log readable (`gpuviewer doctor` →
  `xid errors enabled`).
  Pass: the Xid appears as an `xid_error` Fact quoting the driver text, attributed to the
  right GPU by PCI address; with `kernel.dmesg_restrict=1` and no CAP_SYSLOG, `doctor` says
  "off" and nothing is fabricated.
- [ ] **ECC counters** — Precondition: an ECC-enabled datacenter GPU.
  Pass: `doctor` lists `ecc` as available; GeForce lists it unavailable (never 0).
- [ ] **AMD Phase 2 decoders** — Precondition: Radeon VII/MI50 (gpu_metrics v1_0), MI300
  (v1_5 on 6.7–6.12; v1_7/v1_8 on 6.13+). The offsets were walked by hand from the C struct
  layouts and cross-checked against the offsets in 07-non-nvidia-coverage.md §2.2, not
  against a header in the repo.
  Pass: throttle reasons decode (or stay None) consistently with `amd-smi`/`rocm-smi`;
  MI300 temperature reads the junction sensor and the caveat names it.
- [ ] **`gpuviewer doctor` on every box above** — attach its output to the checklist run.
- [ ] **fdinfo privilege hint** — Precondition: Linux box with another user's GPU process
  running. Run: `cargo run --release -- --db /tmp/smoke.db` unprivileged.
  Pass: process table shows the "your processes only" hint; the list is not presented as
  complete.

## 0.3 metrics and the task manager

- [ ] **NVIDIA new metrics** — Precondition: an NVIDIA dGPU with fans (desktop board) and
  the dev RTX 4090 Laptop. Run: `gpuviewer --json --once | head -1`, `gpuviewer --once`.
  Pass: `pstate` matches `nvidia-smi --query-gpu=pstate` (P8 idle / P0–P2 under load, never
  defaulted to P0); `mem_bw_util_pct` tracks `utilization.memory`; `fan_rpm` reads on the
  desktop board and is null on the laptop (verified null 2026-12-08); `temp_mem_c` reads on
  HBM/GDDR6X parts that expose it, null elsewhere; `energy_mj` rises monotonically. Record
  the counter's rate against `power_mw` (the 4090 Laptop counter ran ~31 W vs ~7 W power at
  idle on 2026-12-08) — the process popup integrates power, counter only where power is null.
- [ ] **AMD new metrics** — Precondition: an RDNA dGPU and an APU. Pass: junction and memory
  temps by hwmon label match `sensors`; voltage only where `in0_label` is `vddgfx`; fan rpm;
  `mem_busy_percent` tracks `amd-smi`. None of these were seen on real AMD hardware before
  0.3 shipped — fixtures only.
- [ ] **Intel per-engine split** — Precondition: A770/i915 and B580/xe, run as root (or
  CAP_SYS_PTRACE). Run a video encode and a render load. Pass: `engines` lists
  render/copy/video/video-enhance/compute with plausible splits vs `intel_gpu_top`, and the
  busiest engine becomes `util_pct`/`util_engine`; unprivileged, `engines` and `util_pct`
  are null with the "your processes only" hint (verified on an iGPU 2026-12-08). xe `temp3`
  VRAM temp only when its label says so.
- [ ] **Process user/start time** — Pass: `user` matches `ps -o user=`, `start_ms` matches
  `ps -o lstart=`; an LDAP-only user reads `—`, never a uid passed off as a name.
- [ ] **Host line** — Pass: CPU % within a few points of `top` (first frame null), RAM used
  = MemTotal − MemAvailable.
- [ ] **Task manager on a real multi-process box** — Run a training job and a second
  short-lived GPU process. Pass: `j`/`k` selection stays on the same process across re-sorts;
  the short one moves to "recently exited" with plausible "seen for" and peak VRAM; `Space` →
  "device energy while it ran" is in the right ballpark of power × time and says "(shared
  with 1 other process)"; `Enter` in the popup lands replay at its first sighting.
- [ ] **Overview / info / charts on ≥2 GPUs** — Pass: `o` cards match each tab; `0`-`9`
  select by tab chip; `i` shows the PCIe link as "GenX xN of GenY xM"; `v` cycles all four
  panel sets, each unread sensor's legend naming the `i` panel's cause ("n/a on this
  device" only where the device has none); `[` to 1h backfills from
  "10s rollups" once the session is older than the 30-minute ring.
- [ ] **Terminal ergonomics** — Pass: mouse tab-click and wheel work in a real terminal
  (kitty/gnome-terminal/Windows Terminal/iTerm2); a second SIGTERM releases mouse capture;
  a 60×16 window shows the compact layout and 50×12 the "terminal too small" notice;
  `NO_COLOR=1` leaves no color while LOST/THROTTLING stay bold.

## Tray (`gpuviewer-tray`)

- [ ] **Linux SNI hosts** — Precondition: KDE Plasma, Cinnamon, and GNOME with the
  AppIndicator extension. Pass: the icon appears; its color follows idle/busy/throttling;
  the tooltip lists one line per GPU ("—" for unread values, "+N more" when long); left-click
  opens `gpuviewer-gui` when installed (else the TUI in `$TERMINAL`/x-terminal-emulator),
  and that viewer replays the tray's recording (no "replay needs persistence" hint; the TUI's
  footer says "recorded by gpuviewer-tray").
- [ ] **Close keeps recording, Quit stops it** — Run the tray, open the TUI from it, close
  the terminal window. Pass: recording continues (`report --since 5m` shows rows after the
  close); menu Quit exits 0, leaves no `gpuviewer` child, and the db ends in a clean
  `recording_stopped`.
- [ ] **Pause/Resume, single instance, lock handoff** — Pass: Pause respawns with
  `--no-persist` and the menu says Resume; a second tray exits with "already running"; with a
  hand-started `gpuviewer` holding the db the tooltip says so and the tray takes over within
  ~1–2 s of it quitting (per-second lock probe), never while it is held; a TUI started while
  the tray records prints "recording is handled by gpuviewer-tray". A lock-file permission
  error is reported as such, not as "another recorder".
- [ ] **Windows** (never run before 0.3) — Pass: notification-area icon, wt.exe (or a new
  console) opens the TUI, Quit's stdout-close stop lands within ~20 s even at idle cadence,
  the tooltip is ≤127 chars with "+N more", "Start at login" writes/removes the HKCU Run value.
- [ ] **macOS** (never run before 0.3) — Pass: menu-bar icon, `open -a Terminal` launches the
  TUI, the LaunchAgent starts the tray at the next login.

## Desktop GUI (`gpuviewer-gui`, new in 0.3)

Pre-integration runs (2026-12-08, Linux only): `--mock`, and the real RTX 4090 Laptop + Intel
iGPU with `--no-tray --db <scratch>`, under xrdp with no DRI3 — i.e. SOFTWARE rendering. No
run on a real GPU-accelerated desktop, on Windows, or on macOS has happened yet.

- [ ] **Linux, accelerated desktop (X11 and Wayland)** — Precondition: a normal GNOME or KDE
  session on the NVIDIA box, no `--no-tray`. Run: `gpuviewer-gui`. Pass: the window opens;
  it starts `gpuviewer-tray` (tray icon appears); real values match `nvidia-smi`, unread ones
  show "—" with the reason on hover; no "Simulated data" pill; the window groups under the
  "gpuviewer" launcher (window id `gpuviewer-gui`). Idle CPU of the GUI process stays low
  (record it — the software-rendered figure was ~1.3% over 30 s).
- [ ] **Closing the window keeps recording** — Run the GUI, wait 1 min, close it. Pass: the
  tray keeps running and `gpuviewer report --since 5m` shows rows after the close; reopening
  the GUI shows "Recording · … kept" and its history reaches back past the close.
- [ ] **Recording pill names the real recorder** — Start `gpuviewer` (TUI) FIRST, then the
  GUI. Pass: the pill's tooltip says another recorder (gpuviewer) holds the lock and the tray
  takes over when it exits; quitting the TUI hands recording to the tray within seconds.
- [ ] **Honesty affordances live** — Pass: stopping the collector (`kill -STOP` the GUI's
  `gpuviewer --json` child) turns the header STALE; unplugging an eGPU dims the device as
  LOST; a throttle (power-limit or thermal) shows the FACT banner; the chart shows a hatched
  hole for a suspend, never a line through zero; a short-lived GPU process appears under
  "Recently exited" and its record says "device energy … shared with N processes".
- [ ] **Settings** — Pass: theme Auto follows the OS; "Start at login" toggles the tray's
  login entry (`gpuviewer-tray --autostart status` agrees); "Keep recording in the tray" off
  makes the window's own child record (`--no-tray` semantics).
- [ ] **Windows** (never run) — Pass: the release exe opens with no console window, children
  flash no consoles, the tray starts detached and survives closing the window, fonts render.
- [ ] **macOS** (never run) — Pass: the window opens from the extracted archive after the
  quarantine step; device-level readings only (per-process list empty with the OS hint).

## Packaging (every channel ships all three binaries)

`verify-assets` already proves each draft asset CONTAINS `gpuviewer`, `gpuviewer-tray` and
`gpuviewer-gui` (tools/verify-release-assets.sh). These checks cover what only a real
desktop can show.

- [ ] **deb/rpm launchers** — `sudo apt install ./gpuviewer_<ver>-1_amd64.deb` (and the
  rpm on Fedora). Pass: the app menu lists "gpuviewer" (opens the window app),
  "gpuviewer (terminal)" (opens the TUI in a terminal) and "gpuviewer tray"; the icon
  renders; the open window groups under the "gpuviewer" launcher (StartupWMClass).
- [ ] **AppImage routing** — Pass: a double-click opens the GUI; `--tui` opens the TUI;
  over `ssh` (no DISPLAY/WAYLAND_DISPLAY) a bare run opens the TUI; `report --since 1h`
  prints a report; "Start at login" from `--tray` writes an autostart entry whose Exec is
  the AppImage path followed by `--tray` (and no `/tmp/.mount_*` path), and the next login
  starts the tray, not the GUI. Open the GUI from the AppImage, close it: the tray it started
  keeps running and recording (AppRun holds the mount while it does), and the AppImage's
  process exits within ~5 s of the tray's Quit.
- [ ] **Windows zip / install.ps1** — Pass: the one-liner installs three exes, the Start
  menu finds "gpuviewer" and it opens the window app without a console window; the zip's
  README-windows.txt pin-to-Start steps work by hand.
- [ ] **macOS tar.gz / Homebrew** — Pass: `brew install singhpratech/tap/gpuviewer` (after
  the tap's `bump.yml` has moved the formula to the new version — dispatch it by hand:
  `gh workflow run bump.yml -R singhpratech/homebrew-tap`; its daily schedule is only a
  backstop and had not fired once as of 2026-12-10) installs all three and `brew test`
  passes;
  a browser-downloaded archive runs after `xattr -dr com.apple.quarantine .`.

## Release and launch (in this order — each gates the next)

The launch drafts in `docs/launch/` link the README screenshots and the release page
through `main`, so nothing is posted until every box above it is ticked.

- [ ] **Push** the release branch and open the release PR against `main` (CI and
  deep-checks run on it; nothing below is judged on an unpushed SHA).
- [ ] **CHANGELOG** — replace "0.3.0 — unreleased" with the release date (and the same for
  any later version) in the release PR, before tagging: the release notes are cut from
  that section.
- [ ] **CI green on the release SHA** — `ci.yml` passed on all three legs (ubuntu,
  windows, macos-15) including launch-smoke, the per-target test floors, `msrv` and
  `package`, AND `deep-checks.yml` (fuzz, Miri, ASan, the 30-minute soak) is green on
  the release PR — it runs on every pull request that touches code, from the PR's own
  copy of the workflow (a `workflow_dispatch`/`schedule`-only file would not run before
  it reached `main`). Link both runs in the release PR and record the green CI run's URL
  here: `CI run on the release SHA: <url>`. The launch drafts' break-it bullet may then
  link the deep-checks run; until a green run exists they name the jobs and cite no run.
- [ ] **Release dry run** — `gh workflow run release.yml -f version=<ver> --ref <branch>`
  is green: every asset built, packaged and verified (Linux, macOS and Windows jobs each
  run `verify-release-assets.sh --only-present` on their own assets).
- [ ] **Merge to main** — the README/site screenshots and docs resolve through `main`.
- [ ] **Pages** — after the merge, the `pages-build-deployment` run for `main` is green and
  https://singhpratech.github.io/gpuviewer/ (the README's "Website", the About box's URL)
  shows the release's site: the tagline and the three-program install block.
- [ ] **Tag** `v<ver>` on the merge commit; `release.yml` builds the draft and
  `verify-assets` re-verifies it; publish the draft (its notes carry the CHANGELOG
  section for the tag plus the install/signing notes).
- [ ] **crates.io** — publish in order: `gpuviewer-core` → `gpuviewer-history` →
  `gpuviewer-ipc` → `gpuviewer-tui`, `gpuviewer-gui`, `gpuviewer-tray`; then
  `cargo install gpuviewer-tui gpuviewer-gui gpuviewer-tray` on a clean machine.
- [ ] **Homebrew** — dispatch the tap's `bump.yml` by hand (`gh workflow run bump.yml -R
  singhpratech/homebrew-tap`; the daily schedule is a backstop, not the release path):
  it moved the formula after its Linux `brew audit`/`install`/`test`, and the macOS
  `test.yml` it dispatches passed; `brew install singhpratech/tap/gpuviewer`. While the
  tap's Actions tab still shows no `schedule` run, the docs must not promise a bump
  "within a day".
- [ ] **Repository metadata** — description = the tagline
  (`gh repo edit --description "…"`), topics include `gpu`, `gui`, `iced`, `tui`,
  `monitoring`; the `hardware-report` issue label exists (`gh label create
  hardware-report`) so the hardware-report template's reports are filterable.
- [ ] **Launch** — post the drafts in `docs/launch/` (README.md there says where and in
  which order), after re-reading each against the release: every number and claim must
  still be true at the tagged SHA.
