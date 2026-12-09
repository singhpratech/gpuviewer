//! The gauge row (power · temp · fan/clock) and the helpers that keep its fills honest.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::{Block, Borders, Gauge};
use ratatui::Frame;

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
    /// Whether the temp gauge flags throttling. `Some(true)`: observed active (live:
    /// current bits; replay: ≥1 observed-active frame in the cursor's bucket).
    /// `Some(false)`: observed quiet. `None`: unobservable on this source (§5.4) — the
    /// gauge says "throttle n/a" instead of implying quiet.
    pub(super) throttling: Option<bool>,
    pub(super) fan_pct: Option<f32>,
    pub(super) sm_clock_mhz: Option<u32>,
    /// Current PCIe link (generation, width) — live only; the rollups do not carry it.
    pub(super) pcie: Option<(u32, u32)>,
    /// Driver performance state (P0 = maximum performance) — live only, like the link;
    /// omitted from the label where the source has no P-state notion.
    pub(super) pstate: Option<u8>,
}

/// Gauge row: power · temp · fan/clock.
pub(super) fn render_gauges(f: &mut Frame, area: Rect, v: &GaugeValues) {
    let [pw_a, tp_a, fc_a] = Layout::horizontal([
        Constraint::Ratio(1, 3),
        Constraint::Ratio(1, 3),
        Constraint::Ratio(1, 3),
    ])
    .areas(area);

    let (p_ratio, p_label) = match (v.power_mw, v.power_limit_mw) {
        (Some(p), Some(lim)) if lim > 0 => (
            (p as f64 / lim as f64).clamp(0.0, 1.0),
            format!("{:.0}W / {:.0}W", p as f64 / 1000.0, lim as f64 / 1000.0),
        ),
        (Some(p), _) => (0.0, format!("{:.0}W", p as f64 / 1000.0)),
        _ => (0.0, "—".into()),
    };
    f.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title(" power "))
            .ratio(p_ratio)
            .gauge_style(Style::default().fg(Color::Yellow))
            .label(p_label),
        pw_a,
    );

    let (t_ratio, t_label, t_color) = match v.temp_c {
        Some(t) => {
            // A gauge's FILL is a claim about proportion: "this far toward the limit".
            // Making one up when the limit is unknown (this was `unwrap_or(95.0)`) puts a
            // number on screen that no source ever reported — a bar reading two-thirds
            // full against a slowdown point the driver never gave us. When the threshold
            // is absent the bar makes no proportional claim at all and the label says why,
            // so an empty bar reads as "no scale" rather than "cold".
            let scale = temp_gauge_ratio(t, v.temp_slowdown_c);
            let throttle_note = match v.throttling {
                Some(true) => " ⚠ THROTTLING",
                Some(false) => "",
                // Unobservable ≠ quiet: say so where the flag would appear.
                None => " · throttle n/a",
            };
            let label = match scale {
                Some(_) => format!("{t:.0}°C{throttle_note}"),
                None => format!("{t:.0}°C{throttle_note} · scale n/a"),
            };
            (
                scale.unwrap_or(0.0),
                label,
                if v.throttling == Some(true) {
                    Color::Red
                } else {
                    Color::Green
                },
            )
        }
        None => (0.0, "—".into(), Color::Green),
    };
    f.render_widget(
        Gauge::default()
            .block(Block::default().borders(Borders::ALL).title(" temp "))
            .ratio(t_ratio)
            .gauge_style(Style::default().fg(t_color))
            .label(t_label),
        tp_a,
    );

    let fan = v
        .fan_pct
        .map(|p| format!("fan {p:.0}%"))
        .unwrap_or_else(|| "fan —".into());
    let clk = v
        .sm_clock_mhz
        .map(|c| format!("{c} MHz"))
        .unwrap_or_else(|| "— MHz".into());
    let fan_ratio = v
        .fan_pct
        .map(|p| (p as f64 / 100.0).clamp(0.0, 1.0))
        .unwrap_or(0.0);
    // The link only shows where a source reports it (NVML); elsewhere it is omitted
    // rather than printed as "—" — the gauge row has no room for a column of dashes.
    let link = v
        .pcie
        .map(|(g, w)| format!(" · Gen{g} x{w}"))
        .unwrap_or_default();
    let pstate = pstate_label(v.pstate);
    f.render_widget(
        Gauge::default()
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(" fan · clock "),
            )
            .ratio(fan_ratio)
            .gauge_style(Style::default().fg(Color::Blue))
            .label(format!("{fan} · {clk}{pstate}{link}")),
        fc_a,
    );
}

#[cfg(test)]
mod tests {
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
