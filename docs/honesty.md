# The honesty contract

A flight recorder you can't trust is decoration. Every rule below exists because a
confidently-wrong number would kill the whole premise, and each one is enforced in code
and covered by tests — they are not aspirations.

- **Facts vs inferences.** Every event carries `confidence: fact | likely`. Facts (a
  throttle bit set, a process gone from the list) are asserted plainly. Inferences (stall,
  hang, spillover, OOM ETA) always read as hedged and carry an `evidence` field with the raw
  numbers — visible in the TUI, the GUI, the digest, and the JSON stream.
- **"Utilization" is duty-cycle, not saturation.** It measures the fraction of time at least
  one kernel was resident — a GPU at "100%" may be nowhere near compute- or bandwidth-bound.
  It is never presented as capacity used.
- **Absence is a normal outcome, not an error.** Every metric is nullable. Driver
  `NOT_SUPPORTED`, missing sysfs/hwmon files, MIG mode, and privilege walls render as
  "unavailable" — never zero, never a crash. Where the reason is knowable it is explained
  in-UI: on WSL2, per-process GPU attribution is unavailable *at the driver level* and the
  process pane says so; without root/`CAP_SYS_PTRACE`, fdinfo can only attribute your own
  processes and the pane shows a "your processes only" hint rather than pretending the list
  is complete. Out-of-range sysfs readings (an AMD utilization of 250%, a power value too
  large to represent) read as unavailable, not as a plausible-looking number.
- **Unrecorded time renders blank.** On the timeline and every chart, a gap in the recording
  is a visible hole — never interpolated, never painted as zero activity.
- **The recorder reports on itself.** A slow driver probe, a missed tick, a pause, or the
  host going to sleep becomes a recorded event ("collection stalled … the data gap is
  recorded", "host likely asleep for 6h 12m") — a hole in the recording never masquerades
  as the GPU having gone quiet. A quarantined-and-recreated history file is narrated as a
  history reset, for the same reason. When the disk fills up, recording is narrated as
  degraded and collection keeps going; the stop mark says whether the tail was actually
  saved. `systemctl stop`, Ctrl-C, a burst of signals, a closed terminal and a dropped SSH
  session all end the session cleanly, so its stop mark lands and the next session does not
  misreport it as a crash.
- **A healthy history is never thrown away.** Only a file that is provably corrupt is
  renamed aside (never deleted). A file that is read-only, busy, on a full disk, or written
  by a newer gpuviewer is left byte-for-byte untouched, and gpuviewer says why.
- **Polling must not perturb what it measures.** Idle GPUs are polled on a stretched cadence
  (up to 5× the interval, capped at 10 s) to cut the wakeups polling causes; the effective
  cadence is shown in the footer rather than hidden; `--no-backoff` opts out. Fewer reads is
  what is measured — whether that lets a laptop's dGPU actually power down is not, and is
  not claimed ([performance](performance.md#gpu-sleep-not-measured)).
- **Self-impact is measured, not assumed.** On the dev machine (RTX 4090 Laptop + Intel
  iGPU, two backends polled at a 1 s interval), 60 s of headless recording cost
  1.6 CPU-seconds — about 2.7% of one core — at about 25 MiB RSS. The full TUI measured
  about 2.8% and 5.8% of one core in two separate 60 s runs (24–31 MiB RSS). Numbers vary
  with GPU count, driver, and kernel; remeasure yours with
  `/usr/bin/time -v gpuviewer --json > /dev/null`.
- **Per-process energy is not measurable — so it is never shown.** No driver meters one
  process's energy. The process detail shows **device energy while it ran**: the whole
  device's power integrated over the time the process was attached, with "(shared with N
  other processes)" when others were on the GPU, "(power unobserved for … of it)" for
  gaps, and "—" when power can't be read. Replay's figure is marked "~… (from 10s power
  averages)".
- **"Seen for" is what was observed, not a lifetime claim.** An exited process shows the
  span gpuviewer saw it for and "gone by" (the first frame it was missing — the exact exit
  time is unknowable). A process already running when gpuviewer started is flagged as such;
  nothing implies data from before gpuviewer was watching.
- **Inferences stay labeled everywhere.** The tab badge reads `VRAM pressure (likely)`;
  a source that cannot report throttling gets no badge at all rather than a reassuring one.
- **Mock data is always labeled.** The footer says "(mock data)" — the GUI says "Simulated
  data" — exactly when the data is mock, including replays of mock recordings, and mock/demo
  runs record to separate database files, never your real history.
- **Shared files carry no secrets by default.** Secret-looking command-line arguments are
  redacted the moment they are read, and an exported `.gpvr` leaves command lines out
  entirely unless you pass `--keep-cmdline`.
- **No vendor SDK is hard-linked, no vendor CLI is exec'd.** NVML is loaded at runtime; AMD
  and Intel are read straight from the kernel's sysfs/fdinfo interfaces.
- **Unverified hardware is labeled as unverified.** The Apple Silicon IOKit/IOReport
  readings say "not yet verified on real Apple Silicon hardware" until they are, and the
  README's platform table says which platforms have run on real hardware and which have only
  been compiled and tested in CI.
- **The marketing follows the same rules.** No benchmark claims, no "fastest", no numbers
  that were not measured. Comparisons with other tools are our reading of their docs and are
  marked where we are unsure — corrections are welcome.
