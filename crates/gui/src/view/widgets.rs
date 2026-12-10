//! Shared building blocks: typography, pills and chips, bars, tiles, the "—" with its
//! reason, and the few small canvas icons (logo, gear, dashed "likely" chip).

use iced::font::Weight;
use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry, LineDash, Path, Stroke};
use iced::widget::{canvas as canvas_widget, column, container, row, text, tooltip, Space};
use iced::{
    alignment, Color, Element, Font, Length, Pixels, Point, Rectangle, Renderer, Size, Theme,
};

use crate::app::Message;
use crate::fmt::NA;
use crate::theme::Pal;
use crate::why::Level;

pub type El<'a> = Element<'a, Message>;

pub const SANS: Font = Font::with_name("Fira Sans");
pub const SANS_SEMI: Font = Font {
    weight: Weight::Semibold,
    ..Font::with_name("Fira Sans")
};
pub const MONO: Font = Font::with_name("Fira Mono");
pub const MONO_MED: Font = Font {
    weight: Weight::Medium,
    ..Font::with_name("Fira Mono")
};

/// The bundled faces beyond iced's Fira Sans Regular (OFL, crates/gui/fonts/).
pub const FONT_BYTES: [&[u8]; 3] = [
    include_bytes!("../../fonts/FiraSans-SemiBold.ttf"),
    include_bytes!("../../fonts/FiraMono-Regular.ttf"),
    include_bytes!("../../fonts/FiraMono-Medium.ttf"),
];

pub fn t<'a>(s: impl text::IntoFragment<'a>, size: f32, color: Color) -> text::Text<'a> {
    text(s).size(size).color(color).font(SANS)
}

pub fn semi<'a>(s: impl text::IntoFragment<'a>, size: f32, color: Color) -> text::Text<'a> {
    text(s).size(size).color(color).font(SANS_SEMI)
}

pub fn mono<'a>(s: impl text::IntoFragment<'a>, size: f32, color: Color) -> text::Text<'a> {
    text(s).size(size).color(color).font(MONO)
}

pub fn mono_b<'a>(s: impl text::IntoFragment<'a>, size: f32, color: Color) -> text::Text<'a> {
    text(s).size(size).color(color).font(MONO_MED)
}

/// A status badge's label: medium mono on ONE line. Inside a pill a wrapped label broke
/// mid-word ("low-" / "power cadence") and made its card taller than its neighbours.
pub fn badge_text<'a>(s: impl text::IntoFragment<'a>, size: f32, color: Color) -> text::Text<'a> {
    mono_b(s, size, color).wrapping(text::Wrapping::None)
}

/// A header pill's label. Every pill in the header uses this one face (semibold sans,
/// 12 px, one line): they used to mix monospace and sans in one row.
pub fn pill_text<'a>(s: impl text::IntoFragment<'a>, color: Color) -> text::Text<'a> {
    semi(s, 12.0, color).wrapping(text::Wrapping::None)
}

/// Section label: "DEVICES".
pub fn eyebrow<'a>(s: &str, pal: Pal) -> El<'a> {
    semi(s.to_uppercase(), 12.0, pal.muted).into()
}

/// Wrap `content` in a hover tooltip carrying `why`.
pub fn tip<'a>(content: impl Into<El<'a>>, why: String, pal: Pal) -> El<'a> {
    tooltip(
        content,
        container(t(why, 12.0, pal.text).width(Length::Shrink))
            .padding(8)
            .max_width(360)
            .style(pal.tooltip()),
        tooltip::Position::Bottom,
    )
    .gap(4)
    .into()
}

/// A value that may be absent: the text, or "—" with the reason on hover.
pub fn value_or_na<'a>(v: Option<String>, why: &str, size: f32, color: Color, pal: Pal) -> El<'a> {
    match v {
        Some(s) => mono_b(s, size, color).into(),
        None => tip(mono_b(NA, size, pal.muted), why.to_string(), pal),
    }
}

pub fn pill<'a>(
    content: impl Into<El<'a>>,
    bg: Color,
    fg: Color,
    outline: Option<Color>,
) -> El<'a> {
    container(content)
        .padding([3, 10])
        .style(Pal::pill(bg, fg, outline))
        .into()
}

/// The FACT chip (solid) — or the LIKELY chip, drawn with a dashed amber outline.
pub fn conf_chip<'a>(fact: bool, label: &str, pal: Pal) -> El<'a> {
    if fact {
        container(mono_b(label.to_string(), 10.0, pal.text))
            .padding([1, 6])
            .style(Pal::pill(pal.raised, pal.text, None))
            .into()
    } else {
        dashed_chip(label, pal.amber, pal.amber_border)
    }
}

/// A rounded chip with a dashed outline (iced borders are solid-only).
pub fn dashed_chip<'a>(label: &str, fg: Color, outline: Color) -> El<'a> {
    let w = label.chars().count() as f32 * 6.3 + 14.0;
    canvas_widget(Chip {
        label: label.to_string(),
        fg,
        outline,
    })
    .width(Length::Fixed(w))
    .height(Length::Fixed(16.0))
    .into()
}

struct Chip {
    label: String,
    fg: Color,
    outline: Color,
}

impl canvas::Program<Message> for Chip {
    type State = ();

    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        _: &Theme,
        bounds: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, bounds.size());
        let r = Path::rounded_rectangle(
            Point::new(0.5, 0.5),
            Size::new(bounds.width - 1.0, bounds.height - 1.0),
            7.5.into(),
        );
        f.stroke(
            &r,
            Stroke {
                line_dash: LineDash {
                    segments: &[3.0, 2.0],
                    offset: 0,
                },
                ..Stroke::default().with_color(self.outline).with_width(1.0)
            },
        );
        f.fill_text(canvas::Text {
            content: self.label.clone(),
            position: Point::new(bounds.width / 2.0, bounds.height / 2.0),
            color: self.fg,
            size: Pixels(10.0),
            font: MONO_MED,
            align_x: alignment::Horizontal::Center.into(),
            align_y: alignment::Vertical::Center,
            ..canvas::Text::default()
        });
        vec![f.into_geometry()]
    }
}

/// Severity → dot color.
pub fn sev_color(s: gpuviewer_core::Severity, pal: Pal) -> Color {
    match s {
        gpuviewer_core::Severity::Critical => pal.red,
        gpuviewer_core::Severity::Warning => pal.amber,
        gpuviewer_core::Severity::Info => pal.util,
    }
}

pub fn level_color(l: Level, pal: Pal) -> Color {
    match l {
        Level::Critical => pal.red,
        Level::Warning => pal.amber,
        Level::Info => pal.util,
        Level::Calm => pal.green,
    }
}

pub fn dot<'a>(c: Color, size: f32) -> El<'a> {
    container(Space::new().width(size).height(size))
        .style(Pal::pill(c, c, None))
        .into()
}

/// A 6px bar: `frac` of the track filled in `c`; `None` = an empty track (unknown).
pub fn bar<'a>(frac: Option<f64>, c: Color, pal: Pal) -> El<'a> {
    let inner: El<'a> = match frac {
        Some(f) => {
            let filled = (f.clamp(0.0, 1.0) * 1000.0).round() as u16;
            row![
                container(Space::new().height(6))
                    .width(Length::FillPortion(filled.max(1)))
                    .style(Pal::bar_fill(c)),
                Space::new().width(Length::FillPortion((1000 - filled).max(1)))
            ]
            .into()
        }
        None => Space::new().height(6).into(),
    };
    container(inner)
        .width(Length::Fill)
        .height(6)
        .style(pal.bar_track())
        .into()
}

/// A reading tile: label, big value (or "—" with its reason), sub-line.
pub fn tile<'a>(
    label: &str,
    value: Option<String>,
    sub: String,
    color: Color,
    why: &str,
    pal: Pal,
) -> El<'a> {
    container(
        column![
            t(label.to_string(), 12.0, pal.muted),
            value_or_na(value, why, 22.0, color, pal),
            t(sub, 12.0, pal.muted),
        ]
        .spacing(3),
    )
    .padding([12, 14])
    .width(Length::Fill)
    .style(pal.panel())
    .into()
}

/// Small canvas icons.
#[derive(Clone, Copy, PartialEq)]
pub enum Icon {
    Logo,
    Gear,
    Warning(Color),
    /// A chevron pointing left / right / down.
    Chevron(Dir),
}

#[derive(Clone, Copy, PartialEq)]
pub enum Dir {
    Left,
    Right,
    Down,
}

pub fn icon<'a>(i: Icon, size: f32, pal: Pal) -> El<'a> {
    canvas_widget(IconProg { icon: i, pal })
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .into()
}

struct IconProg {
    icon: Icon,
    pal: Pal,
}

/// An icon's drawing, kept while its look and size stay the same. Redrawn every frame,
/// an icon was a new primitive each time: the CPU renderer then repainted it as damage,
/// with damage bounds that leave out the outer half of its strokes — so the header
/// redrew the logo every live frame and slowly erased the top row of its rim.
#[derive(Default)]
pub struct IconCache {
    cache: canvas::Cache,
    key: std::cell::Cell<Option<(Icon, Pal, Size)>>,
}

impl canvas::Program<Message> for IconProg {
    type State = IconCache;

    fn draw(
        &self,
        state: &IconCache,
        renderer: &Renderer,
        _: &Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let key = Some((self.icon, self.pal, b.size()));
        if state.key.get() != key {
            state.cache.clear();
            state.key.set(key);
        }
        vec![state.cache.draw(renderer, b.size(), |f| self.paint(f, b))]
    }
}

impl IconProg {
    fn paint(&self, f: &mut Frame, b: Rectangle) {
        let s = b.width / 26.0;
        let p = |x: f32, y: f32| Point::new(x * s, y * s);
        match self.icon {
            // The real product mark (docs/assets/icon/gpuviewer.svg), drawn on its 512-unit
            // grid from the same geometry as the window icon (`crate::icon`): an
            // orange-rimmed dark plate, the cyan stepped waveform, the orange playhead.
            Icon::Logo => {
                use crate::icon::{color, CYAN, ORANGE, PLATE, WAVE};
                let m = b.width / 512.0;
                let q = |x: f32, y: f32| Point::new(x * m, y * m);
                let plate = Path::rounded_rectangle(
                    q(48.0, 48.0),
                    Size::new(416.0 * m, 416.0 * m),
                    (64.0 * m).into(),
                );
                f.fill(&plate, color(PLATE));
                f.stroke(
                    &plate,
                    Stroke::default()
                        .with_color(color(ORANGE))
                        .with_width(28.0 * m),
                );
                let wave = Path::new(|bd| {
                    bd.move_to(q(WAVE[0].0, WAVE[0].1));
                    for &(x, y) in &WAVE[1..] {
                        bd.line_to(q(x, y));
                    }
                });
                f.stroke(
                    &wave,
                    Stroke::default()
                        .with_color(color(CYAN))
                        .with_width(44.0 * m)
                        .with_line_cap(canvas::LineCap::Square)
                        .with_line_join(canvas::LineJoin::Miter),
                );
                let head = Path::line(q(300.0, 96.0), q(300.0, 416.0));
                f.stroke(
                    &head,
                    Stroke::default()
                        .with_color(color(ORANGE))
                        .with_width(32.0 * m),
                );
                let flag = Path::new(|bd| {
                    bd.move_to(q(264.0, 88.0));
                    bd.line_to(q(336.0, 88.0));
                    bd.line_to(q(300.0, 144.0));
                    bd.close();
                });
                f.fill(&flag, color(ORANGE));
            }
            Icon::Gear => {
                let c = p(13.0, 13.0);
                let teeth = Path::new(|bd| {
                    for i in 0..8 {
                        let a = i as f32 * std::f32::consts::PI / 4.0;
                        let (sn, cs) = a.sin_cos();
                        bd.move_to(Point::new(c.x + cs * 6.5 * s, c.y + sn * 6.5 * s));
                        bd.line_to(Point::new(c.x + cs * 10.0 * s, c.y + sn * 10.0 * s));
                    }
                });
                f.stroke(
                    &teeth,
                    Stroke::default()
                        .with_color(self.pal.muted)
                        .with_width(3.0 * s),
                );
                f.stroke(
                    &Path::circle(c, 6.5 * s),
                    Stroke::default()
                        .with_color(self.pal.muted)
                        .with_width(2.0 * s),
                );
                f.stroke(
                    &Path::circle(c, 2.5 * s),
                    Stroke::default()
                        .with_color(self.pal.muted)
                        .with_width(2.0 * s),
                );
            }
            Icon::Warning(col) => {
                let tri = Path::new(|bd| {
                    bd.move_to(p(13.0, 3.0));
                    bd.line_to(p(24.0, 22.0));
                    bd.line_to(p(2.0, 22.0));
                    bd.close();
                });
                let st = Stroke::default()
                    .with_color(col)
                    .with_width(2.0 * s)
                    .with_line_join(canvas::LineJoin::Round);
                f.stroke(&tri, st);
                f.stroke(&Path::line(p(13.0, 10.0), p(13.0, 15.0)), st);
                f.fill(&Path::circle(p(13.0, 18.5), 1.3 * s), col);
            }
            Icon::Chevron(dir) => {
                let pts = match dir {
                    Dir::Left => [(16.0, 6.0), (9.0, 13.0), (16.0, 20.0)],
                    Dir::Right => [(10.0, 6.0), (17.0, 13.0), (10.0, 20.0)],
                    Dir::Down => [(6.0, 10.0), (13.0, 17.0), (20.0, 10.0)],
                };
                let path = Path::new(|bd| {
                    bd.move_to(p(pts[0].0, pts[0].1));
                    bd.line_to(p(pts[1].0, pts[1].1));
                    bd.line_to(p(pts[2].0, pts[2].1));
                });
                f.stroke(
                    &path,
                    Stroke::default()
                        .with_color(self.pal.text2)
                        .with_width(2.4 * s)
                        .with_line_cap(canvas::LineCap::Round)
                        .with_line_join(canvas::LineJoin::Round),
                );
            }
        }
    }
}

/// Vendor color for a device's index badge.
pub fn vendor_color(v: gpuviewer_core::Vendor, pal: Pal) -> Color {
    match v {
        gpuviewer_core::Vendor::Nvidia => pal.green,
        gpuviewer_core::Vendor::Amd => pal.red,
        gpuviewer_core::Vendor::Intel => pal.util,
        gpuviewer_core::Vendor::Apple => pal.muted,
        gpuviewer_core::Vendor::Unknown => pal.purple,
    }
}

/// The colored square with a device's index.
pub fn idx_badge<'a>(i: usize, c: Color, pal: Pal) -> El<'a> {
    container(mono_b(i.to_string(), 12.0, pal.bg))
        .width(22)
        .height(22)
        .align_x(alignment::Horizontal::Center)
        .align_y(alignment::Vertical::Center)
        .style(move |_: &Theme| container::Style {
            background: Some(c.into()),
            border: iced::border::rounded(6),
            ..Default::default()
        })
        .into()
}
