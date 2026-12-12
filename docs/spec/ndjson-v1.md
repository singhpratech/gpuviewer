# gpuviewer NDJSON contract, version 1

## Scope

This document specifies what `gpuviewer --json` writes to stdout. The stream is
[NDJSON](https://github.com/ndjson/ndjson-spec): one JSON object per line, `\n`-terminated,
no enclosing array. It is the machine-readable face of the flight recorder — everything the
TUI shows comes from the same collection tick that produces these lines.

Each tick emits exactly one **frame** line, followed immediately by zero or more **event**
lines for the events that tick produced. With `--once`, gpuviewer prints one frame line plus
that tick's event lines, then exits 0. Diagnostics go to stderr only; stdout carries nothing
but contract lines.

Every line carries `"v": 1` (the contract version this document describes) and a `"type"`
discriminator (`"frame"` or `"event"`), so consumers route lines without guessing from field
shapes.

The machine-checkable companion to this document is
[`ndjson-v1.schema.json`](./ndjson-v1.schema.json) (JSON Schema draft 2020-12). The
conformance suite is `crates/tui/tests/ndjson_contract.rs`, which runs the built binary and
asserts the output against this contract.

## Honesty notes (read before charting anything)

- **Every metric is nullable.** `null` means "this source does not expose it" (driver
  `NOT_SUPPORTED`, missing sysfs file, privilege wall, MIG mode) — a normal outcome, not an
  error. Consumers must treat `null` as "unavailable", never as zero.
- **`util_pct` is duty-cycle, not saturation.** It is the fraction of time at least one
  kernel was resident on the device — a GPU at "100%" may be far from compute- or
  bandwidth-bound. Do not present it as capacity used.
- **Engine-derived percent fields can exceed 100.** On Windows the WDDM source reads PDH
  GPU-engine counters with `PDH_FMT_NOCAP100` (silent capping would make summed numbers
  quietly wrong) and sums per-engine busy% across pids; sampling skew adds a little more.
  So `util_pct`, `encoder_pct`, `decoder_pct`, and per-process `util_pct` can honestly land
  above 100 from such sources. A value over 100 is real data, never corruption — consumers
  must not reject or "fix" it.
- **An unknown process list is `null`, never `[]`.** A failed process probe emits
  `"processes": null`. An empty array is a positive claim that nothing was attached, and
  the stream never makes that claim on the strength of a probe that did not answer. The
  same rule governs narration: no `process_exited` event is derived from a failed probe.
- **The process list may be incomplete.** Listing other users' processes requires
  privileges on most platforms; on WSL2 per-process GPU attribution is unavailable at the
  driver level. The device's `process_hint` (TUI-side) explains such gaps; absence of a
  process from the array is not proof it isn't using the GPU.
- **`throttle: null` is a blind spot, not quiet.** Sources that cannot observe throttle
  state emit `null`; an all-false `throttle` object is an observed "no throttle reason
  active". Alerting logic must not collapse the two.
- **Energy is per device, never per process.** `energy_mj` is the device's cumulative
  energy counter. No driver measures a single process's energy; a per-process figure built
  from it is only ever "device energy while it ran" — the integral of the whole device's
  power over that process's lifetime, which other processes sharing the device also drew.
  Consumers must not present it as the process's own consumption. The counter is
  reported faithfully but need not agree with integrating `power_mw` (an RTX 4090
  Laptop's NVML counter rose at ~31 W while `power_mw` read ~7 W at idle); gpuviewer's
  own "device energy while it ran" integrates `power_mw` — the same source as the power
  chart — and uses counter deltas only where power is `null`, saying so.
- **Events are two-tier.** `"confidence": "fact"` events assert observed state transitions
  plainly. `"confidence": "likely"` events are inferences, always hedged with "likely" in
  the title, and always carry the raw numbers behind the claim in `evidence`.

## Frame line

One per collection tick. Example (wrapped for readability — the stream never wraps):

```json
{"v":1,"type":"frame","ts_ms":1780000000000,"cadence_ms":1000,"devices":[
  {"id":"0000:01:00.0","name":"GeForce RTX 4090","mem_total_bytes":25769803776,
   "sample":{"ts_ms":1780000000000,"util_pct":97.2,"util_engine":null,
             "mem_used_bytes":21354232313,
             "power_mw":400176,"temp_c":74.1,"fan_pct":62.0,"sm_clock_mhz":2447,
             "mem_clock_mhz":10500,"encoder_pct":0.0,"decoder_pct":null,
             "throttle":{"thermal":false,"power_cap":false,"hw_slowdown":false,
                         "sync_boost":false,"other":false},
             "power_limit_mw":450000,"pcie_gen":4,"pcie_width":16,
             "ecc_uncorrected":null,"mem_bw_util_pct":41.0,"energy_mj":912345678,
             "pstate":0,"fan_rpm":null,"temp_junction_c":null,"temp_mem_c":null,
             "voltage_mv":null,"engines":null},
   "processes":[{"pid":4521,"name":"python","kind":"compute","mem_bytes":20620229113,
                 "util_pct":96.0,"cpu_pct":null,"container":null,
                 "cmdline":"python train.py --config big.yaml --hf-token=***",
                 "user":"alice","start_ms":1779999000000}]}
 ],
 "host":{"ts_ms":1780000000000,"cpu_pct":23.5,"mem_used_bytes":27917287424,
         "mem_total_bytes":67108864000}}
```

### Top-level fields

| field     | JSON type | nullable | semantics |
|-----------|-----------|----------|-----------|
| `v`       | integer   | no       | Contract version. `1` for everything in this document. |
| `type`    | string    | no       | `"frame"`. |
| `ts_ms`   | integer   | no       | Unix epoch milliseconds. One timestamp per collection frame — all devices in this line were sampled in the same tick. |
| `devices` | array of device objects | no | One entry per registered device, in stable order. May be empty if no device answered. |
| `host`    | object    | yes      | Whole-host CPU/RAM for this tick (below) — the CPU side a GPU stall is read against. The key is always present; `null` when the host could not be read at all (an object is only emitted when at least one of its metrics was observed). Additive. |
| `cadence_ms` | integer | no      | The sleep the collector takes before the NEXT frame, ms. Equal to `--interval` normally; once every device has idled for 60 consecutive ticks the adaptive backoff stretches it to 5× the interval (at most 10 s), and any activity snaps it back. `ts_ms` is always the real sample time — a backed-off gap is a real gap — and this field is how a consumer tells a deliberate stretched gap from a stall: judge staleness against `max(3 × cadence_ms, 5 s)`. `--no-backoff` pins it to the interval. Additive (0.3.0). |
| `unmonitored` | array of objects | no | What is present but NOT monitored this session, with the observed cause: every backend that failed to start (`backend_failed: true`, e.g. NVML loaded but `nvmlInit` failed, or NVML counts a GPU whose handle answers an error) and every board an initialized backend enumerated but could not open (`backend_failed: false`). Each object: `backend` (string, the registry name — `nvidia`, `amd`, `intel`, `wddm`, `apple`), `reason` (string), `backend_failed` (boolean). `[]` when nothing is missing; a backend that is simply not on this machine is never listed. The same facts as the launch warnings on stderr, carried on EVERY frame so a consumer that never sees this process's stderr (the tray's re-broadcast, a viewer joining hours later) can still say a GPU is there and why it is not shown. Additive (0.3.0): absent from older binaries, which then say nothing either way. |

### Device object

| field             | JSON type | nullable | semantics |
|-------------------|-----------|----------|-----------|
| `id`              | string    | no       | Stable device identity: PCI address (`0000:01:00.0`) for PCI devices; other devices use a prefixed key (e.g. `mock:0000:01:00.0`). Stable across ticks within a run. |
| `name`            | string    | no       | Marketing/product name as reported by the driver. |
| `mem_total_bytes` | integer   | yes      | Total device memory in bytes, so consumers can compute used/total without a second query. VRAM on discrete boards; on unified-memory devices (Apple Silicon) this is a **working-set budget**, not a VRAM capacity — the TUI labels it per device. `null` when the source does not expose it. |
| `sample`          | object    | yes      | This tick's metrics (below). `null` when the device failed to answer this tick — the device is still listed so consumers see the gap. |
| `processes`       | array of process objects | **yes** | Processes attached to this device this tick. `[]` means the list was read and was empty. `null` means the process probe **failed** — the list is unknown, not empty. Consumers must not treat `null` as "nothing running". May be incomplete when non-null (see honesty notes). |
| `info`            | object    | yes      | The device's static facts, queried once at startup and repeated on every frame (below). Lets a consumer judge a reading against its baseline (PCIe generation vs maximum, temperature vs slowdown) and say **why** a metric is absent. Additive. |

### Device info object

Static for the whole run. Every field except `vendor` and `backend` is nullable; `null`
means the source does not expose it — never a default.

| field              | JSON type | nullable | semantics |
|--------------------|-----------|----------|-----------|
| `vendor`           | string    | no       | `"nvidia"`, `"amd"`, `"intel"`, `"apple"`, or `"unknown"`. |
| `backend`          | string    | no       | The collector backend that owns the device (`"nvidia"`, `"amd"`, `"intel"`, `"wddm"`, `"apple"`, `"mock"`). |
| `driver_version`   | string    | yes      | Driver version as reported. |
| `power_limit_mw`   | integer   | yes      | The power limit read at startup, milliwatts. The **current** enforced limit is the sample's `power_limit_mw`. |
| `max_sm_clock_mhz` | integer   | yes      | Maximum SM/shader clock, MHz. |
| `temp_slowdown_c`  | number    | yes      | Temperature at which the driver starts thermal slowdown, °C. |
| `pcie_max_gen`     | integer   | yes      | Highest PCIe generation device and slot support together — the baseline `pcie_link_degraded` compares against. NVML only. |
| `pcie_max_width`   | integer   | yes      | Widest PCIe link reported. Shown, never judged (laptop boards wired x8 report x16). |
| `limits`           | object    | no       | Once-read limits and thresholds, every member nullable (additive, 0.3.1): `power_limit_default_mw` / `power_limit_min_mw` / `power_limit_max_mw` (mW); `temp_target_c` (NVIDIA GPU target, GPS_CURR else ACOUSTIC_CURR), `temp_max_op_c` / `temp_mem_max_op_c` (NVIDIA GPU_MAX / MEM_MAX), `temp_shutdown_c` (NVIDIA SHUTDOWN; amdgpu edge `temp*_emergency`), `temp_crit_c` (amdgpu edge `temp*_crit` — neither the slowdown knee nor shutdown), `temp_junction_crit_c` / `temp_junction_shutdown_c` / `temp_mem_crit_c` / `temp_mem_shutdown_c` (amdgpu per channel), all °C; `max_mem_clock_mhz` / `max_video_clock_mhz`; `persistence_mode` (bool, NVIDIA Linux); `compute_mode` (`"default"`, `"exclusive process"`, `"exclusive thread"`, `"prohibited"`); Intel's frequency table (additive, 0.3.2), MHz: `clock_floor_mhz` (RPn), `clock_efficient_mhz` (RP1 / xe RPe), `clock_min_cap_mhz` / `clock_max_cap_mhz` (the user-settable caps — a max cap below RP0 quietly slows the GPU), `clock_boost_mhz` (i915 only; xe has none); `absence` (field → cause code, like the sample's). Absent object from an older binary = all unknown. |
| `process_hint`     | string    | yes      | Why the process list may be incomplete or absent here (privilege wall, WSL2, macOS). `null` when there is nothing to explain. |
| `source_caveat`    | string    | yes      | A mandatory qualification for reading this source's numbers (WDDM's busiest-engine `util_pct`, Apple's working-set `mem_total_bytes`). `null` when none is needed. |

### Sample object

| field            | JSON type | nullable | semantics |
|------------------|-----------|----------|-----------|
| `ts_ms`          | integer   | no       | When this device was sampled (epoch ms). May trail the frame's `ts_ms` by collection latency. |
| `util_pct`       | number    | yes      | Device utilization, percent. Nominally 0–100, but engine-derived sources can exceed 100 (see honesty notes) — do not treat >100 as broken data. **Duty-cycle, not saturation** (see honesty notes). |
| `util_engine`    | string    | yes      | Name of the engine whose busy% `util_pct` reports, when utilization is an engine headline rather than a whole-device number (Windows WDDM: the busiest single engine, Task-Manager-comparable — e.g. `"3D"`, `"Copy"`; the engtype set is open). `null` where utilization is device-wide. |
| `mem_used_bytes` | integer   | yes      | VRAM in use, bytes. |
| `power_mw`       | integer   | yes      | Board power draw, milliwatts. |
| `temp_c`         | number    | yes      | Primary (edge/hotspot per source) temperature, °C. |
| `fan_pct`        | number    | yes      | Fan speed, 0–100. `null` on fanless parts (iGPUs) and where unexposed. |
| `sm_clock_mhz`   | integer   | yes      | Shader/SM clock, MHz. |
| `mem_clock_mhz`  | integer   | yes      | Memory clock, MHz. |
| `encoder_pct`    | number    | yes      | Video encoder utilization, percent. Nominally 0–100; engine-derived sources can exceed 100 (see honesty notes). |
| `decoder_pct`    | number    | yes      | Video decoder utilization, percent. Nominally 0–100; engine-derived sources can exceed 100 (see honesty notes). |
| `power_limit_mw` | integer   | yes      | The power limit the driver enforces **right now**, milliwatts. Re-read every tick because it changes under a running job (`nvidia-smi -pl`, a control panel, a power-capping policy); a change is narrated as `power_limit_changed`. Added additively under rules (b)/(c). |
| `pcie_gen`       | integer   | yes      | Current PCIe link generation. Links drop speed at idle by design, so a low value on an idle GPU is normal. NVML reports it; since 0.3.0 AMD discrete boards do too, read from the card's upstream port above its internal switch (the GPU function's own sysfs link files describe that switch, not the slot, and are never used). Intel, AMD APUs and topologies that cannot be walked stay `null`. Additive. |
| `pcie_width`     | integer   | yes      | Current PCIe link width, lanes. Reported, never judged (laptop boards wired x8 report a maximum of x16). Additive. |
| `ecc_uncorrected`| integer   | yes      | Uncorrectable ECC memory errors since the driver loaded (NVML volatile counter; AMD RAS `ras/umc_err_count` `ue:` since 0.3.0). `null` on parts without ECC or with ECC disabled — most consumer boards — and **never `0` for "no ECC"**. Additive. |
| `mem_bw_util_pct`| number    | yes      | Memory-controller busy percent (NVML `utilization.memory`): the fraction of the sample period device memory was being read or written. A **duty-cycle like `util_pct`, not bandwidth saturation**. Additive. |
| `energy_mj`      | integer   | yes      | Cumulative **device** energy counter, millijoules since the driver loaded (NVML total energy consumption). Resets with the driver, so only deltas between samples of one session mean anything. Never a per-process quantity (see honesty notes). Additive. |
| `pstate`         | integer   | yes      | Performance state, `0`–`15` (P0 = maximum performance, P15 = minimum), as the driver reports it. `null` where the source has no P-state notion. Additive. |
| `fan_rpm`        | integer   | yes      | Fan tachometer speed, RPM. Distinct from `fan_pct` (the commanded duty): a source may report either, both, or neither. `null` on fanless parts and where unexposed. Additive. |
| `temp_junction_c`| number    | yes      | Junction (hotspot) temperature, °C — the hottest on-die sensor; `temp_c` stays the primary reading. Additive. |
| `temp_mem_c`     | number    | yes      | Memory (VRAM/HBM) temperature, °C. `null` where unexposed (most consumer NVIDIA boards). Additive. |
| `voltage_mv`     | integer   | yes      | Core voltage, millivolts. Additive. |
| `engines`        | array of engine objects | yes | Per-engine busy percent for sources that expose engines separately. **Filled today by the Intel backend only** (i915 and xe: render/video/video-enhance/compute/copy; `--mock` simulates it on its Intel device); NVIDIA, AMD, WDDM and Apple sources emit `null`. Each element is `{"name": string, "pct": number}` — `name` as the source reports it (an open set, never normalized across vendors), `pct` a duty-cycle that, like other engine-derived percents, can exceed 100. `null` means "this source offers no per-engine split here" (not "one engine", not "idle") — **never `[]` standing in for "unknown"**. Consumers must not assume a backend that emits `null` today keeps doing so: more sources may fill it additively. Additive. |
| `ecc_corrected`  | integer   | yes      | Corrected (single-bit) ECC memory errors since the driver loaded: NVML volatile counter, or AMD RAS `ras/umc_err_count` `ce:` (memory block only — other RAS blocks are never summed in). `null` where ECC is absent or disabled, never `0` for "no ECC". Additive (0.3.0). |
| `retired_pages`  | integer   | yes      | Pages retired so far (single-bit + double-bit causes; NVML, pre-Ampere datacenter boards). `null` where the board has no page retirement. Additive (0.3.0). |
| `retired_pages_pending` | boolean | yes | `true` when a page retirement waits for the next driver reload. Additive (0.3.0). |
| `remapped_rows`  | object    | yes      | NVML row remapping (Ampere+; GeForce boards without ECC answer it too, so a zero there is the driver's count, not a memory-health check): `{"correctable": int, "uncorrectable": int, "pending": bool, "failed": bool}`, all keys always present. `null` where unsupported. Additive (0.3.0). |
| `bar1_used_bytes` / `bar1_total_bytes` | integer | yes | NVML BAR1 — the CPU-visible VRAM aperture (256 MiB without Resizable BAR). Not VRAM usage. Additive (0.3.0). |
| `gtt_used_bytes` / `gtt_total_bytes` | integer | yes | AMD GTT — system memory mapped for the GPU (`mem_info_gtt_*`). Its own reading: never added to `mem_used_bytes`. Additive (0.3.0). |
| `graphics_clock_mhz` | integer | yes   | NVML GRAPHICS-domain clock, MHz, read from its own domain (never `sm_clock_mhz` relabeled). Additive (0.3.0). |
| `video_clock_mhz` | integer  | yes      | NVML VIDEO (encode/decode) clock, MHz. Additive (0.3.0). |
| `pcie_tx_kb_s` / `pcie_rx_kb_s` | integer | yes | PCIe transmit / receive throughput, KB/s (NVML, a 20 ms device-side sample). **Opt-in**: `null` (with `absence` cause `"opt_in"`) unless gpuviewer runs with `--pcie-throughput` or config `pcie_throughput = true`, because NVML blocks ~20 ms per direction per GPU per tick to measure it. Additive (0.3.0). |
| `media_pct`      | number    | yes      | Combined video-engine (VCN / multimedia) busy percent where the source cannot split encode from decode: AMD `gpu_metrics` `average_mm_activity` (v1.1–v1.3) or the busiest `vcn_activity` instance (v1.5). `encoder_pct`/`decoder_pct` stay `null` beside it (cause `"combined_in_media"`) — never a fabricated split. APU revisions are refused (unit ambiguity). Additive (0.3.0). |
| `rc6_pct`        | number    | yes      | Percent of the last interval the Intel GT spent in RC6 (power-gated sleep): i915 per-GT `rc6_residency_ms`, xe `gtidle/idle_residency_ms`. 0–100; `null` on the first sample (no interval yet) and on other vendors. Additive (0.3.0). |
| `mig`            | object    | yes      | NVIDIA MIG mode, **device-level only**: `{"enabled": bool, "pending_enabled": bool\|null, "instances": [ {"index": int, "name": string\|null, "mem_used_bytes": int\|null, "mem_total_bytes": int\|null} ]\|null}`. `pending_enabled` is non-null only when the mode changes at the next reset; `instances` is `null` when MIG is off. With MIG on, device-level `util_pct` is legitimately `null` (cause `"mig_enabled"`). `null` where MIG is unsupported (all GeForce). Additive (0.3.0). |
| `nvlink`         | array     | yes      | Per-link NVLink state, `[{"link": int, "active": bool}]`. `null` on boards without NVLink — never `[]` for "none". Additive (0.3.0). |
| `encoder_sessions` | integer | yes      | Active NVENC sessions (NVML encoder stats). `0` is an observed "none". Additive (0.3.1). |
| `encoder_fps` / `encoder_latency_us` | integer | yes | Average fps / encode latency (µs) across the active sessions; `null` when none runs (nothing to average — never `0`). Additive (0.3.1). |
| `clocks_event`   | object    | yes      | Share of the last interval each clocks-event (throttle) reason held the clocks, from NVML's cumulative duration counters differenced between ticks: `{sw_power_cap_pct, sync_boost_pct, sw_thermal_pct, hw_thermal_pct, hw_power_brake_pct}`, each 0–100 or `null` (unread, or a counter reset). `null` on the first sample (cause `first_sample`) and where no counter is readable. The `throttle` bitmask says WHETHER a reason is active at the read; this says HOW MUCH of the interval. Additive (0.3.1). |
| `throttle_detail` | array of string | yes | The limiters active now in the source's OWN terms, finer than the `throttle` buckets: Intel's reason files (`"PL1 (sustained power limit)"`, `"PL2 (burst power limit)"`, `"PL4 (peak current limit)"`, `"RATL (running-average thermal limit)"`, `"VR TDC (voltage-regulator current limit)"`, `"VR thermal alert"`, `"PROCHOT"`, `"thermal"`), NVIDIA's clocks-event bits (`"SW power cap"`, `"applications clocks setting"`, …). `[]` is an observed "none active"; `null` where `throttle` is `null` or the source names nothing finer (AMD, WDDM, Apple). Display text — match on `throttle` for logic. Additive (0.3.2). |
| `mem_reserved_bytes` | integer | yes | NVIDIA framebuffer memory the driver reserves for itself (NVML `nvmlMemory_v2_t.reserved`), bytes — neither used nor free, so total − used overstates free VRAM by this much. Additive (0.3.2). |
| `temp_margin_c`  | number    | yes      | NVIDIA thermal margin, °C (`nvmlDeviceGetMarginTemperature`, nvidia-smi's "GPU T.Limit Temp"): the distance to the driver's current thermal limit, which can sit below the slowdown threshold in `static.temp_slowdown_c` (an RTX 4090 Laptop measured its margin to the 87 °C target, slowdown 97 °C); negative past it. `null` on drivers without the call (cause `driver_too_old`) or boards answering NOT_SUPPORTED. Additive (0.3.2). |
| `pcie_replay_count` | integer | yes   | NVIDIA PCIe link replays (retransmissions) since the driver loaded. A count that keeps rising is link trouble (riser, slot, signal integrity). Additive (0.3.2). |
| `fbc_sessions`   | integer   | yes      | NVIDIA active frame-buffer-capture (NvFBC) sessions; `0` is an observed "none". Additive (0.3.2). |
| `fbc_fps` / `fbc_latency_us` | integer | yes | Average capture fps / latency (µs) across the active FBC sessions; `null` while none runs (never `0`). Additive (0.3.2). |
| `requested_clock_mhz` | integer | yes | Intel: the frequency the driver REQUESTS for the GT (i915 `gt_cur_freq_mhz`, xe `cur_freq`), MHz, beside the measured `sm_clock_mhz`. Only while the GT is awake and an actual-frequency file exists (cause `gt_asleep` otherwise). Additive (0.3.2). |
| `absence`        | object    | yes      | Why metrics are `null` **this sample**, where the backend observed the cause: `{ "<sample field>": "<cause code>" }`. Codes are an open set (consumers must tolerate new ones): `gt_asleep`, `needs_privilege`, `no_clients`, `client_churn`, `no_engine_counters`, `kernel_too_old`, `first_sample`, `integrated`, `tier_b_silent`, `tier_c_off`, `tier_c_no_reading`, `key_absent`, `not_supported`, `query_failed`, `driver_too_old`, `mig_enabled`, `opt_in`, `perfdata_unavailable`, `perfdata_zero`, `combined_in_media`, `no_fan`, `no_util_sample` (per process: NVML returned no utilization sample for it since the last tick — it ran no GPU work), `proc_unreadable` (per process: its `/proc` entry is not visible to this user), `energy_as_power` (Intel: the hwmon energy counter exists and is read as `power_mw` on its one channel's scope, not re-labeled as device energy), `unit_undocumented` (AMD: `gpu_metrics` carries an energy accumulator whose unit is undocumented and differs by ASIC — present, deliberately not converted), `no_ecc` (NVIDIA: NVML answered `remapped_rows`/`retired_pages`, but the board's ECC counter does not — not shown, since no error detection backs the count). A null field with no entry here falls back to the per-source structural reason (`gpuviewer doctor`). `null` when nothing was observed. Additive (0.3.0). |
| `throttle`       | object    | yes      | Decoded throttle reasons. When present, an object of five booleans, all always present: `thermal`, `power_cap`, `hw_slowdown`, `sync_boost`, `other` (unknown future driver bits land in `other`, never dropped). **`null` means the source cannot observe throttling at all** (Windows cross-vendor WDDM counters, macOS, a failed NVML query) — treat it as "unknown", never as "not throttling": an all-false object is an *observation* of quiet, `null` is a blind spot. |

### Process object

| field       | JSON type | nullable | semantics |
|-------------|-----------|----------|-----------|
| `pid`       | integer   | no       | OS process id. |
| `name`      | string    | no       | Process name (comm); best-effort, may be a fallback like the pid when unreadable. |
| `kind`      | string    | no       | One of `"compute"`, `"graphics"`, `"both"`, `"unknown"`. |
| `mem_bytes` | integer   | yes      | Device memory attributed to this process, bytes. `null` where the driver cannot attribute it (e.g. WDDM, WSL2). |
| `util_pct`  | number    | yes      | Per-process GPU utilization, percent. Nominally 0–100; engine-derived sources can exceed 100 (see honesty notes). Weak semantics under concurrency on some drivers — treat as indicative. |
| `cpu_pct`   | number    | yes      | Process CPU usage as % of one core (`100.0` = one full core; can exceed 100 on multithreaded processes). `null` when unknown. |
| `container` | string    | yes      | Container identity when the process runs in one, e.g. `"docker:1a2b3c4d5e6f"`. `null` for host processes or when unknown. Cut at 64 UTF-8 bytes (a longer LXC name ends in `…`). |
| `cmdline`   | string    | yes      | Command line, e.g. `"python train.py --config big.yaml"`: argv0 reduced to its basename, values of secret-looking arguments (`--*token*`, `--password`, `*_API_KEY=`, URL userinfo) replaced with `***`, capped at 240 characters and 720 UTF-8 bytes (an ellipsis marks a cut). `null` when unreadable (another user's process, a kernel thread) and on Windows/macOS today. Additive. |
| `user`      | string    | yes      | Owning user's name, resolved from the process's uid. `null` when unreadable or unresolvable — never a guessed name. Cut at 64 UTF-8 bytes (a longer name ends in `…`). Additive. |
| `start_ms`  | integer   | yes      | Process start time, epoch ms, from the OS's own record of the process (e.g. `/proc/<pid>/stat`) — **not** when gpuviewer first saw it, so a process older than the session is never implied to have started with it. `null` when unreadable. Additive. |
| `ppid`      | integer   | yes      | Parent process id (`/proc/<pid>/stat`), the edge of the TUI's process tree. `null` when unreadable and on Windows/macOS today. Additive (0.3.0). |
| `host_mem_bytes` | integer | yes   | The process's HOST (CPU-side) resident memory, bytes (`/proc/<pid>/statm`). Never GPU memory, never added to `mem_bytes`. `null` when unreadable and on Windows/macOS today. Additive (0.3.0). |
| `enc_pct` / `dec_pct` | number | yes | This process's share of the video encoder / decoder, percent (NVML per-process utilization samples, Linux only). Same weak-under-concurrency semantics as `util_pct`. `null` on every other source. Additive (0.3.0). |
| `mem_bw_util_pct` | number | yes | This process's share of the GPU's memory **bandwidth** (memory-controller busy time), percent — NVML's per-process utilization samples' `memUtil` (Linux only; nvitop's %GMBW), the per-process half of the device's `mem_bw_util_pct`. Not memory used (that is `mem_bytes`). Same weak-under-concurrency semantics as `util_pct`; `null` on every other source. Additive (0.3.2). |
| `gpu_sysmem_bytes` | integer | yes | GPU buffers this process holds in **system RAM** (Intel fdinfo: i915 `drm-total-system0`, kernel 6.8+; xe `system` + `gtt` placements). Never VRAM, never added to `mem_bytes` — an integrated GPU has no VRAM, so its processes' `mem_bytes` stays `null` (cause `integrated`). `null` where the source has no such region. Additive (0.3.1). |
| `absence` | object | omitted | Why a process column is `null`, where the backend observed it: `{ "<process field>": "<cause code>" }` (same open code set as the sample's — `no_util_sample`, `first_sample`, `proc_unreadable`, `integrated`, `not_supported`, `query_failed`, …). Omitted when nothing was observed. Additive (0.3.1). |

### Host object

| field             | JSON type | nullable | semantics |
|-------------------|-----------|----------|-----------|
| `ts_ms`           | integer   | no       | The frame's `ts_ms` (one timestamp per collection frame). |
| `cpu_pct`         | number    | yes      | Whole-host CPU busy percent across **all** cores, 0–100 (100 = every core busy) — unlike the process `cpu_pct`, which is percent of **one** core. `null` until two readings exist to difference, and where unreadable. |
| `mem_used_bytes`  | integer   | yes      | Host RAM in use (total minus available), bytes. |
| `mem_total_bytes` | integer   | yes      | Host RAM total, bytes. |

## Event line

Zero or more per tick, each emitted immediately **after** the frame line of the tick that
produced it. Example:

```json
{"v":1,"type":"event","ts_ms":1780000000000,"device":"0000:01:00.0",
 "kind":"throttle_start","severity":"warning","confidence":"fact",
 "title":"GPU0 began throttling (thermal) — clocks 2520→1815 MHz",
 "evidence":"throttle bits: [thermal]; 84°C vs 84°C slowdown threshold"}
```

| field        | JSON type | nullable | semantics |
|--------------|-----------|----------|-----------|
| `v`          | integer   | no       | Contract version, `1`. |
| `type`       | string    | no       | `"event"`. |
| `ts_ms`      | integer   | no       | When the event was derived (epoch ms; the sample timestamp that triggered it). |
| `device`     | string    | no       | The `id` of the device this event belongs to (matches a frame device `id`). |
| `kind`       | string    | no       | Event kind, snake_case — full list below. |
| `severity`   | string    | no       | `"info"`, `"warning"`, or `"critical"`. |
| `confidence` | string    | no       | `"fact"` (observed state transition) or `"likely"` (inference, hedged in `title`). |
| `title`      | string    | no       | One-line human narration. Inference titles always contain "likely". |
| `evidence`   | string    | no       | The raw numbers behind the narration, always auditable. |

### `kind` values

Emitted today:

| kind               | confidence | meaning |
|--------------------|------------|---------|
| `throttle_start`   | fact       | A performance-limiting throttle reason became active (idle clock-down is not throttling). |
| `throttle_end`     | fact       | All throttle reasons cleared. "Recovered" is only claimed when clocks actually returned near pre-throttle levels. |
| `process_attached` | fact       | A new process appeared in a device's process list. Suppressed on the very first observation (those processes were already there). |
| `process_exited`   | fact       | A process left a device's process list. |
| `vram_pressure`    | likely     | VRAM usage is high and climbing; the title extrapolates a time-to-full. A linear extrapolation, hence an inference. |
| `idle_gap`         | likely     | The device sat idle after sustained activity while a large allocation stayed attached — likely a dataloader or checkpoint stall. |
| `collector_stall`  | fact       | gpuviewer's own collection loop fell behind its tick cadence; the recording has a hole that must not masquerade as device idleness. |
| `history_reset`    | fact       | Recorded history was truncated or restarted; the discontinuity is the recorder's, not the device's. |
| `hang_suspected`   | likely     | A device stopped answering queries while a workload was attached — possibly a hung kernel or driver. |
| `cpu_spillover`    | likely     | A GPU-attached process is burning CPU while the GPU sits idle — the classic CPU-bound dataloader. |
| `device_lost`      | fact       | A registered device stopped answering its dynamic probe for 5 consecutive ticks; the device stays in `devices` with `sample: null`. Only the silence is asserted — the cause (driver reset, unplug, library death) is not. Added additively under rules (b)/(c). |
| `device_returned`  | fact       | A device previously declared lost answered again. The samples between loss and return were never collected; that gap stays blank in history, never zero-filled. Added additively under rules (b)/(c). |
| `recording_started` | fact      | A recording session began folding history into the database — recorder lifecycle, not device behavior; only emitted when persistence is on. `evidence` carries the binary version, tick interval, backend names/device count, and database name. If the previous session never wrote its stop mark, the title says so: it ended uncleanly (crash, kill, or power loss) and the gap size is unknowable. Rides the first frame after startup. Added additively under rules (b)/(c). |
| `recording_stopped` | fact      | The recording session ended cleanly; time after this mark is gpuviewer not running, never the GPU sitting idle. Emission choice: this line is the stream's final event when stdout is still open at shutdown (`--once`, a fatal collector stop); after a consumer hangup the stream is already gone, so the mark is recording-only. A killed process writes no mark at all — the next `recording_started` narrates that. Added additively under rules (b)/(c). |
| `recording_degraded` | fact | History writes started failing (disk full, permissions, file removed; `critical`), or started working again (`warning`, with the count of lost writes). Also (`warning`): the history writer fell behind and shed its oldest pending per-process rows, and later caught up (with the total shed). The live view keeps running in every case; this event is how the stream says a period is not (fully) recorded. |
| `host_suspended` | likely | Between two ticks the wall clock advanced at least 30s more than the monotonic clock (which stops during suspend): the machine very likely slept, so the gap is the host asleep — not the GPU idle, and not gpuviewer stopped. `likely` because a forward wall-clock step looks identical. Info. Added additively under rules (b)/(c). |
| `power_limit_changed` | fact | The enforced power limit moved by at least 1 W between two observations; the title carries both values. Warning when lowered (it caps clocks), Info when raised. Who changed it is never claimed. Additive. |
| `pcie_link_degraded` | likely | The GPU stayed ≥50% busy for an unbroken minute while its PCIe link generation sat below the reported maximum. Only the generation is judged (see `pcie_width`), only under load (idle downclocking is normal), and it narrates once per episode. A riser, a loose seat, or signal integrity are the usual causes — never asserted. Additive. |
| `ecc_error` | fact | The uncorrectable-ECC counter rose (Critical), or was already non-zero at the session's first observation (Warning). Straight from the driver counter. Additive. |
| `xid_error` | fact | The NVIDIA kernel driver logged an Xid error for this device; the title quotes the driver's own description and the evidence carries the raw kernel-log line. Repeats of the same Xid within a minute are folded and counted into the next narration. Requires a readable kernel log (CAP_SYSLOG, or `kernel.dmesg_restrict=0`); without one, no Xid events are emitted — `gpuviewer doctor` says which applies. Additive. |

## Report object (`gpuviewer report --json`)

Not part of the `--json` stream: `gpuviewer report --json` prints exactly ONE line, a
`"type": "report"` object with `"v": 1`, the same versioning and compatibility promise as
stream lines (a stream consumer skips it by rule (c)).

| Field     | Type    | Nullable | Meaning |
|-----------|---------|----------|---------|
| `v`       | integer | no       | `1`. |
| `type`    | string  | no       | `"report"`. |
| `from_ms` / `to_ms` | integer | no | The window, unix ms, inclusive. |
| `devices` | array of report-device objects | no | Every device the history knows, ordered by id. |
| `events`  | array of event objects (the event line shape minus `v`/`type`) | no | The window's events, oldest first. |

Report-device object: `id` (string), `name` (string), `has_samples` (bool — false when the
window holds no rollups for this device; every number below is then `null`),
`util_avg_pct` (number, nullable: the frame-weighted mean — each bucket's average weighted
by its frame count), `util_max_pct`, `temp_max_c` (number, nullable), `mem_max_bytes`
(integer, nullable: the peak — max of the buckets' maxima), `throttle_buckets` (integer, **nullable**: rollup buckets in which throttling was
observed; `null` when no bucket in the window could observe the throttle state at all —
WDDM, Apple, a NOT_SUPPORTED board — because "never observable" is not "0 throttled"),
`throttle_observed_buckets` (integer: buckets in which the throttle state was readable; `0`
together with a `null` count means unobservable), and `bucket_s` (integer, nullable: 60 when
the counts are 1-minute buckets, 10 when only 10 s rows cover the window). `throttle_buckets`
became nullable and the last two fields were added in 0.3.0.

Additive in 0.3.0 with history schema v5, every one nullable (`null` = never recorded in
the window: a pre-v5 recording, or a source without the reading — never `0` standing in
for unknown): `ecc_uncorrected_first` / `ecc_uncorrected_max` and `ecc_corrected_first` /
`ecc_corrected_max` (the driver's cumulative counters — earliest recorded value in the
window and highest, so `max > first` is a recorded rise), `retired_pages_max`,
`remapped_rows_max` (correctable + uncorrectable), `bar1_used_max_bytes` and
`gtt_used_max_bytes` (peak use, bytes).

## Compatibility promise

These rules are the contract; the conformance suite enforces the shape, this section
defines what may change:

- (a) `"v"` bumps **only** on breaking change.
- (b) Additive fields may appear in any release without a bump.
- (c) Consumers **must** ignore unknown fields, unknown `"type"` values, and unknown
  `"kind"` values.
- (d) Field removals/renames/type changes never happen within a major `"v"`.

Corollary: a consumer written against this document keeps working, unmodified, for the
lifetime of `"v": 1`. New event kinds and new fields arrive silently; anything that would
break you arrives as `"v": 2` lines, which rule (c) tells you to skip until you upgrade.

## Consumer recipes

**Alert on events with jq** — frames are noise here; route by `type`:

```sh
gpuviewer --json | jq -r 'select(.type=="event") | "[\(.severity)] \(.title)"'
```

**A python loop** — note the contract-mandated tolerance of unknown shapes:

```python
import json, subprocess

proc = subprocess.Popen(["gpuviewer", "--json"], stdout=subprocess.PIPE, text=True)
for line in proc.stdout:
    msg = json.loads(line)
    if msg.get("v") != 1:
        continue  # rule (c): skip versions you don't speak
    if msg.get("type") == "frame":
        for dev in msg["devices"]:
            util = (dev.get("sample") or {}).get("util_pct")  # nullable, like everything
            print(f'{dev["id"]}: util={util}')
    elif msg.get("type") == "event":
        print(f'{msg["severity"]}: {msg["title"]}')
    # unknown "type": ignore, per the compatibility promise
```

**Poor man's flight recorder** — NDJSON is append-friendly, so a file is a replayable log:

```sh
gpuviewer --json >> gpu-$(date +%F).ndjson
# later: what throttled overnight?
jq -r 'select(.kind=="throttle_start") | .title' gpu-2026-06-06.ndjson
```
