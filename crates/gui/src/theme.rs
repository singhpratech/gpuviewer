//! The palette (the approved mockups' GitHub-dark ground, plus a light counterpart) and
//! the widget styles built from it. Every color the UI draws comes from [`Pal`].

use iced::widget::{button, container, text_input};
use iced::{border, Background, Border, Color, Shadow, Theme};
use std::sync::atomic::{AtomicBool, Ordering};

/// Whether dialogs, tooltips and notes draw their drop shadow. Off when the window
/// draws with tiny-skia ([`crate::renderer::draws_with_tiny_skia`]): iced_tiny_skia
/// 0.14.1 blends a quad's shadow with NO clip mask (`engine.rs` `draw_quad`:
/// `draw_pixmap(.., None)`), once per damaged region per frame. A window repaints only
/// what changed, so every live tick re-blended the 35%-black shadow over pixels it did
/// not repaint — the whole box plus its 16 px blur — and within seconds an open About
/// box or shortcut list sat under black blocks (checklist 7.2/7.4). iced_test draws
/// each frame whole, once, which is why no snapshot saw it; `tools/smoke-launch.sh`
/// checks the real window, and `checklist2_tests` replays that partial-redraw path
/// offscreen. wgpu clips correctly and keeps the shadow.
///
/// The TEST binary starts with shadows off: it renders what a tiny-skia window shows (CI
/// pins `ICED_TEST_BACKEND=tiny-skia`, and the damage-path regression needs exactly that
/// window's styles), and a process-wide switch flipped by one test would race the others.
static SHADOWS: AtomicBool = AtomicBool::new(!cfg!(test));

/// Turn the drop shadow on or off for this process (`main`, before the window opens).
pub fn set_shadows(on: bool) {
    SHADOWS.store(on, Ordering::Relaxed);
}

/// The drop shadow under a floating box, or none at all when shadows are off.
pub fn float_shadow(on: bool) -> Shadow {
    if on {
        Shadow {
            color: Color::from_rgba(0.0, 0.0, 0.0, 0.35),
            offset: iced::Vector::new(0.0, 6.0),
            blur_radius: 16.0,
        }
    } else {
        Shadow::default()
    }
}

const fn hex(rgb: u32) -> Color {
    Color::from_rgb8(
        (rgb >> 16) as u8,
        (rgb >> 8 & 0xff) as u8,
        (rgb & 0xff) as u8,
    )
}

/// User preference (Settings → Theme); defined with the settings model.
pub use gpuviewer_ipc::gui_settings::ThemePref;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pal {
    pub dark: bool,
    /// Window ground.
    pub bg: Color,
    /// Panels / cards.
    pub panel: Color,
    /// Raised controls, track backgrounds.
    pub raised: Color,
    /// Selected card ground.
    pub selected: Color,
    pub border: Color,
    /// Grid lines / row separators.
    pub grid: Color,
    pub text: Color,
    pub text2: Color,
    pub muted: Color,
    /// Utilization (blue).
    pub util: Color,
    /// VRAM (orange).
    pub vram: Color,
    /// Throttle / critical (red).
    pub red: Color,
    pub red_text: Color,
    /// "Likely" / warnings (amber).
    pub amber: Color,
    pub amber_border: Color,
    pub green: Color,
    pub purple: Color,
    /// Fan (teal).
    pub cyan: Color,
    pub link: Color,
    pub primary: Color,
}

impl Pal {
    pub const DARK: Pal = Pal {
        dark: true,
        bg: hex(0x0d1117),
        panel: hex(0x161b22),
        raised: hex(0x21262d),
        selected: hex(0x1c2330),
        border: hex(0x30363d),
        grid: hex(0x21262d),
        text: hex(0xe6edf3),
        text2: hex(0xc9d1d9),
        muted: hex(0x8b949e),
        util: hex(0x58a6ff),
        vram: hex(0xf0883e),
        red: hex(0xf85149),
        red_text: hex(0xff7b72),
        amber: hex(0xd29922),
        amber_border: hex(0x9e6a03),
        green: hex(0x3fb950),
        purple: hex(0xbc8cff),
        cyan: hex(0x39c5cf),
        link: hex(0x58a6ff),
        primary: hex(0x1f6feb),
    };

    pub const LIGHT: Pal = Pal {
        dark: false,
        bg: hex(0xf6f8fa),
        panel: hex(0xffffff),
        raised: hex(0xeaeef2),
        selected: hex(0xddf4ff),
        border: hex(0xd0d7de),
        grid: hex(0xeaeef2),
        text: hex(0x1f2328),
        text2: hex(0x31363c),
        muted: hex(0x59636e),
        util: hex(0x0969da),
        vram: hex(0xbc4c00),
        red: hex(0xcf222e),
        red_text: hex(0xa40e26),
        amber: hex(0x9a6700),
        amber_border: hex(0xbf8700),
        green: hex(0x1a7f37),
        purple: hex(0x8250df),
        cyan: hex(0x1b7c83),
        link: hex(0x0969da),
        primary: hex(0x0969da),
    };

    pub fn for_dark(dark: bool) -> Pal {
        if dark {
            Pal::DARK
        } else {
            Pal::LIGHT
        }
    }

    /// The iced base theme (window background, default text color).
    pub fn iced_theme(&self) -> Theme {
        Theme::custom(
            if self.dark {
                "gpuviewer dark"
            } else {
                "gpuviewer light"
            },
            iced::theme::Palette {
                background: self.bg,
                text: self.text,
                primary: self.primary,
                success: self.green,
                warning: self.amber,
                danger: self.red,
            },
        )
    }

    pub fn alpha(c: Color, a: f32) -> Color {
        Color { a, ..c }
    }

    /// Mix `c` toward the ground — the freeze-dim of a LOST device's card.
    pub fn dim(&self, c: Color) -> Color {
        let t = 0.55;
        Color {
            r: c.r + (self.bg.r - c.r) * t,
            g: c.g + (self.bg.g - c.g) * t,
            b: c.b + (self.bg.b - c.b) * t,
            a: c.a,
        }
    }

    // ---- container styles ----

    pub fn panel(&self) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(p.panel)),
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 10.0.into(),
            },
            text_color: Some(p.text),
            ..Default::default()
        }
    }

    /// A drawer pane: a panel whose edge shows keyboard focus (Tab moves it).
    pub fn pane(&self, focused: bool) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |t| container::Style {
            border: Border {
                color: if focused {
                    Pal::alpha(p.util, 0.7)
                } else {
                    p.border
                },
                width: if focused { 1.5 } else { 1.0 },
                radius: 10.0.into(),
            },
            ..p.panel()(t)
        }
    }

    pub fn sunken(&self) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(p.bg)),
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        }
    }

    pub fn header(&self) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(p.panel)),
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        }
    }

    pub fn ground(&self) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(p.bg)),
            text_color: Some(p.text),
            ..Default::default()
        }
    }

    /// A rounded pill: `fg` text on `bg`, optional outline.
    pub fn pill(
        bg: Color,
        fg: Color,
        outline: Option<Color>,
    ) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(bg)),
            text_color: Some(fg),
            border: Border {
                color: outline.unwrap_or(Color::TRANSPARENT),
                width: if outline.is_some() { 1.0 } else { 0.0 },
                radius: 999.0.into(),
            },
            ..Default::default()
        }
    }

    /// Banner by level: red/amber/blue tinted, or a calm panel.
    pub fn banner(&self, edge: Color, tinted: bool) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(if tinted {
                Pal::alpha(edge, if p.dark { 0.08 } else { 0.07 })
            } else {
                p.panel
            })),
            border: Border {
                color: if tinted { edge } else { p.border },
                width: 1.0,
                radius: 10.0.into(),
            },
            text_color: Some(p.text),
            ..Default::default()
        }
    }

    pub fn bar_track(&self) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(p.raised)),
            border: border::rounded(3),
            ..Default::default()
        }
    }

    pub fn bar_fill(c: Color) -> impl Fn(&Theme) -> container::Style {
        move |_| container::Style {
            background: Some(Background::Color(c)),
            border: border::rounded(3),
            ..Default::default()
        }
    }

    pub fn tooltip(&self) -> impl Fn(&Theme) -> container::Style {
        self.tooltip_with(float_shadow(SHADOWS.load(Ordering::Relaxed)))
    }

    /// [`Pal::tooltip`] with an explicit shadow (tests pin both looks without the switch).
    pub fn tooltip_with(&self, shadow: Shadow) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(if p.dark {
                hex(0x1c2128)
            } else {
                hex(0xffffff)
            })),
            text_color: Some(p.text),
            border: Border {
                color: if p.dark { hex(0x444c56) } else { p.border },
                width: 1.0,
                radius: 8.0.into(),
            },
            shadow,
            ..Default::default()
        }
    }

    // ---- button styles ----

    /// Segmented-control item (nav, ranges, tabs): selected = raised + bold text.
    pub fn seg(&self, selected: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
        let p = *self;
        move |_, status| button::Style {
            background: Some(Background::Color(if selected {
                p.raised
            } else if matches!(status, button::Status::Hovered) {
                Pal::alpha(p.raised, 0.6)
            } else {
                Color::TRANSPARENT
            })),
            text_color: if selected { p.text } else { p.muted },
            border: border::rounded(6),
            ..Default::default()
        }
    }

    /// A device card / clickable panel.
    pub fn card(
        &self,
        selected: bool,
        lost: bool,
    ) -> impl Fn(&Theme, button::Status) -> button::Style {
        let p = *self;
        move |_, status| button::Style {
            background: Some(Background::Color(if selected {
                p.selected
            } else if matches!(status, button::Status::Hovered) {
                Pal::alpha(p.selected, 0.6)
            } else {
                p.panel
            })),
            text_color: if lost { p.dim(p.text) } else { p.text },
            border: Border {
                color: if selected { p.util } else { p.border },
                width: 1.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        }
    }

    /// A legend chip / sparkline tile: `on` = its series is in the main chart.
    pub fn chip(&self, on: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
        let p = *self;
        move |_, status| button::Style {
            background: Some(Background::Color(if on {
                p.raised
            } else if matches!(status, button::Status::Hovered) {
                Pal::alpha(p.raised, 0.5)
            } else {
                p.bg
            })),
            text_color: p.text,
            border: Border {
                color: if on {
                    if p.dark {
                        hex(0x444c56)
                    } else {
                        hex(0xafb8c1)
                    }
                } else {
                    p.border
                },
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }

    /// The device rail's ground (a shade off the window ground, like the mockup).
    pub fn rail(&self) -> impl Fn(&Theme) -> container::Style {
        let p = *self;
        move |_| container::Style {
            background: Some(Background::Color(if p.dark {
                hex(0x0f141a)
            } else {
                hex(0xf0f3f6)
            })),
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        }
    }

    /// Plain secondary button.
    pub fn ghost(&self) -> impl Fn(&Theme, button::Status) -> button::Style {
        let p = *self;
        move |_, status| button::Style {
            background: Some(Background::Color(match status {
                button::Status::Hovered | button::Status::Pressed => p.border,
                button::Status::Disabled => Pal::alpha(p.raised, 0.5),
                button::Status::Active => p.raised,
            })),
            text_color: if matches!(status, button::Status::Disabled) {
                p.muted
            } else {
                p.text
            },
            border: Border {
                color: p.border,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        }
    }

    pub fn primary_btn(&self) -> impl Fn(&Theme, button::Status) -> button::Style {
        let p = *self;
        move |_, status| button::Style {
            background: Some(Background::Color(match status {
                button::Status::Hovered | button::Status::Pressed => Pal::alpha(p.primary, 0.85),
                button::Status::Disabled => Pal::alpha(p.primary, 0.35),
                button::Status::Active => p.primary,
            })),
            text_color: Color::WHITE,
            border: border::rounded(8),
            ..Default::default()
        }
    }

    /// Text-only link button.
    pub fn link_btn(&self) -> impl Fn(&Theme, button::Status) -> button::Style {
        let p = *self;
        move |_, status| button::Style {
            background: None,
            text_color: match status {
                button::Status::Disabled => p.muted,
                button::Status::Hovered => Pal::alpha(p.link, 0.8),
                _ => p.link,
            },
            ..Default::default()
        }
    }

    pub fn input(&self) -> impl Fn(&Theme, text_input::Status) -> text_input::Style {
        let p = *self;
        move |_, status| text_input::Style {
            background: Background::Color(p.bg),
            border: Border {
                color: if matches!(status, text_input::Status::Focused { .. }) {
                    p.util
                } else {
                    p.border
                },
                width: 1.0,
                radius: 8.0.into(),
            },
            icon: p.muted,
            placeholder: p.muted,
            value: p.text,
            selection: Pal::alpha(p.util, 0.35),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_palette_matches_the_mockup() {
        let p = Pal::DARK;
        assert_eq!(p.bg, Color::from_rgb8(0x0d, 0x11, 0x17));
        assert_eq!(p.panel, Color::from_rgb8(0x16, 0x1b, 0x22));
        assert_eq!(p.border, Color::from_rgb8(0x30, 0x36, 0x3d));
        assert_eq!(p.util, Color::from_rgb8(0x58, 0xa6, 0xff));
        assert_eq!(p.vram, Color::from_rgb8(0xf0, 0x88, 0x3e));
        assert!(!Pal::LIGHT.dark && Pal::for_dark(true).dark);
    }

    /// Checklist 7.2/7.4: with shadows off a floating box carries no shadow at all —
    /// iced_tiny_skia skips its unclipped shadow pass only when the colour's alpha is 0 —
    /// and a wgpu window, given the shadow, keeps it.
    #[test]
    fn shadows_off_means_no_shadow_pass() {
        let off = float_shadow(false);
        assert_eq!(
            off.color.a, 0.0,
            "iced_tiny_skia draws any shadow with alpha > 0"
        );
        assert_eq!(off.blur_radius, 0.0);
        let on = float_shadow(true);
        assert!(on.color.a > 0.0 && on.blur_radius > 0.0);
        assert!(
            !SHADOWS.load(Ordering::Relaxed),
            "the test binary draws as the tiny-skia window does"
        );
        assert_eq!(Pal::DARK.tooltip()(&Theme::Dark).shadow, off);
        let tip = Pal::DARK.tooltip_with(on)(&Theme::Dark);
        assert_eq!(
            tip.shadow, on,
            "the floating-box style draws the shadow it is given (wgpu)"
        );
    }
}
