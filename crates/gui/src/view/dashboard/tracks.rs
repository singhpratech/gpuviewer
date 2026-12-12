//! The hero chart's series: live ring buffers, backfilled with the recording's rollups for
//! a window older than this session (never bridging a hole).

use super::*;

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
