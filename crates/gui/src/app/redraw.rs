//! The redraw budget: how often the window redraws, and how much of it, on iced's CPU
//! renderer (tiny-skia) — see docs/performance.md "The CPU renderer, made cheap".

use super::*;

/// The CPU renderer's shortest and longest hold for busy live frames (`cpu_hold_ms`).
pub const CPU_HOLD_MIN_MS: u64 = 2_000;
pub const CPU_HOLD_MAX_MS: u64 = 5_000;
/// A hardware-rendered window this many physical megapixels or more batches busy live
/// frames too (`busy_hold_ms`), for this long at the least and the most.
pub const GPU_HOLD_FROM_MPX: f64 = 4.0;
pub const GPU_HOLD_MIN_MS: u64 = 4_000;
pub const GPU_HOLD_MAX_MS: u64 = 5_000;

impl App {
    /// The window's style: the theme's, with the background nudged by a sub-pixel amount
    /// on every live delivery ([`crate::renderer::full_redraw_background`]). iced's CPU
    /// renderer repaints only what changed between two frames, and that partial path is
    /// both slower (measured 66 vs 24 ms at 1440×940, 257 vs 62 ms at ×2, with ~⅔ of
    /// the window changed per live frame — `checklist2_tests::bench_cpu_render`) and
    /// lossy at the damage edges (iced_tiny_skia 0.14.1 draws a quad that lies inside a
    /// damage rectangle without its clip mask, so its antialiased edge lands on pixels
    /// the partial redraw never cleared). A changed background makes it redraw the whole
    /// window instead; between live frames (hover, a click) the partial path still runs.
    /// The nudge rounds to the same 8-bit color; wgpu always redraws the whole window,
    /// so it is unaffected.
    pub fn window_style(&self, theme: &iced::Theme) -> iced::theme::Style {
        let mut s = iced::theme::Base::base(theme);
        s.background_color =
            crate::renderer::full_redraw_background(s.background_color, self.repaint_epoch);
        s
    }

    /// The window's size in physical megapixels: `win_w`/`win_h` already carry the
    /// interface scale (`Message::Resized`), so only the OS factor is applied.
    pub fn physical_mpx(&self) -> f64 {
        let os = f64::from(self.display.os_scale.unwrap_or(1.0));
        f64::from(self.win_w) * f64::from(self.win_h) * os * os / 1e6
    }

    /// How long the live feed's pacer may hold BUSY frames on Live: on the CPU renderer
    /// every redraw rasterizes the window on the CPU, so the window redraws at most
    /// every 2 s up to ~2 Mpx and proportionally longer above, capped at 5 s at 4K
    /// (2880×1880 physical: a whole redraw measured ~62 ms, i.e. ~1.2% of a core at one
    /// per 5 s). `0` on a hardware renderer (see [`Self::busy_hold_ms`]).
    pub fn cpu_hold_ms(&self) -> u64 {
        if !self.cpu_render {
            return 0;
        }
        ((self.physical_mpx() * 1000.0) as u64).clamp(CPU_HOLD_MIN_MS, CPU_HOLD_MAX_MS)
    }

    /// The busy-frame hold the pacer gets: the CPU renderer's ([`Self::cpu_hold_ms`]),
    /// or — on a hardware renderer — 4–5 s for a 4K-class window (at least
    /// [`GPU_HOLD_FROM_MPX`]). Presenting a 3840×2160 surface every second measured 3.8%
    /// of a core over the busy mock under Xvfb (1.6% at 1920×1080 with the same layout,
    /// so the extra is per pixel, not per widget: each redraw writes the whole 33 MB
    /// frame to the X server — strace counted one ~33 MB write burst per redraw). The
    /// view and layout are ~1.4 ms of it (`bench_cpu_render`); the rest is drawing and
    /// presenting the pixels, so the only lever is how often. Held 2 s at 2880×1880 it
    /// still cost 1.40–1.67%, and 4 s at 3840×2160 1.22–1.50% (docs/performance.md), so
    /// a 4K-class window now redraws at most every 4 s up to ~4.5 Mpx and every 5 s
    /// above — the CPU renderer's cap. Smaller windows redraw every frame.
    pub fn busy_hold_ms(&self) -> u64 {
        if self.cpu_render {
            return self.cpu_hold_ms();
        }
        let mpx = self.physical_mpx();
        if mpx < GPU_HOLD_FROM_MPX {
            return 0;
        }
        // Whole seconds (the caption names them): 5 s at 3840×2160 and 2880×1880.
        ((mpx.round() as u64) * 1000).clamp(GPU_HOLD_MIN_MS, GPU_HOLD_MAX_MS)
    }

    /// The interval the STALE check judges the feed against: the collector's, or long
    /// enough that a frame held by the pacer for its longest hold is never called stale.
    pub fn stale_interval_ms(&self) -> u64 {
        match self.busy_hold_ms() {
            0 => self.interval_ms(),
            hold => self
                .interval_ms()
                .max((hold + crate::pace::TICK_MS + 1_000).div_ceil(3)),
        }
    }
}
