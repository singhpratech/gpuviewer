use std::collections::{hash_map::Entry, HashMap};

// ---- PDH status codes (§3.2 absence-is-normal table) -------------------------------
//
// Defined here (hex from pdhmsg.h) rather than imported so the classification is a
// pure, any-OS-testable contract: future refactors must not turn these into errors.

/// `ERROR_SUCCESS` — and `PDH_CSTATUS_VALID_DATA`, which shares the value 0.
pub const PDH_OK: u32 = 0;
/// `PDH_CSTATUS_NEW_DATA`: valid value, instance appeared since the previous collect.
pub const PDH_CSTATUS_NEW_DATA: u32 = 0x1;
/// No such performance object — exactly what a GPU-less CI runner reports for
/// `GPU Engine` (no WDDM 2.0 GPU/driver in the session).
pub const PDH_CSTATUS_NO_OBJECT: u32 = 0xC000_0BB8;
/// Object exists but the counter does not (older WDDM driver).
pub const PDH_CSTATUS_NO_COUNTER: u32 = 0xC000_0BB9;
/// Counter exists but its value could not be validated (first-sample case per item).
pub const PDH_CSTATUS_INVALID_DATA: u32 = 0xC000_0BBA;
/// No instances right now (e.g. no process currently touches the GPU). Normal.
pub const PDH_CSTATUS_NO_INSTANCE: u32 = 0x8000_07D1;
/// Buffer too small — the "call again with a bigger buffer" half of the two-call
/// pattern, not a failure.
pub const PDH_MORE_DATA: u32 = 0x8000_07D2;
/// The query has no data yet (first collection of rate counters). Normal.
pub const PDH_NO_DATA: u32 = 0x8000_07D5;
/// Query-level first-sample/invalid-data case. Normal.
pub const PDH_INVALID_DATA: u32 = 0xC000_0BC6;
/// The perf-data provider timed out — a transient miss, NOT a lost device.
pub const PDH_QUERY_PERF_DATA_TIMEOUT: u32 = 0xC000_0BFE;

/// The §3.2 contract: each of these maps to `None` (plus at most one collector
/// self-honesty event, emitted upstream), never an `Err`. A refactor that starts
/// treating any of them as a failure breaks the GPU-less-CI-runner path — that is the
/// case the any-OS unit test pins.
pub fn status_is_normal_absence(status: u32) -> bool {
    matches!(
        status,
        PDH_CSTATUS_NO_OBJECT
            | PDH_CSTATUS_NO_COUNTER
            | PDH_CSTATUS_NO_INSTANCE
            | PDH_NO_DATA
            | PDH_CSTATUS_INVALID_DATA
            | PDH_INVALID_DATA
            | PDH_QUERY_PERF_DATA_TIMEOUT
    )
}

/// Per-item `CStatus` gate: only VALID/NEW values are trusted (§3.2 "per-item CStatus
/// checked before trusting any value"). Anything else means *this item* is `None` this
/// tick — not the whole snapshot.
pub fn item_value_is_trustworthy(cstatus: u32) -> bool {
    cstatus == PDH_OK || cstatus == PDH_CSTATUS_NEW_DATA
}

// ---- Counter-instance grammar (pure — fixture-tested on any OS) --------------------

/// The two hex DWORDs of an instance-name `luid` token, **in printed order**.
///
/// WHY not "high, low": the HighPart-then-LowPart order is inferred from observation,
/// not documented anywhere by Microsoft. Matching therefore verifies BOTH parts
/// against an enumerated adapter LUID (either order) and treats no-match as
/// "unattributed" (§3.2) — a wrong attribution is worse than an honest gap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InstanceLuid(pub u32, pub u32);

impl InstanceLuid {
    /// Does this instance belong to the adapter with (`HighPart`, `LowPart`)?
    /// Accepts the pair in either order — see the type-level WHY. A mirrored
    /// collision between two real adapters would require LUIDs (x, y) and (y, x)
    /// alive in one session; the kernel allocates LowPart monotonically with
    /// HighPart almost always 0, so the ambiguity is theoretical.
    pub fn matches(&self, high: i32, low: u32) -> bool {
        let h = high as u32;
        (self.0 == h && self.1 == low) || (self.1 == h && self.0 == low)
    }
}

/// One parsed PDH GPU counter-instance name. Every field optional: the three counter
/// families share one grammar but carry different token subsets
/// (`GPU Engine` = pid+luid+phys+eng+engtype, `GPU Process Memory` = pid+luid+phys,
/// `GPU Adapter Memory` = luid+phys).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedInstance {
    pub pid: Option<u32>,
    pub luid: Option<InstanceLuid>,
    pub phys: Option<u32>,
    pub part: Option<u32>,
    pub eng: Option<u32>,
    /// Engine type — an **opaque string from an open set**, never an exhaustive enum:
    /// drivers and HAGS rename/add engtypes across releases (§3.2), so any
    /// match against it is by name and tolerant of strangers.
    pub engtype: Option<String>,
}

/// Parse one hex DWORD token (`0x0000C739`). The `0x` prefix is mandatory — a token
/// without it is not a luid part, and accepting it would let a malformed name parse
/// into a wrong (never-matching, but noise-generating) LUID.
fn parse_hex_dword(tok: &str) -> Option<u32> {
    let hex = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X"))?;
    if hex.is_empty() || hex.len() > 8 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// Parse a PDH GPU counter-instance name, e.g.
/// `pid_1234_luid_0x00000000_0x0000C739_phys_0_eng_3_engtype_3D`.
///
/// Grammar (mirrors windows_exporter's production parser, §3.2): split on `_`;
/// keyword tokens consume their values — `pid`/`phys`/`part`/`eng` one decimal,
/// `luid` two hex DWORDs, `engtype` the **rest of the string** (underscores
/// preserved — the engtype set is open and future names may contain them). The
/// grammar is keyword-driven, not positional, so token reordering still parses.
/// Anything malformed → `None`: an instance we cannot read is an instance we must
/// not guess about (it counts as unattributed, same as a LUID mismatch).
pub fn parse_instance(name: &str) -> Option<ParsedInstance> {
    let mut out = ParsedInstance::default();
    let mut toks = name.split('_');
    while let Some(tok) = toks.next() {
        match tok {
            "pid" => out.pid = Some(toks.next()?.parse().ok()?),
            "luid" => {
                let a = parse_hex_dword(toks.next()?)?;
                let b = parse_hex_dword(toks.next()?)?;
                out.luid = Some(InstanceLuid(a, b));
            }
            "phys" => out.phys = Some(toks.next()?.parse().ok()?),
            "part" => out.part = Some(toks.next()?.parse().ok()?),
            "eng" => out.eng = Some(toks.next()?.parse().ok()?),
            "engtype" => {
                let rest = toks.collect::<Vec<_>>().join("_");
                if rest.is_empty() {
                    return None;
                }
                out.engtype = Some(rest);
                break;
            }
            // Unknown keyword (or a non-GPU instance name entirely): refuse to guess.
            _ => return None,
        }
    }
    // A name of nothing but separators ("___") would fold to the all-None default;
    // that is not a GPU counter instance.
    if out == ParsedInstance::default() {
        None
    } else {
        Some(out)
    }
}

// ---- Aggregation math (pure — scripted-snapshot-tested on any OS) ------------------

/// One adapter's busiest engine: the device-headline utilization (§3.4).
#[derive(Clone, Debug, PartialEq)]
pub struct EngineHeadline {
    /// Name of the busiest engine (opaque engtype, surfaced in the UI so the headline
    /// is self-explaining: "3D 97%" reads differently from "Copy 97%").
    pub engtype: String,
    /// Busy % of that engine. NOT clamped to 100: reads use `PDH_FMT_NOCAP100`
    /// (mandatory — silent capping would make summed numbers quietly wrong) and
    /// sampling skew can push a sum slightly past 100. Honest > tidy.
    pub pct: f64,
}

/// Engine identity within one adapter: (phys, part, eng, engtype).
type EngineKey = (Option<u32>, Option<u32>, Option<u32>, String);

/// Per-engine busy% for one adapter: instances filtered to the adapter's LUID, then
/// summed per engine — keyed by (phys, part, eng, engtype) — **across pids** (§3.4).
/// Instances whose LUID does not match (or did not parse) are unattributed: skipped.
fn engine_busy(
    engine_util: &[(ParsedInstance, f64)],
    high: i32,
    low: u32,
) -> HashMap<EngineKey, f64> {
    let mut per_engine = HashMap::new();
    for (inst, v) in engine_util {
        if !inst.luid.is_some_and(|l| l.matches(high, low)) {
            continue;
        }
        let key = (
            inst.phys,
            inst.part,
            inst.eng,
            inst.engtype.clone().unwrap_or_default(),
        );
        *per_engine.entry(key).or_insert(0.0) += v;
    }
    per_engine
}

/// Device-headline utilization for one adapter: the **busiest single engine** after
/// per-engine pid-summing — deliberately Task-Manager-Performance-tab-comparable
/// (§3.4). `None` when no instance matched: GPU-less runner, first PDH sample, or an
/// unmatched LUID — all normal.
pub fn device_util(
    engine_util: &[(ParsedInstance, f64)],
    high: i32,
    low: u32,
) -> Option<EngineHeadline> {
    engine_busy(engine_util, high, low)
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|((_, _, _, engtype), pct)| EngineHeadline { engtype, pct })
}

/// Busy% of the busiest engine of one engtype (e.g. `VideoEncode`/`VideoDecode` for
/// the encoder/decoder fields), after per-engine pid-summing. Name comparison is
/// case-insensitive (the engtype set is open; drivers vary casing). Absent engtype →
/// `None` (§3.4) — never 0, which would claim an idle encoder this GPU may not have.
pub fn engtype_util(
    engine_util: &[(ParsedInstance, f64)],
    high: i32,
    low: u32,
    engtype: &str,
) -> Option<f64> {
    engine_busy(engine_util, high, low)
        .into_iter()
        .filter(|((_, _, _, ty), _)| ty.eq_ignore_ascii_case(engtype))
        .map(|(_, v)| v)
        .max_by(f64::total_cmp)
}

/// One pid's utilization on one adapter (§2.4/§3.5).
#[derive(Clone, Debug, PartialEq)]
pub struct PidUtil {
    /// Max across the pid's engine instances — the Task-Manager-comparable per-process
    /// number. Any *summed* per-engtype figure a UI shows instead must be labeled
    /// "engine-sum, can exceed 100%".
    pub pct: f64,
    /// Which engine was busiest (UI tooltip/evidence — names the claim's source).
    pub busiest_engtype: String,
    /// True if any of the pid's engines was named `Compute`/`Cuda` — a **heuristic
    /// only** (§3.5): PDH does not distinguish compute from graphics clients.
    pub compute_hint: bool,
}

/// Per-pid utilization on one adapter: max across each pid's engine instances on this
/// LUID. Unattributed instances (LUID mismatch/unparsed) are skipped.
pub fn per_pid_util(
    engine_util: &[(ParsedInstance, f64)],
    high: i32,
    low: u32,
) -> HashMap<u32, PidUtil> {
    let mut out: HashMap<u32, PidUtil> = HashMap::new();
    for (inst, v) in engine_util {
        if !inst.luid.is_some_and(|l| l.matches(high, low)) {
            continue;
        }
        let Some(pid) = inst.pid else { continue };
        let engtype = inst.engtype.clone().unwrap_or_default();
        let compute =
            engtype.eq_ignore_ascii_case("compute") || engtype.eq_ignore_ascii_case("cuda");
        match out.entry(pid) {
            Entry::Occupied(mut o) => {
                let e = o.get_mut();
                if *v > e.pct {
                    e.pct = *v;
                    e.busiest_engtype = engtype;
                }
                e.compute_hint |= compute;
            }
            Entry::Vacant(slot) => {
                slot.insert(PidUtil {
                    pct: *v,
                    busiest_engtype: engtype,
                    compute_hint: compute,
                });
            }
        }
    }
    out
}

/// Per-pid byte totals (for the `GPU Process Memory` Dedicated/Shared Usage streams)
/// on one adapter, summed across a pid's phys/part instances. Values are raw counter
/// doubles; negatives (a provider glitch) clamp to 0 rather than wrap.
pub fn per_pid_bytes(readings: &[(ParsedInstance, f64)], high: i32, low: u32) -> HashMap<u32, u64> {
    let mut out: HashMap<u32, u64> = HashMap::new();
    for (inst, v) in readings {
        if !inst.luid.is_some_and(|l| l.matches(high, low)) {
            continue;
        }
        let Some(pid) = inst.pid else { continue };
        *out.entry(pid).or_insert(0) += v.max(0.0) as u64;
    }
    out
}

/// Adapter-level byte total (for the `GPU Adapter Memory` streams) for one adapter,
/// summed across its phys/part instances. `None` when nothing matched — a GPU with no
/// counter is "unknown", not "0 bytes used".
pub fn adapter_bytes(readings: &[(ParsedInstance, f64)], high: i32, low: u32) -> Option<u64> {
    let mut total: Option<u64> = None;
    for (inst, v) in readings {
        if !inst.luid.is_some_and(|l| l.matches(high, low)) {
            continue;
        }
        *total.get_or_insert(0) += v.max(0.0) as u64;
    }
    total
}

/// One formatted collection of every GPU counter stream — pure data, so the
/// aggregation functions above are testable from scripted values on any OS. Built on
/// Windows by `SharedPdh::snapshot`; both Windows backends read the same snapshot.
///
/// Empty vectors are the *normal* GPU-less/first-sample state, not an error.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PdhSnapshot {
    /// When this collection happened (unix millis) — one timestamp per frame.
    pub at_ms: u64,
    /// `\GPU Engine(*)\Utilization Percentage` — busy % per (pid, engine) instance.
    pub engine_util: Vec<(ParsedInstance, f64)>,
    /// `\GPU Process Memory(*)\Dedicated Usage` — bytes per (pid, adapter).
    pub proc_dedicated: Vec<(ParsedInstance, f64)>,
    /// `\GPU Process Memory(*)\Shared Usage` — bytes per (pid, adapter). Carried
    /// separately to the UI; **never** added into `mem_bytes` (dedicated vs shared is
    /// the honest split, §2.4).
    pub proc_shared: Vec<(ParsedInstance, f64)>,
    /// `\GPU Adapter Memory(*)\Dedicated Usage` — bytes per adapter (VidMm truth).
    pub adapter_dedicated: Vec<(ParsedInstance, f64)>,
    /// `\GPU Adapter Memory(*)\Shared Usage` — bytes per adapter, shown separately.
    pub adapter_shared: Vec<(ParsedInstance, f64)>,
}

/// The five counter streams, by English wildcard path, in [`PdhSnapshot`] field order.
/// `PdhAddEnglishCounterW` is the localization-safe entry point; the expansion fallback
/// exists because wildcard-add is only proven on English Windows (§3.2). Public (and
/// any-OS) because `doctor --capture` writes them and `wddm::capture` reads them back.
pub const STREAM_PATHS: [&str; 5] = [
    r"\GPU Engine(*)\Utilization Percentage",
    r"\GPU Process Memory(*)\Dedicated Usage",
    r"\GPU Process Memory(*)\Shared Usage",
    r"\GPU Adapter Memory(*)\Dedicated Usage",
    r"\GPU Adapter Memory(*)\Shared Usage",
];

/// One counter item exactly as PDH formatted it — the instance name unparsed and the
/// per-item status unjudged — for `doctor --capture` (`wddm::capture`).
#[derive(Clone, Debug, PartialEq)]
pub struct RawPdhItem {
    /// Index into [`STREAM_PATHS`].
    pub stream: usize,
    pub instance: String,
    pub cstatus: u32,
    pub value: f64,
}

// ---- Shared process-wide query (Windows-only from here down) -----------------------

#[cfg(target_os = "windows")]
pub use windows_impl::{capture_items, shared, SharedPdh};

#[cfg(target_os = "windows")]
mod windows_impl {
    use std::sync::{Mutex, OnceLock};

    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::System::Performance::{
        PdhAddCounterW, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
        PdhExpandWildCardPathW, PdhGetFormattedCounterArrayW, PdhOpenQueryW, PdhRemoveCounter,
        PDH_FMT, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY,
    };

    /// `PDH_FMT_NOCAP100` (pdh.h) is missing from windows-rs 0.62.2's metadata, so
    /// the header value is restated here. It is mandatory (§3.2): without it PDH
    /// silently caps values at 100, which would make summed multi-engine numbers
    /// quietly wrong — a trust-thesis violation, not a crash.
    const PDH_FMT_NOCAP100: PDH_FMT = PDH_FMT(0x0000_8000);

    use super::{
        item_value_is_trustworthy, parse_instance, status_is_normal_absence, ParsedInstance,
        PdhSnapshot, RawPdhItem, PDH_CSTATUS_NO_COUNTER, PDH_CSTATUS_NO_OBJECT, PDH_MORE_DATA,
        PDH_OK, PDH_QUERY_PERF_DATA_TIMEOUT, STREAM_PATHS,
    };

    /// Snapshot cache lifetime: the nvidia and wddm backends polling in the same
    /// Engine tick must share ONE `PdhCollectQueryData` (§3.2) — 250 ms comfortably
    /// covers a tick's worth of refresh calls while never spanning two 1 Hz ticks.
    const SNAPSHOT_REUSE_MS: u64 = 250;

    /// In expanded-path (non-English-locale fallback) mode, instances churn with
    /// process lifecycle and explicitly-added paths do NOT pick up newcomers the way
    /// a wildcard does — so re-expand at this cadence. Two seconds bounds both the
    /// staleness (a new process appears in ≤2 s) and the cost (expansion walks the
    /// registry provider).
    const REEXPAND_MS: u64 = 2_000;

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    enum StreamMode {
        /// One wildcard counter handle — new instances arrive automatically.
        Wildcard(PDH_HCOUNTER),
        /// Per-instance handles from `PdhExpandWildCardPathW` (locale fallback);
        /// requires periodic re-expansion to see instance churn.
        Expanded {
            handles: Vec<PDH_HCOUNTER>,
            last_expand_ms: u64,
        },
        /// The object/counter does not exist (`NO_OBJECT`/`NO_COUNTER`) — the normal
        /// GPU-less outcome. The stream stays permanently empty; never an error.
        Absent,
    }

    struct Stream {
        /// English wildcard path, kept for re-expansion in fallback mode.
        wildcard: &'static str,
        mode: StreamMode,
    }

    struct QueryState {
        query: PDH_HQUERY,
        streams: Vec<Stream>,
        cache: Option<PdhSnapshot>,
    }

    /// The process-wide PDH query (§3.2): opened once, shared by every backend.
    pub struct SharedPdh {
        /// `None` = `PdhOpenQueryW` itself failed — every snapshot is `None`.
        state: Mutex<Option<QueryState>>,
        /// Whether the `GPU Engine` object existed at open time. False on GPU-less
        /// machines (`PDH_CSTATUS_NO_OBJECT`) — drives the "no WDDM 2.0 GPU/driver"
        /// process hint, not an error.
        engine_object_present: bool,
    }

    // SAFETY: the raw PDH handles inside QueryState are only ever touched while
    // holding the Mutex; PDH itself is documented thread-safe per-query with
    // external synchronization, which the Mutex provides.
    unsafe impl Send for SharedPdh {}
    // SAFETY: as for Send above — every access to the handles goes through the Mutex.
    unsafe impl Sync for SharedPdh {}

    /// The one process-wide query. `OnceLock` + `Mutex`: opened on first use, shared
    /// by the nvidia and wddm backends so one tick costs one `PdhCollectQueryData`.
    pub fn shared() -> &'static SharedPdh {
        static SHARED: OnceLock<SharedPdh> = OnceLock::new();
        SHARED.get_or_init(SharedPdh::open)
    }

    impl SharedPdh {
        fn open() -> Self {
            let mut query = PDH_HQUERY::default();
            // No data source (live machine), no user data.
            // SAFETY: a null PCWSTR is the documented "live data" source, and `query`
            // is a valid, writable out-param for the call's duration.
            let status = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
            if status != PDH_OK {
                return SharedPdh {
                    state: Mutex::new(None),
                    engine_object_present: false,
                };
            }
            let streams: Vec<Stream> = STREAM_PATHS
                .iter()
                .map(|path| Stream {
                    wildcard: path,
                    mode: add_stream(query, path),
                })
                .collect();
            let engine_object_present = !matches!(streams[0].mode, StreamMode::Absent);
            SharedPdh {
                state: Mutex::new(Some(QueryState {
                    query,
                    streams,
                    cache: None,
                })),
                engine_object_present,
            }
        }

        /// Whether the `GPU Engine` PDH object exists in this session. False means
        /// "no WDDM 2.0 GPU/driver" — the per-process hint, not a failure.
        pub fn engine_object_present(&self) -> bool {
            self.engine_object_present
        }

        /// The shared formatted snapshot, re-collected only if the cache is older
        /// than ~250 ms (§3.2). `None` only when PDH itself never opened; every
        /// counter-level absence is an *empty stream inside* `Some` — callers map
        /// that to per-metric `None`s.
        pub fn snapshot(&self, now_ms: u64) -> Option<PdhSnapshot> {
            let mut guard = self.state.lock().ok()?;
            let st = guard.as_mut()?;

            if let Some(cache) = &st.cache {
                if now_ms.saturating_sub(cache.at_ms) < SNAPSHOT_REUSE_MS {
                    return Some(cache.clone());
                }
            }

            // Locale-fallback streams: re-expand on cadence so instance churn
            // (process start/exit) is visible despite the explicit paths.
            for stream in &mut st.streams {
                if let StreamMode::Expanded {
                    handles,
                    last_expand_ms,
                } = &mut stream.mode
                {
                    if now_ms.saturating_sub(*last_expand_ms) >= REEXPAND_MS {
                        for h in handles.drain(..) {
                            // Best effort: a failed remove leaks one stale counter,
                            // which is preferable to aborting the snapshot.
                            // SAFETY: `h` was added to this query and is drained
                            // here, so it is removed exactly once and never reused.
                            let _ = unsafe { PdhRemoveCounter(h) };
                        }
                        *handles = expand_and_add(st.query, stream.wildcard);
                        *last_expand_ms = now_ms;
                    }
                }
            }

            // SAFETY: `st.query` is the open query, used only under the state Mutex.
            let status = unsafe { PdhCollectQueryData(st.query) };
            if status != PDH_OK {
                if status == PDH_QUERY_PERF_DATA_TIMEOUT {
                    // Transient provider miss (§3.2): reuse the stale snapshot if
                    // one exists — NOT a device_lost, NOT an error.
                    return Some(st.cache.clone().unwrap_or_default());
                }
                if status_is_normal_absence(status) {
                    // e.g. PDH_NO_DATA: nothing in the query has data (GPU-less, or
                    // very first collection). An honestly-empty frame.
                    let snap = PdhSnapshot {
                        at_ms: now_ms,
                        ..Default::default()
                    };
                    st.cache = Some(snap.clone());
                    return Some(snap);
                }
                return None;
            }

            let mut snap = PdhSnapshot {
                at_ms: now_ms,
                ..Default::default()
            };
            for (i, stream) in st.streams.iter().enumerate() {
                let out = match i {
                    0 => &mut snap.engine_util,
                    1 => &mut snap.proc_dedicated,
                    2 => &mut snap.proc_shared,
                    3 => &mut snap.adapter_dedicated,
                    _ => &mut snap.adapter_shared,
                };
                let handles: &[PDH_HCOUNTER] = match &stream.mode {
                    StreamMode::Wildcard(h) => std::slice::from_ref(h),
                    StreamMode::Expanded { handles, .. } => handles,
                    StreamMode::Absent => continue,
                };
                for &h in handles {
                    read_formatted_array(h, out);
                }
            }
            st.cache = Some(snap.clone());
            Some(snap)
        }
    }

    /// Add one stream: localization-safe English wildcard first; `NO_OBJECT`/
    /// `NO_COUNTER` is the permanent normal absence; any other failure goes through
    /// the documented non-English-locale fallback chain (expand → add per path).
    fn add_stream(query: PDH_HQUERY, path: &'static str) -> StreamMode {
        let wide = to_wide(path);
        let mut handle = PDH_HCOUNTER::default();
        // SAFETY: `wide` is a NUL-terminated UTF-16 buffer that outlives the call, the
        // query is open, and `handle` is a valid out-param.
        let status = unsafe { PdhAddEnglishCounterW(query, PCWSTR(wide.as_ptr()), 0, &mut handle) };
        if status == PDH_OK {
            return StreamMode::Wildcard(handle);
        }
        if status == PDH_CSTATUS_NO_OBJECT || status == PDH_CSTATUS_NO_COUNTER {
            return StreamMode::Absent;
        }
        // Wildcard-add is only proven on English Windows (§3.2): expand the wildcard
        // into concrete instance paths and add each one.
        let handles = expand_and_add(query, path);
        if handles.is_empty() {
            StreamMode::Absent
        } else {
            StreamMode::Expanded {
                handles,
                last_expand_ms: 0,
            }
        }
    }

    /// `PdhExpandWildCardPathW` two-call pattern → `PdhAddCounterW` per expanded
    /// path. Empty on any failure — absence over error, always.
    fn expand_and_add(query: PDH_HQUERY, path: &str) -> Vec<PDH_HCOUNTER> {
        let wide = to_wide(path);
        let mut len: u32 = 0;
        // SAFETY: size-query call — no output buffer, `wide` is NUL-terminated and
        // alive, `len` is a valid out-param.
        let status = unsafe {
            PdhExpandWildCardPathW(PCWSTR::null(), PCWSTR(wide.as_ptr()), None, &mut len, 0)
        };
        if status != PDH_MORE_DATA || len == 0 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` holds exactly the `len` UTF-16 units the size query asked
        // for, and `len` tells PDH that capacity.
        let status = unsafe {
            PdhExpandWildCardPathW(
                PCWSTR::null(),
                PCWSTR(wide.as_ptr()),
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
                0,
            )
        };
        if status != PDH_OK {
            return Vec::new();
        }
        // MULTI_SZ: NUL-separated strings, double-NUL terminated.
        let mut handles = Vec::new();
        for entry in buf.split(|&c| c == 0) {
            if entry.is_empty() {
                continue;
            }
            let mut entry_z: Vec<u16> = entry.to_vec();
            entry_z.push(0);
            let mut h = PDH_HCOUNTER::default();
            // SAFETY: `entry_z` is NUL-terminated and alive; `h` is a valid out-param.
            let status = unsafe { PdhAddCounterW(query, PCWSTR(entry_z.as_ptr()), 0, &mut h) };
            if status == PDH_OK {
                handles.push(h);
            }
        }
        handles
    }

    /// Read one counter's formatted instance array (two-call buffer pattern,
    /// `PDH_FMT_DOUBLE | PDH_FMT_NOCAP100`) and append the parseable items.
    ///
    /// NOCAP100 is mandatory (§3.2): without it values are silently capped at 100,
    /// which would make summed multi-engine numbers quietly wrong — a trust-thesis
    /// violation, not a crash. Per-item `CStatus` is checked before trusting any
    /// value; an untrusted item is skipped (that item is None this tick), and an
    /// unparseable instance name is skipped (unattributed) — neither aborts the read.
    fn read_formatted_array(counter: PDH_HCOUNTER, out: &mut Vec<(ParsedInstance, f64)>) {
        for_each_item(counter, |name, cstatus, value| {
            if !item_value_is_trustworthy(cstatus) {
                return;
            }
            if let Some(parsed) = parse_instance(name) {
                out.push((parsed, value));
            }
        });
    }

    /// Every item of one counter's formatted array, unjudged: `(instance name, CStatus,
    /// value)`. The value is only meaningful where the status is trustworthy — callers
    /// decide ([`read_formatted_array`] skips, [`capture_items`] records the status).
    fn for_each_item(counter: PDH_HCOUNTER, mut f: impl FnMut(&str, u32, f64)) {
        let fmt = PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100.0);
        let mut buf_bytes: u32 = 0;
        let mut count: u32 = 0;
        // SAFETY: size-query call (no buffer); both out-params are valid.
        let status =
            unsafe { PdhGetFormattedCounterArrayW(counter, fmt, &mut buf_bytes, &mut count, None) };
        if status != PDH_MORE_DATA {
            // Includes the per-counter absence statuses (NO_INSTANCE, first-sample
            // INVALID_DATA, ...) — normal: this stream is simply empty this tick.
            return;
        }
        // u64-backed buffer: PDH_FMT_COUNTERVALUE_ITEM_W contains an f64 union and
        // needs 8-byte alignment, which Vec<u8> does not guarantee.
        let mut buf = vec![0u64; (buf_bytes as usize).div_ceil(8)];
        let items_ptr = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
        // SAFETY: `buf` is 8-byte aligned and at least `buf_bytes` long (rounded up),
        // the size PDH asked for; `buf_bytes` passes that capacity back in.
        let status = unsafe {
            PdhGetFormattedCounterArrayW(counter, fmt, &mut buf_bytes, &mut count, Some(items_ptr))
        };
        if status != PDH_OK {
            return;
        }
        // SAFETY: on PDH_OK, PDH wrote `count` initialized items at the start of
        // `buf`, which is aligned for the item type and still alive here.
        let items = unsafe { std::slice::from_raw_parts(items_ptr, count as usize) };
        for item in items {
            // SAFETY: `szName` points into `buf` (PDH packs the strings after the
            // items) and is NUL-terminated; `buf` outlives this loop.
            let name = match unsafe { item.szName.to_string() } {
                Ok(n) => n,
                Err(_) => continue,
            };
            // SAFETY: PDH_FMT_DOUBLE was requested, so the union's doubleValue arm is
            // the one PDH populated (read for an untrusted status too; the caller
            // judges the status before using the value).
            let value = unsafe { item.FmtValue.Anonymous.doubleValue };
            f(&name, item.FmtValue.CStatus, value);
        }
    }

    /// `doctor --capture`: one collection of the five GPU counter streams on a PRIVATE
    /// query (the shared one and its cache are untouched), every item recorded raw —
    /// instance names the parser would refuse and untrusted statuses included, because
    /// those are exactly what a fixture from an unfamiliar driver must show. Rate
    /// counters need two collections, `interval` apart. Empty when PDH cannot open.
    pub fn capture_items(interval: std::time::Duration) -> Vec<RawPdhItem> {
        let mut query = PDH_HQUERY::default();
        // SAFETY: a null PCWSTR is the documented "live data" source, and `query` is a
        // valid, writable out-param for the call's duration.
        if unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) } != PDH_OK {
            return Vec::new();
        }
        let streams: Vec<StreamMode> = STREAM_PATHS
            .iter()
            .map(|path| add_stream(query, path))
            .collect();
        // SAFETY: `query` is open and owned by this function.
        let _ = unsafe { PdhCollectQueryData(query) };
        std::thread::sleep(interval);
        let mut out = Vec::new();
        // SAFETY: as above.
        if unsafe { PdhCollectQueryData(query) } == PDH_OK {
            for (stream, mode) in streams.iter().enumerate() {
                let handles: &[PDH_HCOUNTER] = match mode {
                    StreamMode::Wildcard(h) => std::slice::from_ref(h),
                    StreamMode::Expanded { handles, .. } => handles,
                    StreamMode::Absent => continue,
                };
                for &h in handles {
                    for_each_item(h, |name, cstatus, value| {
                        out.push(RawPdhItem {
                            stream,
                            instance: name.to_string(),
                            cstatus,
                            value,
                        })
                    });
                }
            }
        }
        // SAFETY: closes the query opened above exactly once (its counters with it).
        let _ = unsafe { PdhCloseQuery(query) };
        out
    }
}
