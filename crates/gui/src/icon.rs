//! The window icon, rasterized from the master mark's geometry
//! (`docs/assets/icon/gpuviewer.svg`, a 512-unit grid) — no image decoder, no bundled
//! bitmap. Every shape in the mark is a rounded square, an axis-aligned bar or a triangle,
//! so a 4×4-supersampled point test reproduces it exactly enough at window-icon sizes.

/// Edge length of the window icon, in pixels.
pub const SIZE: u32 = 64;

pub(crate) const PLATE: [u8; 3] = [0x10, 0x15, 0x1d];
pub(crate) const ORANGE: [u8; 3] = [0xff, 0x8a, 0x3d];
pub(crate) const CYAN: [u8; 3] = [0x7f, 0xd4, 0xff];

/// The stepped waveform's vertices on the mark's 512-unit grid (the SVG polyline).
/// Shared with the in-app header mark (`view::widgets::Icon::Logo`): one source of truth.
pub(crate) const WAVE: [(f32, f32); 8] = [
    (104.0, 344.0),
    (184.0, 344.0),
    (184.0, 272.0),
    (256.0, 272.0),
    (256.0, 200.0),
    (344.0, 200.0),
    (344.0, 344.0),
    (408.0, 344.0),
];

/// A mark color as an iced color.
pub(crate) fn color(c: [u8; 3]) -> iced::Color {
    iced::Color::from_rgb8(c[0], c[1], c[2])
}

/// Inside a rounded rectangle `[x0, x1] × [y0, y1]` with corner radius `r`?
fn in_rounded(x: f32, y: f32, (x0, y0, x1, y1): (f32, f32, f32, f32), r: f32) -> bool {
    if x < x0 || x > x1 || y < y0 || y > y1 {
        return false;
    }
    let cx = x.clamp(x0 + r, x1 - r);
    let cy = y.clamp(y0 + r, y1 - r);
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

/// The mark's color at a point of its 512-unit canvas (`None` = transparent), painted
/// in the SVG's order: plate, rim, waveform, playhead.
fn sample(x: f32, y: f32) -> Option<[u8; 3]> {
    let mut c = None;
    // Plate 48..464 (rx 64) with a 28-unit rim centered on its edge.
    if in_rounded(x, y, (34.0, 34.0, 478.0, 478.0), 78.0) {
        c = Some(ORANGE);
        if in_rounded(x, y, (62.0, 62.0, 450.0, 450.0), 50.0) {
            c = Some(PLATE);
        }
    }
    // The stepped waveform: 44-unit square-capped, miter-joined strokes along axis-
    // aligned segments = the union of each segment's rectangle grown by 22 units.
    for w in WAVE.windows(2) {
        let (ax, ay, bx, by) = (w[0].0, w[0].1, w[1].0, w[1].1);
        if x >= ax.min(bx) - 22.0
            && x <= ax.max(bx) + 22.0
            && y >= ay.min(by) - 22.0
            && y <= ay.max(by) + 22.0
        {
            c = Some(CYAN);
        }
    }
    // The playhead: a 32-unit bar at x=300 from y 96 to 416, and its flag.
    if (284.0..=316.0).contains(&x) && (96.0..=416.0).contains(&y) {
        c = Some(ORANGE);
    }
    // Flag triangle (264,88) (336,88) (300,144).
    if (88.0..=144.0).contains(&y) {
        let half = 36.0 * (144.0 - y) / 56.0;
        if (x - 300.0).abs() <= half {
            c = Some(ORANGE);
        }
    }
    c
}

/// Row-major RGBA, `size * size * 4` bytes, straight (non-premultiplied) alpha.
pub fn rgba(size: u32) -> Vec<u8> {
    const SS: u32 = 4;
    let n = size as usize;
    let scale = 512.0 / size as f32;
    let mut out = vec![0u8; n * n * 4];
    for py in 0..size {
        for px in 0..size {
            let (mut acc, mut hits) = ([0u32; 3], 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = (px as f32 + (sx as f32 + 0.5) / SS as f32) * scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / SS as f32) * scale;
                    if let Some(c) = sample(x, y) {
                        for k in 0..3 {
                            acc[k] += c[k] as u32;
                        }
                        hits += 1;
                    }
                }
            }
            let i = (py as usize * n + px as usize) * 4;
            for k in 0..3 {
                // No hits: a transparent pixel (its color channels stay 0).
                out[i + k] = acc[k].checked_div(hits).unwrap_or(0) as u8;
            }
            out[i + 3] = (hits * 255 / (SS * SS)) as u8;
        }
    }
    out
}

/// The iced window icon.
pub fn window_icon() -> Option<iced::window::Icon> {
    iced::window::icon::from_rgba(rgba(SIZE), SIZE, SIZE).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(buf: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * size + x) * 4) as usize;
        [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
    }

    /// The mark's three shapes land where the SVG puts them, on a transparent ground.
    #[test]
    fn the_window_icon_is_the_master_mark() {
        let b = rgba(SIZE);
        assert_eq!(b.len(), (SIZE * SIZE * 4) as usize);
        assert_eq!(px(&b, SIZE, 0, 0)[3], 0, "corners are transparent");
        // Plate interior (unit ~(120, 140)) is the dark slate.
        assert_eq!(px(&b, SIZE, 15, 17), [0x10, 0x15, 0x1d, 255]);
        // The rim (unit ~48 on the left edge, mid-height) is orange.
        let rim = px(&b, SIZE, 6, 32);
        assert!(rim[0] > 200 && rim[3] == 255, "{rim:?}");
        // The waveform's low plateau (unit ~(140, 344)) is cyan.
        assert_eq!(px(&b, SIZE, 17, 43), [0x7f, 0xd4, 0xff, 255]);
        // The playhead (unit x=300) crosses the plate at mid-height in orange.
        assert_eq!(px(&b, SIZE, 37, 40), [0xff, 0x8a, 0x3d, 255]);
        assert!(window_icon().is_some());
    }
}
