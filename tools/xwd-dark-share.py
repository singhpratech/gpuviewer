#!/usr/bin/env python3
"""Share of near-black pixels in an X window dump (xwd), stdlib only.

usage: xwd-dark-share.py <dump.xwd> [x y w h]

Prints the fraction (0..1) of pixels whose R, G and B are all below 3 (black) inside the given
rectangle (default: the whole dump). tools/smoke-launch.sh uses it to catch a dialog
painted over with black blocks on the tiny-skia renderer: the light theme draws no
near-black area larger than a glyph, so a large share is a rendering fault.
"""
import struct
import sys


def load(path):
    with open(path, "rb") as f:
        data = f.read()
    hdr = struct.unpack(">25I", data[:100])
    (header_size, version, fmt, _depth, width, height, _xoff, byte_order, _unit,
     _bit_order, _pad, bpp, bytes_per_line, _vclass, rmask, gmask, bmask, _bits_rgb,
     _cmap_entries, ncolors) = hdr[:20]
    if version != 7 or fmt != 2 or bpp not in (24, 32):
        raise SystemExit(f"unsupported xwd: version {version} format {fmt} bpp {bpp}")
    start = header_size + ncolors * 12
    pixels = data[start:start + bytes_per_line * height]
    if len(pixels) < bytes_per_line * height:
        raise SystemExit("truncated xwd")
    order = "little" if byte_order == 0 else "big"

    def shift(mask):
        s = 0
        while mask and not mask & 1:
            mask >>= 1
            s += 1
        return s, mask

    chans = [shift(m) for m in (rmask, gmask, bmask)]
    return width, height, bytes_per_line, bpp // 8, order, chans, pixels


def main():
    width, height, bpl, step, order, chans, pixels = load(sys.argv[1])
    if len(sys.argv) >= 6:
        x0, y0, w, h = (int(v) for v in sys.argv[2:6])
    else:
        x0, y0, w, h = 0, 0, width, height
    x1, y1 = min(width, x0 + w), min(height, y0 + h)
    dark = total = 0
    for y in range(max(0, y0), y1):
        row = pixels[y * bpl:(y + 1) * bpl]
        for x in range(max(0, x0), x1):
            v = int.from_bytes(row[x * step:x * step + step], order)
            total += 1
            if all(((v >> s) & m) * 255 // max(m, 1) < 3 for s, m in chans):
                dark += 1
    print(f"{dark / max(total, 1):.4f}")


if __name__ == "__main__":
    main()
