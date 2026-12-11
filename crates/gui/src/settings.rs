//! GUI preferences, persisted in the ONE config file the TUI uses too — `config.toml`,
//! as `gui_*` keys (`gui_theme = dark`), through `gpuviewer_ipc::config`, which edits
//! the file in place so the TUI's keys and the user's comments survive every save. The
//! pre-0.3 `gui.conf` is migrated into it once (and renamed `gui.conf.migrated`).
//! [`Settings::parse`]/[`Settings::render`] keep speaking the unprefixed `key = value`
//! text; the prefix is added and stripped at the file boundary. Like the TUI's config, a
//! bad file can never stop startup: unknown keys and bad values are ignored with defaults
//! kept.
//!
//! The model itself (`Settings`, its parser and renderer, the units and theme
//! preferences) is `gpuviewer_ipc::gui_settings`, a library module the cargo-fuzz
//! `gui_settings` target calls directly; this module adds the window geometry around it.

pub use gpuviewer_ipc::gui_settings::{default_path, Settings, INTERVALS};

/// Monitors at least this many physical pixels wide count as high-density when the OS
/// reports no scaling for them (a 4K panel at "100%").
pub const AUTO_DPI_MIN_PX: f32 = 3000.0;
/// The logical width the automatic factor aims for (a 1080p-class workspace).
pub const AUTO_DPI_TARGET_W: f32 = 1920.0;

/// The automatic DPI factor: 1 whenever the OS scales the window itself (any factor but
/// 1 — the OS knows the panel better than a guess does) or the monitor is unknown or
/// narrower than [`AUTO_DPI_MIN_PX`]; otherwise the monitor's physical width over
/// [`AUTO_DPI_TARGET_W`], in quarter steps, at most 3 (3840 px → 2, 5120 px → 2.75).
pub fn auto_factor(os_scale: Option<f32>, monitor_px_w: Option<f32>) -> f32 {
    let (Some(os), Some(w)) = (os_scale, monitor_px_w) else {
        return 1.0;
    };
    if (os - 1.0).abs() > 0.01 || !w.is_finite() || w < AUTO_DPI_MIN_PX {
        return 1.0;
    }
    ((w / AUTO_DPI_TARGET_W * 4.0).round() / 4.0).clamp(1.0, 3.0)
}

/// The factor the GUI asks iced for (iced multiplies it with the OS's): the automatic
/// factor when enabled, times the manual Interface scale.
pub fn effective_scale(
    os_scale: Option<f32>,
    monitor_px_w: Option<f32>,
    auto: bool,
    manual_pct: u16,
) -> f32 {
    let a = if auto {
        auto_factor(os_scale, monitor_px_w)
    } else {
        1.0
    };
    a * f32::from(manual_pct.clamp(50, 300)) / 100.0
}

/// The window size (layout units) to request after the interface scale moved from
/// `before` to `now`: the default workspace ([`crate::WINDOW_SIZE`]) at the new scale,
/// fitted inside the monitor (`monitor_then` in layout units at `scale_then`, as iced
/// measured it) with a margin for panels and decorations. `None` when the scale did not
/// change (nothing to refit) or the monitor is unknown at a smaller-than-default size —
/// except on the window's FIRST display report (`first`), where a default size that
/// does not fit the monitor is fitted too: a 1366×768 laptop panel opened a 1440×940
/// window, its bottom and right edges off the screen wherever the window manager does
/// not clamp (Windows, a bare X server).
pub fn refit_window(
    monitor_then: Option<(f32, f32)>,
    scale_then: f32,
    before: f32,
    now: f32,
    first: bool,
) -> Option<(f32, f32)> {
    if !(now.is_finite() && now > 0.0) {
        return None;
    }
    let rescaled = (now - before).abs() >= 0.01;
    let (w, h) = crate::WINDOW_SIZE;
    let Some((mw, mh)) = monitor_then else {
        // No monitor to fit: only a smaller scale is safe to grow into.
        return (rescaled && now < before).then_some((w, h));
    };
    // The monitor in layout units at the NEW scale (the OS factor cancels out).
    let k = scale_then / now;
    let (mw, mh) = (mw * k, mh * k);
    if !(mw.is_finite() && mh.is_finite() && mw > 0.0 && mh > 0.0) {
        return rescaled.then_some((w, h));
    }
    let fit = (w.min(mw * 0.92).max(320.0), h.min(mh * 0.88).max(240.0));
    (rescaled || (first && fit != (w, h))).then_some(fit)
}

/// A monitor width iced reported in layout units back in physical pixels: iced divides
/// by the OS factor AND the app's own factor in effect at that moment.
pub fn physical_width(layout_w: f32, os_scale: f32, app_scale_then: f32) -> f32 {
    layout_w * os_scale * app_scale_then
}

/// The UI-scale choices the Settings screen offers (percent).
pub const UI_SCALES: [u16; 5] = [80, 100, 125, 150, 200];

/// Below this window width the device rail collapses on its own: the hero chart needs
/// the room more than the full cards do.
pub const RAIL_AUTO_COLLAPSE_W: f32 = 900.0;

/// Whether the rail renders collapsed: the saved choice on a wide window; on a narrow one
/// collapsed unless the user opened it for this session (`narrow_open`).
pub fn rail_collapsed(saved: bool, width: f32, narrow_open: bool) -> bool {
    if width < RAIL_AUTO_COLLAPSE_W {
        !narrow_open
    } else {
        saved
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Auto DPI: a 4K monitor the OS draws at scale 1 is scaled up; a monitor the OS
    /// already scales, an ordinary one, or an unknown one is left alone; the manual
    /// Interface scale multiplies on top; and iced's monitor size converts back to
    /// physical pixels through BOTH factors.
    #[test]
    fn auto_dpi_math() {
        assert_eq!(auto_factor(Some(1.0), Some(3840.0)), 2.0);
        assert_eq!(auto_factor(Some(1.0), Some(5120.0)), 2.75);
        assert_eq!(auto_factor(Some(1.0), Some(3200.0)), 1.75);
        assert_eq!(auto_factor(Some(1.0), Some(7680.0)), 3.0, "capped");
        assert_eq!(
            auto_factor(Some(1.0), Some(2560.0)),
            1.0,
            "1440p is not HiDPI"
        );
        assert_eq!(
            auto_factor(Some(2.0), Some(3840.0)),
            1.0,
            "the OS scales it already"
        );
        assert_eq!(auto_factor(Some(1.25), Some(3840.0)), 1.0);
        assert_eq!(auto_factor(None, Some(3840.0)), 1.0, "unknown: no guess");
        assert_eq!(auto_factor(Some(1.0), None), 1.0);
        assert_eq!(auto_factor(Some(1.0), Some(f32::NAN)), 1.0);
        assert_eq!(effective_scale(Some(1.0), Some(3840.0), true, 100), 2.0);
        assert_eq!(effective_scale(Some(1.0), Some(3840.0), true, 125), 2.5);
        assert_eq!(effective_scale(Some(1.0), Some(3840.0), false, 125), 1.25);
        assert_eq!(effective_scale(Some(2.0), Some(3840.0), true, 80), 0.8);
        assert_eq!(effective_scale(None, None, true, 100), 1.0);
        // iced reports 1920 layout px for a 3840 px monitor while the app scale is 2.
        assert_eq!(physical_width(1920.0, 1.0, 2.0), 3840.0);
        assert_eq!(physical_width(1920.0, 2.0, 1.0), 3840.0);
        let s = Settings::parse("auto_dpi = false");
        assert!(!s.auto_dpi);
        assert!(Settings::default().auto_dpi, "on by default");
    }

    /// The rail: the saved choice rules a wide window; a narrow one collapses it unless
    /// the user opened it this session — and the saved choice survives either way.
    #[test]
    fn the_rail_auto_collapses_on_a_narrow_window() {
        assert!(!rail_collapsed(false, 1440.0, false));
        assert!(rail_collapsed(true, 1440.0, false));
        assert!(rail_collapsed(false, 800.0, false), "narrow: collapsed");
        assert!(
            !rail_collapsed(true, 800.0, true),
            "narrow but opened by hand"
        );
        assert!(rail_collapsed(false, RAIL_AUTO_COLLAPSE_W - 1.0, false));
        assert!(!rail_collapsed(false, RAIL_AUTO_COLLAPSE_W, false));
        let s = Settings::parse("device_rail = collapsed\ndrawer = closed\n");
        assert!(s.rail_collapsed && !s.drawer_open);
        let d = Settings::parse("");
        assert!(
            !d.rail_collapsed && d.drawer_open,
            "defaults: rail open, drawer open"
        );
    }
}
