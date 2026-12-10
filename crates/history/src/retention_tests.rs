//! The soak-only retention knob (`GPV_TEST_RETENTION_DIVISOR`, `store/retention.rs`).

use crate::store::{SqliteStore, Tier};
use crate::tests::{dev, event_at, full_sample, Scratch};
use crate::Recorder;
use gpuviewer_core::EventKind;

/// The soak knob (`GPV_TEST_RETENTION_DIVISOR`, docs/performance.md): divisor 96 makes
/// the 10s tier keep 30 min and prunes every 3 buckets instead of 360. A 60-min-old 10s
/// row goes; a 20-min-old one and the 1m/event tiers (7.5 h at ÷96) stay. Without the
/// divisor the same frames prune nothing (360 crossings are never reached).
#[test]
fn retention_divisor_shortens_windows_and_prune_cadence() {
    let now = 1_800_000_000_000u64;
    let hour_old = now - 3_600_000;
    let recent = now - 20 * 60_000;
    let run = |divisor: u64| {
        let scratch = Scratch::new();
        let (store, _) = SqliteStore::open(&scratch.path).unwrap();
        let d = dev("soak");
        let mut rec = Recorder::with_retention_divisor(store, 1);
        for ts in [hour_old, recent] {
            rec.observe(&d, &full_sample(ts, 5.0, 1, None), &[]);
            rec.flush();
        }
        rec.record_events(&[event_at(&d, hour_old, EventKind::ThrottleStart, "old")]);
        drop(rec);
        let (store, _) = SqliteStore::open(&scratch.path).unwrap();
        let mut rec = Recorder::with_retention_divisor(store, divisor);
        for i in 0..6 {
            rec.observe(&d, &full_sample(now + i * 10_000, 5.0, 1, None), &[]);
        }
        let s = rec.store();
        let n = |ts: u64, tier: Tier| s.samples_between(&d, ts, ts + 1, tier).unwrap().len();
        (
            n(hour_old, Tier::TenSec),
            n(recent, Tier::TenSec),
            n(hour_old - hour_old % 60_000, Tier::OneMin),
            s.events_between(hour_old, hour_old).unwrap().len(),
        )
    };
    assert_eq!(
        run(1),
        (1, 1, 1, 1),
        "shipped retention: nothing is old enough"
    );
    assert_eq!(
        run(96),
        (0, 1, 1, 1),
        "÷96: only the 10s row past 30 min is deleted"
    );
}

#[test]
fn retention_divisor_parse_is_one_unless_a_positive_number() {
    use crate::store::retention_divisor_from as f;
    assert_eq!(f(None), 1);
    assert_eq!(f(Some("")), 1);
    assert_eq!(f(Some("0")), 1);
    assert_eq!(f(Some("-4")), 1);
    assert_eq!(f(Some("junk")), 1);
    assert_eq!(f(Some(" 96 ")), 96);
    assert_eq!(f(Some("99999999")), crate::MAX_RETENTION_DIVISOR);
}
