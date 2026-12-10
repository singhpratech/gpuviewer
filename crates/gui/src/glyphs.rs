//! Every character the window app's own UI strings use must be in a bundled font.
//!
//! WHY: the GUI bundles Fira Sans/Mono so a machine with no matching system font still
//! renders it — and the goldens pin fontconfig to NOTHING but the bundled faces. A glyph
//! outside them (the old "▾" sort arrow, "◀ event") drew as a tofu box there, and on any
//! system whose fallback lacks it. This scans the shipped (non-test) sources' string
//! literals and checks each non-ASCII character against the bundled fonts' `cmap`.

use std::path::Path;

/// `(start, end)` code point ranges a TrueType font maps, from its `cmap` format 4 and
/// format 12 subtables (the two every modern Latin font carries).
fn cmap_ranges(ttf: &[u8]) -> Vec<(u32, u32)> {
    let be16 = |o: usize| u16::from_be_bytes([ttf[o], ttf[o + 1]]) as usize;
    let be32 = |o: usize| u32::from_be_bytes([ttf[o], ttf[o + 1], ttf[o + 2], ttf[o + 3]]);
    let tables = be16(4);
    let cmap = (0..tables)
        .map(|i| 12 + 16 * i)
        .find(|&r| &ttf[r..r + 4] == b"cmap")
        .map(|r| be32(r + 8) as usize)
        .expect("a cmap table");
    let mut out = Vec::new();
    for i in 0..be16(cmap + 2) {
        let sub = cmap + be32(cmap + 4 + 8 * i + 4) as usize;
        match be16(sub) {
            4 => {
                let segs = be16(sub + 6) / 2;
                let ends = sub + 14;
                let starts = ends + 2 * segs + 2;
                for k in 0..segs {
                    let (s, e) = (be16(starts + 2 * k) as u32, be16(ends + 2 * k) as u32);
                    if s != 0xFFFF {
                        out.push((s, e));
                    }
                }
            }
            12 => {
                let groups = be32(sub + 12) as usize;
                for k in 0..groups {
                    let g = sub + 16 + 12 * k;
                    out.push((be32(g), be32(g + 4)));
                }
            }
            _ => {}
        }
    }
    out
}

/// The string-literal characters above ASCII in `src` before its test module.
fn ui_chars(src: &str) -> Vec<char> {
    let shipped = src.split("#[cfg(test)]").next().unwrap_or("");
    let mut out = Vec::new();
    for line in shipped.lines() {
        let line = line.trim_start();
        if line.starts_with("//") {
            continue;
        }
        let mut in_str = false;
        let mut esc = false;
        for c in line.chars() {
            match (in_str, esc, c) {
                (true, true, _) => esc = false,
                (true, false, '\\') => esc = true,
                (_, false, '"') => in_str = !in_str,
                (true, false, c) if !c.is_ascii() => out.push(c),
                _ => {}
            }
        }
    }
    out
}

#[test]
fn every_ui_glyph_is_in_a_bundled_font() {
    let mut ranges = Vec::new();
    for f in crate::view::widgets::FONT_BYTES {
        ranges.extend(cmap_ranges(f));
    }
    let covered = |c: char| ranges.iter().any(|&(s, e)| (s..=e).contains(&(c as u32)));
    // The parser itself: ASCII and the dash are in Fira; the old sort arrow is not.
    assert!(covered('A') && covered('—') && covered('↓'));
    assert!(!covered('▾'), "the cmap parser must see the real coverage");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut missing = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            // Test-only modules feed hostile names (CJK, emoji) on purpose.
            if [
                "torture.rs",
                "ux_tests.rs",
                "snapshots.rs",
                "goldens.rs",
                "glyphs.rs",
                "tests.rs",
            ]
            .contains(&name.as_str())
            {
                continue;
            }
            for c in ui_chars(&std::fs::read_to_string(&p).unwrap()) {
                if !covered(c) {
                    missing.push(format!("{} U+{:04X} in {}", c, c as u32, p.display()));
                }
            }
        }
    }
    missing.sort();
    missing.dedup();
    assert!(
        missing.is_empty(),
        "glyphs no bundled font has:\n{}",
        missing.join("\n")
    );
}
