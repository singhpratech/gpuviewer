//! The dashboard (Main.dc.html): device sidebar, the "why" banner, reading tiles, the
//! util+VRAM chart with ranges, three mini charts, processes and the event feed. Live and
//! Replay render the same layout from a [`Dash`] built from either source.

use gpuviewer_core::{DynamicSample, Event, Vendor};
use gpuviewer_history::{SampleRollup, Tier};
use iced::widget::{button, canvas, column, container, grid, row, scrollable, text, Space};
use iced::{Alignment, Color, Length};

use super::widgets::*;
use crate::app::{App, Message, Range, Screen};
use crate::chart::{
    self, auto_range, Dash as LineDash, Fmt, Marker, Pt, RefLine, Series, TimeChart, GAP_BRIDGE_MS,
};
use crate::fmt::{self, NA};
use crate::history;
use crate::theme::Pal;
use crate::why::{self, Basis, Level, Why};

/// One sidebar card.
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
    pub lost: bool,
    /// Utilization history for the overview grid's sparkline.
    pub spark: Vec<Pt>,
}

#[derive(Clone, Debug)]
pub struct TileSpec {
    pub label: &'static str,
    pub value: Option<String>,
    pub sub: String,
    pub color: Color,
    pub why: String,
}

#[derive(Clone, Debug)]
pub struct Mini {
    pub title: &'static str,
    pub now: String,
    pub series: Vec<Series>,
    pub refs: Vec<RefLine>,
    pub note: String,
    pub empty: String,
}

/// Everything one dashboard frame shows.
#[derive(Clone, Debug)]
pub struct Dash {
    pub replay_at: Option<u64>,
    pub cards: Vec<Card>,
    pub sel: usize,
    pub why: Option<Why>,
    pub tiles: Vec<TileSpec>,
    pub t0: u64,
    pub t1: u64,
    pub util: Vec<Pt>,
    pub vram: Vec<Pt>,
    pub mem_total: Option<u64>,
    pub throttle: Vec<(u64, u64)>,
    pub holes: Vec<(u64, u64)>,
    pub markers: Vec<Marker>,
    pub minis: Vec<Mini>,
    pub source_note: String,
    /// Longest step drawn as a line (wider when rollups are in view).
    pub gap_ms: u64,
}

fn na_why(metric: &str, caveat: Option<&str>) -> String {
    let mut s = format!("This driver does not report {metric} for this GPU here.");
    if let Some(c) = caveat {
        s.push(' ');
        s.push_str(c);
    }
    s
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
        return Dash::empty(cards, pal);
    };
    let caveat = d.info.source_caveat.as_deref();
    let w = why::assess(d, cadence, interval, units);
    let s = d.latest().cloned().unwrap_or_default();
    let has = d.latest().is_some();

    // ---- tiles ----
    let slope = d.vram_slope_per_min(180_000);
    let mut tiles = vec![
        TileSpec {
            label: "Utilization",
            value: s.util_pct.filter(|_| has).map(fmt::pct),
            sub: match &s.util_engine {
                Some(e) => format!("busiest engine: {e} · duty cycle"),
                None => "duty cycle, not capacity".into(),
            },
            color: pal.util,
            why: na_why("utilization", caveat),
        },
        TileSpec {
            label: "VRAM",
            value: s.mem_used_bytes.filter(|_| has).map(|b| units.bytes(b)),
            sub: {
                let total = d
                    .mem_total
                    .map(|t| {
                        format!(
                            "of {}",
                            fmt::trim_num(units.gib_value(t)) + " " + units.big_unit()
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
            why: na_why("memory use", caveat),
        },
        TileSpec {
            label: "Power",
            value: s.power_mw.filter(|_| has).map(fmt::watts),
            sub: match (s.power_limit_mw, d.info.power_limit_mw) {
                (Some(l), _) => format!("limit {} (enforced)", fmt::watts(l)),
                (None, Some(l)) => format!("limit {} (at startup)", fmt::watts(l)),
                _ => "limit not reported".into(),
            },
            color: pal.text,
            why: na_why("board power", caveat),
        },
        TileSpec {
            label: "Temperature",
            value: s.temp_c.filter(|_| has).map(|c| units.temp(c)),
            sub: {
                let mut v = Vec::new();
                if let Some(j) = s.temp_junction_c {
                    v.push(format!(
                        "junction {}",
                        units.temp(j).trim_end_matches(['°', 'C', 'F', ' '])
                    ));
                }
                if let Some(mt) = s.temp_mem_c {
                    v.push(format!(
                        "mem {}",
                        units.temp(mt).trim_end_matches(['°', 'C', 'F', ' '])
                    ));
                }
                if v.is_empty() {
                    match d.info.temp_slowdown_c {
                        Some(sd) => format!("slowdown at {}", units.temp(sd)),
                        None => "junction/memory not reported".into(),
                    }
                } else {
                    v.join(" · ")
                }
            },
            color: match (s.temp_c, d.info.temp_slowdown_c) {
                (Some(c), Some(sd)) if c >= sd - 5.0 => pal.red_text,
                _ => pal.text,
            },
            why: na_why("temperature", caveat),
        },
        TileSpec {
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
            color: pal.text,
            why: na_why("the shader clock", caveat),
        },
        TileSpec {
            label: "Fan",
            value: match (s.fan_rpm, s.fan_pct) {
                (Some(r), _) => Some(r.to_string()),
                (None, Some(p)) => Some(fmt::pct(p)),
                _ => None,
            }
            .filter(|_| has),
            sub: match (s.fan_rpm, s.fan_pct) {
                (Some(_), Some(p)) => format!("rpm · {}", fmt::pct(p)),
                (Some(_), None) => "rpm".into(),
                (None, Some(_)) => "commanded duty".into(),
                _ => "fanless or not exposed".into(),
            },
            color: pal.text,
            why: "No fan reading: fanless (laptop/iGPU) or not exposed by this driver.".into(),
        },
        TileSpec {
            label: "PCIe link",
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
            color: pal.text,
            why: "Only NVML reports the slot link; AMD/Intel sysfs link files describe the card's \
                  internal switch, so they are not shown."
                .into(),
        },
    ];
    if d.is_lost() {
        for t in &mut tiles {
            t.sub = format!("LOST · frozen · {}", t.sub);
            t.color = pal.dim(t.color);
        }
    }

    // ---- window: live samples, with the recording filling anything older ----
    let t1 = m.last_frame_ms.unwrap_or_else(|| app.now());
    let t0 = t1.saturating_sub(app.range.ms());
    let live_first = d.series.front().map_or(u64::MAX, |s| s.ts_ms);
    let cache = &app.range_cache;
    let rolled: (Option<Tier>, Vec<&SampleRollup>) =
        if cache.dev.as_ref() == Some(&d.id) && cache.range == Some(app.range) {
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
    let lv: Vec<&DynamicSample> = d.since(t0).collect();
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
    let util = merge(&|r| r.util_avg.map(f64::from), &|s| {
        s.util_pct.map(f64::from)
    });
    let vram = merge(&|r| r.mem_avg.map(|v| v as f64), &|s| {
        s.mem_used_bytes.map(|v| v as f64)
    });
    let power = merge(&|r| r.power_avg_mw.map(f64::from), &|s| {
        s.power_mw.map(f64::from)
    });
    let temp = merge(&|r| r.temp_avg_c.map(f64::from), &|s| {
        s.temp_c.map(f64::from)
    });
    let junction: Vec<Pt> = lv
        .iter()
        .map(|s| Pt::new(s.ts_ms, s.temp_junction_c.map(f64::from)))
        .collect();
    let clock = merge(&|r| r.sm_clock_avg.map(f64::from), &|s| {
        s.sm_clock_mhz.map(f64::from)
    });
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

    // Events on the axis: this session's, plus the recording's for the older part.
    let mut evs: Vec<&Event> = m
        .events_for(Some(&d.id))
        .filter(|e| e.ts_ms >= t0)
        .collect();
    if cache.dev.as_ref() == Some(&d.id) {
        for e in &cache.events {
            if e.device == d.id
                && e.ts_ms >= t0
                && !evs.iter().any(|x| x.ts_ms == e.ts_ms && x.title == e.title)
            {
                evs.push(e);
            }
        }
    }
    let markers = evs
        .iter()
        .filter(|e| {
            !matches!(
                e.kind,
                gpuviewer_core::EventKind::ProcessAttached
                    | gpuviewer_core::EventKind::ProcessExited
            )
        })
        .map(|e| Marker {
            t: e.ts_ms,
            color: sev_color(e.severity, pal),
            label: e.title.clone(),
        })
        .collect();

    let minis = minis(
        &MiniInputs {
            power,
            limit: s.power_limit_mw.or(d.info.power_limit_mw).map(f64::from),
            temp,
            junction,
            slowdown: d.info.temp_slowdown_c.map(f64::from),
            clock,
            clock_ref: d
                .clock_before_throttle
                .filter(|_| d.throttle_since.is_some())
                .map(f64::from),
            max_clock: d.info.max_sm_clock_mhz.map(f64::from),
            now_power: s.power_mw.filter(|_| has),
            now_limit: s.power_limit_mw.or(d.info.power_limit_mw),
            now_temp: s.temp_c.filter(|_| has),
            now_junction: s.temp_junction_c.filter(|_| has),
            now_clock: s.sm_clock_mhz.filter(|_| has),
            throttle_since: d.throttle_since,
            replay: false,
        },
        app,
    );
    let source_note = if rolled.1.is_empty() {
        "live".to_string()
    } else {
        format!(
            "live + recording ({} rollups before this window opened)",
            if tier == Tier::TenSec { "10s" } else { "1m" }
        )
    };
    Dash {
        replay_at: None,
        cards,
        sel,
        why: (has || d.is_lost()).then_some(w),
        tiles,
        t0,
        t1,
        util,
        vram,
        mem_total: d.mem_total,
        throttle,
        holes,
        markers,
        minis,
        source_note,
        gap_ms: gap,
    }
}

impl Dash {
    fn empty(cards: Vec<Card>, _pal: Pal) -> Dash {
        Dash {
            replay_at: None,
            cards,
            sel: 0,
            why: None,
            tiles: Vec::new(),
            t0: 0,
            t1: 1,
            util: Vec::new(),
            vram: Vec::new(),
            mem_total: None,
            throttle: Vec::new(),
            holes: Vec::new(),
            markers: Vec::new(),
            minis: Vec::new(),
            source_note: String::new(),
            gap_ms: GAP_BRIDGE_MS,
        }
    }
}

pub struct MiniInputs {
    pub power: Vec<Pt>,
    pub limit: Option<f64>,
    pub temp: Vec<Pt>,
    pub junction: Vec<Pt>,
    pub slowdown: Option<f64>,
    pub clock: Vec<Pt>,
    pub clock_ref: Option<f64>,
    pub max_clock: Option<f64>,
    pub now_power: Option<u32>,
    pub now_limit: Option<u32>,
    pub now_temp: Option<f32>,
    pub now_junction: Option<f32>,
    pub now_clock: Option<u32>,
    pub throttle_since: Option<u64>,
    pub replay: bool,
}

pub fn minis(i: &MiniInputs, app: &App) -> Vec<Mini> {
    let pal = app.pal();
    let units = app.settings.units;
    let vals = |p: &[Pt]| p.iter().filter_map(|x| x.v).collect::<Vec<_>>();

    // Power vs limit.
    let pv = vals(&i.power);
    let (_, phi) = auto_range(pv.iter().copied().chain(i.limit), 0.0, 10_000.0, 1.1);
    let mut power_refs = Vec::new();
    if let Some(l) = i.limit {
        power_refs.push(RefLine {
            v: l,
            color: pal.muted,
            dash: LineDash::Dashed,
            label: format!("limit {}", fmt::watts(l as u32)),
        });
    }
    let pinned = i.limit.is_some_and(|l| {
        let recent: Vec<f64> = i.power.iter().rev().take(30).filter_map(|p| p.v).collect();
        !recent.is_empty() && recent.iter().all(|&v| v >= l * 0.97)
    });
    let power = Mini {
        title: "Power vs limit",
        now: match (i.now_power, i.now_limit) {
            (Some(p), Some(l)) => format!("{:.0} / {}", p as f64 / 1000.0, fmt::watts(l)),
            (Some(p), None) => fmt::watts(p),
            _ => NA.into(),
        },
        series: vec![Series::line(
            "power",
            pal.amber,
            i.power.clone(),
            0.0,
            phi,
            Fmt::Watts,
        )],
        refs: power_refs,
        note: if i.limit.is_none() {
            "No power limit reported.".into()
        } else if pinned {
            "Dashed = enforced limit. Pinned at the cap right now.".into()
        } else {
            "Dashed line = enforced limit.".into()
        },
        empty: "Power is not reported by this driver".into(),
    };

    // Temperature.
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
        "edge",
        pal.red_text,
        i.temp.clone(),
        lo,
        hi,
        Fmt::Temp,
    )];
    if i.junction.iter().any(|p| p.v.is_some()) {
        temp_series.push(
            Series::line(
                "junction",
                Pal::alpha(pal.red_text, 0.75),
                i.junction.clone(),
                lo,
                hi,
                Fmt::Temp,
            )
            .dashed(LineDash::Dotted),
        );
    }
    let mut temp_refs = Vec::new();
    if let Some(sd) = i.slowdown {
        temp_refs.push(RefLine {
            v: sd,
            color: pal.red,
            dash: LineDash::Dashed,
            label: format!("slowdown {}", units.temp(sd as f32)),
        });
    }
    let temp = Mini {
        title: "Temperature",
        now: match (i.now_temp, i.now_junction) {
            (Some(t), Some(j)) => format!(
                "{} · junction {:.0}",
                units.temp(t),
                units.temp_value(j as f64)
            ),
            (Some(t), None) => units.temp(t),
            _ => NA.into(),
        },
        note: {
            let mut v = vec!["Solid edge".to_string()];
            if temp_series.len() > 1 {
                v.push("dotted junction".into());
            }
            match i.slowdown {
                Some(sd) => v.push(format!("red dashed = {} slowdown", units.temp(sd as f32))),
                None => v.push("slowdown threshold not reported".into()),
            }
            v.join(", ") + "."
        },
        series: temp_series,
        refs: temp_refs,
        empty: "Temperature is not reported by this driver".into(),
    };

    // SM clock.
    let cv = vals(&i.clock);
    let (_, chi) = auto_range(
        cv.iter().copied().chain(i.clock_ref).chain(i.max_clock),
        0.0,
        500.0,
        1.05,
    );
    let mut clock_refs = Vec::new();
    if let Some(r) = i.clock_ref {
        clock_refs.push(RefLine {
            v: r,
            color: pal.muted,
            dash: LineDash::Dashed,
            label: format!("pre-throttle {r:.0}"),
        });
    }
    let clock = Mini {
        title: "SM clock",
        now: i
            .now_clock
            .map_or_else(|| NA.into(), |c| format!("{c} MHz")),
        series: vec![Series::line(
            "SM clock",
            pal.purple,
            i.clock.clone(),
            0.0,
            chi,
            Fmt::Mhz,
        )],
        note: match (i.clock_ref, i.throttle_since) {
            (Some(r), Some(t)) => format!(
                "Dashed = clock before throttling ({r:.0} MHz, the minute before {}).",
                fmt::clock(t)
            ),
            _ if i.replay => "10s averages; shading = throttling observed in the bucket.".into(),
            (None, Some(t)) => format!(
                "Throttling since {}; no unthrottled minute before it to compare against.",
                fmt::clock(t)
            ),
            _ => "No throttle episode in progress, so no pre-throttle reference.".into(),
        },
        refs: clock_refs,
        empty: "The shader clock is not reported by this driver".into(),
    };
    vec![power, temp, clock]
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
            let badge = row.as_ref().and_then(|x| {
                if lost {
                    Some(("NOT RECORDED HERE".to_string(), Level::Info))
                } else if x.throttle_thermal_n > 0 {
                    Some(("THERMAL THROTTLE".to_string(), Level::Critical))
                } else if x.throttle_n > 0 {
                    Some(("THROTTLING".to_string(), Level::Warning))
                } else {
                    None
                }
            });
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
                lost: false,
                spark: Vec::new(),
            }
        })
        .collect();
    let sel = r.sel.min(r.devices.len().saturating_sub(1));
    let Some(dev) = r.devices.get(sel) else {
        let mut d = Dash::empty(cards, pal);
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
    let tiles = vec![
        TileSpec {
            label: "Utilization",
            value: row.as_ref().and_then(|x| x.util_avg).map(fmt::pct),
            sub: row
                .as_ref()
                .and_then(|x| x.util_min.zip(x.util_max))
                .map_or("10s average".into(), |(a, b)| {
                    format!("10s avg · range {a:.0}–{b:.0}%")
                }),
            color: pal.util,
            why: if row.is_some() {
                na_why("utilization", None)
            } else {
                not_rec.into()
            },
        },
        TileSpec {
            label: "VRAM",
            value: row.as_ref().and_then(|x| x.mem_avg).map(|b| units.bytes(b)),
            sub: dev
                .mem_total_bytes
                .map_or("total not recorded".into(), |t| {
                    format!("of {} · 10s avg", units.bytes(t))
                }),
            color: pal.vram,
            why: if row.is_some() {
                na_why("memory use", None)
            } else {
                not_rec.into()
            },
        },
        TileSpec {
            label: "Power",
            value: row.as_ref().and_then(|x| x.power_avg_mw).map(fmt::watts),
            sub: row
                .as_ref()
                .and_then(|x| x.power_max_mw)
                .map_or("10s average".into(), |m| {
                    format!("10s avg · peak {}", fmt::watts(m))
                }),
            color: pal.text,
            why: if row.is_some() {
                na_why("board power", None)
            } else {
                not_rec.into()
            },
        },
        TileSpec {
            label: "Temperature",
            value: row
                .as_ref()
                .and_then(|x| x.temp_avg_c)
                .map(|c| units.temp(c)),
            sub: row
                .as_ref()
                .and_then(|x| x.temp_max_c)
                .map_or("10s average".into(), |m| {
                    format!("10s avg · max {}", units.temp(m))
                }),
            color: pal.text,
            why: if row.is_some() {
                na_why("temperature", None)
            } else {
                not_rec.into()
            },
        },
        TileSpec {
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
            color: pal.text,
            why: if row.is_some() {
                na_why("the shader clock", None)
            } else {
                not_rec.into()
            },
        },
        TileSpec {
            label: "Fan",
            value: row.as_ref().and_then(|x| x.fan_max_pct).map(fmt::pct),
            sub: "max in the bucket".into(),
            color: pal.text,
            why: "No fan reading was recorded (fanless, or not exposed by the driver).".into(),
        },
        TileSpec {
            label: "PCIe link",
            value: None,
            sub: "live-only reading".into(),
            color: pal.text,
            why: "The PCIe link is a live reading; the recording does not keep it.".into(),
        },
    ];
    let why = Some(match &row {
        Some(x) if x.throttle_n > 0 => Why {
            kind: why::WhyKind::Throttle,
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
            detail: {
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
                v.join(" · ")
            },
            chip: "FACT · recorded throttle bits".into(),
            onset_ms: None,
        },
        Some(x) if x.throttle_observed_n > 0 => Why {
            kind: why::WhyKind::Clear,
            level: Level::Calm,
            basis: Basis::Fact,
            headline: format!("No throttling recorded at {}", fmt::clock(at)),
            detail: format!(
                "{} frames in this 10s bucket, throttle bits clear in all of them.",
                x.n
            ),
            chip: "FACT · recorded throttle bits".into(),
            onset_ms: None,
        },
        Some(_) => Why {
            kind: why::WhyKind::Unobservable,
            level: Level::Calm,
            basis: Basis::Fact,
            headline: "Throttling was not observable in this recording".into(),
            detail: "The source could not report throttle reasons here — neither ruled in nor out."
                .into(),
            chip: "throttle: not observable".into(),
            onset_ms: None,
        },
        None => Why {
            kind: why::WhyKind::NoData,
            level: Level::Info,
            basis: Basis::Fact,
            headline: format!("Nothing recorded at {}", fmt::day_clock(at)),
            detail: "This is a hole in the recording — gpuviewer was not running or the host was \
                     asleep. It is not the GPU sitting idle."
                .into(),
            chip: "FACT · no rows".into(),
            onset_ms: None,
        },
    });
    let (t0, t1) = r.window;
    let util = history::pts(&r.rows, tier, |x| x.util_avg.map(f64::from));
    let vram = history::pts(&r.rows, tier, |x| x.mem_avg.map(|v| v as f64));
    let markers = r
        .events
        .iter()
        .filter(|e| e.device == dev.device_id)
        .filter(|e| {
            !matches!(
                e.kind,
                gpuviewer_core::EventKind::ProcessAttached
                    | gpuviewer_core::EventKind::ProcessExited
            )
        })
        .map(|e| Marker {
            t: e.ts_ms,
            color: sev_color(e.severity, pal),
            label: e.title.clone(),
        })
        .collect();
    let minis = minis(
        &MiniInputs {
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
            now_power: row.as_ref().and_then(|x| x.power_avg_mw),
            now_limit: None,
            now_temp: row.as_ref().and_then(|x| x.temp_avg_c),
            now_junction: None,
            now_clock: row.as_ref().and_then(|x| x.sm_clock_avg),
            throttle_since: None,
            replay: true,
        },
        app,
    );
    Dash {
        replay_at: Some(at),
        cards,
        sel,
        why,
        tiles,
        t0,
        t1,
        util,
        vram,
        mem_total: dev.mem_total_bytes,
        throttle: history::throttle_spans(&r.rows, tier),
        holes: history::holes(&r.rows, tier, t0, t1),
        markers,
        minis,
        source_note: format!(
            "recording · {} rollups",
            if tier == Tier::TenSec { "10s" } else { "1m" }
        ),
        gap_ms: history::bucket_gap(tier),
    }
}

// ------------------------------------------------------------------------------------
// Rendering
// ------------------------------------------------------------------------------------

pub fn view<'a>(app: &'a App, d: Dash) -> El<'a> {
    let pal = app.pal();
    let side = sidebar(app, &d);
    let mut main = column![].spacing(16).width(Length::Fill);
    if let Some(at) = d.replay_at {
        main = main.push(super::replay_bar(app, at));
    }
    if d.replay_at.is_none() && !d.tiles.is_empty() {
        if let Some(msg) = collector_down(app) {
            main = main.push(collector_down_banner(app, msg));
        }
    }
    if let Some(w) = &d.why {
        main = main.push(banner(app, w, d.replay_at.is_some()));
    }
    if !d.tiles.is_empty() {
        let tiles = d.tiles.iter().map(|ts| {
            tile(
                ts.label,
                ts.value.clone(),
                ts.sub.clone(),
                ts.color,
                &ts.why,
                pal,
            )
        });
        main = main.push(
            grid(tiles)
                .fluid(150)
                .spacing(10)
                .height(grid::Sizing::EvenlyDistribute(Length::Shrink)),
        );
        main = main.push(main_chart(app, &d));
        main = main.push(
            row(d.minis.iter().map(|m| mini_panel(app, &d, m)))
                .spacing(12)
                .width(Length::Fill),
        );
    } else if d.replay_at.is_none() {
        main = main.push(waiting(app));
    }
    let lower = row![
        container(super::procs::panel(app, d.replay_at)).width(Length::FillPortion(2)),
        container(super::feed::panel(app, d.replay_at)).width(Length::FillPortion(1)),
    ]
    .spacing(16);
    main = main.push(lower);
    scrollable(
        row![side, main]
            .spacing(16)
            .padding([16, 20])
            .width(Length::Fill),
    )
    .height(Length::Fill)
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
        column![
            semi(msg, 14.0, pal.red_text),
            t(
                "The numbers below are the last ones received — not current.",
                12.0,
                pal.muted
            ),
        ]
        .spacing(4),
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

fn sidebar<'a>(app: &'a App, d: &Dash) -> El<'a> {
    let pal = app.pal();
    let units = app.settings.units;
    let mut col = column![container(eyebrow("Devices", pal)).padding([4, 2])]
        .spacing(10)
        .width(270);
    for c in &d.cards {
        let selected = c.idx == d.sel;
        let dimc = |col: Color| if c.lost { pal.dim(col) } else { col };
        let frac = c
            .mem_used
            .zip(c.mem_total)
            .map(|(u, t)| u as f64 / t.max(1) as f64);
        let mut body = column![
            row![
                idx_badge(c.idx, dimc(vendor_color(c.vendor, pal)), pal),
                semi(fmt::ellipsize(&c.name, 28), 14.0, dimc(pal.text)).width(Length::Fill),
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
                12.0,
                pal.muted
            ),
            bar(frac, dimc(pal.vram), pal),
        ]
        .spacing(8);
        if let Some((b, lvl)) = &c.badge {
            let (bg, fg) = match lvl {
                Level::Critical => (Pal::alpha(pal.red, 0.14), pal.red_text),
                Level::Warning => (Pal::alpha(pal.amber, 0.14), pal.amber),
                _ => (pal.raised, pal.muted),
            };
            body = body.push(pill(mono_b(b.clone(), 11.0, fg), bg, fg, None));
        }
        col = col.push(
            button(body)
                .padding(12)
                .width(Length::Fill)
                .style(pal.card(selected, c.lost))
                .on_press(Message::SelectDevice(c.idx)),
        );
    }
    if d.cards.len() > 1 && d.replay_at.is_none() {
        col = col.push(
            button(t("All GPUs overview", 13.0, pal.text))
                .padding([8, 12])
                .width(Length::Fill)
                .style(pal.ghost())
                .on_press(Message::Nav(Screen::Overview)),
        );
    }
    let note = if app.tray_owns_recording() {
        "Closing this window keeps recording in the tray. Quit from the tray icon."
    } else {
        "Recording runs in this window's collector (no tray): it stops when the window closes."
    };
    col = col.push(
        container(t(note, 12.0, pal.muted))
            .padding(12)
            .width(Length::Fill)
            .style(pal.sunken()),
    );
    col.into()
}

fn banner<'a>(app: &'a App, w: &Why, replay: bool) -> El<'a> {
    let pal = app.pal();
    let tinted = w.level != Level::Calm;
    let chip = conf_chip(w.basis == Basis::Fact, &w.chip, pal);
    let mark: El<'a> = if tinted {
        icon(Icon::Warning(level_color(w.level, pal)), 20.0, pal)
    } else {
        container(dot(level_color(w.level, pal), 10.0))
            .width(20)
            .align_x(iced::alignment::Horizontal::Center)
            .into()
    };
    let mut r = row![
        mark,
        column![
            semi(w.headline.clone(), 15.0, pal.text),
            t(w.detail.clone(), 13.0, pal.text2),
        ]
        .spacing(2)
        .width(Length::Fill),
        chip,
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if let (Some(onset), false) = (w.onset_ms, replay) {
        let dev = app.model.devices.get(app.sel).map(|d| d.id.clone());
        let mut b = button(semi("Rewind to onset →", 14.0, pal.link)).style(pal.link_btn());
        if app.db.is_some() {
            b = b.on_press(Message::Rewind(dev, onset));
            r = r.push(b);
        } else {
            r = r.push(tip(
                b,
                "No readable recording to rewind (is the tray recording?)".into(),
                pal,
            ));
        }
    }
    container(r)
        .padding([14, 16])
        .width(Length::Fill)
        .style(pal.banner(level_color(w.level, pal), tinted))
        .into()
}

fn legend<'a>(c: Color, label: String, area: bool, pal: Pal) -> El<'a> {
    let sw: El<'a> = if area {
        container(Space::new().width(14).height(8))
            .style(move |_: &iced::Theme| container::Style {
                background: Some(Pal::alpha(c, 0.3).into()),
                border: iced::Border {
                    color: c,
                    width: 0.0,
                    radius: 1.0.into(),
                },
                ..Default::default()
            })
            .into()
    } else {
        container(Space::new().width(14).height(3))
            .style(Pal::bar_fill(c))
            .into()
    };
    row![sw, t(label, 12.0, pal.muted)]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
}

fn main_chart<'a>(app: &'a App, d: &Dash) -> El<'a> {
    let pal = app.pal();
    let units = app.settings.units;
    let (_, vhi) = match d.mem_total {
        Some(t) => (0.0, t as f64),
        None => auto_range(d.vram.iter().filter_map(|p| p.v), 0.0, 1.0, 1.1),
    };
    let mut c: TimeChart<Message> = TimeChart::new(d.t0, d.t1, pal, units);
    c.series
        .push(Series::line("util", pal.util, d.util.clone(), 0.0, 100.0, Fmt::Pct).gap(d.gap_ms));
    c.series.push(
        Series::line("VRAM", pal.vram, d.vram.clone(), 0.0, vhi, Fmt::Bytes)
            .filled()
            .gap(d.gap_ms),
    );
    c.throttle = d.throttle.clone();
    c.holes = d.holes.clone();
    c.markers = d.markers.clone();
    c.axis = true;
    c.y_labels = true;
    c.now_label = d.replay_at.is_none();
    c.cursor = d.replay_at;
    c.empty_note = Some("Nothing recorded in this window".into());
    if d.replay_at.is_some() {
        c.on_click = Some(Box::new(Message::ReplayAt));
    }
    let vram_label = match d.mem_total {
        Some(t) => format!("VRAM of {}", units.bytes(t)),
        None => "VRAM (total not reported)".into(),
    };
    let legends = row![
        legend(pal.util, "util (duty cycle)".into(), false, pal),
        legend(pal.vram, vram_label, true, pal),
        legend(pal.red, "throttling (observed)".into(), true, pal),
        legend(pal.muted, "not recorded (hatched)".into(), true, pal),
    ]
    .spacing(14)
    .align_y(Alignment::Center);
    let mut head = row![
        semi("Utilization & VRAM", 14.0, pal.text),
        Space::new().width(Length::Fill),
    ]
    .spacing(14)
    .align_y(Alignment::Center);
    if d.replay_at.is_none() {
        let ranges = row(Range::ALL.iter().map(|&r| {
            button(
                text(r.label())
                    .size(12)
                    .font(if r == app.range { SANS_SEMI } else { SANS }),
            )
            .padding([5, 10])
            .style(pal.seg(r == app.range))
            .on_press(Message::Range(r))
            .into()
        }))
        .spacing(2);
        head = head.push(container(ranges).padding(2).style(pal.sunken()));
    } else {
        head = head.push(t(d.source_note.clone(), 12.0, pal.muted));
    }
    container(
        column![
            head,
            canvas(c).width(Length::Fill).height(250),
            row![
                legends,
                Space::new().width(Length::Fill),
                t(
                    if d.replay_at.is_none() {
                        d.source_note.clone()
                    } else {
                        "click the chart to move the replay cursor".into()
                    },
                    11.0,
                    pal.muted
                )
            ],
        ]
        .spacing(10),
    )
    .padding([14, 16])
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}

fn mini_panel<'a>(app: &'a App, d: &Dash, m: &Mini) -> El<'a> {
    let pal = app.pal();
    let mut c: TimeChart<Message> = TimeChart::new(d.t0, d.t1, pal, app.settings.units);
    c.series = m.series.iter().cloned().map(|s| s.gap(d.gap_ms)).collect();
    c.refs = m.refs.clone();
    c.throttle = d.throttle.clone();
    c.holes = d.holes.clone();
    c.cursor = d.replay_at;
    c.empty_note = Some(m.empty.clone());
    container(
        column![
            row![
                semi(m.title, 14.0, pal.text),
                Space::new().width(Length::Fill),
                mono(m.now.clone(), 12.0, pal.muted)
            ]
            .align_y(Alignment::Center),
            canvas(c).width(Length::Fill).height(96),
            t(m.note.clone(), 12.0, pal.muted),
        ]
        .spacing(8),
    )
    .padding([12, 14])
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}
