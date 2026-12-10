//! The dashboard (the owner-approved Main.dc.html layout): a collapsible device rail on
//! the left; one hero chart in the middle whose legend chips ARE the live readings (click
//! to toggle a series) with the "why" pill in its header; a sparkline strip under it
//! (click to promote one to the main chart); and a collapsible "Processes & events"
//! drawer at the bottom. Live and Replay render the same layout from a [`Dash`] built
//! from either source.

use gpuviewer_core::{DynamicSample, Event, EventKind, Vendor};
use gpuviewer_history::{SampleRollup, Tier};
use iced::widget::{button, canvas, column, container, responsive, row, scrollable, text, Space};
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
        }
    }

    pub fn track(&self, m: Metric) -> Option<&Track> {
        self.tracks.iter().find(|t| t.metric == m)
    }
}

/// Why a live reading is "—", from `gpuviewer_core::absence` (shared with `doctor` and
/// the TUI info panel), naming the metric (`key` is the absence table's name for it):
/// the cause the backend OBSERVED this tick when the sample carries one (an Intel GT
/// asleep in RC6, a needed privilege, an opt-in left off), else the source's structural
/// reason — never a cause the source could not know.
pub(crate) fn na_why(
    backend: Option<&str>,
    metric: &str,
    key: &str,
    caveat: Option<&str>,
    sample: Option<&DynamicSample>,
) -> String {
    let backend = backend.unwrap_or("");
    let reason = match sample {
        Some(s) => gpuviewer_core::absence::why_absent_in(backend, key, s),
        None => gpuviewer_core::absence::why_absent(backend, key),
    };
    let mut s = format!("No {metric} reading: {reason}.");
    if let Some(c) = caveat {
        s.push(' ');
        s.push_str(c);
    }
    s
}

/// The vendor readings for a live device, from the same rows the TUI's info panel draws
/// (`gpuviewer_core::readings`): the common ones always (a "—" says why, with the cause
/// observed this tick), the rare-hardware ones (MIG, NVLink, page retirement, row
/// remapping) only once the board reports them.
fn vendor_readings(
    d: &Device,
    s: &DynamicSample,
    has: bool,
    units: Units,
    pal: Pal,
) -> Vec<Reading> {
    let caveat = d.info.source_caveat.as_deref();
    let backend = d.info.backend.as_deref();
    let bytes = |b| units.bytes(b);
    let mut out = Vec::new();
    let scope = gpuviewer_core::readings::scope_backend(backend.unwrap_or(""), d.info.vendor());
    for r in gpuviewer_core::readings::vendor_rows(scope, s, &bytes) {
        let value = r.value.filter(|_| has);
        if r.rare && value.is_none() {
            continue;
        }
        out.push(Reading {
            metric: None,
            label: r.label,
            value,
            sub: if d.is_lost() {
                format!("LOST · frozen · {}", r.note)
            } else {
                r.note.into()
            },
            color: pal.muted,
            why: na_why(backend, r.label, r.key, caveat, Some(s)),
            area: false,
            hot: false,
        });
    }
    out
}

/// The replay chips for what schema v5 keeps per bucket (the ECC counters, retired pages,
/// remapped rows, BAR1/GTT peaks) — only the ones the bucket actually holds: a pre-v5
/// recording or a source without them adds no chip (never a zero for "not recorded").
fn recorded_readings(row: Option<&SampleRollup>, units: Units, pal: Pal) -> Vec<Reading> {
    let Some(x) = row.map(|r| r.extra) else {
        return Vec::new();
    };
    let chip = |label: &'static str, value: String, sub: &str| Reading {
        metric: None,
        label,
        value: Some(value),
        sub: sub.into(),
        color: pal.muted,
        why: String::new(),
        area: false,
        hot: false,
    };
    let mut out = Vec::new();
    if x.ecc_uncorr_max.is_some() || x.ecc_corr_max.is_some() {
        let n = |v: Option<u64>| v.map_or_else(|| NA.to_string(), |n| n.to_string());
        out.push(chip(
            "ECC",
            format!(
                "uncorr {} · corr {}",
                n(x.ecc_uncorr_max),
                n(x.ecc_corr_max)
            ),
            "since driver load · 10s max",
        ));
    }
    if let Some(n) = x.retired_pages_max {
        out.push(chip("Retired pages", n.to_string(), "10s max"));
    }
    if let Some(n) = x.remapped_rows_max {
        out.push(chip("Remapped rows", n.to_string(), "10s max"));
    }
    if let Some(b) = x.bar1_used_max {
        out.push(chip(
            "BAR1",
            units.bytes(b),
            "peak in the bucket · not VRAM",
        ));
    }
    if let Some(b) = x.gtt_used_max {
        out.push(chip("GTT", units.bytes(b), "peak in the bucket · not VRAM"));
    }
    out
}

/// A temperature number without its unit ("91"), in the user's unit.
fn bare_temp(units: Units, c: f32) -> String {
    format!("{:.0}", units.temp_value(c as f64))
}

/// Events on the axis: everything but process attach/exit (those crowd the lane; the
/// drawer lists them).
fn markers_of<'e>(evs: impl Iterator<Item = &'e Event>, pal: Pal) -> Vec<Marker> {
    evs.filter(|e| {
        !matches!(
            e.kind,
            EventKind::ProcessAttached | EventKind::ProcessExited
        )
    })
    .map(|e| Marker {
        t: e.ts_ms,
        color: sev_color(e.severity, pal),
        label: e.title.clone(),
    })
    .collect()
}

// ------------------------------------------------------------------------------------
// Tracks (shared by live and replay)
// ------------------------------------------------------------------------------------

/// The raw series and references the tracks are built from.
pub struct TrackInputs {
    pub util: Vec<Pt>,
    pub vram: Vec<Pt>,
    pub mem_total: Option<u64>,
    pub power: Vec<Pt>,
    pub limit: Option<f64>,
    pub temp: Vec<Pt>,
    pub junction: Vec<Pt>,
    pub slowdown: Option<f64>,
    pub clock: Vec<Pt>,
    pub clock_ref: Option<f64>,
    pub max_clock: Option<f64>,
    pub fan: Vec<Pt>,
    /// The fan series is a duty percentage (else rpm).
    pub fan_pct: bool,
    pub now: Nows,
}

/// The sparkline tiles' current-value lines.
#[derive(Default)]
pub struct Nows {
    pub util: String,
    pub vram: String,
    pub power: String,
    pub temp: String,
    pub clock: String,
    pub fan: String,
}

pub fn tracks(i: TrackInputs, app: &App) -> Vec<Track> {
    let pal = app.pal();
    let units = app.settings.units;
    let vals = |p: &[Pt]| p.iter().filter_map(|x| x.v).collect::<Vec<_>>();

    let util = Track {
        metric: Metric::Util,
        title: "Utilization",
        now: i.now.util,
        series: vec![Series::line("util", pal.util, i.util, 0.0, 100.0, Fmt::Pct)],
        refs: Vec::new(),
        empty: "Utilization is not reported by this driver".into(),
    };

    let vhi = match i.mem_total {
        Some(t) => t as f64,
        None => auto_range(vals(&i.vram).into_iter(), 0.0, 1.0, 1.1).1,
    };
    let vram = Track {
        metric: Metric::Vram,
        title: "VRAM",
        now: i.now.vram,
        series: vec![Series::line("VRAM", pal.vram, i.vram, 0.0, vhi, Fmt::Bytes).filled()],
        refs: Vec::new(),
        empty: "VRAM use is not reported by this driver".into(),
    };

    let (_, phi) = auto_range(
        vals(&i.power).into_iter().chain(i.limit),
        0.0,
        10_000.0,
        1.1,
    );
    let power = Track {
        metric: Metric::Power,
        title: "Power vs limit",
        now: i.now.power,
        series: vec![Series::line(
            "power",
            pal.amber,
            i.power,
            0.0,
            phi,
            Fmt::Watts,
        )],
        refs: i
            .limit
            .map(|l| RefLine {
                v: l,
                color: pal.muted,
                dash: LineDash::Dashed,
                label: format!("limit {}", fmt::watts(l as u32)),
                scale: Some((0.0, phi)),
            })
            .into_iter()
            .collect(),
        empty: "Power is not reported by this driver".into(),
    };

    let tv: Vec<f64> = vals(&i.temp).into_iter().chain(vals(&i.junction)).collect();
    let tmax = tv
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max)
        .max(i.slowdown.unwrap_or(0.0));
    let tmin = tv.iter().copied().fold(f64::INFINITY, f64::min);
    let lo = if tmin.is_finite() {
        ((tmin - 10.0) / 10.0).floor().max(0.0) * 10.0
    } else {
        30.0
    };
    let hi = if tmax.is_finite() && tmax > 0.0 {
        ((tmax + 8.0) / 10.0).ceil() * 10.0
    } else {
        100.0
    };
    let mut temp_series = vec![Series::line(
        "temp",
        pal.red_text,
        i.temp,
        lo,
        hi,
        Fmt::Temp,
    )];
    if i.junction.iter().any(|p| p.v.is_some()) {
        temp_series.push(
            Series::line(
                "junction",
                Pal::alpha(pal.red_text, 0.75),
                i.junction,
                lo,
                hi,
                Fmt::Temp,
            )
            .dashed(LineDash::Dotted),
        );
    }
    let temp = Track {
        metric: Metric::Temp,
        title: "Temperature",
        now: i.now.temp,
        series: temp_series,
        refs: i
            .slowdown
            .map(|sd| RefLine {
                v: sd,
                color: pal.red,
                dash: LineDash::Dashed,
                label: format!("slowdown {}", units.temp(sd as f32)),
                scale: Some((lo, hi)),
            })
            .into_iter()
            .collect(),
        empty: "Temperature is not reported by this driver".into(),
    };

    let (_, chi) = auto_range(
        vals(&i.clock)
            .into_iter()
            .chain(i.clock_ref)
            .chain(i.max_clock),
        0.0,
        500.0,
        1.05,
    );
    let clock = Track {
        metric: Metric::Clock,
        title: "SM clock",
        now: i.now.clock,
        series: vec![Series::line(
            "SM clock",
            pal.purple,
            i.clock,
            0.0,
            chi,
            Fmt::Mhz,
        )],
        refs: i
            .clock_ref
            .map(|r| RefLine {
                v: r,
                color: pal.muted,
                dash: LineDash::Dashed,
                label: format!("before throttling {r:.0}"),
                scale: Some((0.0, chi)),
            })
            .into_iter()
            .collect(),
        empty: "The shader clock is not reported by this driver".into(),
    };

    let fan_series = if i.fan_pct {
        Series::line("fan", pal.cyan, i.fan, 0.0, 100.0, Fmt::Pct)
    } else {
        let (_, fhi) = auto_range(vals(&i.fan).into_iter(), 0.0, 1000.0, 1.1);
        Series::line("fan", pal.cyan, i.fan, 0.0, fhi, Fmt::Rpm)
    };
    let fan = Track {
        metric: Metric::Fan,
        title: "Fan",
        now: i.now.fan,
        series: vec![fan_series],
        refs: Vec::new(),
        empty: "No fan reading (fanless, or not exposed by this driver)".into(),
    };
    vec![util, vram, power, temp, clock, fan]
}

// ------------------------------------------------------------------------------------
// Building a Dash from the live model (+ the recording for older parts of the range)
// ------------------------------------------------------------------------------------

pub fn live(app: &App) -> Dash {
    let pal = app.pal();
    let units = app.settings.units;
    let m = &app.model;
    let cadence = m.cadence_ms();
    let interval = app.interval_ms();
    let cards: Vec<Card> = m
        .devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let s = d.latest();
            let w = why::assess(d, cadence, interval, units);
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
                badge: why::badge(&w).map(|b| (b, w.level)),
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
    let w = why::assess(d, cadence, interval, units);
    let s = d.latest().cloned().unwrap_or_default();
    let has = d.latest().is_some();
    let readings = live_readings(d, &s, has, units, pal);
    let details = vendor_readings(d, &s, has, units, pal);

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
    let tracks = tracks(inputs, app);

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
    let holes = chart::holes(&times, t0, t1, gap);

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
    let mut source_note = if rolled.1.is_empty() {
        "live".to_string()
    } else {
        format!(
            "live + recording ({} rollups before this window opened)",
            if tier == Tier::TenSec { "10s" } else { "1m" }
        )
    };
    if app.paced {
        // The pacer is holding quiet frames: say the picture refreshes less often.
        source_note.push_str(" · quiet: redrawn every few seconds");
    }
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
    }
}

/// The legend chips for a live device: each reading's value now, and its context.
fn live_readings(d: &Device, s: &DynamicSample, has: bool, units: Units, pal: Pal) -> Vec<Reading> {
    let caveat = d.info.source_caveat.as_deref();
    let backend = d.info.backend.as_deref();
    let slope = d.vram_slope_per_min(180_000);
    let mut v = vec![
        Reading {
            metric: Some(Metric::Util),
            label: "Util",
            value: s.util_pct.filter(|_| has).map(fmt::pct),
            sub: match &s.util_engine {
                Some(e) => format!("busiest engine: {e} · duty cycle"),
                None => "duty cycle".into(),
            },
            color: pal.util,
            why: na_why(backend, "utilization", "util", caveat, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Vram),
            label: "VRAM",
            value: s.mem_used_bytes.filter(|_| has).map(|b| units.bytes(b)),
            sub: {
                let total = d
                    .mem_total
                    .map(|t| {
                        format!(
                            "of {} {}",
                            fmt::trim_num(units.gib_value(t)),
                            units.big_unit()
                        )
                    })
                    .unwrap_or_else(|| "total not reported".into());
                match slope {
                    Some(sl) if sl.abs() >= 1024.0 * 1024.0 => format!(
                        "{total} · {}{}/min",
                        if sl >= 0.0 { "+" } else { "−" },
                        units.bytes(sl.abs() as u64)
                    ),
                    _ => total,
                }
            },
            color: pal.vram,
            why: na_why(backend, "memory use", "vram used", caveat, Some(s)),
            area: true,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Power),
            label: "Power",
            value: s.power_mw.filter(|_| has).map(fmt::watts),
            sub: match (s.power_limit_mw, d.info.power_limit_mw) {
                (Some(l), _) => format!("limit {}", fmt::trim_num(l as f64 / 1000.0)),
                (None, Some(l)) => format!("limit {} at startup", fmt::watts(l)),
                _ => "limit not reported".into(),
            },
            color: pal.amber,
            why: na_why(backend, "board power", "power", caveat, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Temp),
            label: "Temp",
            value: s.temp_c.filter(|_| has).map(|c| units.temp(c)),
            sub: {
                let mut v = Vec::new();
                if let Some(j) = s.temp_junction_c {
                    v.push(format!("jct {}", bare_temp(units, j)));
                }
                if let Some(mt) = s.temp_mem_c {
                    v.push(format!("mem {}", bare_temp(units, mt)));
                }
                match d.info.temp_slowdown_c {
                    Some(sd) => v.push(format!("slowdown {}", bare_temp(units, sd))),
                    None if v.is_empty() => v.push("slowdown not reported".into()),
                    None => {}
                }
                v.join(" · ")
            },
            color: pal.red_text,
            why: na_why(backend, "temperature", "temp", caveat, Some(s)),
            area: false,
            hot: matches!((s.temp_c, d.info.temp_slowdown_c), (Some(c), Some(sd)) if c >= sd - 5.0),
        },
        Reading {
            metric: Some(Metric::Clock),
            label: "SM clock",
            value: s.sm_clock_mhz.filter(|_| has).map(|c| c.to_string()),
            sub: {
                let mut v = vec!["MHz".to_string()];
                if let (Some(was), Some(_)) = (d.clock_before_throttle, d.throttle_since) {
                    v.push(format!("was {was}"));
                }
                if let Some(p) = s.pstate {
                    v.push(format!("P{p}"));
                }
                v.join(" · ")
            },
            color: pal.purple,
            why: na_why(backend, "the shader clock", "sm clock", caveat, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Fan),
            label: "Fan",
            value: match (s.fan_rpm, s.fan_pct) {
                (Some(r), _) => Some(format!("{r} rpm")),
                (None, Some(p)) => Some(fmt::pct(p)),
                _ => None,
            }
            .filter(|_| has),
            sub: match (s.fan_rpm, s.fan_pct) {
                (Some(_), Some(p)) => fmt::pct(p),
                (None, Some(_)) => "commanded duty".into(),
                _ => String::new(),
            },
            color: pal.cyan,
            why: na_why(backend, "fan", "fan", None, Some(s)),
            area: false,
            hot: false,
        },
        Reading {
            metric: None,
            label: "PCIe",
            value: s.pcie_gen.filter(|_| has).map(|gn| {
                format!(
                    "Gen{gn}{}",
                    s.pcie_width.map(|w| format!(" x{w}")).unwrap_or_default()
                )
            }),
            sub: match (d.info.pcie_max_gen, d.info.pcie_max_width) {
                (Some(gm), Some(wm)) => format!("max Gen{gm} x{wm} · width not judged"),
                (Some(gm), None) => format!("max Gen{gm} · width not judged"),
                _ => "max not reported · width not judged".into(),
            },
            color: pal.muted,
            why: na_why(backend, "the PCIe link", "pcie gen", caveat, Some(s)),
            area: false,
            hot: false,
        },
    ];
    if d.is_lost() {
        for r in &mut v {
            r.sub = format!("LOST · frozen · {}", r.sub);
        }
    }
    v
}

// ------------------------------------------------------------------------------------
// Replay
// ------------------------------------------------------------------------------------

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
    // A recording keeps no backend name, so the reason is the generic "not reported by
    // this source" rather than a guessed driver.
    let why_of = |m: &str, key: &str| {
        if row.is_some() {
            na_why(None, m, key, None, None)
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
            why: why_of("the shader clock", "sm clock"),
            area: false,
            hot: false,
        },
        Reading {
            metric: Some(Metric::Fan),
            label: "Fan",
            value: row.as_ref().and_then(|x| x.fan_max_pct).map(fmt::pct),
            sub: "max in the bucket".into(),
            color: pal.cyan,
            why: if row.is_some() {
                "No fan reading was recorded (fanless, or not exposed by the driver).".into()
            } else {
                not_rec.into()
            },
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
    let tracks = tracks(inputs, app);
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

pub fn view<'a>(app: &'a App, d: Dash) -> El<'a> {
    responsive(move |size| body(app, &d, size)).into()
}

/// Pixel height of the hero chart for a body of `size` (the window minus the header):
/// about [`HERO_SHARE`] of the window, less the hero's header and legend rows.
pub fn hero_chart_height(body_h: f32) -> f32 {
    let window_h = body_h + 60.0;
    (window_h * HERO_SHARE - 130.0).clamp(160.0, 1400.0)
}

/// About how tall the details row will draw at `body_w`: one 34 px line per ~170 px
/// chips' worth of width (they wrap). 0 without details.
pub fn details_height(n: usize, body_w: f32) -> f32 {
    if n == 0 {
        return 0.0;
    }
    let per_line = ((body_w - RAIL_W - 64.0) / 170.0).floor().max(1.0);
    (n as f32 / per_line).ceil() * 34.0
}

/// The compact layout's chart height: what is left of the body under the device line
/// (and the padding), never below 72 px.
pub fn compact_chart_height(body_h: f32) -> f32 {
    (body_h - 62.0).clamp(72.0, 400.0)
}

fn body<'a>(app: &'a App, d: &Dash, size: Size) -> El<'a> {
    let narrow = size.width < RAIL_AUTO_COLLAPSE_W;
    let compact = size.width < COMPACT_W || size.height < COMPACT_H;
    let collapsed = rail_collapsed(
        app.settings.rail_collapsed,
        size.width,
        app.rail_narrow_open,
    );
    let side = rail(app, d, collapsed, narrow);
    let mut main = column![]
        .spacing(if compact { 8 } else { 12 })
        .width(Length::Fill);
    if let Some(at) = d.replay_at {
        main = main.push(super::replay_bar(app, at));
    }
    let has_device = !d.readings.is_empty();
    if d.replay_at.is_none() && has_device {
        if let Some(msg) = collector_down(app) {
            main = main.push(collector_down_banner(app, msg));
        }
    }
    if has_device {
        main = main.push(if compact {
            hero_compact(app, d, compact_chart_height(size.height))
        } else {
            // The details row lives inside the hero's share: the chart gives up its
            // height, so the drawer below never moves for it.
            let h = (hero_chart_height(size.height) - details_height(d.details.len(), size.width))
                .max(160.0);
            hero(app, d, h, size.width < 1280.0)
        });
    } else if d.replay_at.is_none() {
        main = main.push(waiting(app));
    }
    let small = size.height < DRAWER_AUTO_COLLAPSE_H;
    main = main.push(drawer(app, d, size.width < 1100.0, small));
    row![
        side,
        scrollable(container(main).padding(if compact { [8, 6] } else { [14, 16] }))
            .height(Length::Fill),
    ]
    .height(Length::Fill)
    .into()
}

/// The "zoomed" chip and its reset, when the chart shows a custom window.
fn zoom_chip<'a>(app: &'a App, d: &Dash) -> Option<El<'a>> {
    let pal = app.pal();
    let zoomed = match d.replay_at {
        None => app.live_zoom.is_some(),
        Some(_) => app.replay.zoom.is_some(),
    };
    zoomed.then(|| {
        tip(
            button(t(
                format!("{} · reset", fmt::dur(d.t1.saturating_sub(d.t0))),
                12.0,
                pal.link,
            ))
            .padding([5, 8])
            .style(pal.ghost())
            .on_press(Message::Chart(Gesture::Reset)),
            "Zoomed: wheel or +/− to zoom, drag to select, shift- or middle-drag to pan. \
             Double-click the chart or Ctrl+0 resets."
                .into(),
            pal,
        )
    })
}

/// The range presets (live), or the source note (replay), plus the zoom chip.
fn range_row<'a>(app: &'a App, d: &Dash) -> El<'a> {
    let pal = app.pal();
    let mut tail = row![].spacing(8).align_y(Alignment::Center);
    if d.replay_at.is_none() {
        let preset = app.live_zoom.is_none();
        let ranges = row(Range::ALL.iter().map(|&r| {
            let on = preset && r == app.range;
            button(
                text(r.label())
                    .size(12)
                    .font(if on { SANS_SEMI } else { SANS }),
            )
            .padding([5, 8])
            .style(pal.seg(on))
            .on_press(Message::Range(r))
            .into()
        }))
        .spacing(2);
        tail = tail.push(container(ranges).padding(2).style(pal.sunken()));
    } else {
        tail = tail.push(t(d.source_note.clone(), 12.0, pal.muted));
    }
    if let Some(z) = zoom_chip(app, d) {
        tail = tail.push(z);
    }
    tail.wrap().vertical_spacing(6).into()
}

/// The hero for a small window: device line, chart, then the ranges and readings.
fn hero_compact<'a>(app: &'a App, d: &Dash, chart_h: f32) -> El<'a> {
    let pal = app.pal();
    let mut head = row![].spacing(8).align_y(Alignment::Center);
    if let Some(c) = d.cards.get(d.sel) {
        head = head.push(idx_badge(c.idx, vendor_color(c.vendor, pal), pal));
        head = head.push(semi(fmt::ellipsize(&c.name, 18), 13.0, pal.text));
    }
    // The "why" banner goes right under the chart here: on one line with the device it
    // would wrap and push the chart off a 240 px window.
    let why = d.why.as_ref().map(|w| why_pill(w, pal));
    let chips = d.readings.iter().map(|r| {
        let on = r.metric.is_some_and(|m| app.shown.has(m));
        let value: El<'a> = match &r.value {
            Some(v) => mono_b(v.clone(), 13.0, if r.hot { pal.red_text } else { pal.text }).into(),
            None => tip(mono_b(NA, 13.0, pal.muted), r.why.clone(), pal),
        };
        let body = row![
            swatch(r.color, r.area, on || r.metric.is_none()),
            t(r.label, 11.0, pal.muted),
            value
        ]
        .spacing(5)
        .align_y(Alignment::Center);
        match r.metric {
            Some(m) => button(body)
                .padding([4, 7])
                .style(pal.chip(on))
                .on_press(Message::ToggleSeries(m))
                .into(),
            None => container(body).padding([4, 7]).style(pal.sunken()).into(),
        }
    });
    container(
        column![head.wrap().vertical_spacing(4), main_chart(app, d, chart_h)]
            .push(why)
            .push(range_row(app, d))
            .push(row(chips).spacing(6).wrap().vertical_spacing(6))
            .push(details_row(app, d))
            .spacing(8),
    )
    .padding(8)
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}

/// The live collector is down: what happened, and when it is retried. `None` while it
/// runs (or before it ever started).
pub fn collector_down(app: &App) -> Option<String> {
    let what = match &app.child {
        crate::app::ChildState::Failed(e) => format!("Could not start the live collector: {e}"),
        crate::app::ChildState::Exited(e) => format!("The live collector stopped: {e}"),
        _ => return None,
    };
    Some(match app.child_restart.due_ms {
        Some(due) => format!(
            "{what} — restarting in {}",
            fmt::dur(due.saturating_sub(app.now()).max(1000))
        ),
        None => what,
    })
}

/// Shown above the (now frozen) live panes when the collector died after frames had
/// arrived: the STALE pill alone said "old numbers" but never why, or that a restart is
/// coming.
fn collector_down_banner<'a>(app: &'a App, msg: String) -> El<'a> {
    let pal = app.pal();
    container(
        row![
            icon(Icon::Warning(pal.red), 20.0, pal),
            column![
                semi(msg, 14.0, pal.red_text),
                t(
                    "The numbers below are the last ones received — not current.",
                    12.0,
                    pal.muted
                ),
            ]
            .spacing(4),
        ]
        .spacing(12)
        .align_y(Alignment::Center),
    )
    .padding([10, 14])
    .width(Length::Fill)
    .style(pal.banner(pal.red, true))
    .into()
}

fn waiting<'a>(app: &'a App) -> El<'a> {
    let pal = app.pal();
    let msg =
        collector_down(app).unwrap_or_else(|| "Waiting for the first frame from gpuviewer…".into());
    container(
        column![
            semi(msg, 15.0, pal.text),
            t(app.notes.join("\n"), 12.0, pal.muted)
        ]
        .spacing(6),
    )
    .padding(16)
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}

fn badge_colors(lvl: Level, pal: Pal) -> (Color, Color) {
    match lvl {
        Level::Critical => (Pal::alpha(pal.red, 0.14), pal.red_text),
        Level::Warning => (Pal::alpha(pal.amber, 0.14), pal.amber),
        _ => (pal.raised, pal.muted),
    }
}

/// The note under the rail: who records, and whether closing this window stops it —
/// true to what is actually running.
pub fn recording_note(app: &App) -> &'static str {
    if app.tray_owns_recording() {
        "Closing this window keeps recording in the tray. Quit from the tray icon."
    } else if app.tray_running() {
        "gpuviewer-tray is still running and keeps recording in the background (Settings can quit it)."
    } else {
        "Recording runs in this window's collector (no tray): it stops when the window closes."
    }
}

fn rail<'a>(app: &'a App, d: &Dash, collapsed: bool, narrow: bool) -> El<'a> {
    let pal = app.pal();
    let units = app.settings.units;
    let chevron = tip(
        button(icon(
            Icon::Chevron(if collapsed { Dir::Right } else { Dir::Left }),
            14.0,
            pal,
        ))
        .padding(8)
        .style(pal.ghost())
        .on_press(Message::ToggleRail { narrow }),
        if collapsed {
            "Expand the device list".into()
        } else {
            "Collapse the device list".into()
        },
        pal,
    );
    let head: El<'a> = if collapsed {
        container(chevron)
            .width(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .into()
    } else {
        row![
            eyebrow("Devices", pal),
            Space::new().width(Length::Fill),
            chevron
        ]
        .align_y(Alignment::Center)
        .into()
    };
    let mut col = column![head].spacing(8).width(Length::Fill);
    for c in &d.cards {
        let selected = c.idx == d.sel;
        let dimc = |col: Color| if c.lost { pal.dim(col) } else { col };
        if collapsed {
            let body = column![
                idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
                mono_b(fmt::pct_opt(c.util), 11.0, dimc(pal.text)),
                dot(c.dot(pal), 8.0),
            ]
            .spacing(6)
            .align_x(Alignment::Center);
            let mut hint = format!("GPU{} {} · util {}", c.idx, c.name, fmt::pct_opt(c.util));
            if let Some((b, _)) = &c.badge {
                hint.push_str(" · ");
                hint.push_str(b);
            }
            col = col.push(tip(
                button(
                    container(body)
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                )
                .padding([8, 4])
                .width(Length::Fill)
                .style(pal.card(selected, c.lost))
                .on_press(Message::SelectDevice(c.idx)),
                hint,
                pal,
            ));
            continue;
        }
        let frac = c
            .mem_used
            .zip(c.mem_total)
            .map(|(u, t)| u as f64 / t.max(1) as f64);
        let mut body = column![
            row![
                idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
                semi(fmt::ellipsize(&c.name, 24), 13.0, dimc(pal.text)).width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
            row![
                mono("util ", 12.0, pal.muted),
                mono_b(fmt::pct_opt(c.util), 12.0, dimc(pal.text)),
                Space::new().width(Length::Fill),
                mono(units.temp_opt(c.temp), 12.0, pal.muted),
                Space::new().width(Length::Fill),
                mono(fmt::watts_opt(c.power), 12.0, pal.muted),
            ],
            bar(c.util.map(|u| u as f64 / 100.0), dimc(pal.util), pal),
            mono(
                format!("VRAM {}", units.used_of(c.mem_used, c.mem_total)),
                11.0,
                pal.muted
            ),
            bar(frac, dimc(pal.vram), pal),
        ]
        .spacing(7);
        if let Some((b, lvl)) = &c.badge {
            let (bg, fg) = badge_colors(*lvl, pal);
            body = body.push(pill(mono_b(b.clone(), 10.0, fg), bg, fg, None));
        }
        col = col.push(
            button(body)
                .padding(11)
                .width(Length::Fill)
                .style(pal.card(selected, c.lost))
                .on_press(Message::SelectDevice(c.idx)),
        );
    }
    if d.cards.len() > 1 && d.replay_at.is_none() {
        let b = if collapsed {
            tip(
                button(
                    container(t("All", 12.0, pal.text))
                        .width(Length::Fill)
                        .align_x(Alignment::Center),
                )
                .padding([6, 4])
                .width(Length::Fill)
                .style(pal.ghost())
                .on_press(Message::Nav(Screen::Overview)),
                "All GPUs overview".into(),
                pal,
            )
        } else {
            button(t("All GPUs overview", 13.0, pal.text))
                .padding([8, 12])
                .width(Length::Fill)
                .style(pal.ghost())
                .on_press(Message::Nav(Screen::Overview))
                .into()
        };
        col = col.push(b);
    }
    if !collapsed {
        col = col.push(
            container(t(recording_note(app), 12.0, pal.muted))
                .padding(10)
                .width(Length::Fill)
                .style(pal.sunken()),
        );
    }
    container(scrollable(col.padding([14, 10])).height(Length::Fill))
        .width(if collapsed { RAIL_W_COLLAPSED } else { RAIL_W })
        .height(Length::Fill)
        .style(pal.rail())
        .into()
}

/// The "why" pill on the chart: the compact verdict + FACT/LIKELY chip; the full
/// headline, detail and provenance on hover.
fn why_pill<'a>(w: &Why, pal: Pal) -> El<'a> {
    let lc = level_color(w.level, pal);
    let (bg, fg, edge) = match w.level {
        Level::Critical => (Pal::alpha(pal.red, 0.12), pal.red_text, pal.red),
        Level::Warning => (Pal::alpha(pal.amber, 0.12), pal.amber, pal.amber_border),
        Level::Info => (Pal::alpha(pal.util, 0.10), pal.text, Pal::alpha(lc, 0.7)),
        Level::Calm => (pal.raised, pal.text2, pal.border),
    };
    let mut r = row![semi(w.short.clone(), 12.0, fg)]
        .spacing(8)
        .align_y(Alignment::Center);
    if !matches!(w.kind, WhyKind::NoData | WhyKind::Unobservable) {
        let fact = w.basis == Basis::Fact;
        r = r.push(conf_chip(fact, if fact { "FACT" } else { "LIKELY" }, pal));
    }
    tip(
        container(r)
            .padding([4, 10])
            .style(Pal::pill(bg, fg, Some(edge))),
        format!("{}\n{}\n{}", w.headline, w.detail, w.chip),
        pal,
    )
}

fn hero<'a>(app: &'a App, d: &Dash, chart_h: f32, compact: bool) -> El<'a> {
    let pal = app.pal();
    let mut head = row![].spacing(10).align_y(Alignment::Center);
    if let Some(c) = d.cards.get(d.sel) {
        head = head.push(idx_badge(c.idx, vendor_color(c.vendor, pal), pal));
        head = head.push(semi(fmt::ellipsize(&c.name, 40), 16.0, pal.text));
    }
    if let Some(w) = &d.why {
        head = head.push(why_pill(w, pal));
        if let (Some(onset), None) = (w.onset_ms, d.replay_at) {
            let dev = app.model.devices.get(app.sel).map(|d| d.id.clone());
            let b = button(semi("Rewind to onset →", 13.0, pal.link))
                .padding([2, 4])
                .style(pal.link_btn());
            head = head.push(if app.db.is_some() {
                El::from(b.on_press(Message::Rewind(dev, onset)))
            } else {
                tip(
                    b,
                    "No readable recording to rewind (is the tray recording?)".into(),
                    pal,
                )
            });
        }
    }
    head = head.push(Space::new().width(Length::Fill));
    // On a narrow window the ranges get their own line under the header.
    let tail = range_row(app, d);
    let mut col = if compact {
        column![head, tail].spacing(10)
    } else {
        column![head.push(tail)].spacing(10)
    };
    if let Some(w) = &d.why {
        if !w.detail.is_empty() {
            col = col.push(t(w.detail.clone(), 12.0, pal.muted));
        }
    }
    col = col.push(legend(app, d));
    col = col.push(main_chart(app, d, chart_h));
    col = col.push(
        row![
            t(
                "throttling shaded (observed only) · hatched = not recorded · dots = events",
                11.0,
                pal.muted
            ),
            Space::new().width(Length::Fill),
            t(
                if d.replay_at.is_none() {
                    format!("{} · wheel zooms, drag selects", d.source_note)
                } else {
                    "click to move the cursor · wheel zooms, drag selects".into()
                },
                11.0,
                pal.muted
            ),
        ]
        .spacing(12),
    );
    col = col.push(sparks(app, d));
    if let Some(row) = details_row(app, d) {
        col = col.push(row);
    }
    container(col)
        .padding([14, 16])
        .width(Length::Fill)
        .style(pal.panel())
        .into()
}

fn swatch<'a>(c: Color, area: bool, on: bool) -> El<'a> {
    let c = if on { c } else { Pal::alpha(c, 0.3) };
    container(Space::new().width(12).height(if area { 10 } else { 3 }))
        .style(Pal::bar_fill(c))
        .into()
}

/// The details row under the chart: the vendor readings as small read-only chips, each
/// "—" with its reason on hover. `None` when the source has none.
fn details_row<'a>(app: &'a App, d: &Dash) -> Option<El<'a>> {
    if d.details.is_empty() {
        return None;
    }
    let pal = app.pal();
    // One tooltip per chip: the reason for a "—", else what the number is.
    let chips = d.details.iter().map(|r| {
        let (value, hover) = match &r.value {
            Some(v) => (mono_b(v.clone(), 12.0, pal.text), r.sub.clone()),
            None => (mono_b(NA, 12.0, pal.muted), r.why.clone()),
        };
        let body = row![t(r.label, 11.0, pal.muted), value]
            .spacing(6)
            .align_y(Alignment::Center);
        tip(
            container(body).padding([4, 8]).style(pal.sunken()),
            hover,
            pal,
        )
    });
    Some(row(chips).spacing(6).wrap().vertical_spacing(6).into())
}

/// Legend-as-readings: each chip shows its series' value now and its context; clicking
/// toggles the series in the main chart.
fn legend<'a>(app: &'a App, d: &Dash) -> El<'a> {
    let pal = app.pal();
    let chips = d.readings.iter().map(|r| {
        let on = r.metric.is_some_and(|m| app.shown.has(m));
        let value: El<'a> = match &r.value {
            Some(v) => mono_b(v.clone(), 15.0, if r.hot { pal.red_text } else { pal.text }).into(),
            None => tip(mono_b(NA, 15.0, pal.muted), r.why.clone(), pal),
        };
        let mut body = row![
            swatch(r.color, r.area, on || r.metric.is_none()),
            t(r.label, 12.0, pal.muted),
            value,
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if !r.sub.is_empty() {
            body = body.push(t(r.sub.clone(), 11.0, pal.muted));
        }
        match r.metric {
            Some(m) => button(body)
                .padding([6, 10])
                .style(pal.chip(on))
                .on_press(Message::ToggleSeries(m))
                .into(),
            None => container(body).padding([6, 10]).style(pal.sunken()).into(),
        }
    });
    row(chips).spacing(8).wrap().into()
}

fn main_chart<'a>(app: &'a App, d: &Dash, h: f32) -> El<'a> {
    let pal = app.pal();
    let mut c: TimeChart<Message> = TimeChart::new(d.t0, d.t1, pal, app.settings.units);
    for tr in &d.tracks {
        if !app.shown.has(tr.metric) {
            continue;
        }
        c.series
            .extend(tr.series.iter().cloned().map(|s| s.gap(d.gap_ms)));
        c.refs.extend(tr.refs.iter().cloned());
    }
    let none_on = c.series.is_empty();
    c.throttle = d.throttle.clone();
    c.holes = d.holes.clone();
    c.markers = d.markers.clone();
    c.axis = true;
    c.y_labels = true;
    c.now_label = d.replay_at.is_none();
    c.cursor = d.replay_at;
    c.empty_note = Some(match app.shown.sole().and_then(|m| d.track(m)) {
        _ if none_on => "No series selected — click a reading above to chart it".into(),
        Some(tr) if d.replay_at.is_none() => tr.empty.clone(),
        _ => "Nothing recorded in this window".into(),
    });
    if d.replay_at.is_some() {
        c.on_click = Some(Box::new(Message::ReplayAt));
    }
    c.on_gesture = Some(Box::new(Message::Chart));
    container(canvas(c).width(Length::Fill).height(h))
        .id(HERO_CHART_ID)
        .width(Length::Fill)
        .into()
}

/// The sparkline strip: power vs limit, temperature, SM clock, fan. Clicking one
/// promotes it — the main chart then shows only that reading.
fn sparks<'a>(app: &'a App, d: &Dash) -> El<'a> {
    let pal = app.pal();
    let tiles = [Metric::Power, Metric::Temp, Metric::Clock, Metric::Fan]
        .into_iter()
        .filter_map(|m| d.track(m))
        .map(|tr| {
            let mut c: TimeChart<Message> = TimeChart::new(d.t0, d.t1, pal, app.settings.units);
            c.series = tr
                .series
                .iter()
                .take(1)
                .cloned()
                .map(|s| {
                    let mut s = s.gap(d.gap_ms);
                    s.width = 1.5;
                    s.fill = false;
                    s
                })
                .collect();
            c.refs = tr
                .refs
                .iter()
                .cloned()
                .map(|mut r| {
                    r.label.clear();
                    r
                })
                .collect();
            c.holes = d.holes.clone();
            c.hover = false;
            let solo = app.shown.sole() == Some(tr.metric);
            button(
                row![
                    column![
                        t(tr.title, 11.0, pal.muted),
                        mono_b(tr.now.clone(), 13.0, pal.text)
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    canvas(c).width(90).height(28),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            )
            .padding([8, 10])
            .width(Length::Fill)
            .style(pal.chip(solo))
            .on_press(Message::Promote(tr.metric))
            .into()
        });
    container(row(tiles).spacing(8).width(Length::Fill))
        .padding(iced::Padding {
            top: 8.0,
            ..Default::default()
        })
        .into()
}

/// The drawer's one-line summary: "3 running · 2 exited · 5 events in range".
pub fn drawer_summary(app: &App, d: &Dash) -> String {
    match d.replay_at {
        Some(_) => format!(
            "{} at the cursor · {} events in this window",
            app.replay.procs.len(),
            d.events_in_range
        ),
        None => {
            let (running, exited) = app.model.devices.get(app.sel).map_or((0, 0), |dev| {
                let led = &app.model.ledger;
                (
                    led.running(&dev.id).count(),
                    led.exited().filter(|e| e.rec.dev == dev.id).count(),
                )
            });
            format!(
                "{running} running · {exited} exited · {} events in range",
                d.events_in_range
            )
        }
    }
}

/// Whether the drawer renders open: the saved choice, except on a short window, where
/// it starts collapsed unless opened this session (like the rail).
pub fn drawer_open(saved: bool, small: bool, small_open: bool) -> bool {
    if small {
        small_open
    } else {
        saved
    }
}

fn drawer<'a>(app: &'a App, d: &Dash, stack: bool, small: bool) -> El<'a> {
    let pal = app.pal();
    let open = drawer_open(app.settings.drawer_open, small, app.drawer_small_open);
    let toggle = row![
        button(
            row![
                icon(
                    Icon::Chevron(if open { Dir::Down } else { Dir::Right }),
                    12.0,
                    pal
                ),
                t("Processes & events", 13.0, pal.text),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([7, 12])
        .style(pal.ghost())
        .on_press(Message::ToggleDrawer { small }),
        t(drawer_summary(app, d), 12.0, pal.muted),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .wrap()
    .vertical_spacing(4);
    let mut col = column![toggle].spacing(12);
    if open {
        let procs = super::procs::panel(app, d.replay_at);
        let feed = super::feed::panel(app, d.replay_at);
        let panes: El<'a> = if stack {
            column![procs, feed].spacing(12).into()
        } else {
            row![
                container(procs).width(Length::FillPortion(2)),
                container(feed).width(Length::FillPortion(1)),
            ]
            .spacing(12)
            .into()
        };
        col = col.push(panes);
    }
    col.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Shown;

    #[test]
    fn the_hero_is_about_half_the_window() {
        // 980 px window → ~920 px body: the chart gets 980 × 0.55 − 130 ≈ 409 px.
        let h = hero_chart_height(920.0);
        assert!((400.0..420.0).contains(&h), "{h}");
        assert_eq!(hero_chart_height(1.0), 160.0, "never collapses to nothing");
        assert!(hero_chart_height(2100.0) > hero_chart_height(920.0));
    }

    #[test]
    fn shown_series_toggle_promote_and_sole() {
        let mut s = Shown::default();
        assert!(s.has(Metric::Util) && s.has(Metric::Vram) && !s.has(Metric::Power));
        assert_eq!(s.sole(), None);
        s.toggle(Metric::Vram);
        assert_eq!(s.sole(), Some(Metric::Util));
        s.toggle(Metric::Power);
        assert!(s.has(Metric::Power));
        let p = Shown::only(Metric::Fan);
        assert_eq!(p.sole(), Some(Metric::Fan));
        for m in Metric::ALL {
            assert_eq!(p.has(m), m == Metric::Fan);
        }
    }

    #[test]
    fn a_dot_is_green_only_for_an_observed_all_clear() {
        let pal = Pal::DARK;
        let mut c = Card {
            idx: 0,
            name: String::new(),
            vendor: Vendor::Nvidia,
            util: None,
            temp: None,
            power: None,
            mem_used: None,
            mem_total: None,
            badge: None,
            clear: false,
            lost: false,
            spark: Vec::new(),
        };
        assert_eq!(c.dot(pal), pal.muted, "unobservable is not all-clear");
        c.clear = true;
        assert_eq!(c.dot(pal), pal.green);
        c.lost = true;
        assert_eq!(c.dot(pal), pal.muted);
        c.badge = Some(("THERMAL THROTTLE".into(), Level::Critical));
        assert_eq!(c.dot(pal), pal.red);
    }

    /// A "—" tooltip names the cause the backend OBSERVED this tick (shipped over NDJSON
    /// in the sample's `absence` map) — an Intel GT asleep in RC6 is not "no clock file
    /// on this kernel" — and falls back to the structural reason without one.
    #[test]
    fn dash_tooltips_use_the_observed_cause() {
        let mut s = DynamicSample::default();
        s.note_absent("sm_clock_mhz", gpuviewer_core::absence::cause::GT_ASLEEP);
        let observed = na_why(
            Some("intel"),
            "the shader clock",
            "sm clock",
            None,
            Some(&s),
        );
        assert!(observed.contains("RC6"), "{observed}");
        let structural = na_why(
            Some("intel"),
            "the shader clock",
            "sm clock",
            None,
            Some(&DynamicSample::default()),
        );
        assert!(
            structural.contains("actual-frequency file") && !structural.contains("RC6"),
            "{structural}"
        );
    }

    /// The vendor readings reach the dashboard: the mock NVIDIA device's BAR1 and clocks
    /// (from the same rows as the TUI info panel), each a read-only details chip; a
    /// rare-hardware reading it does not report (MIG, NVLink) adds no "—" chip.
    #[test]
    fn vendor_readings_are_legend_chips() {
        let app = crate::snapshots::app_on(Screen::Live, false);
        let d = live(&app);
        let chip = |l: &str| d.details.iter().find(|r| r.label == l);
        let bar1 = chip("BAR1").expect("the BAR1 chip");
        assert!(bar1.metric.is_none() && bar1.value.is_some(), "{bar1:?}");
        assert!(bar1.sub.contains("not VRAM"));
        assert!(chip("clocks").and_then(|r| r.value.clone()).is_some());
        assert!(chip("MIG").is_none() && chip("NVLink").is_none());
        // The legend keeps the core seven (the cards index into them); the vendor
        // readings sit in the details row under the chart, never pushing it down.
        assert_eq!(d.readings.len(), 7);
        assert_eq!(d.readings[0].label, "Util");
        assert_eq!(d.readings[5].label, "Fan");
    }
}
