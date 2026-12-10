use std::ffi::c_void;
use std::time::Instant;

use core_foundation::base::{kCFAllocatorDefault, CFRelease, CFTypeRef, TCFType};
use core_foundation::dictionary::{
    CFDictionaryCreateMutableCopy, CFDictionaryGetTypeID, CFDictionaryRef, CFMutableDictionaryRef,
};
use core_foundation::string::{CFString, CFStringRef};
use dlopen2::wrapper::{Container, WrapperApi};

use super::cf;
use super::parse::{self, ChannelDesc, EnergyReading, TierCReading};

/// On modern macOS the dylib usually has no file on disk (dyld shared cache): dlopen
/// — not a filesystem check — is the only honest presence test.
const LIB_PATH: &str = "/usr/lib/libIOReport.dylib";
/// GPUPH carries OFF + a handful of P-states; anything past this is garbage.
const MAX_STATES: i32 = 256;

/// Opaque `IOReportSubscriptionRef`.
type Subscription = *const c_void;

/// Prototypes per macmon `sources.rs` (MIT). Every field optional: dlopen2 maps a
/// missing symbol to `None` instead of failing the load.
#[derive(WrapperApi)]
struct Api {
    #[dlopen2_name = "IOReportCopyAllChannels"]
    copy_all_channels: Option<unsafe extern "C" fn(a: u64, b: u64) -> CFDictionaryRef>,
    #[dlopen2_name = "IOReportCopyChannelsInGroup"]
    copy_channels_in_group: Option<
        unsafe extern "C" fn(
            group: CFStringRef,
            subgroup: CFStringRef,
            a: u64,
            b: u64,
            c: u64,
        ) -> CFDictionaryRef,
    >,
    #[dlopen2_name = "IOReportMergeChannels"]
    merge_channels:
        Option<unsafe extern "C" fn(into: CFDictionaryRef, from: CFDictionaryRef, nil: CFTypeRef)>,
    #[dlopen2_name = "IOReportCreateSubscription"]
    create_subscription: Option<
        unsafe extern "C" fn(
            a: *const c_void,
            desired: CFMutableDictionaryRef,
            subscribed: *mut CFMutableDictionaryRef,
            channel_id: u64,
            b: CFTypeRef,
        ) -> Subscription,
    >,
    #[dlopen2_name = "IOReportCreateSamples"]
    create_samples: Option<
        unsafe extern "C" fn(
            sub: Subscription,
            channels: CFMutableDictionaryRef,
            a: CFTypeRef,
        ) -> CFDictionaryRef,
    >,
    #[dlopen2_name = "IOReportCreateSamplesDelta"]
    create_samples_delta: Option<
        unsafe extern "C" fn(
            prev: CFDictionaryRef,
            cur: CFDictionaryRef,
            a: CFTypeRef,
        ) -> CFDictionaryRef,
    >,
    #[dlopen2_name = "IOReportChannelGetGroup"]
    channel_get_group: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
    #[dlopen2_name = "IOReportChannelGetSubGroup"]
    channel_get_sub_group: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
    #[dlopen2_name = "IOReportChannelGetChannelName"]
    channel_get_channel_name: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
    #[dlopen2_name = "IOReportChannelGetUnitLabel"]
    channel_get_unit_label: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> CFStringRef>,
    #[dlopen2_name = "IOReportStateGetCount"]
    state_get_count: Option<unsafe extern "C" fn(ch: CFDictionaryRef) -> i32>,
    #[dlopen2_name = "IOReportStateGetNameForIndex"]
    state_get_name_for_index:
        Option<unsafe extern "C" fn(ch: CFDictionaryRef, index: i32) -> CFStringRef>,
    #[dlopen2_name = "IOReportStateGetResidency"]
    state_get_residency: Option<unsafe extern "C" fn(ch: CFDictionaryRef, index: i32) -> i64>,
    #[dlopen2_name = "IOReportSimpleGetIntegerValue"]
    simple_get_integer_value: Option<unsafe extern "C" fn(ch: CFDictionaryRef, index: i32) -> i64>,
}

/// Every IOReport channel this Mac enumerates — `doctor --capture`'s `channel|`
/// inventory, the same list `examples/macos_probe.rs` prints. `None` when the dylib or
/// the enumeration call is missing (the capture then records that absence).
pub(super) fn all_channels() -> Option<Vec<ChannelDesc>> {
    // SAFETY: loading a system dylib; every symbol is Option-typed.
    let api: Container<Api> = unsafe { Container::load(LIB_PATH) }.ok()?;
    // SAFETY: plain value arguments; the result is NULL or owned (Copy rule).
    let all = unsafe { api.copy_all_channels(0, 0) }?;
    if all.is_null() {
        return None;
    }
    // SAFETY: `all` is a live owned dictionary; every descriptor is copied out into
    // owned Strings before `all` is released below.
    let descs = unsafe { channel_items(&api, all) }
        .into_iter()
        .map(|(d, _)| d)
        .collect();
    // SAFETY: owned (Copy rule) and released exactly once, after its last use.
    unsafe { CFRelease(all.cast()) };
    Some(descs)
}

/// A live IOReport subscription to the GPU energy + GPUPH channels.
pub(super) struct Sampler {
    api: Container<Api>,
    /// Desired-channels dict (owned; released on drop, as macmon does).
    chan: CFMutableDictionaryRef,
    /// The subscription (owned; released on drop, as macmon does).
    sub: Subscription,
    /// Previous tick's raw sample (owned) and when it was taken.
    prev: Option<(CFDictionaryRef, Instant)>,
    /// Decoded `voltage-states9` table; empty = no clock, util still computed.
    dvfs_mhz: Vec<u32>,
}

// SAFETY: the raw pointers are CF objects owned exclusively by this struct and only
// touched through `&mut self` (one thread at a time). CF retain/release is
// thread-safe, and IOReport carries no thread affinity in any known consumer
// (macmon samples from whatever thread calls it). Required because the collector
// moves backends onto its tick thread (`GpuBackend: Send`).
unsafe impl Send for Sampler {}

impl Drop for Sampler {
    fn drop(&mut self) {
        // SAFETY: each pointer is owned (Create/Copy rule) and released exactly once.
        unsafe {
            if let Some((p, _)) = self.prev.take() {
                CFRelease(p.cast());
            }
            if !self.sub.is_null() {
                CFRelease(self.sub);
            }
            if !self.chan.is_null() {
                CFRelease(self.chan as CFTypeRef);
            }
        }
    }
}

impl Sampler {
    /// Open the dylib, subscribe to the GPU channels, and keep the subscription.
    /// `None` (Tier C off, no per-tick cost) when the dylib, a sampling symbol, or
    /// every GPU channel is missing — the paravirt CI guest's verified situation.
    pub(super) fn open(dvfs_mhz: Vec<u32>) -> Option<Self> {
        // SAFETY: loading a system dylib; every symbol is Option-typed.
        let api: Container<Api> = unsafe { Container::load(LIB_PATH) }.ok()?;
        let can_sample = api.has_create_subscription()
            && api.has_create_samples()
            && api.has_create_samples_delta()
            && api.has_channel_get_group()
            && api.has_channel_get_sub_group()
            && api.has_channel_get_channel_name();
        if !can_sample {
            return None;
        }
        // SAFETY: documented-by-prior-art sequence; all results NULL-checked.
        unsafe {
            let chan = desired_channels(&api)?;
            let any_gpu = channel_items(&api, chan as CFDictionaryRef)
                .iter()
                .any(|(d, _)| {
                    parse::is_gpu_energy_channel(d) || parse::is_gpu_perf_states_channel(d)
                });
            if !any_gpu {
                CFRelease(chan as CFTypeRef);
                return None;
            }
            // The subscribed-channels out-param is deliberately leaked once per
            // backend lifetime: its ownership is undocumented, and an over-release
            // would crash the collector for a few hundred bytes.
            let mut subscribed: CFMutableDictionaryRef = std::ptr::null_mut();
            let sub = api
                .create_subscription(std::ptr::null(), chan, &mut subscribed, 0, std::ptr::null())
                .unwrap_or(std::ptr::null());
            if sub.is_null() {
                CFRelease(chan as CFTypeRef);
                return None;
            }
            Some(Self {
                api,
                chan,
                sub,
                prev: None,
                dvfs_mhz,
            })
        }
    }

    /// Highest DVFS clock — `StaticInfo::max_sm_clock_mhz`.
    pub(super) fn max_clock_mhz(&self) -> Option<u32> {
        self.dvfs_mhz.iter().copied().max()
    }

    /// One interval reading: delta between the previous tick's sample and now.
    /// `None` on the first call (no interval yet) and whenever a sample fails — the
    /// next tick starts a fresh interval rather than spanning the failure.
    pub(super) fn sample(&mut self) -> Option<TierCReading> {
        let now = Instant::now();
        // SAFETY: live subscription + channels; result NULL-checked and owned.
        let cur = unsafe {
            self.api
                .create_samples(self.sub, self.chan, std::ptr::null())
                .filter(|p| !p.is_null())
        };
        let Some(cur) = cur else {
            if let Some((p, _)) = self.prev.take() {
                // SAFETY: owned sample released once.
                unsafe { CFRelease(p.cast()) };
            }
            return None;
        };
        let (prev, t0) = self.prev.replace((cur, now))?;
        let dt_ms = u64::try_from(now.duration_since(t0).as_millis()).unwrap_or(u64::MAX);
        // SAFETY: both samples live; delta is owned and released below; `prev` is
        // released exactly once here (it was swapped out of `self.prev`).
        unsafe {
            let delta = self
                .api
                .create_samples_delta(prev, cur, std::ptr::null())
                .filter(|p| !p.is_null());
            CFRelease(prev.cast());
            let delta = delta?;
            let reading = self.read_delta(delta, dt_ms);
            CFRelease(delta.cast());
            Some(reading)
        }
    }

    /// Extract raw energy/residency data from a delta sample and hand it to the pure
    /// maths ([`parse::tier_c_reading`]).
    ///
    /// # Safety
    /// `delta` is a live IOReport sample-delta dictionary.
    unsafe fn read_delta(&self, delta: CFDictionaryRef, dt_ms: u64) -> TierCReading {
        let api = &self.api;
        let mut energy: Option<Vec<EnergyReading>> = Some(Vec::new());
        let mut gpuph: Option<Vec<Vec<(String, i64)>>> = Some(Vec::new());
        // SAFETY: `delta` is a live dictionary (caller contract).
        for (desc, item) in unsafe { channel_items(api, delta) } {
            if parse::is_gpu_energy_channel(&desc) {
                // A die whose value cannot be read poisons the sum (all-or-nothing).
                // SAFETY: `item` is a live channel dict borrowed from `delta`; index 0 is
                // the simple-format value slot (macmon's call).
                let v = unsafe { api.simple_get_integer_value(item, 0) };
                match (energy.as_mut(), v) {
                    (Some(e), Some(d)) => e.push(EnergyReading {
                        unit: desc.unit,
                        delta: d,
                    }),
                    _ => energy = None,
                }
            } else if parse::is_gpu_perf_states_channel(&desc) {
                // SAFETY: `item` is a live channel dict borrowed from `delta`.
                match (gpuph.as_mut(), unsafe { residencies(api, item) }) {
                    (Some(g), Some(r)) => g.push(r),
                    _ => gpuph = None,
                }
            }
        }
        parse::tier_c_reading(
            energy.as_deref().unwrap_or(&[]),
            gpuph.as_deref().unwrap_or(&[]),
            &self.dvfs_mhz,
            dt_ms,
        )
    }
}

/// One channel's state residencies; `None` when a state symbol is missing or the
/// count is implausible.
///
/// # Safety
/// `item` is a live IOReport state-format channel dictionary.
unsafe fn residencies(api: &Api, item: CFDictionaryRef) -> Option<Vec<(String, i64)>> {
    // SAFETY: `item` is a live channel dict (caller contract); the call only reads it.
    let n = unsafe { api.state_get_count(item) }?;
    if !(0..=MAX_STATES).contains(&n) {
        return None;
    }
    (0..n)
        .map(|i| {
            // SAFETY: `item` is live and `0 <= i < n` = its own state count; the name is
            // returned under the Get rule (borrowed), which `cf::string` expects.
            let name = unsafe { cf::string(api.state_get_name_for_index(item, i)?) };
            // SAFETY: as above — a live channel and an in-range state index.
            Some((name, unsafe { api.state_get_residency(item, i) }?))
        })
        .collect()
}

/// The `IOReportChannels` entries of a channels/sample dict, each with its
/// descriptor. Unit is read only when the symbol exists (empty otherwise, which the
/// energy-unit decoder refuses — no power rather than a guessed unit).
///
/// # Safety
/// `dict` is NULL or a live CF object; the returned channel pointers are borrowed from
/// it and valid only while it is.
unsafe fn channel_items(api: &Api, dict: CFDictionaryRef) -> Vec<(ChannelDesc, CFDictionaryRef)> {
    // SAFETY: `dict` is NULL or live (caller contract); both helpers type-check first.
    let items = unsafe { cf::array_items(cf::dict_get(dict, "IOReportChannels")) };
    items
        .into_iter()
        // SAFETY: each `p` is a live element borrowed from `dict`'s channel array.
        .filter(|p| unsafe { cf::is_type(*p, CFDictionaryGetTypeID()) })
        .map(|p| {
            let item = p as CFDictionaryRef;
            // SAFETY: the getters return Get-rule strings (or NULL) that `cf::string`
            // type-checks before reading.
            let get =
                |f: Option<CFStringRef>| f.map(|s| unsafe { cf::string(s) }).unwrap_or_default();
            // SAFETY: `item` is a live channel dictionary (checked above); each of the
            // four getters only reads it.
            let desc = unsafe {
                ChannelDesc {
                    group: get(api.channel_get_group(item)),
                    subgroup: get(api.channel_get_sub_group(item)),
                    channel: get(api.channel_get_channel_name(item)),
                    unit: get(api.channel_get_unit_label(item)).trim().to_string(),
                }
            };
            (desc, item)
        })
        .collect()
}

/// The channels to subscribe to, as an owned mutable dict. Group-scoped copies
/// (macmon's approach) keep every per-tick sample small: `Energy Model` (all of it —
/// the GPU channel is then picked by name) and `GPU Stats`/`GPU Performance States`.
/// Fallback when `IOReportCopyChannelsInGroup` is absent: every channel (correct,
/// just costlier per sample).
///
/// # Safety
/// `api` was loaded from the real libIOReport (the prototypes match macmon's).
unsafe fn desired_channels(api: &Api) -> Option<CFMutableDictionaryRef> {
    let mut got: Vec<CFDictionaryRef> = Vec::new();
    // Keep a group only if it really holds channels: a group the machine lacks (the
    // paravirt guest has no GPU Stats) may come back NULL, as a non-dict, or as a
    // dict without an `IOReportChannels` array — and merging such a dict is
    // behavior no prior art exercises. Anything else is released here.
    let mut keep = |d: CFDictionaryRef| {
        // SAFETY: `d` is NULL or an owned (Copy rule) CF object just returned by
        // IOReport; the helpers type-check before reading.
        let has_channels = unsafe {
            cf::is_type(d.cast(), CFDictionaryGetTypeID())
                && !cf::array_items(cf::dict_get(d, "IOReportChannels")).is_empty()
        };
        if has_channels {
            got.push(d);
        } else if !d.is_null() {
            // SAFETY: owned (Copy rule) and not kept: released exactly once.
            unsafe { CFRelease(d.cast()) };
        }
    };
    if api.has_copy_channels_in_group() {
        for (group, subgroup) in [
            ("Energy Model", None),
            ("GPU Stats", Some("GPU Performance States")),
        ] {
            let g = CFString::new(group);
            let sg = subgroup.map(CFString::new);
            let sg_ref = sg
                .as_ref()
                .map_or(std::ptr::null(), |s| s.as_concrete_TypeRef());
            // SAFETY: `g`/`sg_ref` are live CFStrings (or NULL for "every subgroup") for
            // the call; the result is owned (Copy rule) and handed to `keep`.
            let d = unsafe { api.copy_channels_in_group(g.as_concrete_TypeRef(), sg_ref, 0, 0, 0) };
            keep(d.unwrap_or(std::ptr::null()));
        }
    } else {
        // SAFETY: plain value arguments; the result is owned (Copy rule).
        let all = unsafe { api.copy_all_channels(0, 0) };
        if let Some(d) = all {
            keep(d);
        }
    }
    let (&first, rest) = got.split_first()?;
    if api.has_merge_channels() {
        for &r in rest {
            // SAFETY: `first` and `r` are live owned channel dicts; merge copies `r`'s
            // channels into `first` (the nil third argument is macmon's call).
            unsafe { api.merge_channels(first, r, std::ptr::null()) };
        }
    }
    // Without IOReportMergeChannels only the first non-empty group is subscribed
    // (normally Energy Model → power); GPUPH then reads as absent → util falls to
    // Tier B, clock None.
    // SAFETY: `first` is a live dictionary; the copy is owned by the caller.
    let m = unsafe { CFDictionaryCreateMutableCopy(kCFAllocatorDefault, 0, first) };
    for d in got {
        // SAFETY: every kept dict is owned (Copy rule) and released exactly once here.
        unsafe { CFRelease(d.cast()) };
    }
    (!m.is_null()).then_some(m)
}
