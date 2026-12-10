//! The redraw budget: how often the window redraws, and how much of it, on iced's CPU
//! renderer (tiny-skia) — see docs/performance.md "The CPU renderer, made cheap".

use super::*;

/// The CPU renderer's shortest and longest hold for busy live frames (`cpu_hold_ms`).
pub const CPU_HOLD_MIN_MS: u64 = 2_000;
pub const CPU_HOLD_MAX_MS: u64 = 5_000;

impl App {
    /// The window's style: the theme's, with the background nudged by one 8-bit step on
    /// every other live delivery. iced's CPU renderer repaints only what changed between
    /// two frames, and that partial path is both slower (measured 66 vs 24 ms at
    /// 1440×940, 257 vs 62 ms at ×2, with ~⅔ of the window changed per live frame —
    /// `checklist2_tests::bench_cpu_render`) and lossy at the damage edges
    /// (iced_tiny_skia 0.14.1 draws a quad that lies inside a damage rectangle without
    /// its clip mask, so its antialiased edge lands on pixels the partial redraw never
    /// cleared). A changed background makes it redraw the whole window instead; between
    /// live frames (hover, a click) the partial path still runs. One step of one channel
    /// is not visible; wgpu always redraws the whole window, so it is unaffected.
    pub fn window_style(&self, theme: &iced::Theme) -> iced::theme::Style {
        let mut s = iced::theme::Base::base(theme);
        if self.repaint_epoch % 2 == 1 {
            let step = 1.0 / 255.0;
            let b = s.background_color.b;
            s.background_color.b = if b + step <= 1.0 { b + step } else { b - step };
        }
        s
    }

    /// How long the live feed's pacer may hold BUSY frames on Live: on the CPU renderer
    /// every redraw rasterizes the window on the CPU, so the window redraws at most
    /// every 2 s up to ~2 Mpx and proportionally longer above, capped at 5 s at 4K
    /// (2880×1880 physical: a whole redraw measured ~62 ms, i.e. ~1.2% of a core at one
    /// per 5 s). `0` on a hardware renderer: busy frames go at once.
    pub fn cpu_hold_ms(&self) -> u64 {
        if !self.cpu_render {
            return 0;
        }
        let os = f64::from(self.display.os_scale.unwrap_or(1.0));
        let mpx = f64::from(self.win_w) * f64::from(self.win_h) * os * os / 1e6;
        ((mpx * 1000.0) as u64).clamp(CPU_HOLD_MIN_MS, CPU_HOLD_MAX_MS)
    }

    /// The interval the STALE check judges the feed against: the collector's, or long
    /// enough that a frame held by the pacer for its longest hold is never called stale.
    pub fn stale_interval_ms(&self) -> u64 {
        match self.cpu_hold_ms() {
            0 => self.interval_ms(),
            hold => self
                .interval_ms()
                .max((hold + crate::pace::TICK_MS + 1_000).div_ceil(3)),
        }
    }
}
