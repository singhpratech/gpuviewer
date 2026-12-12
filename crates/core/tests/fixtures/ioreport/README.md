# IOReport / Apple-telemetry fixtures

**All but two of these fixtures are SYNTHETIC** — hand-written for deterministic tests of
the pure parsing/maths layer in `crates/core/src/apple.rs` (`apple::parse`), not captured
from real hardware. The exceptions are `channels-paravirt-macos15.txt`, a verbatim capture
from the CI runner, and `perfstats-paravirt-macos15.txt`, real values from that runner
transcribed into the `stat|` line form (see below). They deliberately include decoy entries that a wrong code path would match
(`CPU Energy`, `GPU SRAM Energy`, a `GPUPH` under the wrong subgroup, `Device Utilization
at cur p-state`). Per the repo's fixture policy, replace/augment them with real captures
per chip and macOS release once hardware passes through the manual pre-release checklist.

Channel inventories, unit labels, and the residency/DVFS pairing model are based on
macmon's `sources.rs` (MIT) — the prior art named in `docs/design/cross-platform.md` §4.1.

## How to capture real fixtures

On any Apple Silicon Mac with gpuviewer installed (what the hardware-report form asks
for):

```sh
gpuviewer doctor --capture ~/gpv-capture
```

It writes `ioreport/channels.txt` (`channel|` lines), `ioreport/perfstats.txt` (`stat|`
lines) and `ioreport/voltage-states9.hex` in exactly the formats below
(`apple::capture`, round-trip tested against these fixtures); a source that did not
answer gets its file with a `# absent: …` line. Rename them to the
`<kind>-<chip>-<macos>` names below when committing. GPUPH residency (`state|`) is still
not captured (it needs two IOReport samples and the raw delta).

From a checkout, the one-off CI probe does the channel part too (manual `macos-probe`
job, or locally on a Mac):

```sh
cargo run -p gpuviewer-core --example macos_probe
ioreg -r -c IOAccelerator -d 2     # Tier B PerformanceStatistics ground truth
```

The probe prints `channel|…` lines in exactly the format below — commit its output
verbatim as `channels-<chip>-<macos>.txt`.

For Tier B, the macOS-only test that drives the real backend prints the live
PerformanceStatistics dictionary as `stat|…` lines (plus one `apple-ci|tick=…` line per
tick); commit the `stat|` lines verbatim as `perfstats-<chip>-<macos>.txt`:

```sh
cargo test -p gpuviewer-core --lib apple_backend_real -- --nocapture
```

Residency (`state|…`) captures are still hand-made; `voltage-states9` comes from
`doctor --capture` above.

## File formats (must stay line-compatible with `apple::parse` and the probe)

- `channels-*.txt` — one IOReport channel per line:
  `channel|<group>|<subgroup>|<name>|<unit>` (empty fields allowed; `|` has never been
  observed inside a name — if Apple ever ships one, the parser drops that line and the
  fixture must record the fact here).
- `gpuph-*.txt` — one GPUPH performance-state residency per line, as an **interval
  delta** (i.e. `IOReportCreateSamplesDelta` output, not cumulative counters):
  `state|<name>|<delta_ticks>`.
- `perfstats-*.txt` — one IOAccelerator `PerformanceStatistics` number entry per line:
  `stat|<key>|<value>` (the value is the LAST `|` field, so keys may contain `|`;
  non-numeric lines are skipped, as non-number CF values are on the live path).
- `voltage-states9-*.hex` — the raw IOKit pmgr `voltage-states9` property blob as hex
  bytes (whitespace/`#`-comments ignored): little-endian `(u32 freq, u32 voltage)` rows.
  Frequency units have churned per chip family (Hz observed on M1-era; kHz elsewhere) —
  the decoder normalizes by magnitude, and each chip's fixture pins its unit.

## Current fixtures

- `channels-m2.txt` — single-die inventory (M1/M2-shaped): `GPU Energy` in **mJ** under
  `Energy Model`, `GPUPH` under `GPU Stats`/`GPU Performance States`, plus decoys.
- `channels-m2-ultra.txt` — Ultra two-die inventory: `DIE_0_`/`DIE_1_` prefixes on both
  the energy and GPUPH channels (contains-matching coverage).
- `channels-m4-nj.txt` — future-chip shape reporting **nJ** (unit must be read from the
  channel's own label, never assumed).
- `gpuph-m2.txt` — interval residencies: 1,000,000 total ticks, 600,000 on `OFF`
  → 40% active; P-state ticks pair with `voltage-states9-m2.hex` → 798 MHz weighted.
- `voltage-states9-m2.hex` — 5 DVFS rows in **Hz** plus the leading all-zero "off" row
  every observed chip ships (must be dropped, not read as 0 MHz).
- `voltage-states9-khz-synthetic.hex` — synthetic kHz + already-MHz rows exercising the
  magnitude-based unit normalization branches.
- `channels-paravirt-macos15.txt` — **REAL**, not synthetic: the verbatim 116-channel
  inventory of the macos-15 Actions runner (Apple Virtualization.framework guest),
  captured by the `macos-probe` job on 2026-08-09. It carries no planted decoys — it is
  whatever the machine reported. Neither Tier C GPU selector matches it (no `GPU Energy`,
  no `GPUPH`), which is what makes `None` the correct reading on CI rather than a parser
  bug; the `Internal Statistics` group that Tier B memory reads from IS present. If a
  future runner image starts exposing GPU channels, its test fails and the CI assertions
  get tightened to match reality (design §4.5). Recapture rather than hand-edit.
- `perfstats-m1.txt` / `perfstats-m2.txt` / `perfstats-m3.txt` — **SYNTHETIC**
  PerformanceStatistics dictionaries for M1/M2/M3-class chips. The KEY SETS are modeled on
  publicly posted `ioreg -r -c IOAccelerator -d 2` dumps (`Device`/`Renderer`/`Tiler
  Utilization %`, `In use system memory`, `Alloc system memory`, `In use system memory
  (driver)`, `Allocated PB Size`, `TiledSceneBytes`, `SplitSceneCount`, `recoveryCount`,
  `lastRecoveryTime`); the VALUES are hand-chosen and none was captured by this project.
  Planted cases: M1 = every Tier B key at mid load; M2 = an idle GPU (zeros must decode as
  `Some(0)`) plus the `Device Utilization at cur p-state` decoy; M3 = full load (100 is the
  inclusive bound) plus an out-of-range `Tiler Utilization %` of 250 (→ `None`, never
  clamped). Replace with real captures per chip/macOS release.
- `perfstats-paravirt-macos15.txt` — **TRANSCRIBED real values**: the PerformanceStatistics
  numbers recorded in `docs/design/cross-platform.md`'s 2026-08-09 addendum (macos-15
  runner, AppleParavirtDevice). Memory keys only — no utilization keys exist on the guest,
  so util must read `None`. Recapture from the CI test's `stat|` lines rather than
  hand-edit.
