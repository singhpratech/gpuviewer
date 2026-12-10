use objc2::runtime::NSObjectProtocol;
use objc2::sel;
use objc2_metal::MTLDevice as _;

pub(super) struct MetalInfo {
    pub name: Option<String>,
    pub has_unified_memory: Option<bool>,
    pub working_set_bytes: Option<u64>,
}

/// Probe the default Metal device. Every selector is verified with
/// `respondsToSelector:` before it is called: on GitHub's paravirt runners a missing
/// selector raises `NSInvalidArgumentException` instead of returning an error
/// (Godot #101773), and `MTLDevice` methods must not be assumed total — an
/// unanswered selector is a `None` field, never a crash (design §4.3).
///
/// WHY guards instead of objc2's `exception`-feature `catch`: that feature pulls
/// `objc2-exception-helper`, which compiles an Objective-C shim at build time —
/// rejected under the all-Rust dependency rule, and its host-cc build breaks the
/// Linux-host `cargo check --target aarch64-apple-darwin` gate (decision recorded in
/// crates/core/Cargo.toml and the design-doc addendum). `respondsToSelector:` guards
/// the exact documented hazard (missing selectors) in pure Rust.
pub(super) fn probe() -> Option<MetalInfo> {
    let dev = objc2_metal::MTLCreateSystemDefaultDevice()?;
    let name = dev
        .respondsToSelector(sel!(name))
        .then(|| dev.name().to_string());
    let has_unified_memory = dev
        .respondsToSelector(sel!(hasUnifiedMemory))
        .then(|| dev.hasUnifiedMemory());
    // A zero working-set budget is not a budget — absence, not a 0-byte GPU.
    let working_set_bytes = dev
        .respondsToSelector(sel!(recommendedMaxWorkingSetSize))
        .then(|| dev.recommendedMaxWorkingSetSize())
        .filter(|&b| b > 0);
    Some(MetalInfo {
        name,
        has_unified_memory,
        working_set_bytes,
    })
}
