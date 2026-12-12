//! The dashboard (the owner-approved Main.dc.html layout): a collapsible device rail on
//! the left; one hero chart in the middle whose legend chips ARE the live readings (click
//! to toggle a series) with the "why" pill in its header; a sparkline strip under it
//! (click to promote one to the main chart); and a collapsible "Processes & events"
//! drawer at the bottom. Live and Replay render the same layout from a [`Dash`] built
//! from either source.

use gpuviewer_core::{DynamicSample, Event, EventKind, Vendor};
use gpuviewer_history::{SampleRollup, Tier};
use iced::widget::{button, container, responsive, scrollable, text, Space};
use iced::{Alignment, Color, Length, Size};

use super::widgets::*;
use crate::app::{App, Message, Metric, Range, Screen};
use crate::chart::{
    self, auto_range, Dash as LineDash, Fmt, Gesture, Marker, Pt, RefLine, Series, TimeChart,
    GAP_BRIDGE_MS,
};
use crate::fmt::{self, Units, NA};
use crate::history;
use crate::live::Device;
use crate::settings::{rail_collapsed, RAIL_AUTO_COLLAPSE_W};
use crate::theme::Pal;
use crate::why::{self, Basis, Level, Why, WhyKind};

mod tracks;
pub use tracks::*;

mod readings;
pub(crate) use readings::*;

pub(crate) mod render;
pub use render::*;

/// Rail widths (the mockup's 244 px cards and 64 px chips).
pub const RAIL_W: f32 = 244.0;
pub const RAIL_W_COLLAPSED: f32 = 64.0;
/// The hero takes about this share of the window's height.
pub const HERO_SHARE: f32 = 0.55;
/// Below this body width or height the dashboard switches to its compact layout: the
/// chart right under the device line, the readings and ranges below it, no sparkline
/// strip, tighter padding — so the chart is on screen without scrolling.
pub const COMPACT_W: f32 = 600.0;
pub const COMPACT_H: f32 = 420.0;
/// Below this body height the drawer starts collapsed to its summary line (the chart
/// needs the room; the toggle opens it for the session).
pub const DRAWER_AUTO_COLLAPSE_H: f32 = 420.0;
/// The hero chart's widget id (tests find it to check it is on screen).
pub const HERO_CHART_ID: &str = "hero-chart";

/// One device-rail card.
#[derive(Clone, Debug)]
pub struct Card {
    pub idx: usize,
    pub name: String,
    pub vendor: Vendor,
    pub util: Option<f32>,
    pub temp: Option<f32>,
    pub power: Option<u32>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub badge: Option<(String, Level)>,
    /// The driver reports no throttle reason (an OBSERVED all-clear — a source that
    /// cannot observe throttling is never "clear").
    pub clear: bool,
    pub lost: bool,
    /// Utilization history for the overview grid's sparkline.
    pub spark: Vec<Pt>,
}

impl Card {
    /// The collapsed rail's status dot: the badge's level, green only for an observed
    /// all-clear, grey when nothing can be said.
    pub fn dot(&self, pal: Pal) -> Color {
        match &self.badge {
            Some((_, l)) if *l == Level::Info => pal.muted,
            Some((_, l)) => level_color(*l, pal),
            None if self.clear && !self.lost => pal.green,
            None => pal.muted,
        }
    }
}

/// A legend chip: one reading's current value and its context. `metric` = clicking it
/// toggles that series in the main chart; `None` = read-only (the PCIe link).
#[derive(Clone, Debug)]
pub struct Reading {
    pub metric: Option<Metric>,
    pub label: &'static str,
    pub value: Option<String>,
    pub sub: String,
    pub color: Color,
    /// Why the value is "—", on hover.
    pub why: String,
    /// Drawn as an area (VRAM): the swatch is a block, not a line.
    pub area: bool,
    pub hot: bool,
}

/// One plottable reading: its series in their own scale, reference lines in that scale,
/// and what its sparkline tile says.
#[derive(Clone, Debug)]
pub struct Track {
    pub metric: Metric,
    pub title: &'static str,
    pub now: String,
    pub series: Vec<Series>,
    pub refs: Vec<RefLine>,
    pub empty: String,
}

/// Everything one dashboard frame shows.
#[derive(Clone, Debug)]
pub struct Dash {
    pub replay_at: Option<u64>,
    pub cards: Vec<Card>,
    pub sel: usize,
    pub why: Option<Why>,
    pub readings: Vec<Reading>,
    /// The vendor readings (BAR1, GTT, ECC, clocks, …; replay: what the recording kept),
    /// drawn as a details row UNDER the chart so they never push it down.
    pub details: Vec<Reading>,
    pub tracks: Vec<Track>,
    pub t0: u64,
    pub t1: u64,
    pub throttle: Vec<(u64, u64)>,
    pub holes: Vec<(u64, u64)>,
    pub markers: Vec<Marker>,
    pub source_note: String,
    /// Longest step drawn as a line (wider when rollups are in view).
    pub gap_ms: u64,
    /// Events of the selected device inside `[t0, t1]` (the drawer's summary).
    pub events_in_range: usize,
    /// Some frame or rollup of the selected device lies inside `[t0, t1]`: an empty
    /// chart then means "not reported", never "not recorded".
    pub recorded: bool,
}

impl Dash {
    fn empty(cards: Vec<Card>) -> Dash {
        Dash {
            replay_at: None,
            cards,
            sel: 0,
            why: None,
            readings: Vec::new(),
            details: Vec::new(),
            tracks: Vec::new(),
            t0: 0,
            t1: 1,
            throttle: Vec::new(),
            holes: Vec::new(),
            markers: Vec::new(),
            source_note: String::new(),
            gap_ms: GAP_BRIDGE_MS,
            events_in_range: 0,
            recorded: false,
        }
    }

    pub fn track(&self, m: Metric) -> Option<&Track> {
        self.tracks.iter().find(|t| t.metric == m)
    }
}

pub fn live(app: &App) -> Dash {
    let pal = app.pal();
    let units = app.settings.units;
    let m = &app.model;
    // The collector's own announced sleep when the stream carries it (exact), else the
    // observed frame cadence (an older binary).
    let cadence = m.announced_cadence_ms.or_else(|| m.cadence_ms());
    let interval = app.interval_ms();
    let cards: Vec<Card> = m
        .devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let s = d.latest();
            let w = why::assess_live(d, &m.events, cadence, interval, units);
            let t1 = s.map_or(0, |s| s.ts_ms);
            Card {
                idx: i,
                name: d.name.clone(),
                vendor: d.info.vendor(),
                util: s.and_then(|s| s.util_pct),
                temp: s.and_then(|s| s.temp_c),
                power: s.and_then(|s| s.power_mw),
                mem_used: s.and_then(|s| s.mem_used_bytes),
                mem_total: d.mem_total,
                badge: why::badge(&w, s.and_then(|s| s.throttle.as_ref())).map(|b| (b, w.level)),
                clear: w.kind == WhyKind::Clear,
                lost: d.is_lost(),
                spark: d
                    .since(t1.saturating_sub(5 * 60_000))
                    .map(|s| Pt::new(s.ts_ms, s.util_pct.map(f64::from)))
                    .collect(),
            }
        })
        .collect();
    let sel = app.sel.min(m.devices.len().saturating_sub(1));
    let Some(d) = m.devices.get(sel) else {
        return Dash::empty(cards);
    };
    let w = why::assess_live(d, &m.events, cadence, interval, units);
    let s = d.latest().cloned().unwrap_or_default();
    let has = d.latest().is_some();
    let readings = live_readings(d, &s, has, units, pal);
    let mut details = vendor_readings(d, &s, has, units, pal);
    details.extend(limit_readings(d, pal));

    // ---- window: live samples, with the recording filling anything older ----
    let (t0, t1) = app.live_window();
    let live_first = d.series.front().map_or(u64::MAX, |s| s.ts_ms);
    let cache = &app.range_cache;
    let rolled: (Option<Tier>, Vec<&SampleRollup>) =
        if cache.dev.as_ref() == Some(&d.id) && cache.key.map(|k| k.0) == Some(app.live_key().0) {
            (
                cache.tier,
                cache
                    .rows
                    .iter()
                    .filter(|r| r.bucket_ms + 10_000 < live_first)
                    // Only buckets that overlap the window (the cache is keyed by the
                    // range, not the zoomed/panned span): out-of-window rows drew under
                    // the axes before the series were clipped.
                    .filter(|r| {
                        let w = cache.tier.map_or(10_000, |t| t.width_ms());
                        r.bucket_ms.saturating_add(w) >= t0 && r.bucket_ms <= t1
                    })
                    .collect(),
            )
        } else {
            (None, Vec::new())
        };
    let tier = rolled.0.unwrap_or(Tier::TenSec);
    let rmid = |r: &SampleRollup| history::mid(r, tier);
    let lv: Vec<&DynamicSample> = d.since(t0).filter(|s| s.ts_ms <= t1).collect();
    let merge = |fr: &dyn Fn(&SampleRollup) -> Option<f64>,
                 fl: &dyn Fn(&DynamicSample) -> Option<f64>|
     -> Vec<Pt> {
        rolled
            .1
            .iter()
            .map(|r| Pt::new(rmid(r), fr(r)))
            .chain(lv.iter().map(|s| Pt::new(s.ts_ms, fl(s))))
            .collect()
    };
    // Fan: a duty percentage when the driver reports one (the recording keeps only the
    // bucket's max percentage), else rpm (live only — never recorded).
    let fan_pct = lv.iter().any(|s| s.fan_pct.is_some()) || lv.iter().all(|s| s.fan_rpm.is_none());
    let fan = if fan_pct {
        merge(&|r| r.fan_max_pct.map(f64::from), &|s| {
            s.fan_pct.map(f64::from)
        })
    } else {
        lv.iter()
            .map(|s| Pt::new(s.ts_ms, s.fan_rpm.map(f64::from)))
            .collect()
    };
    let now_of = |r: &Reading| r.value.clone().unwrap_or_else(|| NA.into());
    let limit_now = s.power_limit_mw.or(d.info.power_limit_mw);
    let inputs = TrackInputs {
        util: merge(&|r| r.util_avg.map(f64::from), &|s| {
            s.util_pct.map(f64::from)
        }),
        vram: merge(&|r| r.mem_avg.map(|v| v as f64), &|s| {
            s.mem_used_bytes.map(|v| v as f64)
        }),
        mem_total: d.mem_total,
        power: merge(&|r| r.power_avg_mw.map(f64::from), &|s| {
            s.power_mw.map(f64::from)
        }),
        limit: limit_now.map(f64::from),
        temp: merge(&|r| r.temp_avg_c.map(f64::from), &|s| {
            s.temp_c.map(f64::from)
        }),
        junction: lv
            .iter()
            .map(|s| Pt::new(s.ts_ms, s.temp_junction_c.map(f64::from)))
            .collect(),
        slowdown: d.info.temp_slowdown_c.map(f64::from),
        clock: merge(&|r| r.sm_clock_avg.map(f64::from), &|s| {
            s.sm_clock_mhz.map(f64::from)
        }),
        clock_ref: d
            .clock_before_throttle
            .filter(|_| d.throttle_since.is_some())
            .map(f64::from),
        max_clock: d.info.max_sm_clock_mhz.map(f64::from),
        fan,
        fan_pct,
        now: Nows {
            util: now_of(&readings[0]),
            vram: units.used_of(s.mem_used_bytes.filter(|_| has), d.mem_total),
            power: match (s.power_mw.filter(|_| has), limit_now) {
                (Some(p), Some(l)) => format!("{:.0} / {}", p as f64 / 1000.0, fmt::watts(l)),
                (Some(p), None) => fmt::watts(p),
                _ => NA.into(),
            },
            temp: match (s.temp_c.filter(|_| has), s.temp_junction_c.filter(|_| has)) {
                (Some(t), Some(j)) => format!("{} · jct {}", units.temp(t), bare_temp(units, j)),
                (Some(t), None) => units.temp(t),
                _ => NA.into(),
            },
            clock: s
                .sm_clock_mhz
                .filter(|_| has)
                .map_or_else(|| NA.into(), |c| format!("{c} MHz")),
            fan: match (s.fan_rpm.filter(|_| has), s.fan_pct.filter(|_| has)) {
                (Some(r), Some(p)) => format!("{r} rpm · {}", fmt::pct(p)),
                (Some(r), None) => format!("{r} rpm"),
                (None, Some(p)) => fmt::pct(p),
                _ => NA.into(),
            },
        },
    };
    let mut tracks = tracks(inputs, app);
    // A chart left empty by a reading this GPU does not report says why, with the cause
    // the backend observed (the same text as the legend chip's "—").
    for tr in &mut tracks {
        if let Some(r) = readings.iter().find(|r| r.metric == Some(tr.metric)) {
            tr.empty = r.why.clone();
        }
    }

    let mut spans = history::throttle_spans(
        &rolled.1.iter().map(|r| (*r).clone()).collect::<Vec<_>>(),
        tier,
    );
    let flags: Vec<(u64, Option<bool>)> = lv
        .iter()
        .map(|s| (s.ts_ms, s.throttle.map(|t| t.any())))
        .collect();
    spans.extend(chart::throttle_spans(&flags, GAP_BRIDGE_MS));
    let throttle = chart::merge_spans(spans);
    let mut times: Vec<u64> = rolled.1.iter().map(|r| rmid(r)).collect();
    times.extend(lv.iter().map(|s| s.ts_ms));
    let gap = if rolled.1.is_empty() {
        GAP_BRIDGE_MS
    } else {
        history::bucket_gap(tier)
    };
    // Until the recording behind this window has been read (the first frame, or a
    // device switch), time before the live buffer is unknown — not "not recorded".
    let loading = cache.dev.as_ref() != Some(&d.id);
    let holes = if loading {
        chart::holes(&times, t0.max(live_first.min(t1)), t1, gap)
    } else {
        chart::holes(&times, t0, t1, gap)
    };

    // Events: this session's, plus the recording's for the older part.
    let mut evs: Vec<&Event> = m
        .events_for(Some(&d.id))
        .filter(|e| e.ts_ms >= t0 && e.ts_ms <= t1)
        .collect();
    if cache.dev.as_ref() == Some(&d.id) {
        for e in &cache.events {
            if e.device == d.id
                && e.ts_ms >= t0
                && e.ts_ms <= t1
                && !evs.iter().any(|x| x.ts_ms == e.ts_ms && x.title == e.title)
            {
                evs.push(e);
            }
        }
    }
    let events_in_range = evs.len();
    let markers = markers_of(evs.into_iter(), pal);
    let mut source_note = if loading {
        "live · loading history…".to_string()
    } else if rolled.1.is_empty() {
        "live".to_string()
    } else {
        format!(
            "live + recording ({} rollups before this window opened)",
            if tier == Tier::TenSec { "10s" } else { "1m" }
        )
    };
    let cpu_hold = app.cpu_hold_ms();
    let big_hold = app.busy_hold_ms();
    if cpu_hold > 0 {
        // No hardware renderer: every redraw is rasterized on the CPU, so busy frames are
        // batched too (pace.rs) — say how often the picture refreshes, and why.
        source_note.push_str(&format!(
            " · CPU renderer: redrawn every {} s",
            cpu_hold.div_ceil(1000)
        ));
    } else if big_hold > 0 {
        // A 4K-class window: busy frames are batched too, and the caption says so.
        source_note.push_str(&format!(
            " · large window: redrawn every {} s",
            big_hold.div_ceil(1000)
        ));
    } else if app.paced {
        // The pacer is holding quiet frames: say the picture refreshes less often.
        source_note.push_str(" · quiet: redrawn every few seconds");
    }
    if let (_, Some(end)) = app.live_key() {
        // Paused (`p`) or panned back: the window no longer follows now.
        source_note.push_str(&format!(
            " · held at {} (p or Ctrl+0 follows now)",
            crate::fmt::clock(end)
        ));
    }
    let recorded = !times.is_empty();
    Dash {
        replay_at: None,
        cards,
        sel,
        why: (has || d.is_lost()).then_some(w),
        readings,
        details,
        tracks,
        t0,
        t1,
        throttle,
        holes,
        markers,
        source_note,
        gap_ms: gap,
        events_in_range,
        recorded,
    }
}

pub fn replay(app: &App) -> Dash {
    let pal = app.pal();
    let units = app.settings.units;
    let r = &app.replay;
    let at = r.at;
    let cards: Vec<Card> = r
        .devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let row = r.at_rows.get(i).cloned().flatten();
            let lost = row.as_ref().is_none_or(|x| x.bucket_ms + 30_000 < at);
            let badge = if lost {
                Some(("NOT RECORDED HERE".to_string(), Level::Info))
            } else {
                row.as_ref().and_then(|x| {
                    if x.throttle_thermal_n > 0 {
                        Some(("THERMAL THROTTLE".to_string(), Level::Critical))
                    } else if x.throttle_n > 0 {
                        Some(("THROTTLING".to_string(), Level::Warning))
                    } else {
                        None
                    }
                })
            };
            let clear = row
                .as_ref()
                .is_some_and(|x| !lost && x.throttle_n == 0 && x.throttle_observed_n > 0);
            Card {
                idx: i,
                name: d.name.clone(),
                vendor: d.vendor,
                util: row.as_ref().and_then(|x| x.util_avg).filter(|_| !lost),
                temp: row.as_ref().and_then(|x| x.temp_avg_c).filter(|_| !lost),
                power: row.as_ref().and_then(|x| x.power_avg_mw).filter(|_| !lost),
                mem_used: row.as_ref().and_then(|x| x.mem_avg).filter(|_| !lost),
                mem_total: d.mem_total_bytes,
                badge,
                clear,
                lost: false,
                spark: Vec::new(),
            }
        })
        .collect();
    let sel = r.sel.min(r.devices.len().saturating_sub(1));
    let Some(dev) = r.devices.get(sel) else {
        let mut d = Dash::empty(cards);
        d.replay_at = Some(at);
        return d;
    };
    let tier = r.tier.unwrap_or(Tier::TenSec);
    let row = r
        .at_rows
        .get(sel)
        .cloned()
        .flatten()
        .filter(|x| x.bucket_ms + 30_000 >= at);
    let not_rec = "Not recorded at this moment (gpuviewer was not running, or the host slept).";
    // A recording keeps no backend name and no absence cause: the reason is the one the
    // same GPU gives live (`recorded_why`, the Timeline's text), never a guessed driver.
    let why_of = |m: &str, key: &str| {
        if row.is_some() {
            recorded_why(app, &dev.device_id, m, key)
        } else {
            not_rec.into()
        }
    };
    let readings = vec![
        Reading {
            metric: Some(Metric::Util),
            label: "Util",
            value: row.as_ref().and_then(|x| x.util_avg).map(fmt::pct),
            sub: row
                .as_ref()
                .and_then(|x| x.util_min.zip(x.util_max))
                .map_or("10s avg · duty cycle".into(), |(a, b)| {
                    format!("10s avg · range {a:.0}–{b:.0}%")
                }),
            color: pal.util,
            why: why_of("utilization", "util"),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Vram),
            label: "VRAM",
            value: row.as_ref().and_then(|x| x.mem_avg).map(|b| units.bytes(b)),
            sub: dev
                .mem_total_bytes
                .map_or("total not recorded".into(), |t| {
                    format!("of {} · 10s avg", units.bytes(t))
                }),
            color: pal.vram,
            why: why_of("memory use", "vram used"),
            area: true,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Power),
            label: "Power",
            value: row.as_ref().and_then(|x| x.power_avg_mw).map(fmt::watts),
            sub: row
                .as_ref()
                .and_then(|x| x.power_max_mw)
                .map_or("10s avg".into(), |m| {
                    format!("10s avg · peak {}", fmt::watts(m))
                }),
            color: pal.amber,
            why: why_of("board power", "power"),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Temp),
            label: "Temp",
            value: row
                .as_ref()
                .and_then(|x| x.temp_avg_c)
                .map(|c| units.temp(c)),
            sub: row
                .as_ref()
                .and_then(|x| x.temp_max_c)
                .map_or("10s avg".into(), |m| {
                    format!("10s avg · max {}", units.temp(m))
                }),
            color: pal.red_text,
            why: why_of("temperature", "temp"),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Clock),
            label: "SM clock",
            value: row
                .as_ref()
                .and_then(|x| x.sm_clock_avg)
                .map(|c| c.to_string()),
            sub: row
                .as_ref()
                .and_then(|x| x.sm_clock_min.zip(x.sm_clock_max))
                .map_or("MHz · 10s avg".into(), |(a, b)| {
                    format!("MHz · range {a}–{b}")
                }),
            color: pal.purple,
            why: why_of("shader clock", "sm clock"),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Fan),
            label: "Fan",
            value: row.as_ref().and_then(|x| x.fan_max_pct).map(fmt::pct),
            sub: "max in the bucket".into(),
            color: pal.cyan,
            why: why_of("fan", "fan"),
            area: false,
            hot: false,
        },
        Reading {
            metric: None,
            label: "PCIe",
            value: None,
            sub: "live-only reading".into(),
            color: pal.muted,
            why: "The PCIe link is a live reading; the recording does not keep it.".into(),
            area: false,
            hot: false,
        },
    ];
    let details = recorded_readings(row.as_ref(), units, pal);
    let why = Some(replay_why(row.as_ref(), at));
    let (t0, t1) = r.window;
    let opt = |v: Option<String>| v.unwrap_or_else(|| NA.into());
    let inputs = TrackInputs {
        util: history::pts(&r.rows, tier, |x| x.util_avg.map(f64::from)),
        vram: history::pts(&r.rows, tier, |x| x.mem_avg.map(|v| v as f64)),
        mem_total: dev.mem_total_bytes,
        power: history::pts(&r.rows, tier, |x| x.power_avg_mw.map(f64::from)),
        limit: None,
        temp: history::pts(&r.rows, tier, |x| x.temp_avg_c.map(f64::from)),
        junction: Vec::new(),
        slowdown: app
            .model
            .device(&dev.device_id)
            .and_then(|d| d.info.temp_slowdown_c)
            .map(f64::from),
        clock: history::pts(&r.rows, tier, |x| x.sm_clock_avg.map(f64::from)),
        clock_ref: None,
        max_clock: None,
        fan: history::pts(&r.rows, tier, |x| x.fan_max_pct.map(f64::from)),
        fan_pct: true,
        now: Nows {
            util: opt(readings[0].value.clone()),
            vram: units.used_of(row.as_ref().and_then(|x| x.mem_avg), dev.mem_total_bytes),
            power: opt(readings[2].value.clone()),
            temp: opt(readings[3].value.clone()),
            clock: opt(readings[4].value.clone().map(|c| format!("{c} MHz"))),
            fan: opt(readings[5].value.clone()),
        },
    };
    let mut tracks = tracks(inputs, app);
    // A chart left empty over recorded rows says why with the reason the Timeline strip
    // gives for the same rows (the window's, not the cursor bucket's: an empty window is
    // "Nothing recorded" before this text is ever used).
    for tr in &mut tracks {
        let (metric, key) = recorded_metric(tr.metric);
        tr.empty = recorded_why(app, &dev.device_id, metric, key);
    }
    let evs: Vec<&Event> = r
        .events
        .iter()
        .filter(|e| e.device == dev.device_id && e.ts_ms >= t0 && e.ts_ms <= t1)
        .collect();
    Dash {
        replay_at: Some(at),
        cards,
        sel,
        why,
        readings,
        details,
        tracks,
        t0,
        t1,
        throttle: history::throttle_spans(&r.rows, tier),
        holes: history::holes(&r.rows, tier, t0, t1),
        events_in_range: evs.len(),
        markers: markers_of(evs.into_iter(), pal),
        source_note: format!(
            "recording · {} rollups",
            if tier == Tier::TenSec { "10s" } else { "1m" }
        ),
        gap_ms: history::bucket_gap(tier),
        recorded: r
            .rows
            .iter()
            .any(|x| x.bucket_ms <= t1 && x.bucket_ms + tier.width_ms() >= t0),
    }
}

/// The replay verdict at the cursor's bucket: recorded throttle bits are FACTs; a bucket
/// that could not observe throttling says so; no bucket is a hole, never "idle".
fn replay_why(row: Option<&SampleRollup>, at: u64) -> Why {
    match row {
        Some(x) if x.throttle_n > 0 => {
            let mut v = Vec::new();
            if x.throttle_thermal_n > 0 {
                v.push(format!("thermal {}", x.throttle_thermal_n));
            }
            if x.throttle_power_n > 0 {
                v.push(format!("power cap {}", x.throttle_power_n));
            }
            if x.throttle_hw_n > 0 {
                v.push(format!("hw slowdown {}", x.throttle_hw_n));
            }
            if let (Some(a), Some(b)) = (x.sm_clock_min, x.sm_clock_max) {
                v.push(format!("SM clock {a}–{b} MHz"));
            }
            Why {
                kind: WhyKind::Throttle,
                level: if x.throttle_thermal_n > 0 || x.throttle_hw_n > 0 {
                    Level::Critical
                } else {
                    Level::Warning
                },
                basis: Basis::Fact,
                headline: format!(
                    "Throttling at {}: {} of {} frames in this 10s bucket",
                    fmt::clock(at),
                    x.throttle_n,
                    x.n
                ),
                short: format!(
                    "{} at {} · {} of {} frames",
                    if x.throttle_thermal_n > 0 {
                        "Thermal throttling"
                    } else {
                        "Throttling"
                    },
                    fmt::clock(at),
                    x.throttle_n,
                    x.n
                ),
                detail: v.join(" · "),
                chip: "FACT · recorded throttle bits".into(),
                onset_ms: None,
            }
        }
        Some(x) if x.throttle_observed_n > 0 => Why {
            kind: WhyKind::Clear,
            level: Level::Calm,
            basis: Basis::Fact,
            headline: format!("No throttling recorded at {}", fmt::clock(at)),
            short: format!("No throttling recorded at {}", fmt::clock(at)),
            detail: format!(
                "{} frames in this 10s bucket, throttle bits clear in all of them.",
                x.n
            ),
            chip: "FACT · recorded throttle bits".into(),
            onset_ms: None,
        },
        Some(_) => Why {
            kind: WhyKind::Unobservable,
            level: Level::Calm,
            basis: Basis::Fact,
            headline: "Throttling was not observable in this recording".into(),
            short: "Throttling not observable in this recording".into(),
            detail: "The source could not report throttle reasons here — neither ruled in nor out."
                .into(),
            chip: "throttle: not observable".into(),
            onset_ms: None,
        },
        None => Why {
            kind: WhyKind::NoData,
            level: Level::Info,
            basis: Basis::Fact,
            headline: format!("Nothing recorded at {}", fmt::day_clock(at)),
            short: format!("Nothing recorded at {}", fmt::day_clock(at)),
            detail: "This is a hole in the recording — gpuviewer was not running or the host was \
                     asleep. It is not the GPU sitting idle."
                .into(),
            chip: "FACT · no rows".into(),
            onset_ms: None,
        },
    }
}

// ------------------------------------------------------------------------------------
// Rendering
// ------------------------------------------------------------------------------------

#[cfg(test)]
mod tests;
