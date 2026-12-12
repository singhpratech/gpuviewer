//! The gauge row (power · temp · fan/clock) and the helpers that keep its fills honest.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Borders, Gauge};
use ratatui::Frame;

use super::clip::pick;

/// The temp gauge's fill, or `None` when there is nothing to be a fraction OF.
///
/// A gauge's fill is a claim about proportion — "this far toward the limit". When the
/// driver never reported a slowdown threshold there is no limit to be a proportion of,
/// and filling toward an assumed one (this used to default to 95 °C) puts a number on
/// screen that no source ever produced. `None` means the caller draws an empty bar and
/// says why; a two-thirds-full bar against an invented ceiling says something false.
fn temp_gauge_ratio(temp_c: f32, slowdown_c: Option<f32>) -> Option<f64> {
    slowdown_c
        .filter(|s| *s > 0.0)
        .map(|s| (temp_c as f64 / s as f64).clamp(0.0, 1.0))
}

/// What the gauge row says about throttling, split by WHERE it belongs: a thermal
/// slowdown is a temperature story, a power cap is a power story. Flagging the temp
/// gauge "⚠ THROTTLING" in red beside 60 °C when the only reason was the power cap read
/// as thermal throttling — a false cause on the gauge people look at first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct GaugeThrottle {
    /// Thermal slowdown or the hardware slowdown brake (temperature / power-brake
    /// assertion) — marked on the temp gauge.
    pub(super) thermal: bool,
    /// The software power cap — marked on the power gauge ("⚠ CAPPED").
    pub(super) power_cap: bool,
    /// Sync boost or another clock limiter — marked on the clock gauge.
    pub(super) other: bool,
}

impl GaugeThrottle {
    /// From one live sample's decoded reasons.
    pub(super) fn from_reasons(t: gpuviewer_core::ThrottleReasons) -> Self {
        GaugeThrottle {
            thermal: t.thermal || t.hw_slowdown,
            power_cap: t.power_cap,
            other: t.sync_boost || t.other,
        }
    }

    /// From one recorded bucket's per-reason counts. `None` when the bucket observed
    /// nothing (see [`bucket_throttling`]). The rollups keep thermal/power/hw counts but
    /// not sync-boost/other, so "other" is claimed only when a throttled frame is not
    /// explained by any recorded category.
    pub(super) fn from_bucket(
        throttle_n: u32,
        observed_n: u32,
        thermal_n: u32,
        power_n: u32,
        hw_n: u32,
    ) -> Option<Self> {
        bucket_throttling(throttle_n, observed_n)?;
        let thermal = thermal_n + hw_n > 0;
        let power_cap = power_n > 0;
        Some(GaugeThrottle {
            thermal,
            power_cap,
            other: throttle_n > 0 && !thermal && !power_cap,
        })
    }
}

/// Replay's throttle reading for one recorded bucket — three states, not two.
///
/// `throttle_n` alone cannot answer this: zero means both "observed, and it was not
/// throttling" and "nothing here could ever see the bitmask" (wddm and apple by design,
/// NVML on a per-metric NOT_SUPPORTED, and every row written before schema v3). Reading
/// `throttle_n > 0` as the whole answer reported every blind bucket as an observed
/// all-clear — the live gauge has always distinguished the two, and replay must match it,
/// because replay is the mode this product is FOR.
pub(super) fn bucket_throttling(throttle_n: u32, throttle_observed_n: u32) -> Option<bool> {
    match (throttle_n, throttle_observed_n) {
        // An observed-active frame is a fact regardless of the observed count, so a v2
        // row that recorded throttling still reads as throttling after migration.
        (n, _) if n > 0 => Some(true),
        (_, 0) => None,
        _ => Some(false),
    }
}

/// The P-state suffix for the fan · clock label (" · P2"), or nothing where the source
/// reports none — same omission rule as the PCIe link: absent is not "P0".
fn pstate_label(pstate: Option<u8>) -> String {
    pstate.map(|p| format!(" · P{p}")).unwrap_or_default()
}

/// The gauge row's inputs, shared by live (latest sample) and replay (bucket at cursor).
/// Every field is `Option`: an absent metric renders "—", never a fake zero.
pub(super) struct GaugeValues {
    pub(super) power_mw: Option<u32>,
    pub(super) power_limit_mw: Option<u32>,
    pub(super) temp_c: Option<f32>,
    pub(super) temp_slowdown_c: Option<f32>,
    /// Which clock limiters are active, each flagged on its own gauge. `Some`: observed
    /// (live: current bits; replay: the cursor bucket's observed-active frames; all
    /// false = observed quiet). `None`: unobservable on this source (§5.4) — the temp
    /// gauge says "throttle n/a" instead of implying quiet.
    pub(super) throttle: Option<GaugeThrottle>,
    pub(super) fan_pct: Option<f32>,
    pub(super) sm_clock_mhz: Option<u32>,
    /// Current PCIe link (generation, width) — live only; the rollups do not carry it.
    pub(super) pcie: Option<(u32, u32)>,
    /// Driver performance state (P0 = maximum performance) — live only, like the link;
    /// omitted from the label where the source has no P-state notion.
    pub(super) pstate: Option<u8>,
}

/// Gauge row: power · temp · fan/clock. Each label is the longest of its wordings that
/// fits the gauge (`clip::pick`): a hard clip once showed "86°C ⚠ THROTTL" and
/// "fan 76% · 1789" — the clock's unit gone — at 80 columns.
pub(super) fn render_gauges(f: &mut Frame, area: Rect, v: &GaugeValues) {
    let [pw_a, tp_a, fc_a] = Layout::horizontal([
        Constraint::Ratio(1, 3),
        Constraint::Ratio(1, 3),
        Constraint::Ratio(1, 3),
    ])
    .areas(area);
    let fit = |forms: &[String], a: Rect| pick(forms, a.width.saturating_sub(2) as usize);

    let (p_ratio, p_labels, p_color) = power_gauge(v);
    f.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title(" power "))
            .ratio(p_ratio)
            .gauge_style(Style::default().fg(p_color))
            .label(fit(&p_labels, pw_a)),
        pw_a,
    );

    let (t_ratio, t_labels, t_color) = temp_gauge(v);
    f.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title(" temp "))
            .ratio(t_ratio)
            .gauge_style(Style::default().fg(t_color))
            .label(fit(&t_labels, tp_a)),
        tp_a,
    );

    let fan_ratio = v
        .fan_pct
        .map(|p| (p as f64 / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    f.render_widget(
        Gauge::default()
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" fan · clock "),
            )
            .ratio(fan_ratio)
            .gauge_style(Style::default().fg(Color::Blue))
            .label(fit(&fan_clock_labels(v), fc_a)),
        fc_a,
    );
}

/// The fan · clock gauge's wordings, longest first: the link and the P-state go first,
/// then the units tighten ("1789MHz"), then the "fan" word — the box title already
/// says which reading is which. A number never loses its unit.
fn fan_clock_labels(v: &GaugeValues) -> Vec<String> {
    let fan = v
        .fan_pct
        .map(|p| format!("fan {p:.0}%"))
        .unwrap_or_else(|| "fan —".into());
    let fan_c = v
        .fan_pct
        .map(|p| format!("{p:.0}%"))
        .unwrap_or_else(|| "—".into());
    let clk = v
        .sm_clock_mhz
        .map(|c| format!("{c} MHz"))
        .unwrap_or_else(|| "— MHz".into());
    let clk_c = v
        .sm_clock_mhz
        .map(|c| format!("{c}MHz"))
        .unwrap_or_else(|| "—MHz".into());
    // The link only shows where a source reports it (NVML); elsewhere it is omitted
    // rather than printed as "—" — the gauge row has no room for a column of dashes.
    let link = v
        .pcie
        .map(|(g, w)| format!(" · Gen{g} x{w}"))
        .unwrap_or_default();
    let pstate = pstate_label(v.pstate);
    // Sync boost / another limiter holds the clocks: said on the clock gauge, the only
    // place it is true of.
    let other = v.throttle.is_some_and(|t| t.other);
    let (limited, limited_s) = if other {
        (" ⚠ LIMITED", " ⚠ LIM")
    } else {
        ("", "")
    };
    vec![
        format!("{fan} · {clk}{limited}{pstate}{link}"),
        format!("{fan} · {clk}{limited}{pstate}"),
        format!("{fan} · {clk}{limited}"),
        format!("{fan} · {clk_c}{limited_s}"),
        format!("{fan_c} · {clk_c}{limited_s}"),
    ]
}

/// The power gauge's (fill, wordings longest first, color): "⚠ CAPPED" in red while the
/// software power cap holds the clocks — the power story told on the power gauge.
fn power_gauge(v: &GaugeValues) -> (f64, Vec<String>, Color) {
    let capped = v.throttle.is_some_and(|t| t.power_cap);
    let marks: [&str; 3] = if capped {
        [" ⚠ CAPPED", " ⚠ CAP", " ⚠"]
    } else {
        [""; 3]
    };
    let w = |mw: u32| format!("{:.0}W", mw as f64 / 1000.0);
    let (ratio, labels) = match (v.power_mw, v.power_limit_mw) {
        (Some(p), Some(lim)) if lim > 0 => (
            (p as f64 / lim as f64).clamp(0.0, 1.0),
            vec![
                format!("{} / {}{}", w(p), w(lim), marks[0]),
                format!("{}/{}{}", w(p), w(lim), marks[1]),
                format!("{}{}", w(p), marks[1]),
                format!("{}{}", w(p), marks[2]),
            ],
        ),
        (Some(p), _) => (0.0, marks.iter().map(|m| format!("{}{m}", w(p))).collect()),
        _ => (0.0, marks.iter().map(|m| format!("—{m}")).collect()),
    };
    let color = if capped { Color::Red } else { Color::Yellow };
    (ratio, labels, color)
}

/// The temp gauge's (fill, wordings longest first, color). Red and "⚠ THROTTLING" ONLY
/// for a thermal or hardware-slowdown reason: a power cap alone is not a temperature
/// story. Every wording keeps the flag (or "thr n/a"): the narrow forms shorten it, and
/// where even that does not fit the cut is marked "…", never silently quiet.
fn temp_gauge(v: &GaugeValues) -> (f64, Vec<String>, Color) {
    let Some(t) = v.temp_c else {
        return (0.0, vec!["—".into()], Color::Green);
    };
    // A gauge's FILL is a claim about proportion: "this far toward the limit". Making
    // one up when the limit is unknown (this was `unwrap_or(95.0)`) puts a number on
    // screen that no source ever reported — a bar reading two-thirds full against a
    // slowdown point the driver never gave us. When the threshold is absent the bar
    // makes no proportional claim at all and the label says why, so an empty bar reads
    // as "no scale" rather than "cold".
    let scale = temp_gauge_ratio(t, v.temp_slowdown_c);
    let thermal = v.throttle.is_some_and(|t| t.thermal);
    let (note, note_s) = match v.throttle {
        Some(_) if thermal => (" ⚠ THROTTLING", " ⚠ THR"),
        Some(_) => ("", ""),
        // Unobservable ≠ quiet: say so where the flag would appear.
        None => (" · throttle n/a", " · thr n/a"),
    };
    let no_scale = if scale.is_some() { "" } else { " · scale n/a" };
    let labels = vec![
        format!("{t:.0}°C{note}{no_scale}"),
        format!("{t:.0}°C{note_s}{no_scale}"),
        format!("{t:.0}°C{note_s}"),
    ];
    let color = if thermal { Color::Red } else { Color::Green };
    (scale.unwrap_or(0.0), labels, color)
}

#[cfg(test)]
mod tests {
    use super::{power_gauge, temp_gauge, GaugeThrottle, GaugeValues};
    use gpuviewer_core::ThrottleReasons;
    use ratatui::style::Color;

    fn values(throttle: Option<GaugeThrottle>) -> GaugeValues {
        GaugeValues {
            power_mw: Some(80_000),
            power_limit_mw: Some(80_000),
            temp_c: Some(58.0),
            temp_slowdown_c: Some(87.0),
            throttle,
            fan_pct: None,
            sm_clock_mhz: None,
            pcie: None,
            pstate: None,
        }
    }

    /// Cycle-2 grading: a power cap alone painted the temp gauge red with "⚠ THROTTLING"
    /// beside 58 °C (87 °C slowdown) — read as THERMAL throttling. The power cap belongs
    /// on the power gauge; the temp gauge flags only thermal / hw-slowdown reasons.
    #[test]
    fn power_cap_alone_never_marks_the_temp_gauge() {
        let cap = GaugeThrottle::from_reasons(ThrottleReasons {
            power_cap: true,
            ..Default::default()
        });
        let v = values(Some(cap));
        let (_, label, color) = temp_gauge(&v);
        assert!(!label[0].contains("THROTTLING"), "{label:?}");
        assert_eq!(color, Color::Green);
        let (_, plabel, pcolor) = power_gauge(&v);
        assert_eq!(plabel[0], "80W / 80W ⚠ CAPPED");
        assert_eq!(pcolor, Color::Red);

        // Sync boost / other: neither the temp nor the power gauge.
        let other = GaugeThrottle::from_reasons(ThrottleReasons {
            sync_boost: true,
            ..Default::default()
        });
        let v = values(Some(other));
        assert!(!temp_gauge(&v).1.iter().any(|l| l.contains('⚠')));
        assert!(!power_gauge(&v).1.iter().any(|l| l.contains('⚠')));
        assert!(other.other);

        // Thermal (and the hw brake) do mark the temp gauge.
        for r in [
            ThrottleReasons {
                thermal: true,
                ..Default::default()
            },
            ThrottleReasons {
                hw_slowdown: true,
                ..Default::default()
            },
        ] {
            let v = values(Some(GaugeThrottle::from_reasons(r)));
            let (_, label, color) = temp_gauge(&v);
            assert!(label[0].contains("⚠ THROTTLING"), "{label:?}");
            assert_eq!(color, Color::Red);
            assert!(!power_gauge(&v).1[0].contains("CAPPED"));
        }
        // Unobservable stays "n/a" — never an implied all-clear.
        assert!(temp_gauge(&values(None)).1[0].contains("throttle n/a"));
    }

    /// Replay splits a recorded bucket the same way: a power-only bucket never marks
    /// the temp gauge; a blind bucket is `None`.
    #[test]
    fn replay_bucket_splits_reasons_by_gauge() {
        assert_eq!(GaugeThrottle::from_bucket(0, 0, 0, 0, 0), None);
        let power = GaugeThrottle::from_bucket(3, 6, 0, 3, 0).unwrap();
        assert!(power.power_cap && !power.thermal && !power.other);
        let hot = GaugeThrottle::from_bucket(2, 6, 1, 0, 1).unwrap();
        assert!(hot.thermal && !hot.power_cap);
        let unexplained = GaugeThrottle::from_bucket(2, 6, 0, 0, 0).unwrap();
        assert!(unexplained.other && !unexplained.thermal);
        assert_eq!(
            GaugeThrottle::from_bucket(0, 6, 0, 0, 0),
            Some(GaugeThrottle::default())
        );
    }

    /// Replay must read a recorded bucket in the same three states the live gauge does.
    /// Before `throttle_observed_n` existed, replay flagged on `throttle_n > 0` alone, so
    /// every bucket from a source that cannot see the bitmask — and every row written by
    /// an older build — rendered as an observed all-clear. That is the None-as-Some(false)
    /// conflation the model forbids, arriving through the store.
    #[test]
    fn replay_bucket_throttle_has_three_states() {
        assert_eq!(
            super::bucket_throttling(0, 0),
            None,
            "no observations = unknown, NOT an all-clear"
        );
        assert_eq!(
            super::bucket_throttling(0, 6),
            Some(false),
            "six frames looked and none was throttling = a real all-clear"
        );
        assert_eq!(
            super::bucket_throttling(2, 6),
            Some(true),
            "an observed-active frame is throttling"
        );
        assert_eq!(
            super::bucket_throttling(2, 0),
            Some(true),
            "a v2 row that recorded throttling stays a fact after migration, even though \
             it never recorded an observed count"
        );
    }

    /// Checklist 1.5: at 80 columns a gauge is 14 cells inside, and a hard clip showed
    /// "86°C ⚠ THROTTL" and "fan 76% · 1789" (the clock's unit gone). At every width
    /// the label is a whole wording or cut between words, and a number keeps its unit.
    #[test]
    fn narrow_gauges_keep_numbers_with_their_units() {
        use crate::ui::clip::{cuts_a_number, pick, width};
        let hot = GaugeThrottle::from_reasons(ThrottleReasons {
            thermal: true,
            ..Default::default()
        });
        let v = GaugeValues {
            power_mw: Some(329_000),
            power_limit_mw: Some(450_000),
            temp_c: Some(86.0),
            temp_slowdown_c: Some(90.0),
            throttle: Some(hot),
            fan_pct: Some(76.0),
            sm_clock_mhz: Some(1789),
            pcie: Some((4, 16)),
            pstate: Some(2),
        };
        for labels in [
            power_gauge(&v).1,
            temp_gauge(&v).1,
            super::fan_clock_labels(&v),
        ] {
            for w in 0..60 {
                let got = pick(&labels, w);
                assert!(width(&got) <= w, "{w}: {got}");
                assert!(!cuts_a_number(&got, &labels[0]), "{w}: {got}");
                for (num, unit) in [("1789", "MHz"), ("86", "°C"), ("329", "W")] {
                    if let Some(i) = got.find(num) {
                        let rest = got[i + num.len()..].trim_start();
                        assert!(rest.starts_with(unit), "{w}: {num} without {unit}: {got}");
                    }
                }
            }
        }
        assert_eq!(pick(&temp_gauge(&v).1, 14), "86°C ⚠ THR");
        assert_eq!(pick(&super::fan_clock_labels(&v), 14), "76% · 1789MHz");
        assert_eq!(pick(&power_gauge(&v).1, 14), "329W / 450W");
    }

    /// The P-state shows only when reported, and verbatim: P0 is a real reading (maximum
    /// performance), so an unreported state must be omitted, never defaulted to "P0".
    #[test]
    fn pstate_label_is_omitted_when_unknown() {
        assert_eq!(super::pstate_label(Some(2)), " · P2");
        assert_eq!(super::pstate_label(Some(0)), " · P0");
        assert_eq!(super::pstate_label(None), "");
    }

    /// A gauge's fill is a claim about proportion. With no reported slowdown threshold
    /// there is nothing to be a proportion of, so the bar must make no claim at all — it
    /// used to fill toward a hardcoded 95 °C, putting a ratio on screen no source gave.
    #[test]
    fn temp_gauge_makes_no_proportional_claim_without_a_threshold() {
        assert_eq!(
            super::temp_gauge_ratio(70.0, None),
            None,
            "no threshold reported = no proportional claim"
        );
        assert_eq!(
            super::temp_gauge_ratio(42.0, Some(84.0)),
            Some(0.5),
            "a real threshold gives a real fraction"
        );
        assert_eq!(
            super::temp_gauge_ratio(99.0, Some(84.0)),
            Some(1.0),
            "over the threshold clamps rather than overflowing the bar"
        );
        assert_eq!(
            super::temp_gauge_ratio(70.0, Some(0.0)),
            None,
            "a zero threshold is not a scale — dividing by it would read as infinitely hot"
        );
    }
}
