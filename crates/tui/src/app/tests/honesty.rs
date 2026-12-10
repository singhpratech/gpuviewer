//! Honesty regressions from the 0.3 A-checklist (metrics lane): every truncation says what
//! it hid, history notes name the first RECORDED bucket, a young timeline never paints a
//! hole as recorded, and a GPU that could not be opened is named on screen.

use super::*;

/// A distinct event per `i`, so each renders as its own countable row.
fn nth_event(i: u64, dev: &DeviceId) -> Event {
    Event {
        title: format!("story event #{i:02}"),
        ..throttle_event(BASE + i * 1_000, dev)
    }
}

/// Rows of the story feed on screen (each event title appears once, in the feed).
fn shown_rows(screen: &str) -> usize {
    screen
        .lines()
        .filter(|l| l.contains("story event #"))
        .count()
}

/// The number after `marker` on the line that carries it (e.g. "↓ +12 older" → 12).
fn hidden(screen: &str, marker: &str) -> usize {
    screen
        .lines()
        .find_map(|l| {
            let at = l.find(marker)? + marker.len();
            let digits: String = l[at..].chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .unwrap_or(0)
}

/// Checklist 5.3: the live story feed did `.skip(skip).take(cap)` with no word on what it
/// cut — 40 events in an 8-row pane read as "these are all the events". The bottom
/// border now counts the hidden rows: older ones below, and once the selection scrolls
/// the feed, newer ones above. Shown + hidden is always the whole feed.
#[test]
fn live_story_says_how_many_rows_scrolling_hid() {
    let mut app = App::new(test_collector(None));
    let dev = app.collector.shared.lock().unwrap().infos[0].id.clone();
    app.collector
        .shared
        .lock()
        .unwrap()
        .history
        .push_events((0..40).map(|i| nth_event(i, &dev)));
    let screen = draw(&app);
    let shown = shown_rows(&screen);
    let older = hidden(&screen, "↓ +");
    assert!(shown > 0 && older > 0, "a cut feed says so:\n{screen}");
    assert!(screen.contains(&format!("↓ +{older} older")), "{screen}");
    assert!(
        !screen.contains("newer"),
        "nothing above the newest row:\n{screen}"
    );
    assert_eq!(shown + older, 40, "{screen}");

    // Scroll the selection past the bottom: rows now hide above too.
    for _ in 0..30 {
        app.handle_key(KeyCode::Char('s')); // `s` always steps the story feed down
    }
    let screen = draw(&app);
    let newer = hidden(&screen, "↑ +");
    let older = hidden(&screen, "↓ +");
    assert!(newer > 0, "the newest rows scrolled off the top:\n{screen}");
    assert!(screen.contains(&format!("↑ +{newer} newer")), "{screen}");
    assert_eq!(shown_rows(&screen) + newer + older, 40, "{screen}");

    // A feed that fits says nothing.
    let small = App::new(test_collector(None));
    small
        .collector
        .shared
        .lock()
        .unwrap()
        .history
        .push_events([nth_event(0, &dev)]);
    let screen = draw(&small);
    assert!(
        !screen.contains("older") && !screen.contains("newer"),
        "{screen}"
    );
}

/// Checklist 5.3, replay: the window's events around the cursor were cut above and below
/// with no "+N" — seven earlier events and the later ones vanished silently. The label
/// counts earlier/later events (the cursor marker is not an event, and is named on its
/// own when it is the row cut).
#[test]
fn replay_story_says_how_many_rows_scrolling_hid() {
    let path = scratch_path();
    let dev = DeviceId("0000:09:00.0".into());
    seed_store(&path, &dev);
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.record_events(&(0..40).map(|i| nth_event(i, &dev)).collect::<Vec<_>>());
        rec.flush();
    }
    let mut app = viewer_over(&path, &dev);
    app.enter_replay(Some(BASE + 20_000));
    let total = app
        .replay_window()
        .expect("replay window")
        .events
        .iter()
        .filter(|e| e.title.starts_with("story event #"))
        .count();
    assert_eq!(total, 40);
    let screen = draw(&app);
    let shown = shown_rows(&screen);
    let earlier = hidden(&screen, "↑ +");
    let later = hidden(&screen, "↓ +");
    assert!(earlier > 0 && later > 0, "cut on both sides:\n{screen}");
    assert!(
        screen.contains(&format!("↑ +{earlier} earlier"))
            && screen.contains(&format!("↓ +{later} later")),
        "{screen}"
    );
    // Every event of the window is either a row or counted (the seed's own two events
    // carry other titles: count them out of the hidden totals by the window's events).
    let window = app.replay_window().unwrap().events.len();
    let other_rows = screen
        .lines()
        .filter(|l| l.contains("began throttling") || l.contains("sat idle"))
        .count();
    assert_eq!(shown + other_rows + earlier + later, window, "{screen}");
    cleanup(&path);
}

/// The label itself: arrows, words, the cursor note, and silence when nothing is hidden.
#[test]
fn hidden_rows_label_names_both_directions_and_the_cursor() {
    use crate::ui::story::hidden_label;
    assert_eq!(hidden_label((0, "newer"), (0, "older"), None), None);
    assert_eq!(
        hidden_label((3, "earlier"), (5, "later"), Some("cursor ↓")).as_deref(),
        Some(" ↑ +3 earlier · ↓ +5 later · cursor ↓ ")
    );
    assert_eq!(
        hidden_label((0, "newer"), (12, "older"), None).as_deref(),
        Some(" ↓ +12 older ")
    );
}

/// Replay's "Recorded since" read the minute floor (`earliest_bucket_ms`, MIN across
/// tiers) while the timeline read the first recorded bucket: on one db the two notes
/// said 03:01:00 and 03:01:50. Both now name the first recorded 10s bucket.
#[test]
fn replay_recorded_since_is_the_first_recorded_bucket_like_the_timeline() {
    let path = scratch_path();
    let collector = test_collector(Some(path.clone()));
    let dev = collector.shared.lock().unwrap().infos[0].id.clone();
    let now = gpuviewer_core::now_ms();
    let minute = (now - 180_000) / 60_000 * 60_000;
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        rec.observe(&dev, &full_sample(minute + 41_000, 40.0), &[]);
        rec.observe(&dev, &full_sample(minute + 61_000, 60.0), &[]);
        rec.flush();
    }
    let first_bucket = minute + 40_000;
    let mut app = App::new(collector);
    app.handle_key(KeyCode::Char('r'));
    assert_eq!(app.mode, Mode::Replay);
    assert_eq!(
        app.replay_window().and_then(|w| w.recorded_since),
        Some(first_bucket),
        "the first 10s bucket, not the minute floor {minute}"
    );
    let want = format!("Recorded since {}", crate::ui::fmt_clock(first_bucket));
    assert!(draw(&app).contains(&want), "{want}:\n{}", draw(&app));
    app.handle_key(KeyCode::Char('t'));
    assert_eq!(
        app.timeline_window().and_then(|w| w.recorded_since),
        Some(first_bucket),
        "the timeline agrees"
    );
    cleanup(&path);
}

/// A young recording (two sessions inside two minutes, 50 s apart) clamps the 6h rung to
/// a ~100 s window, where a column is about a second. It read the 1m tier, so each minute
/// bucket painted ~half the strip and the 50 s hole between the sessions rendered as
/// recorded under a caption claiming "1 col ≈ 1s". It now reads the 10s tier there, the
/// hole stays blank, and the caption states the bucket width.
#[test]
fn a_young_timeline_reads_the_10s_tier_and_keeps_the_hole_between_sessions() {
    let path = scratch_path();
    let dev = DeviceId("0000:09:00.0".into());
    {
        let (store, _) = SqliteStore::open(&path).unwrap();
        let mut rec = Recorder::new(store);
        rec.store_mut()
            .register_device(&dev, "Seeded GPU", Vendor::Unknown, Some(24 << 30))
            .unwrap();
        // Session 1: buckets +0/+10/+20 s. Session 2: +80/+90 s. Nothing in 30..80 s.
        for t in [1_000, 11_000, 21_000, 81_000, 91_000] {
            rec.observe(&dev, &full_sample(BASE + t, 50.0), &[]);
        }
        rec.flush();
    }
    let mut app = viewer_over(&path, &dev);
    app.handle_key(KeyCode::Char('t'));
    let w = app.timeline_window().expect("a window");
    assert!(w.clamped, "the 6h rung is clamped to the recording");
    assert_eq!(
        w.tier,
        Tier::TenSec,
        "columns finer than a minute read 10s buckets"
    );
    let ncols = app.timeline_cols;
    let cols = crate::ui::timeline_columns(
        &w.samples[0],
        w.from_ms,
        w.to_ms,
        w.tier.width_ms(),
        ncols,
        |r| r.util_max.map(f64::from),
    );
    let span = w.to_ms - w.from_ms;
    let col_at = |ms: u64| ((ms - w.from_ms) * ncols as u64 / span) as usize;
    assert!(cols[col_at(BASE + 5_000)].is_some(), "session 1 is drawn");
    assert!(cols[col_at(BASE + 85_000)].is_some(), "session 2 is drawn");
    for ms in [BASE + 35_000, BASE + 55_000, BASE + 75_000] {
        assert!(
            cols[col_at(ms)].is_none(),
            "the hole at +{}s is blank",
            (ms - BASE) / 1000
        );
    }
    let screen = draw(&app);
    assert!(
        screen.contains("· 10s buckets"),
        "the caption's real resolution:\n{screen}"
    );
    cleanup(&path);
}

/// The rule itself: the 1h rung is already 10s; a wide window keeps the 1m tier unless a
/// column is under half a minute, and never past what the 10s tier retains.
#[test]
fn the_timeline_tier_follows_the_column_width() {
    use super::super::timeline_tier;
    const MIN: u64 = 60_000;
    assert_eq!(timeline_tier(Tier::TenSec, 60 * MIN, 200), Tier::TenSec);
    assert_eq!(timeline_tier(Tier::OneMin, 6 * 60 * MIN, 200), Tier::OneMin);
    assert_eq!(timeline_tier(Tier::OneMin, 2 * MIN, 200), Tier::TenSec);
    assert_eq!(timeline_tier(Tier::OneMin, 3 * 60 * MIN, 400), Tier::TenSec);
    assert_eq!(timeline_tier(Tier::OneMin, 3 * 60 * MIN, 200), Tier::OneMin);
    assert_eq!(
        timeline_tier(Tier::OneMin, 7 * 24 * 60 * MIN, 1_000_000),
        Tier::OneMin,
        "past the 10s retention"
    );
}

/// Checklist 3.1/5.4: with the RTX 4090 in a driver fault, the TUI showed only the iGPU
/// and said nothing — the launch warning went to stderr, behind the alternate screen.
/// It now opens in the footer (until the first key).
#[test]
fn a_launch_warning_opens_in_the_footer() {
    let warn = "gpuviewer: nvidia backend skipped: unavailable: NVML counts 1 NVIDIA GPU but \
                could not open it (index 0: Unknown Error (NVML_ERROR_UNKNOWN = 999)) — \
                nvidia-smi and the kernel log (dmesg, NVRM lines) show the driver's side";
    assert_eq!(super::super::launch_notice(&[]), None);
    let mut app = App::new(test_collector(None));
    app.notice = super::super::launch_notice(&[warn.to_string()]);
    let screen = draw(&app);
    assert!(
        screen.contains("⚠ nvidia backend skipped: unavailable: NVML counts 1 NVIDIA GPU"),
        "{screen}"
    );
    assert!(screen.contains("details: gpuviewer doctor"), "{screen}");
    app.handle_key(KeyCode::Char('c'));
    assert!(
        !draw(&app).contains("NVML counts"),
        "cleared by the next key"
    );
}
