//! Why RECORDED rows carry no value for a metric — the replay chart legend and the
//! timeline's strips and cursor readout.
//!
//! A window with no rows is a hole (nothing recorded then); a window whose rows exist but
//! hold no util/VRAM is something else: the device did not report it (an Intel iGPU has
//! no VRAM; its util needs every client's fdinfo). Drawn the same, the two read alike —
//! a recorded iGPU looked like a recording gap (checklist row 5). The recording does not
//! keep WHY a reading was missing, so the reason is worded for what is actually known:
//!
//! - the device is here now and its backend observed it is integrated: a fact about the
//!   device, true of the past too ("integrated GPU: no VRAM — it shares system RAM");
//! - the device is here now and still lacks the reading: today's cause, labeled "now"
//!   (never presented as the cause back then);
//! - the device reports it now, or is not here: only that the recording kept no value.

use std::borrow::Cow;

use gpuviewer_core::absence::{self, cause};
use gpuviewer_core::DynamicSample;

/// What is known about a recorded-but-absent metric.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RecordedWhy {
    /// A fact about the device (it is integrated): `(short, long)`.
    Device(&'static str, &'static str),
    /// The device lacks it now too: today's cause, `(short if one is honest, long)`.
    Now(Option<&'static str>, &'static str),
    /// The device reports it now; why it was missing then is not recorded.
    ReportsNow,
    /// The device is not here to ask.
    Unknown,
}

/// Classify `metric` (an `absence::METRICS` name) on `backend` against `now`, the
/// device's latest live sample (`None` when it is not being collected — `view`, a lost
/// device).
pub(super) fn recorded_why(
    backend: &str,
    metric: &str,
    now: Option<&DynamicSample>,
) -> RecordedWhy {
    let Some(s) = now else {
        return RecordedWhy::Unknown;
    };
    let reported = absence::metric_presence(s)
        .iter()
        .any(|&(m, present)| m == metric && present);
    if reported {
        return RecordedWhy::ReportsNow;
    }
    let integrated = absence::field_of(metric)
        .and_then(|f| s.absence_cause(f))
        .is_some_and(|c| c == cause::INTEGRATED);
    let long = absence::why_absent_in(backend, metric, s);
    if integrated {
        return RecordedWhy::Device(absence::SHORT_NOT_ON_DEVICE, long);
    }
    RecordedWhy::Now(absence::short_why_absent(backend, metric, Some(s)), long)
}

/// Replay's word for the recorded rows lacking it: "not recorded", plus today's cause
/// labeled "now" where one is known, or the device fact.
pub(super) fn short(why: RecordedWhy) -> Cow<'static, str> {
    match why {
        RecordedWhy::Device(short, _) => short.into(),
        RecordedWhy::Now(Some(short), _) => format!("not recorded · now {short}").into(),
        RecordedWhy::Now(None, _) | RecordedWhy::ReportsNow | RecordedWhy::Unknown => {
            "not recorded".into()
        }
    }
}

/// The full sentence for a strip whose recorded rows lack `name` ("util", "vram").
pub(super) fn long(why: RecordedWhy, name: &str) -> String {
    let head = format!("recorded, but no {name} reading");
    match why {
        RecordedWhy::Device(_, long) => format!("{head} — {long}"),
        RecordedWhy::Now(_, long) => format!("{head} — now: {long}"),
        RecordedWhy::ReportsNow => {
            format!("{head} — this GPU reports it now; why it was missing then was not recorded")
        }
        RecordedWhy::Unknown => format!("{head} — why was not recorded"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn igpu_now() -> DynamicSample {
        let mut s = DynamicSample::default();
        s.note_absent("mem_used_bytes", cause::INTEGRATED);
        s.note_absent("util_pct", cause::NEEDS_PRIVILEGE);
        s
    }

    /// The Intel iGPU as observed on the dev machine: VRAM is a device fact, util is
    /// today's privilege wall — labeled "now", never claimed for the past.
    #[test]
    fn igpu_reasons_say_what_is_known() {
        let s = igpu_now();
        let vram = recorded_why("intel", "vram used", Some(&s));
        assert!(matches!(vram, RecordedWhy::Device(..)), "{vram:?}");
        assert_eq!(short(vram), "n/a on this device");
        assert!(
            long(vram, "vram").contains("shares system RAM"),
            "{}",
            long(vram, "vram")
        );

        let util = recorded_why("intel", "util", Some(&s));
        assert_eq!(short(util), "not recorded · now needs root (fdinfo)");
        let l = long(util, "util");
        assert!(
            l.starts_with("recorded, but no util reading — now: "),
            "{l}"
        );
        assert!(l.contains("fdinfo"), "{l}");
    }

    /// No live device, or one that reports the reading now: nothing about the cause
    /// then is known, and nothing is invented.
    #[test]
    fn unknown_or_reported_now_borrows_no_cause() {
        assert_eq!(recorded_why("intel", "util", None), RecordedWhy::Unknown);
        let s = DynamicSample {
            util_pct: Some(3.0),
            ..Default::default()
        };
        let why = recorded_why("intel", "util", Some(&s));
        assert_eq!(why, RecordedWhy::ReportsNow);
        assert_eq!(short(why), "not recorded");
        assert!(long(why, "util").contains("reports it now"));
        assert!(long(RecordedWhy::Unknown, "util").ends_with("why was not recorded"));
    }
}
