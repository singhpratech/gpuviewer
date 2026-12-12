//! Redraw pacing for the live feed. Every message the window receives costs a full view
//! rebuild, layout and redraw, so frames are delivered in batches whenever a new frame
//! would change nothing that matters:
//!
//! - Anything that is not a frame (an event, a child start/exit, a stderr note) is
//!   delivered at once, flushing whatever was held before it.
//! - A frame is held only while the feed is QUIET — every device's utilization is unread
//!   or below [`QUIET_UTIL_PCT`] and no process came or went — for at least
//!   [`QUIET_AFTER`] frames in a row, or while the window shows a screen that draws no
//!   live chart ([`Mode::Background`]).
//! - On the CPU renderer (tiny-skia, no hardware adapter) busy Live frames are held too,
//!   for `App::cpu_hold_ms` (2–5 s by window size): every redraw there rasterizes the
//!   window on the CPU. So is a 4K-class window on a hardware renderer
//!   (`App::busy_hold_ms`, 4–5 s): presenting its 4–8 Mpx surface each second cost
//!   3.8% of a core on Xvfb. The chart caption says so, and the STALE check allows for it.
//! - Nothing is held longer than [`HOLD_MS`] (checked every [`TICK_MS`]), so the newest
//!   frame on screen is at most `HOLD_MS + TICK_MS` old — inside the 5 s floor of the
//!   STALE threshold, which therefore still only fires for a collector that went quiet.
//! - With no delivery for [`HEARTBEAT_MS`], a [`Feed::Tick`] is sent instead, so
//!   staleness, the recording status and toasts still refresh.
//!
//! Every held frame is still folded (in order) when the batch lands: pacing changes when
//! the window redraws, never what it knows.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::futures::channel::mpsc;
use iced::futures::{Stream, StreamExt};

use crate::procs::{ChildSpec, Feed};
use crate::wire::{Frame, Line};

/// Utilization below this (or unread) counts as quiet — the collector's own idle bar.
pub const QUIET_UTIL_PCT: f32 = 5.0;
/// Quiet frames in a row before holding starts (a burst that just ended still shows).
pub const QUIET_AFTER: u32 = 3;
/// The longest a frame is held before it is delivered.
pub const HOLD_MS: u64 = 3_000;
/// How often the pacer wakes to flush (no redraw unless something is due).
pub const TICK_MS: u64 = 1_000;
/// With nothing delivered for this long, a heartbeat [`Feed::Tick`] is sent.
pub const HEARTBEAT_MS: u64 = 5_000;

/// What the window shows, as far as pacing cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The live dashboard or overview: quiet frames are held, busy ones go at once.
    Live = 0,
    /// A screen with no live chart (timeline, replay, report, settings, a record): only
    /// the header reads live data, so every frame may be held.
    Background = 1,
}

/// The window's current [`Mode`] and CPU-renderer hold, shared with the pacer thread.
/// Deliberately invisible to `Hash`/`Eq`: it rides along in the subscription key, and
/// changing it must never restart the collector.
#[derive(Clone, Debug, Default)]
pub struct Pace(Arc<AtomicU8>, Arc<AtomicU64>);

impl Pace {
    pub fn set(&self, m: Mode) {
        self.0.store(m as u8, Ordering::Relaxed);
    }

    pub fn get(&self) -> Mode {
        if self.0.load(Ordering::Relaxed) == Mode::Background as u8 {
            Mode::Background
        } else {
            Mode::Live
        }
    }

    /// How long busy Live frames may be held (`App::busy_hold_ms`; 0 = never).
    pub fn set_busy_hold(&self, ms: u64) {
        self.1.store(ms, Ordering::Relaxed);
    }

    pub fn busy_hold(&self) -> u64 {
        self.1.load(Ordering::Relaxed)
    }
}

impl std::hash::Hash for Pace {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

impl PartialEq for Pace {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Pace {}

/// The batching state machine (pure: the caller supplies the clock).
#[derive(Debug, Default)]
pub struct Pacer {
    held: Vec<Feed>,
    held_since: Option<u64>,
    last_delivery: Option<u64>,
    quiet_run: u32,
    last_pids: Option<BTreeSet<(String, u32)>>,
    /// The hold for busy Live frames (see [`Pacer::set_busy_hold`]).
    busy_hold_ms: u64,
    /// The hold the frames held now were taken for: the shortest of theirs.
    held_limit: u64,
}

impl Pacer {
    /// When every redraw is expensive (the CPU renderer, a 4K-class window) hold BUSY
    /// Live frames too, for up to `ms` (0 = hold only quiet ones). Events still go at once.
    pub fn set_busy_hold(&mut self, ms: u64) {
        self.busy_hold_ms = ms;
    }

    /// How long a frame may be held: a quiet frame (or any frame on a screen with no
    /// live chart) up to [`HOLD_MS`] or the busy hold if longer; a busy frame for the
    /// busy hold exactly — the caption names that period, so it must be the real one.
    fn hold_ms(&self, quiet: bool) -> u64 {
        if quiet {
            HOLD_MS.max(self.busy_hold_ms)
        } else {
            self.busy_hold_ms
        }
    }

    /// One item from the source at `now_ms`; returns what to deliver now (0, 1 or 2
    /// items: a flushed batch and/or the item itself).
    pub fn push(&mut self, item: Feed, now_ms: u64, mode: Mode) -> Vec<Feed> {
        match item {
            Feed::Tick => self.tick(now_ms),
            Feed::Line(Line::Ignored) => Vec::new(),
            Feed::Line(Line::Frame(f)) => {
                let quiet = self.observe(&f) || mode == Mode::Background;
                let limit = self.hold_ms(quiet);
                let recent = self
                    .last_delivery
                    .is_some_and(|t| now_ms.saturating_sub(t) < limit);
                let hold = recent && limit > 0;
                self.held.push(Feed::Line(Line::Frame(f)));
                if hold {
                    if self.held_since.is_none() {
                        self.held_since = Some(now_ms);
                        self.held_limit = limit;
                    }
                    self.held_limit = self.held_limit.min(limit);
                    Vec::new()
                } else {
                    self.flush(now_ms).into_iter().collect()
                }
            }
            other => {
                // Not a frame: it matters now, and so does everything before it.
                let mut out: Vec<Feed> = self.flush(now_ms).into_iter().collect();
                self.last_delivery = Some(now_ms);
                out.push(other);
                out
            }
        }
    }

    /// The periodic wake-up: flush a hold that is due, else a heartbeat when the window
    /// has heard nothing for [`HEARTBEAT_MS`].
    pub fn tick(&mut self, now_ms: u64) -> Vec<Feed> {
        let limit = self.held_limit;
        if self
            .held_since
            .is_some_and(|t| now_ms.saturating_sub(t) >= limit)
        {
            return self.flush(now_ms).into_iter().collect();
        }
        if self.held.is_empty()
            && self
                .last_delivery
                .is_none_or(|t| now_ms.saturating_sub(t) >= HEARTBEAT_MS)
        {
            self.last_delivery = Some(now_ms);
            return vec![Feed::Tick];
        }
        Vec::new()
    }

    /// Deliver everything held: one frame as itself, several as one batch.
    fn flush(&mut self, now_ms: u64) -> Option<Feed> {
        self.held_since = None;
        let out = match self.held.len() {
            0 => return None,
            1 => self.held.pop(),
            _ => Some(Feed::Batch(std::mem::take(&mut self.held))),
        };
        self.last_delivery = Some(now_ms);
        out
    }

    /// Whether this frame is quiet, and long enough in a row to hold.
    fn observe(&mut self, f: &Frame) -> bool {
        let pids: BTreeSet<(String, u32)> = f
            .devices
            .iter()
            .flat_map(|d| {
                d.processes
                    .iter()
                    .flatten()
                    .map(move |p| (d.id.0.clone(), p.pid))
            })
            .collect();
        let calm = f.devices.iter().all(|d| {
            d.sample
                .as_ref()
                .and_then(|s| s.util_pct)
                .is_none_or(|u| u < QUIET_UTIL_PCT)
        });
        let same = self.last_pids.as_ref().is_some_and(|p| *p == pids);
        self.last_pids = Some(pids);
        if calm && same {
            self.quiet_run = self.quiet_run.saturating_add(1);
        } else {
            self.quiet_run = 0;
        }
        self.quiet_run >= QUIET_AFTER
    }
}

/// The live feed (see [`crate::procs::child_stream`]), paced. A timer thread feeds
/// [`Feed::Tick`]s into the same channel, so the pacer needs no async timer.
pub fn paced_stream(arg: &(ChildSpec, Pace)) -> impl Stream<Item = Feed> + use<> {
    let (spec, pace) = arg.clone();
    let (out_tx, out_rx) = mpsc::unbounded();
    let (tick_tx, tick_rx) = mpsc::unbounded::<Feed>();
    std::thread::Builder::new()
        .name("gpuviewer-pace-tick".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_millis(TICK_MS));
            if tick_tx.unbounded_send(Feed::Tick).is_err() {
                break;
            }
        })
        .ok();
    let mut input = iced::futures::stream::select(crate::procs::child_stream(&spec), tick_rx);
    std::thread::Builder::new()
        .name("gpuviewer-pace".into())
        .spawn(move || {
            let start = Instant::now();
            let mut pacer = Pacer::default();
            while let Some(item) = iced::futures::executor::block_on(input.next()) {
                // Checked on every item (a tick comes each second), not only on a send:
                // a superseded subscription must release its child — which may hold the
                // recording lock its successor needs — promptly, not at the next heartbeat.
                if out_tx.is_closed() {
                    return;
                }
                let now = start.elapsed().as_millis() as u64;
                pacer.set_busy_hold(pace.busy_hold());
                for out in pacer.push(item, now, pace.get()) {
                    if out_tx.unbounded_send(out).is_err() {
                        // The window is gone: dropping the input ends the feed (and the
                        // child with it, through its closed stdout) and the ticks.
                        return;
                    }
                }
            }
        })
        .ok();
    out_rx
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::WireDevice;
    use gpuviewer_core::{DeviceId, DynamicSample, ProcessSample};

    fn frame(ts: u64, util: Option<f32>, pids: &[u32]) -> Feed {
        Feed::Line(Line::Frame(Box::new(Frame {
            ts_ms: ts,
            devices: vec![WireDevice {
                id: DeviceId("d0".into()),
                name: "GPU".into(),
                mem_total_bytes: None,
                sample: Some(DynamicSample {
                    ts_ms: ts,
                    util_pct: util,
                    ..Default::default()
                }),
                processes: Some(
                    pids.iter()
                        .map(|&pid| ProcessSample {
                            pid,
                            ..Default::default()
                        })
                        .collect(),
                ),
                info: None,
            }],
            host: None,
            cadence_ms: Some(1000),
            unmonitored: Vec::new(),
        })))
    }

    fn frames_in(v: &[Feed]) -> usize {
        v.iter()
            .map(|f| match f {
                Feed::Line(Line::Frame(_)) => 1,
                Feed::Batch(b) => b.len(),
                _ => 0,
            })
            .sum()
    }

    /// An idle GPU at the collector's 1 s warm-up cadence: after a few quiet frames the
    /// window is woken about once per HOLD_MS instead of every second — and every frame
    /// still arrives, in order.
    #[test]
    fn quiet_frames_are_batched_and_none_is_lost() {
        let mut p = Pacer::default();
        let mut deliveries = 0;
        let mut frames = 0;
        let mut ts = Vec::new();
        for s in 0..60u64 {
            let now = s * 1000;
            let mut out = p.push(frame(now, Some(0.0), &[7]), now, Mode::Live);
            out.extend(p.tick(now + 500));
            for f in &out {
                match f {
                    Feed::Line(Line::Frame(fr)) => ts.push(fr.ts_ms),
                    Feed::Batch(b) => ts.extend(b.iter().filter_map(|x| match x {
                        Feed::Line(Line::Frame(fr)) => Some(fr.ts_ms),
                        _ => None,
                    })),
                    _ => {}
                }
            }
            deliveries += out.iter().filter(|f| !matches!(f, Feed::Tick)).count();
            frames += frames_in(&out);
        }
        // Flush the tail.
        let tail = p.tick(70_000);
        frames += frames_in(&tail);
        assert_eq!(frames, 60, "every frame is delivered");
        assert!(ts.windows(2).all(|w| w[0] < w[1]), "in order: {ts:?}");
        assert!(
            deliveries <= 25,
            "{deliveries} wake-ups for 60 quiet frames"
        );
    }

    /// Activity is never delayed: a busy frame, a new process, or an event goes at once
    /// (flushing what was held before it).
    #[test]
    fn activity_and_events_are_immediate() {
        let mut p = Pacer::default();
        for s in 0..3u64 {
            let out = p.push(frame(s * 1000, Some(1.0), &[7]), s * 1000, Mode::Live);
            assert_eq!(frames_in(&out), 1, "not quiet long enough to hold yet");
        }
        assert!(
            p.push(frame(3000, Some(1.0), &[7]), 3000, Mode::Live)
                .is_empty(),
            "quiet: held"
        );
        let busy = p.push(frame(3500, Some(80.0), &[7]), 3500, Mode::Live);
        assert_eq!(frames_in(&busy), 2, "the held frame and the busy one");
        // Quiet again, then a process appears.
        for s in 4..6u64 {
            let _ = p.push(frame(s * 1000, Some(1.0), &[7]), s * 1000, Mode::Live);
        }
        assert!(p
            .push(frame(6000, Some(1.0), &[7]), 6000, Mode::Live)
            .is_empty());
        let new_proc = p.push(frame(6500, Some(1.0), &[7, 9]), 6500, Mode::Live);
        assert_eq!(frames_in(&new_proc), 2);
        let ev = p.push(Feed::Note("hi".into()), 6600, Mode::Live);
        assert!(matches!(ev.last(), Some(Feed::Note(_))));
    }

    /// A screen with no live chart holds even busy frames, but never past HOLD_MS; and
    /// with nothing to deliver the heartbeat still comes.
    #[test]
    fn background_screens_hold_and_heartbeats_continue() {
        let mut p = Pacer::default();
        let first = p.push(frame(0, Some(90.0), &[1]), 0, Mode::Background);
        assert_eq!(frames_in(&first), 1, "the first frame is never held");
        assert!(p
            .push(frame(1000, Some(90.0), &[1]), 1000, Mode::Background)
            .is_empty());
        assert!(p.tick(2000).is_empty());
        let due = p.tick(4000);
        assert_eq!(frames_in(&due), 1, "held at most HOLD_MS");
        assert!(p.tick(6000).is_empty());
        assert!(matches!(p.tick(9000).as_slice(), [Feed::Tick]));
    }

    /// Checklist 2.8: on the CPU renderer busy Live frames are held too (up to the CPU hold,
    /// never longer), every frame still arrives in order, and an event still goes at once.
    #[test]
    fn the_cpu_renderer_holds_busy_frames_but_never_events() {
        let mut p = Pacer::default();
        p.set_busy_hold(5_000);
        let mut deliveries = 0;
        let mut frames = 0;
        let mut oldest_held = 0u64;
        for s in 0..60u64 {
            let now = s * 1000;
            let mut out = p.push(frame(now, Some(90.0), &[7]), now, Mode::Live);
            out.extend(p.tick(now + 500));
            if !out.is_empty() {
                deliveries += 1;
            }
            frames += frames_in(&out);
            if let Some(t) = p.held_since {
                oldest_held = oldest_held.max(now + 500 - t);
            }
        }
        frames += frames_in(&p.tick(70_000));
        assert_eq!(frames, 60, "every busy frame is delivered");
        assert!(deliveries <= 14, "{deliveries} redraws for 60 busy frames");
        assert!(oldest_held <= 5_000 + TICK_MS, "held {oldest_held} ms");
        let ev = p.push(Feed::Note("x".into()), 80_000, Mode::Live);
        assert!(
            matches!(ev.last(), Some(Feed::Note(_))),
            "events are immediate"
        );
        // A hardware renderer: busy frames go at once.
        let mut p = Pacer::default();
        for s in 0..10u64 {
            let out = p.push(frame(s * 1000, Some(90.0), &[7]), s * 1000, Mode::Live);
            assert_eq!(frames_in(&out), 1);
        }
    }

    /// The caption names the busy hold ("redrawn every 2 s"), so a busy frame is held
    /// for that long — not for [`HOLD_MS`] whenever the busy hold is shorter (a 2 s CPU
    /// hold used to redraw every 3–4 s).
    #[test]
    fn a_busy_hold_shorter_than_hold_ms_is_the_real_period() {
        let mut p = Pacer::default();
        p.set_busy_hold(2_000);
        let mut longest = 0u64;
        let mut frames = 0;
        let mut last = None::<u64>;
        for s in 0..30u64 {
            let now = s * 1000;
            let mut out = p.push(frame(now, Some(90.0), &[7]), now, Mode::Live);
            out.extend(p.tick(now + 500));
            if frames_in(&out) > 0 {
                if let Some(l) = last {
                    longest = longest.max(now + 500 - l);
                }
                last = Some(now + 500);
            }
            frames += frames_in(&out);
        }
        frames += frames_in(&p.tick(40_000));
        assert_eq!(frames, 30, "every frame arrives");
        assert!(
            longest <= 2_000 + TICK_MS,
            "deliveries {longest} ms apart with a 2 s hold"
        );
        // Quiet frames still wait the longer of the two.
        let mut p = Pacer::default();
        p.set_busy_hold(2_000);
        for s in 0..4u64 {
            let _ = p.push(frame(s * 1000, Some(0.0), &[7]), s * 1000, Mode::Live);
        }
        assert!(p
            .push(frame(4_000, Some(0.0), &[7]), 4_000, Mode::Live)
            .is_empty());
        assert!(p.tick(5_500).is_empty(), "quiet: held up to HOLD_MS");
        assert_eq!(frames_in(&p.tick(6_000)), 2, "then delivered");
    }

    #[test]
    fn the_pace_handle_never_changes_the_subscription_key() {
        use std::hash::{BuildHasher, RandomState};
        let a = Pace::default();
        let b = Pace::default();
        b.set(Mode::Background);
        assert_eq!(a, b);
        let s = RandomState::new();
        assert_eq!(s.hash_one(&a), s.hash_one(&b));
        assert_eq!(b.get(), Mode::Background);
        assert_eq!(a.get(), Mode::Live);
    }
}
