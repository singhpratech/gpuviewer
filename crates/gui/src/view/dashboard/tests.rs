use super::*;
use crate::app::Shown;

#[test]
fn the_hero_is_about_half_the_window() {
    // 980 px window → ~920 px body: the chart gets 980 × 0.55 − 130 ≈ 409 px.
    let h = hero_chart_height(920.0, hero_above_h(false));
    assert!((400.0..420.0).contains(&h), "{h}");
    assert_eq!(
        hero_chart_height(1.0, hero_above_h(false)),
        160.0,
        "never collapses to nothing"
    );
    assert!(hero_chart_height(2100.0, 245.0) > hero_chart_height(920.0, 245.0));
    // The floor: never under ~42% of the window while it fits under the rows above.
    let h = hero_chart_height(740.0, hero_above_h(false));
    assert!(h >= 800.0 * 0.42, "{h}");
    // …and capped by them on a short window: the chart stays on screen.
    let h = hero_chart_height(515.0, hero_above_h(true));
    assert!(h <= 515.0 - 305.0, "{h}");
}

#[test]
fn shown_series_toggle_promote_and_sole() {
    // Every reading starts on (the owner's call); a chip click hides one.
    let mut s = Shown::default();
    assert_eq!(s, Shown::all());
    for m in Metric::ALL {
        assert!(s.has(m), "{m:?} on by default");
    }
    assert_eq!(s.sole(), None);
    for m in [
        Metric::Vram,
        Metric::Power,
        Metric::Temp,
        Metric::Clock,
        Metric::Fan,
    ] {
        s.toggle(m);
    }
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
    let observed = na_why(Some("intel"), "shader clock", "sm clock", None, Some(&s));
    assert!(observed.contains("RC6"), "{observed}");
    let structural = na_why(
        Some("intel"),
        "shader clock",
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

/// Ship review (cycle 4): a replayed bucket from a board without ECC (the GeForce RTX
/// 4090 Laptop's remapper answers 0) shows its remapped-row count with the caveat that
/// no ECC counter backs it; beside a recorded ECC counter the chip stays plain.
#[test]
fn replayed_remapped_rows_without_ecc_say_so() {
    use gpuviewer_history::SampleExtras;
    let dev = gpuviewer_core::DeviceId("mock:0000:01:00.0".into());
    let row = |extra: SampleExtras| SampleRollup {
        extra,
        ..crate::grade3_tests::null_row(&dev, 0)
    };
    let chip = |r: &SampleRollup| {
        super::readings::recorded_readings(Some(r), Units::default(), Pal::DARK)
            .into_iter()
            .find(|c| c.label == "Remapped rows")
            .expect("a remapped-rows chip")
    };
    let geforce = chip(&row(SampleExtras {
        remapped_rows_max: Some(0),
        ..Default::default()
    }));
    assert_eq!(geforce.value.as_deref(), Some("0"));
    assert!(geforce.sub.contains("no ECC counter"), "{}", geforce.sub);
    let ecc = chip(&row(SampleExtras {
        ecc_uncorr_max: Some(0),
        remapped_rows_max: Some(0),
        ..Default::default()
    }));
    assert_eq!(ecc.sub, "10s max");
}
