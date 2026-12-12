//! Which renderer the window uses. iced prefers wgpu and takes whatever adapter wgpu
//! offers — on a machine with no usable GPU driver that is a SOFTWARE rasterizer
//! (Mesa llvmpipe/lavapipe, SwiftShader, Windows WARP), and wgpu on a software adapter
//! cost 5× what iced's own CPU renderer (tiny-skia) does for the same window: measured
//! here at 1440×900 on `--mock`, 19.6% of a core vs 4.0% (docs/performance.md). So when
//! every adapter wgpu can see is a CPU one, the window asks iced for tiny-skia instead.
//! An explicit `ICED_BACKEND` always wins; a hardware adapter keeps wgpu.

use iced::Color;
use wgpu::DeviceType;

/// The window background for the `n`th live delivery (`App::window_style`): `base`,
/// nudged by an amount far below one 8-bit step, alternating between two values on odd
/// and even `n`.
///
/// WHY: iced 0.14's tiny-skia compositor redraws only the regions it computes as
/// damaged between frames (`iced_tiny_skia::window::compositor::present`). That partial
/// path is lossy — a quad's drop shadow is blended with no clip mask, and antialiased
/// edges land on pixels it never cleared, so within seconds of live updates the `?`
/// list, the About box and the young-history banner carried dark bands and holes (the
/// same build on wgpu stayed clean) — and with most of the window changing per live
/// frame it is also SLOWER than a whole redraw (`checklist2_tests::bench_cpu_render`).
/// The compositor falls back to a FULL redraw whenever the background color differs
/// from the previous frame's, so alternating it by a sub-pixel amount on every live
/// delivery makes each live frame a full, correct one; hover-only redraws keep the
/// cheap partial path. Both values round (and truncate) to the same 8-bit color, so
/// nothing visible changes. wgpu redraws everything every frame anyway.
pub fn full_redraw_background(base: Color, n: u64) -> Color {
    // The channel with the most headroom below 1.0 takes the nudge: +0.1 and +0.2 of
    // an 8-bit step above its exact level stay inside that step whether the rasterizer
    // rounds or truncates.
    let q = |c: f32| (c.clamp(0.0, 1.0) * 255.0).round();
    let (r, g, b) = (q(base.r), q(base.g), q(base.b));
    let step = if n.is_multiple_of(2) { 0.1 } else { 0.2 };
    let nudge = |level: f32| (level + step) / 255.0;
    let mut c = base;
    if r <= g && r <= b && r < 255.0 {
        c.r = nudge(r);
    } else if g <= b && g < 255.0 {
        c.g = nudge(g);
    } else if b < 255.0 {
        c.b = nudge(b);
    } else {
        // Pure white: the only nudge left is just under 1.0 (rounds to 255).
        c.r = if n.is_multiple_of(2) {
            1.0
        } else {
            1.0 - 0.3 / 255.0
        };
    }
    c
}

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

    /// Checklist cycle 2: consecutive style evaluations (one per update) must yield
    /// DIFFERENT background colors — that difference is what makes iced's tiny-skia
    /// compositor redraw the whole frame instead of a damage region that left overlays
    /// corrupt — while every one of them is the same 8-bit color on screen, rounded or
    /// truncated. Over many frames, for both themes and the extremes.
    #[test]
    fn every_updated_frame_redraws_fully_and_looks_the_same() {
        let to8 =
            |c: Color| [c.r, c.g, c.b].map(|v| ((v * 255.0).round() as u8, (v * 255.0) as u8));
        let themes = [
            crate::theme::Pal::for_dark(true).bg,
            crate::theme::Pal::for_dark(false).bg,
            Color::BLACK,
            Color::WHITE,
            Color::from_rgb8(255, 255, 0),
            Color::from_rgb(0.5, 0.5, 0.5),
        ];
        for base in themes {
            let mut prev: Option<Color> = None;
            for n in 0..1000u64 {
                let c = full_redraw_background(base, n);
                if let Some(p) = prev {
                    assert_ne!(p, c, "{base:?}: frame {n} would be a damage-only redraw");
                }
                let [r, g, b] = to8(c);
                let want = to8(full_redraw_background(base, 0));
                assert_eq!(
                    [r.0, g.0, b.0],
                    [want[0].0, want[1].0, want[2].0],
                    "{base:?}"
                );
                if base != Color::WHITE {
                    assert_eq!([r, g, b], want, "{base:?}: truncation too");
                }
                let q = |v: f32| (v * 255.0).round() as u8;
                assert_eq!(
                    [r.0, g.0, b.0],
                    [q(base.r), q(base.g), q(base.b)],
                    "{base:?}"
                );
                prev = Some(c);
            }
        }
    }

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
