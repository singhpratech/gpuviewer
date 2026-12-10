//! Which renderer the window uses. iced prefers wgpu and takes whatever adapter wgpu
//! offers — on a machine with no usable GPU driver that is a SOFTWARE rasterizer
//! (Mesa llvmpipe/lavapipe, SwiftShader, Windows WARP), and wgpu on a software adapter
//! cost 5× what iced's own CPU renderer (tiny-skia) does for the same window: measured
//! here at 1440×900 on `--mock`, 19.6% of a core vs 4.0% (docs/performance.md). So when
//! every adapter wgpu can see is a CPU one, the window asks iced for tiny-skia instead.
//! An explicit `ICED_BACKEND` always wins; a hardware adapter keeps wgpu.

use wgpu::DeviceType;

/// The renderer to request (`Some("tiny-skia")`) given the adapter types wgpu found, or
/// `None` to keep iced's default. No adapter at all also means tiny-skia: wgpu would fail
/// and iced fall back to it anyway, after a slower failed attempt.
pub fn pick(adapters: &[DeviceType]) -> Option<&'static str> {
    adapters
        .iter()
        .all(|t| *t == DeviceType::Cpu)
        .then_some("tiny-skia")
}

/// Set `ICED_BACKEND=tiny-skia` for this process when wgpu sees only software adapters
/// and the user chose no backend. Called first thing in `main`, before any thread exists
/// (setting the environment is not thread-safe). Returns what it decided, for the log.
pub fn choose() -> Option<&'static str> {
    if std::env::var_os("ICED_BACKEND").is_some_and(|v| !v.is_empty()) {
        return None;
    }
    let backends = wgpu::Backends::from_env().unwrap_or(wgpu::Backends::all());
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    let types: Vec<DeviceType> = instance
        .enumerate_adapters(backends)
        .iter()
        .map(|a| a.get_info().device_type)
        .collect();
    drop(instance);
    let pick = pick(&types)?;
    std::env::set_var("ICED_BACKEND", pick);
    Some(pick)
}

/// Whether the window will draw with tiny-skia, given `ICED_BACKEND` as [`choose`] left
/// it. iced (`iced_renderer` 0.14 `fallback.rs`) walks the comma list in order: a
/// `tiny-skia`/`tiny_skia` entry is tiny-skia, a `wgpu` entry is wgpu, anything else is
/// skipped; no entry at all means wgpu. The one case this cannot know is wgpu failing
/// to start although a hardware adapter was listed (iced then falls back to tiny-skia
/// on its own) — that reads as wgpu here.
pub fn draws_with_tiny_skia(iced_backend: Option<&str>) -> bool {
    iced_backend
        .unwrap_or_default()
        .split(',')
        .find_map(|c| match c {
            "tiny-skia" | "tiny_skia" => Some(true),
            "wgpu" => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checklist 7.2/7.4: the shadow switch must follow the renderer the window really
    /// gets — the one [`choose`] sets on a software-only machine and an explicit choice.
    #[test]
    fn the_tiny_skia_window_is_recognised() {
        assert!(draws_with_tiny_skia(pick(&[DeviceType::Cpu])));
        assert!(draws_with_tiny_skia(Some("tiny_skia")));
        assert!(draws_with_tiny_skia(Some("bogus,,tiny-skia,wgpu")));
        assert!(!draws_with_tiny_skia(None));
        assert!(!draws_with_tiny_skia(Some("")));
        assert!(!draws_with_tiny_skia(Some("wgpu")));
        assert!(!draws_with_tiny_skia(Some("wgpu,tiny-skia")));
        assert!(!draws_with_tiny_skia(pick(&[DeviceType::DiscreteGpu])));
    }

    #[test]
    fn only_software_adapters_switch_to_the_cpu_renderer() {
        assert_eq!(pick(&[DeviceType::Cpu]), Some("tiny-skia"));
        assert_eq!(pick(&[DeviceType::Cpu, DeviceType::Cpu]), Some("tiny-skia"));
        assert_eq!(pick(&[]), Some("tiny-skia"));
        for hw in [
            DeviceType::DiscreteGpu,
            DeviceType::IntegratedGpu,
            DeviceType::VirtualGpu,
            DeviceType::Other,
        ] {
            assert_eq!(pick(&[DeviceType::Cpu, hw]), None, "{hw:?} keeps wgpu");
        }
    }
}
