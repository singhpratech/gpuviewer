//! `--json`: the NDJSON v1 wire structs (`docs/spec/ndjson-v1.md`) and the stream loop,
//! ending with the `recording_stopped` mark as the final line.

use super::*;

/// NDJSON v1 envelopes (docs/spec/ndjson-v1.md; conformance: tests/ndjson_contract.rs).
/// Each stdout line carries `"v":1` and a `"type"` discriminator so consumers can route
/// lines without guessing from field shapes. `"v"` bumps only on breaking change.
#[derive(Serialize)]
pub(super) struct FrameLine<'a> {
    pub(super) v: u8,
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    pub(super) ts_ms: u64,
    pub(super) devices: Vec<WireDevice<'a>>,
    /// Whole-host CPU/RAM this tick (additive): always present as a key, `null` when the
    /// host could not be read. Never part of the device array — the host is not a GPU.
    pub(super) host: Option<&'a gpuviewer_core::HostSample>,
    /// The sleep the collector takes before the NEXT frame, ms (additive, 0.3). Equal to
    /// `--interval` normally; up to 5× (≤ 10 s) once every device has idled 60 ticks
    /// (adaptive backoff). A consumer's staleness rule must read this rather than assume
    /// the configured interval, or a deliberate backed-off gap reads as a stall.
    pub(super) cadence_ms: u64,
    /// Present but not monitored (additive, 0.3): every backend that FAILED and every
    /// board an initialized backend could not open, with the observed cause — the launch
    /// warnings, on every frame, so a viewer of the tray's re-broadcast (which never sees
    /// this process's stderr, and may join hours later) can still name a GPU it cannot
    /// show. Always present; `[]` when nothing is missing.
    pub(super) unmonitored: &'a [gpuviewer_core::Unmonitored],
}

/// A frame device on the wire: the collector's [`FrameDevice`] plus the additive `info`
/// object (the device's once-queried static facts — vendor, slowdown temperature, PCIe
/// maximum, and the honesty labels `source_caveat`/`process_hint`). A consumer needs
/// these to judge a reading (PCIe "below max", temperature "vs slowdown") or to say WHY
/// a metric is absent; the GUI reads them here because NDJSON is its only interface.
#[derive(Serialize)]
pub(super) struct WireDevice<'a> {
    #[serde(flatten)]
    pub(super) dev: &'a FrameDevice,
    /// `null` only if the device has no static info (never the case for a registered
    /// device today; kept nullable so a future source may omit it).
    pub(super) info: Option<&'a WireInfo>,
}

/// The `info` object (docs/spec/ndjson-v1.md "Device info object"). Every field nullable
/// except `vendor`/`backend`; absence means the source does not expose it.
#[derive(Serialize)]
pub(super) struct WireInfo {
    pub(super) vendor: gpuviewer_core::Vendor,
    pub(super) backend: String,
    pub(super) driver_version: Option<String>,
    pub(super) power_limit_mw: Option<u32>,
    pub(super) max_sm_clock_mhz: Option<u32>,
    pub(super) temp_slowdown_c: Option<f32>,
    pub(super) pcie_max_gen: Option<u32>,
    pub(super) pcie_max_width: Option<u32>,
    /// Power-limit range, temperature thresholds, top clocks, persistence/compute mode —
    /// every member nullable, with `absence` causes (additive, 0.3).
    pub(super) limits: gpuviewer_core::DeviceLimits,
    pub(super) process_hint: Option<String>,
    pub(super) source_caveat: Option<String>,
}

impl WireInfo {
    pub(super) fn of(i: &StaticInfo) -> Self {
        Self {
            vendor: i.vendor,
            backend: i.backend.clone(),
            driver_version: i.driver_version.clone(),
            power_limit_mw: i.power_limit_mw,
            max_sm_clock_mhz: i.max_sm_clock_mhz,
            temp_slowdown_c: i.temp_slowdown_c,
            pcie_max_gen: i.pcie_max_gen,
            pcie_max_width: i.pcie_max_width,
            limits: i.limits.clone(),
            process_hint: i.process_hint.clone(),
            source_caveat: i.source_caveat.clone(),
        }
    }
}

/// One line per event, emitted immediately after the frame line of the tick that produced
/// it — events are not embedded in the frame, so `tail`-style consumers can filter by
/// `"type"` alone.
#[derive(Serialize)]
pub(super) struct EventLine<'a> {
    pub(super) v: u8,
    #[serde(rename = "type")]
    pub(super) kind: &'static str,
    #[serde(flatten)]
    pub(super) event: &'a Event,
}

pub(super) fn run_json(
    mut engine: Engine,
    interval: Duration,
    once: bool,
    backoff: bool,
    unmonitored: &[gpuviewer_core::Unmonitored],
) -> Result<()> {
    // Static facts are queried once at startup; serialize them once per device id.
    let infos: std::collections::HashMap<DeviceId, WireInfo> = engine
        .static_infos()
        .iter()
        .map(|i| (i.id.clone(), WireInfo::of(i)))
        .collect();
    // The same adaptive backoff the TUI collector runs (`--no-backoff` turns it off): the
    // GUI's and the tray's live data come from THIS loop, so without it every desktop
    // session polled an idle GPU at full rate — the bottom #1291 harm, and ~4.7% of a core
    // on an idle laptop. Frame `ts_ms` stays the real sample time; the stretched sleep is
    // announced per frame as `cadence_ms` so consumers judge staleness honestly.
    let mut cadence = Backoff::new(backoff, interval, infos.len());
    loop {
        // The same panic firewall the TUI's collector thread runs behind: a panicked tick
        // emits its CollectorStall event line (an existing kind — the NDJSON contract is
        // untouched; the fact was already persisted/`--on-event`-fired inside the guard)
        // and the stream retries; a fatal panic ends the stream loudly — final stderr
        // line, nonzero exit — never by silently emitting nothing forever. A `--once` run
        // retries within the budget or dies loudly.
        let frame = match engine.tick_guarded() {
            TickOutcome::Frame(frame) => frame,
            TickOutcome::Panicked { event, fatal, .. } => {
                let line = serde_json::to_string(&EventLine {
                    v: 1,
                    kind: "event",
                    event: &event,
                })?;
                if !emit_line(&line) {
                    // Consumer gone: end the session (stop mark + tail), recording-only.
                    engine.finish();
                    return Ok(());
                }
                if fatal {
                    // The stream is still open on this path, so the session's stop mark
                    // goes out as the final line before the loud exit.
                    emit_stop_mark(&mut engine);
                    bail!(
                        "collector stopped: {MAX_CONSECUTIVE_PANICS} consecutive tick \
                         panics — stream ended (panic details on stderr above)"
                    );
                }
                if signals::sleep_or_shutdown(interval) {
                    emit_stop_mark(&mut engine);
                    return Ok(());
                }
                continue;
            }
        };
        let sleep = cadence.observe(&frame);
        engine.set_cadence(sleep);
        let mut lines = vec![serde_json::to_string(&FrameLine {
            v: 1,
            kind: "frame",
            ts_ms: frame.ts_ms,
            cadence_ms: sleep.as_millis() as u64,
            devices: frame
                .devices
                .iter()
                .map(|dev| WireDevice {
                    dev,
                    info: infos.get(&dev.id),
                })
                .collect(),
            host: frame.host.as_ref(),
            unmonitored,
        })?];
        for event in &frame.events {
            lines.push(serde_json::to_string(&EventLine {
                v: 1,
                kind: "event",
                event,
            })?);
        }
        for line in &lines {
            if !emit_line(line) {
                // The consumer hung up (`--json | head` is a normal way to grab a frame).
                // End the run cleanly, persisting the tail (and the session's stop mark —
                // recording-only here: stdout is already gone) like any other exit.
                engine.finish();
                return Ok(());
            }
        }
        if once {
            // The session ends here, and stdout is still open: the stop mark is the
            // stream's final line (the spec documents this emission choice), then the
            // partial tail persists like any other exit.
            emit_stop_mark(&mut engine);
            return Ok(());
        }
        // SIGTERM (`systemctl stop`), SIGINT, SIGHUP: the same clean end as `--once` — the
        // stream is still open, so the stop mark goes out as the final line.
        if signals::sleep_or_shutdown(sleep) {
            emit_stop_mark(&mut engine);
            return Ok(());
        }
    }
}

/// End the recording session and, when a stop mark was written, put it on the NDJSON
/// stream as the final event line. Emission is best-effort — `finish` already persisted
/// the mark, and a consumer that vanished between the last frame and this line loses
/// nothing from the recording.
pub(super) fn emit_stop_mark(engine: &mut Engine) {
    if let Some(event) = engine.finish() {
        if let Ok(line) = serde_json::to_string(&EventLine {
            v: 1,
            kind: "event",
            event: &event,
        }) {
            let _ = emit_line(&line);
        }
    }
}

// ===========================================================================================
// report subcommand — a plain-text (no ANSI) digest of recorded history.
// ===========================================================================================

#[cfg(test)]
mod tests;
