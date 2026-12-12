//! The tray icon, drawn procedurally: a chip outline filled with the state color. No
//! image decoder and no bundled asset — one RGBA buffer per state, built on demand.

use crate::status::IconState;

/// Edge length in pixels. Both backends scale; 32 is crisp at 1x and fine at 2x.
pub const SIZE: u32 = 32;

/// The fill color per state (RGB).
pub fn color(state: IconState) -> [u8; 3] {
    match state {
        IconState::Idle => [0x5b, 0x7f, 0xa6],
        IconState::Busy => [0x2e, 0xb8, 0x5c],
        IconState::Throttling => [0xf2, 0xa1, 0x1f],
        IconState::Lost => [0xe0, 0x3e, 0x3e],
        IconState::Unknown => [0x8a, 0x8a, 0x8a],
    }
}

const PIN: [u8; 3] = [0xb8, 0xbe, 0xc6];
const DIE: [u8; 3] = [0x1e, 0x22, 0x28];

/// Row-major RGBA, `SIZE * SIZE * 4` bytes, transparent background.
pub fn rgba(state: IconState) -> Vec<u8> {
    let n = SIZE as usize;
    let mut buf = vec![0u8; n * n * 4];
    let mut put = |x: usize, y: usize, c: [u8; 3]| {
        let i = (y * n + x) * 4;
        buf[i..i + 4].copy_from_slice(&[c[0], c[1], c[2], 0xff]);
    };
    let fill = color(state);
    let border = fill.map(|v| (v as u16 * 6 / 10) as u8);
    for y in 0..n {
        for x in 0..n {
            // Pins: three per side, 2px wide, in the 5px margin around the body.
            let pin_band = [9usize, 15, 21].iter().any(|p| x >= *p && x < p + 2)
                || [9usize, 15, 21].iter().any(|p| y >= *p && y < p + 2);
            let in_body = (5..27).contains(&x) && (5..27).contains(&y);
            let corner = (x == 5 || x == 26) && (y == 5 || y == 26);
            if in_body && !corner {
                let edge = x == 5 || x == 26 || y == 5 || y == 26;
                let die = (12..20).contains(&x) && (12..20).contains(&y);
                put(
                    x,
                    y,
                    if edge {
                        border
                    } else if die {
                        DIE
                    } else {
                        fill
                    },
                );
            } else if pin_band && (1..31).contains(&x) && (1..31).contains(&y) && !in_body {
                // Only the strips straight out from each side, not the diagonal corners.
                let side_x = (5..27).contains(&x);
                let side_y = (5..27).contains(&y);
                if side_x != side_y {
                    put(x, y, PIN);
                }
            }
        }
    }
    buf
}

/// RGBA → ARGB32 in network byte order, as the StatusNotifierItem `IconPixmap` wants.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn rgba_to_argb(mut rgba: Vec<u8>) -> Vec<u8> {
    for px in rgba.as_chunks_mut::<4>().0 {
        px.rotate_right(1);
    }
    rgba
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(buf: &[u8], x: usize, y: usize) -> [u8; 4] {
        let i = (y * SIZE as usize + x) * 4;
        buf[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn every_state_has_a_distinct_fill() {
        let states = [
            IconState::Idle,
            IconState::Busy,
            IconState::Throttling,
            IconState::Lost,
            IconState::Unknown,
        ];
        for (i, a) in states.iter().enumerate() {
            let buf = rgba(*a);
            assert_eq!(buf.len(), (SIZE * SIZE * 4) as usize);
            let c = color(*a);
            assert_eq!(
                pixel(&buf, 8, 8),
                [c[0], c[1], c[2], 0xff],
                "{a:?} body fill"
            );
            for b in &states[i + 1..] {
                assert_ne!(color(*a), color(*b), "{a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn background_is_transparent_and_pins_are_drawn() {
        let buf = rgba(IconState::Busy);
        assert_eq!(pixel(&buf, 0, 0)[3], 0, "corner transparent");
        assert_eq!(pixel(&buf, 2, 2)[3], 0, "no diagonal pin");
        assert_eq!(pixel(&buf, 9, 2), [PIN[0], PIN[1], PIN[2], 0xff], "top pin");
        assert_eq!(
            pixel(&buf, 2, 15),
            [PIN[0], PIN[1], PIN[2], 0xff],
            "left pin"
        );
        assert_eq!(pixel(&buf, 15, 15), [DIE[0], DIE[1], DIE[2], 0xff], "die");
    }

    #[test]
    fn argb_conversion_moves_alpha_first() {
        assert_eq!(rgba_to_argb(vec![1, 2, 3, 4]), vec![4, 1, 2, 3]);
    }
}
