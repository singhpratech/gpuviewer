//! `--since`/`--until` time specs (`report`, `export`): `30s`/`45m`/`12h`/`7d` before now,
//! or `HH:MM` today (else yesterday). Kept free of the rest of the binary — chrono is its
//! only dependency — so the cargo-fuzz `timespec` target compiles this exact file by path
//! (`fuzz/fuzz_targets/timespec.rs`). Invariant the fuzzer holds it to: a resolved spec is
//! NEVER later than `now` (you cannot have recorded the future), and nothing panics.

/// Resolve a `--since`/`--until` SPEC against `now_ms`:
/// - `12h` / `45m` / `7d` → that long before `now`.
/// - `HH:MM` → that clock time *today*; if today's instant is still in the future relative to
///   `now`, it means yesterday (you cannot have recorded a future event).
///
/// `now_ms` is passed in (not read from the clock) so the parser is deterministic in tests.
/// Returns `None` for an unparseable spec so the caller can report a clear error.
pub fn parse_spec(spec: &str, now_ms: u64) -> Option<u64> {
    parse_spec_in(&chrono::Local, spec, now_ms)
}

/// [`parse_spec`] in zone `tz` (the clock seam: production passes `Local`; tests and the
/// fuzz target pass fixed or DST-shaped zones).
pub fn parse_spec_in<Tz: chrono::TimeZone>(tz: &Tz, spec: &str, now_ms: u64) -> Option<u64> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }

    // Relative duration: <digits><unit> where unit ∈ {s, m, h, d}.
    if let Some(unit) = spec.chars().last() {
        if matches!(unit, 's' | 'm' | 'h' | 'd') {
            let num: u64 = spec[..spec.len() - 1].parse().ok()?;
            let secs = match unit {
                's' => num,
                'm' => num.checked_mul(60)?,
                'h' => num.checked_mul(3600)?,
                'd' => num.checked_mul(86_400)?,
                _ => unreachable!(),
            };
            let ms = secs.checked_mul(1000)?;
            return Some(now_ms.saturating_sub(ms));
        }
    }

    // Clock time HH:MM (today, or yesterday if that instant is still in the future).
    let (h, m) = spec.split_once(':')?;
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    if h > 23 || m > 59 {
        return None;
    }
    clock_spec_in(tz, h, m, now_ms)
}

/// `HH:MM` → unix ms in zone `tz` (the clock seam: production passes `Local`, tests a zone
/// with DST transitions). Resolved on the CALENDAR, never by ±24 h arithmetic, and total
/// over DST:
/// - the fall-back hour (the clock read HH:MM twice) → the EARLIER instant, so a window
///   starting there covers both passes rather than silently dropping the first;
/// - the spring-forward gap (HH:MM never happened that day) → the instant the gap ends,
///   the first moment the clock read past HH:MM.
///
/// The previous `with_hour`/`- Duration::days(1)` form refused both DST cases as
/// "cannot parse", and its "yesterday" was 24 h back — an hour off the asked-for clock
/// time whenever a transition fell in between.
pub fn clock_spec_in<Tz: chrono::TimeZone>(tz: &Tz, h: u32, m: u32, now_ms: u64) -> Option<u64> {
    use chrono::LocalResult;
    let now = tz
        .timestamp_millis_opt(i64::try_from(now_ms).ok()?)
        .single()?;
    let at = |date: chrono::NaiveDate| -> Option<i64> {
        let naive = date.and_hms_opt(h, m, 0)?;
        match tz.from_local_datetime(&naive) {
            LocalResult::Single(t) => Some(t.timestamp_millis()),
            LocalResult::Ambiguous(earlier, _) => Some(earlier.timestamp_millis()),
            // Real gaps are at most a few hours; step to the first minute that exists.
            LocalResult::None => (1..=24 * 60).find_map(|k| {
                tz.from_local_datetime(&(naive + chrono::Duration::minutes(k)))
                    .earliest()
                    .map(|t| t.timestamp_millis())
            }),
        }
    };
    let today = now.date_naive();
    let mut chosen = at(today)?;
    if chosen > now_ms as i64 {
        chosen = at(today.pred_opt()?)?;
    }
    Some(chosen.max(0) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seeded-fuzz iterations: the full run natively, a slice under Miri (an
    /// interpreter ~1000x slower), where the point is UB in the parse, not volume.
    const MIRI_SCALED_ITERS: u32 = if cfg!(miri) { 200 } else { 20_000 };

    // A fixed "now": 2026-06-07 12:00:00 local. Computed from chrono so the test is
    // timezone-independent (the spec resolves in local time, like the user types it).
    fn fixed_now() -> u64 {
        use chrono::{Local, TimeZone};
        Local
            .with_ymd_and_hms(2026, 6, 7, 12, 0, 0)
            .single()
            .unwrap()
            .timestamp_millis() as u64
    }

    #[test]
    fn parse_spec_relative_durations() {
        let now = fixed_now();
        assert_eq!(parse_spec("12h", now), Some(now - 12 * 3600 * 1000));
        assert_eq!(parse_spec("45m", now), Some(now - 45 * 60 * 1000));
        assert_eq!(parse_spec("7d", now), Some(now - 7 * 86_400 * 1000));
        assert_eq!(parse_spec("30s", now), Some(now - 30 * 1000));
        // Whitespace is tolerated.
        assert_eq!(parse_spec("  2h ", now), Some(now - 2 * 3600 * 1000));
    }

    #[test]
    fn parse_spec_clock_today_vs_yesterday() {
        let now = fixed_now(); // 12:00 today
                               // An earlier time today resolves to today.
        let nine = parse_spec("09:30", now).unwrap();
        assert!(nine < now);
        assert_eq!(now - nine, (2 * 3600 + 30 * 60) * 1000);
        // A later time (still in the future today) must mean yesterday.
        let twenty = parse_spec("20:00", now).unwrap();
        assert!(twenty < now, "a future clock time means yesterday");
        // 20:00 yesterday is 16h before 12:00 today.
        assert_eq!(now - twenty, 16 * 3600 * 1000);
    }

    #[test]
    fn parse_spec_rejects_garbage() {
        let now = fixed_now();
        assert_eq!(parse_spec("", now), None);
        assert_eq!(parse_spec("12x", now), None);
        assert_eq!(parse_spec("abc", now), None);
        assert_eq!(parse_spec("99:99", now), None); // out-of-range clock
        assert_eq!(parse_spec("25:00", now), None);
        assert_eq!(parse_spec("h", now), None); // no number
                                                // u64 edges: no overflow, no panic.
        assert_eq!(parse_spec("12:00", u64::MAX), None);
        assert_eq!(parse_spec("99999999999999999999d", now), None);
        assert_eq!(parse_spec("1d", 5), Some(0));
    }

    /// A Europe/Berlin-shaped zone for 2026 (CET +1, CEST +2 from 2026-03-29 01:00 UTC to
    /// 2026-10-25 01:00 UTC): spring-forward 02:00→03:00 local, fall-back 03:00→02:00.
    /// chrono-tz is not a dependency; this is the minimal `TimeZone` the clock seam needs.
    #[derive(Clone, Copy, Debug)]
    struct Berlin2026;

    impl Berlin2026 {
        const SPRING_UTC: i64 = 1_774_746_000; // 2026-03-29T01:00:00Z
        const FALL_UTC: i64 = 1_792_890_000; // 2026-10-25T01:00:00Z
        fn off(h: i32) -> chrono::FixedOffset {
            chrono::FixedOffset::east_opt(h * 3600).unwrap()
        }
        fn at_utc(secs: i64) -> chrono::FixedOffset {
            if (Self::SPRING_UTC..Self::FALL_UTC).contains(&secs) {
                Self::off(2)
            } else {
                Self::off(1)
            }
        }
    }

    impl chrono::TimeZone for Berlin2026 {
        type Offset = chrono::FixedOffset;
        fn from_offset(_: &chrono::FixedOffset) -> Self {
            Berlin2026
        }
        fn offset_from_local_date(
            &self,
            local: &chrono::NaiveDate,
        ) -> chrono::LocalResult<chrono::FixedOffset> {
            self.offset_from_local_datetime(&local.and_hms_opt(12, 0, 0).unwrap())
        }
        fn offset_from_local_datetime(
            &self,
            local: &chrono::NaiveDateTime,
        ) -> chrono::LocalResult<chrono::FixedOffset> {
            let l = local.and_utc().timestamp();
            // Each candidate offset is valid iff it is the offset in force at the UTC
            // instant it maps to.
            let ok: Vec<_> = [1, 2]
                .into_iter()
                .map(Self::off)
                .filter(|o| Self::at_utc(l - o.local_minus_utc() as i64) == *o)
                .collect();
            match ok.as_slice() {
                [] => chrono::LocalResult::None,
                [one] => chrono::LocalResult::Single(*one),
                // Earlier instant = the larger offset (summer time, first pass).
                [a, b] => chrono::LocalResult::Ambiguous(*b, *a),
                _ => unreachable!(),
            }
        }
        fn offset_from_utc_date(&self, utc: &chrono::NaiveDate) -> chrono::FixedOffset {
            self.offset_from_utc_datetime(&utc.and_hms_opt(0, 0, 0).unwrap())
        }
        fn offset_from_utc_datetime(&self, utc: &chrono::NaiveDateTime) -> chrono::FixedOffset {
            Self::at_utc(utc.and_utc().timestamp())
        }
    }

    /// Unix ms of a Berlin2026 local wall time that exists unambiguously.
    fn berlin(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> u64 {
        use chrono::TimeZone;
        Berlin2026
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .single()
            .unwrap()
            .timestamp_millis() as u64
    }

    /// Break-it (time): `HH:MM` on the DST weekends. The old resolver refused the
    /// fall-back hour and the spring-forward gap as "cannot parse", and its "yesterday"
    /// was 24 h back — an hour off the asked-for clock time across a transition.
    #[test]
    fn clock_spec_is_total_and_calendar_correct_across_dst() {
        let tz = Berlin2026;
        // Spring-forward day, 10:00 CEST: "23:00" is still ahead today → yesterday 23:00
        // CET (22:00Z), NOT today's 23:00 CEST − 24 h (21:00Z = 22:00 CET, an hour off).
        let now = berlin(2026, 3, 29, 10, 0);
        assert_eq!(
            clock_spec_in(&tz, 23, 0, now),
            Some(berlin(2026, 3, 28, 23, 0))
        );
        // Spring-forward day, 12:00: 02:30 never happened → the instant the gap ended
        // (03:00 CEST = 01:00Z), never a refusal.
        let now = berlin(2026, 3, 29, 12, 0);
        assert_eq!(
            clock_spec_in(&tz, 2, 30, now),
            Some(Berlin2026::SPRING_UTC as u64 * 1000)
        );
        // Fall-back day, 12:00: 02:30 happened twice → the earlier pass (00:30Z).
        let now = berlin(2026, 10, 25, 12, 0);
        assert_eq!(
            clock_spec_in(&tz, 2, 30, now),
            Some((Berlin2026::FALL_UTC as u64 - 1800) * 1000)
        );
        // Day after fall-back, 01:00: "09:00" → yesterday 09:00 CET (08:00Z).
        let now = berlin(2026, 10, 26, 1, 0);
        assert_eq!(
            clock_spec_in(&tz, 9, 0, now),
            Some(berlin(2026, 10, 25, 9, 0))
        );
    }

    /// Break-it (fixed-seed, the in-tree twin of the `timespec` fuzz target): any spec,
    /// any `now`, any zone offset, the DST-shaped zone — never a panic, and a resolved
    /// time is never later than `now`.
    #[test]
    fn fuzz_resolved_spec_is_never_in_the_future() {
        let mut x: u64 = 0x5DEE_CE66_D1CE_4E5B;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        const ALPHABET: &[u8] = b"0123456789:smhd +-x\x009";
        let berlin_2026 = berlin(2026, 6, 1, 12, 0);
        for case in 0..MIRI_SCALED_ITERS {
            let len = (next() % 12) as usize;
            let spec: String = (0..len)
                .map(|_| ALPHABET[(next() % ALPHABET.len() as u64) as usize] as char)
                .collect();
            let now = match case % 4 {
                0 => next(),
                1 => next() % 4_102_444_800_000,
                2 => berlin_2026 + next() % (400 * 86_400_000),
                _ => next() % 1_000,
            };
            let off = (next() % (2 * 86_399) as u64) as i32 - 86_399;
            let fixed = chrono::FixedOffset::east_opt(off).unwrap();
            for got in [
                parse_spec_in(&fixed, &spec, now),
                parse_spec_in(&Berlin2026, &spec, now),
                parse_spec_in(&chrono::Utc, &spec, now),
            ]
            .into_iter()
            .flatten()
            {
                assert!(
                    got <= now,
                    "{spec:?} at {now} (offset {off}) resolved to {got}"
                );
            }
        }
    }
}
