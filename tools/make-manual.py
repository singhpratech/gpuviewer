#!/usr/bin/env python3
"""Compose the animated training manual (docs/manual/*.gif) from frames the REAL apps render.

Needs Pillow and ffmpeg (on PATH, or $FFMPEG, or ~/.local/bin/ffmpeg). Two steps:

  1. Render the frames (each writes <frames>/<reel>/script.json plus its frames):

       ICED_TEST_BACKEND=tiny-skia cargo test -p gpuviewer-gui -- --ignored manual_frames
       cargo test -p gpuviewer-tui --bin gpuviewer -- --ignored manual_frames
       cargo test -p gpuviewer-tray -- --ignored manual_frames

     GUI reels are iced_test snapshots (PNG, rendered at 2x); TUI reels are ratatui
     TestBackend buffers dumped cell by cell (the format tools/make-screenshots.py reads);
     the tray reel is its real icon pixels plus the real tooltip and menu strings.
     Frames go to target/manual-frames unless $GPV_MANUAL_DIR says otherwise.

  2. Compose and encode:

       python3 tools/make-manual.py target/manual-frames docs/manual [reel ...]

What is added here, and only this: the mouse pointer (moved, in a straight line, to the
position the generator clicked, with a ring on the click), the caption bar, and the key
badge naming the key the generator pressed. Every pixel of the app itself comes from the
frames. A GIF over the size budget fails the run instead of being written.
"""

import importlib.util
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

# Loading make-screenshots.py by path must not leave a __pycache__ in tools/.
sys.dont_write_bytecode = True

from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parent.parent
FONTS = ROOT / "crates" / "gui" / "fonts"
SANS = FONTS / "FiraSans-SemiBold.ttf"
MONO = FONTS / "FiraMono-Regular.ttf"
MONO_BOLD = FONTS / "FiraMono-Medium.ttf"

MAX_BYTES = 2_500_000
CAPTION_H = 46
BAR_BG = (11, 15, 20)
BAR_LINE = (255, 140, 40)  # the product mark's orange
BAR_TEXT = (240, 246, 252)
BAR_DIM = (139, 148, 158)
RING = (255, 140, 40)

MOVE_MS = 520  # pointer travel time
MOVE_STEP_MS = 40
CLICK_RING_MS = 420
TARGET_MS = 12_000  # a reel longer than this plays faster…
MAX_SPEED = 1.5  # …but never more than this


def screenshots_module():
    """tools/make-screenshots.py (hyphenated, so loaded by path): the TUI palette and
    block-glyph table are shared, so the manual's terminal matches the README's."""
    spec = importlib.util.spec_from_file_location(
        "make_screenshots", ROOT / "tools" / "make-screenshots.py"
    )
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def font(path, size):
    return ImageFont.truetype(str(path), size)


# ---- the terminal (TUI reels) ----


class Terminal:
    """Rasterize a ratatui buffer dump (rows of [symbol, fg, bg, modifiers]) with the
    bundled Fira Mono; block, braille and box-drawing glyphs are drawn as geometry so
    rows join without seams whatever the font carries."""

    CELL_W = 9
    CELL_H = 19
    PAD = 10
    FONT_SIZE = 15

    def __init__(self):
        self.ms = screenshots_module()
        self.reg = font(MONO, self.FONT_SIZE)
        self.bold = font(MONO_BOLD, self.FONT_SIZE)

    def rgb(self, hexstr):
        return tuple(int(hexstr[i : i + 2], 16) for i in (1, 3, 5))

    def size(self, rows):
        return (
            len(rows[0]) * self.CELL_W + 2 * self.PAD,
            len(rows) * self.CELL_H + 2 * self.PAD,
        )

    def render(self, rows):
        ms = self.ms
        w, h = self.size(rows)
        img = Image.new("RGB", (w, h), self.rgb(ms.BG_DEFAULT))
        d = ImageDraw.Draw(img)
        cw, chh = self.CELL_W, self.CELL_H
        for y, row in enumerate(rows):
            top = self.PAD + y * chh
            for x, cell in enumerate(row):
                sym = cell[0]
                fg, bg, bold, under, _italic = ms.cell_style(cell)
                left = self.PAD + x * cw
                if bg:
                    d.rectangle([left, top, left + cw - 1, top + chh - 1], fill=self.rgb(bg))
                if sym in (" ", ""):
                    continue
                col = self.rgb(fg)
                if sym in ms.BLOCKS:
                    frac, top_half = ms.BLOCKS[sym]
                    hh = round(chh * frac)
                    y0 = top if top_half else top + chh - hh
                    d.rectangle([left, y0, left + cw - 1, y0 + hh - 1], fill=col)
                elif self.braille(d, sym, left, top, col):
                    pass
                elif self.boxchar(d, sym, left, top, col):
                    pass
                elif self.shape(d, sym, left, top, col):
                    pass
                else:
                    f = self.bold if bold else self.reg
                    d.text((left, top + 1), sym, font=f, fill=col)
                if under:
                    d.line([left, top + chh - 2, left + cw - 1, top + chh - 2], fill=col)
        return img

    def braille(self, d, sym, left, top, col):
        cp = ord(sym[0]) if sym else 0
        if not 0x2800 <= cp <= 0x28FF:
            return False
        bits = cp - 0x2800
        # dot n -> (column, row): 1-3 + 7 left, 4-6 + 8 right.
        dots = [(0, 0), (0, 1), (0, 2), (1, 0), (1, 1), (1, 2), (0, 3), (1, 3)]
        r = 1.6
        for i, (cx, cy) in enumerate(dots):
            if bits & (1 << i):
                px = left + 2.5 + cx * 4.0
                py = top + 2.5 + cy * 4.5
                d.ellipse([px - r, py - r, px + r, py + r], fill=col)
        return True

    def shape(self, d, sym, left, top, col):
        """The few symbols the TUI uses that Fira Mono lacks."""
        cw, ch = self.CELL_W, self.CELL_H
        cy = top + ch / 2
        if sym in ("▶", "▸"):
            s = 0.42 if sym == "▶" else 0.3
            h = ch * s
            d.polygon([(left + 1.5, cy - h), (left + 1.5, cy + h), (left + cw - 1.5, cy)],
                      fill=col)
        elif sym == "⚠":
            d.polygon([(left + cw / 2, top + 3), (left, top + ch - 3), (left + cw, top + ch - 3)],
                      outline=col)
            d.line([left + cw / 2, top + 8, left + cw / 2, top + ch - 8], fill=col)
            d.point((left + cw / 2, top + ch - 5), fill=col)
        elif sym == "⇄":
            y1, y2 = cy - 3, cy + 3
            d.line([left, y1, left + cw - 1, y1], fill=col)
            d.line([left + cw - 4, y1 - 3, left + cw - 1, y1, left + cw - 4, y1 + 3], fill=col)
            d.line([left, y2, left + cw - 1, y2], fill=col)
            d.line([left + 3, y2 - 3, left, y2, left + 3, y2 + 3], fill=col)
        else:
            return False
        return True

    # (left, right, up, down) arms of the light box-drawing set.
    BOX = {
        "─": (1, 1, 0, 0), "│": (0, 0, 1, 1), "┌": (0, 1, 0, 1), "┐": (1, 0, 0, 1),
        "└": (0, 1, 1, 0), "┘": (1, 0, 1, 0), "├": (0, 1, 1, 1), "┤": (1, 0, 1, 1),
        "┬": (1, 1, 0, 1), "┴": (1, 1, 1, 0), "┼": (1, 1, 1, 1), "╭": (0, 1, 0, 1),
        "╮": (1, 0, 0, 1), "╰": (0, 1, 1, 0), "╯": (1, 0, 1, 0),
    }

    def boxchar(self, d, sym, left, top, col):
        arms = self.BOX.get(sym)
        if not arms:
            return False
        cx = left + self.CELL_W // 2
        cy = top + self.CELL_H // 2
        l, r, u, dn = arms
        if l:
            d.line([left, cy, cx, cy], fill=col)
        if r:
            d.line([cx, cy, left + self.CELL_W - 1, cy], fill=col)
        if u:
            d.line([cx, top, cx, cy], fill=col)
        if dn:
            d.line([cx, cy, cx, top + self.CELL_H - 1], fill=col)
        return True


# ---- the overlay ----


def pointer(draw, x, y, pressed=False):
    """A classic arrow pointer with its tip at (x, y)."""
    pts = [(0, 0), (0, 25), (6, 19), (11, 30), (16, 28), (11, 18), (19, 18)]
    poly = [(x + px, y + py) for px, py in pts]
    draw.line(poly + [poly[0]], fill=(0, 0, 0), width=3)
    draw.polygon(poly, fill=(40, 40, 40) if pressed else (255, 255, 255))


def halo(img, x, y):
    """A soft highlight on what is about to be clicked."""
    over = Image.new("RGBA", img.size, (0, 0, 0, 0))
    d = ImageDraw.Draw(over)
    for rad, alpha in ((30, 40), (22, 60), (15, 70)):
        d.ellipse([x - rad, y - rad, x + rad, y + rad], fill=RING + (alpha,))
    d.ellipse([x - 30, y - 30, x + 30, y + 30], outline=RING + (220,), width=2)
    return Image.alpha_composite(img.convert("RGBA"), over).convert("RGB")


def ring(draw, x, y, t):
    """The click ring, t in 0..1 (grows and fades)."""
    rad = 10 + 18 * t
    width = max(1, round(4 * (1 - t)) + 1)
    draw.ellipse([x - rad, y - rad, x + rad, y + rad], outline=RING, width=width)


def caption_bar(base, caption, step, steps, key, cap_font, small, keyf):
    """The app frame with the caption bar under it: the key pressed as a key cap, then
    the caption, then the step counter."""
    out = Image.new("RGB", (base.width, base.height + CAPTION_H), BAR_BG)
    out.paste(base, (0, 0))
    d = ImageDraw.Draw(out)
    y = base.height
    d.line([0, y, base.width, y], fill=BAR_LINE, width=3)
    x = 16
    mid = y + CAPTION_H / 2 + 1
    if key:
        d.text((x, mid), "Press", font=small, fill=BAR_DIM, anchor="lm")
        x += d.textlength("Press", font=small) + 8
        tw = d.textlength(key, font=keyf)
        w = max(30, tw + 18)
        top, bot = y + 7, y + CAPTION_H - 6
        d.rounded_rectangle([x, top + 2, x + w, bot + 2], radius=6, fill=(120, 70, 20))
        d.rounded_rectangle([x, top, x + w, bot], radius=6, fill=(245, 246, 248),
                            outline=BAR_LINE, width=2)
        d.text((x + w / 2, (top + bot) / 2), key, font=keyf, fill=(20, 24, 30), anchor="mm")
        x += w + 14
    d.text((x, mid), caption, font=cap_font, fill=BAR_TEXT, anchor="lm")
    d.text((base.width - 14, mid), f"{step}/{steps}", font=small, fill=BAR_DIM, anchor="rm")
    return out


# ---- a reel ----


class TrayScene:
    """The tray reel's frames. The menu and tooltip are drawn by the desktop, so this lays
    out a neutral panel around what gpuviewer-tray really supplies: its icon pixels for
    each state, and its headline, tooltip lines and menu labels (all from the script)."""

    W, H = 900, 470
    BAR_H = 38
    ICON = 26

    def __init__(self, script):
        self.s = script
        self.sans = font(SANS, 15)
        self.mono = font(MONO, 14)
        self.small = font(SANS, 13)
        n = script["icon_size"]
        self.icons = {
            k: Image.frombytes("RGBA", (n, n), bytes.fromhex(v))
            for k, v in script["icons"].items()
        }
        self.icon_xy = (self.W - 150, (self.BAR_H - self.ICON) // 2)
        self.menu_x = self.W - 150 - 250
        self.row_h = 32
        self.sep_h = 11

    def icon_center(self):
        x, y = self.icon_xy
        return (x + self.ICON / 2, y + self.ICON / 2)

    def rows(self):
        """(top, height, entry) of each menu row."""
        y = self.BAR_H + 8 + 6
        out = []
        for e in self.s["menu"]:
            h = self.row_h if e is not None else self.sep_h
            out.append((y, h, e))
            y += h
        return out

    def cursor(self, target):
        if target is None:
            return None
        if target == "icon":
            return self.icon_center()
        idx = int(target.split(":")[1])
        top, h, _ = self.rows()[idx]
        return (self.menu_x + 120, top + h / 2)

    def paste_icon(self, img, key, xy, size):
        ic = self.icons[key].resize((size, size), Image.LANCZOS)
        img.paste(ic, xy, ic)

    def render(self, scene):
        img = Image.new("RGB", (self.W, self.H), (36, 41, 51))
        d = ImageDraw.Draw(img)
        # Desktop: a soft vertical gradient under a dark panel bar.
        for y in range(self.BAR_H, self.H):
            t = (y - self.BAR_H) / (self.H - self.BAR_H)
            c = tuple(round(a + (b - a) * t) for a, b in zip((44, 52, 66), (26, 30, 38)))
            d.line([0, y, self.W, y], fill=c)
        d.rectangle([0, 0, self.W, self.BAR_H], fill=(16, 18, 22))
        # Neighbouring tray slots: plain placeholders, not anyone's real icons.
        for k in range(3):
            cx = self.W - 110 + k * 32
            d.rounded_rectangle([cx, 11, cx + 16, 27], radius=4, fill=(70, 76, 88))
        if scene["icon"] == "legend":
            x0 = 120
            for k, key in enumerate(["busy", "idle", "throttling", "lost", "unknown"]):
                x = x0 + k * 140
                self.paste_icon(img, key, (x + 30, 150), 64)
                d.text((x + 62, 240), key, font=self.sans, fill=(230, 235, 242), anchor="mm")
            self.paste_icon(img, "busy", self.icon_xy, self.ICON)
            return img
        self.paste_icon(img, scene["icon"], self.icon_xy, self.ICON)
        if scene.get("tooltip"):
            lines = [self.s["headline"]] + self.s["body"]
            w = max(d.textlength(l, font=self.sans) for l in lines) + 28
            x1 = self.icon_xy[0] + self.ICON
            x0 = max(10, x1 - w)
            y0 = self.BAR_H + 10
            h = 18 + 22 * len(lines)
            d.rounded_rectangle([x0, y0, x0 + w, y0 + h], radius=6, fill=(250, 250, 252),
                                outline=(120, 120, 130))
            for k, l in enumerate(lines):
                d.text((x0 + 14, y0 + 11 + 22 * k), l, font=self.sans,
                       fill=(20, 24, 30) if k == 0 else (60, 66, 76))
        menu = scene.get("menu")
        if menu is not None:
            rows = self.rows()
            top = rows[0][0] - 6
            bot = rows[-1][0] + rows[-1][1] + 6
            x0, x1 = self.menu_x, self.menu_x + 300
            d.rounded_rectangle([x0 + 3, top + 4, x1 + 3, bot + 4], radius=8, fill=(10, 10, 12))
            d.rounded_rectangle([x0, top, x1, bot], radius=8, fill=(250, 250, 252),
                                outline=(150, 150, 160))
            for k, (y, h, e) in enumerate(rows):
                if e is None:
                    d.line([x0 + 10, y + h / 2, x1 - 10, y + h / 2], fill=(200, 200, 208))
                    continue
                if menu.get("hover") == k:
                    d.rounded_rectangle([x0 + 5, y + 1, x1 - 5, y + h - 1], radius=5,
                                        fill=(255, 140, 40))
                disabled = k == 0
                col = (120, 124, 132) if disabled else (20, 24, 30)
                tx = x0 + 16
                if e.startswith("☐ "):
                    d.rectangle([tx, y + h / 2 - 6, tx + 12, y + h / 2 + 6], outline=col, width=2)
                    tx += 22
                    e = e[2:]
                d.text((tx, y + h / 2), e, font=self.sans, fill=col, anchor="lm")
        return img


def load_frames(reel_dir, script, term):
    out = []
    scale = script.get("scale", 1)
    if script.get("kind") == "tray":
        scene = TrayScene(script)
        for f in script["frames"]:
            out.append(scene.render(f["scene"]))
            f["cursor"] = scene.cursor(f.get("cursor"))
        return out
    for f in script["frames"]:
        if "png" in f:
            im = Image.open(reel_dir / f["png"]).convert("RGB")
            if scale != 1:
                im = im.resize((im.width // scale, im.height // scale), Image.LANCZOS)
        else:
            im = term.render(json.loads((reel_dir / f["cells"]).read_text()))
        out.append(im)
    return out


_GLYPH_CACHE = {}


def missing_glyphs(text):
    """Characters the caption font (Fira Sans) cannot draw: they render exactly like its
    .notdef box, which is what a character from a Private Use plane draws."""

    def ink(ch):
        if ch not in _GLYPH_CACHE:
            im = Image.new("L", (48, 48))
            ImageDraw.Draw(im).text((4, 4), ch, font=font(SANS, 24), fill=255)
            _GLYPH_CACHE[ch] = im.tobytes()
        return _GLYPH_CACHE[ch]

    notdef = ink("\U000F0000")
    return "".join(sorted({c for c in text if ord(c) > 127 and ink(c) == notdef}))


def compose(reel_dir, term):
    script = json.loads((reel_dir / "script.json").read_text())
    frames = script["frames"]
    images = load_frames(reel_dir, script, term)
    sans = font(SANS, 18)
    small = font(SANS, 15)
    keyf = font(SANS, 18)
    seq = []  # (image, duration_ms)
    prev_cursor = None
    steps = len(frames)
    for i, (f, im) in enumerate(zip(frames, images)):
        # The caption must fit the bar: a long one gets a smaller font, never cut off.
        cap_font = sans
        avail = im.width - 80 - (130 if f.get("key") else 0)
        probe = ImageDraw.Draw(im)
        while probe.textlength(f["caption"], font=cap_font) > avail and cap_font.size > 13:
            cap_font = font(SANS, cap_font.size - 1)
        if probe.textlength(f["caption"], font=cap_font) > avail:
            raise SystemExit(f"{reel_dir.name}: caption too long for the bar: {f['caption']!r}")
        missing = missing_glyphs(f["caption"] + (f.get("key") or ""))
        if missing:
            raise SystemExit(f"{reel_dir.name}: the caption font has no {missing!r} "
                             f"(it would draw as a box): {f['caption']!r}")

        def bar(base, f=f, i=i, cap_font=cap_font):
            return caption_bar(base, f["caption"], i + 1, steps, f.get("key"), cap_font,
                               small, keyf)

        cur = tuple(f["cursor"]) if f.get("cursor") else None
        nxt = frames[i + 1] if i + 1 < len(frames) else None
        # About to click here: highlight the target.
        aiming = (cur and nxt and nxt.get("click")
                  and tuple(nxt.get("cursor") or ()) == cur)
        # Pointer travel: over the PREVIOUS frame (the app has not reacted yet).
        if cur and cur != prev_cursor and i > 0:
            start = prev_cursor or (im.width * 0.5, im.height * 0.92)
            n = max(1, MOVE_MS // MOVE_STEP_MS)
            for k in range(1, n + 1):
                t = 0.5 - math.cos(math.pi * k / n) / 2  # ease in-out
                x = start[0] + (cur[0] - start[0]) * t
                y = start[1] + (cur[1] - start[1]) * t
                base = images[i - 1].copy()
                pointer(ImageDraw.Draw(base), x, y)
                seq.append((bar(base), MOVE_STEP_MS))
        hold = int(f.get("hold_ms", 1500))
        if f.get("click") and cur:
            # Press + ring over the result, then the plain result.
            for k in range(4):
                base = im.copy()
                d = ImageDraw.Draw(base)
                ring(d, cur[0], cur[1], k / 3)
                pointer(d, cur[0], cur[1], pressed=k < 2)
                seq.append((bar(base), CLICK_RING_MS // 4))
            hold = max(200, hold - CLICK_RING_MS)
        base = halo(im, *cur) if aiming else im.copy()
        if cur:
            pointer(ImageDraw.Draw(base), cur[0], cur[1])
        seq.append((bar(base), hold))
        prev_cursor = cur or prev_cursor
    # A long reel plays faster (at most 1.5x) so it loops in about 12 s.
    total = sum(ms for _, ms in seq)
    speed = min(MAX_SPEED, max(1.0, total / TARGET_MS))
    # GIF delays are whole centiseconds, and players stretch anything under 2 cs.
    return script, [(im, max(20, round(ms / speed / 10) * 10)) for im, ms in seq], speed


def ffmpeg_bin():
    for c in (os.environ.get("FFMPEG"), shutil.which("ffmpeg"),
              str(Path.home() / ".local" / "bin" / "ffmpeg")):
        if c and Path(c).exists():
            return c
    raise SystemExit("ffmpeg not found: install it, or set $FFMPEG")


def encode(seq, out_path, colors=256):
    """Palette-optimized GIF: one palette for the whole reel (no flicker), frames stored
    as the rectangles that changed."""
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        lines = []
        for k, (im, ms) in enumerate(seq):
            p = tmp / f"f{k:04d}.png"
            im.save(p)
            # Per file: a 100 fps image demuxer, so no frame is shorter than its own
            # nominal 1/25 s duration (those were silently dropped).
            lines.append(f"file '{p}'\noption framerate 100\nduration {ms / 1000:.3f}\n")
        # The concat demuxer drops the last entry's duration unless it is repeated, and
        # the repeat itself is encoded with a ~10 ms delay: repeating the last frame
        # straight after its own entry left the final step's hold at 10 ms (every reel's
        # last caption flashed by before the loop). A short closing copy carries that
        # cost instead; it is the same picture, so nothing visible is added.
        last = tmp / f"f{len(seq) - 1:04d}.png"
        lines.append(f"file '{last}'\noption framerate 100\nduration 0.020\n")
        lines.append(f"file '{last}'\n")
        (tmp / "list.txt").write_text("".join(lines))
        graph = (
            f"[0:v]split[a][b];[a]palettegen=max_colors={colors}:stats_mode=full[p];"
            "[b][p]paletteuse=dither=none:diff_mode=rectangle"
        )
        subprocess.run(
            [ffmpeg_bin(), "-v", "error", "-y", "-f", "concat", "-safe", "0", "-i",
             str(tmp / "list.txt"), "-filter_complex", graph, "-fps_mode", "vfr",
             "-loop", "0", str(out_path)],
            check=True,
        )
    # Every composed frame must survive encoding (a frame shorter than the demuxer's
    # nominal frame duration used to vanish — the tooltip frame of the tray reel did).
    with Image.open(out_path) as gif:
        n = getattr(gif, "n_frames", 1)
        gif.seek(min(len(seq), n) - 1)
        last_ms = gif.info.get("duration", 0)
    if n != len(seq) + 1:
        raise SystemExit(f"{out_path.name}: {len(seq)} frames composed (+1 closing copy), "
                         f"{n} encoded")
    # The final step keeps its hold (it used to be encoded as 10 ms).
    want = seq[-1][1]
    if abs(last_ms - want) > 10:
        raise SystemExit(f"{out_path.name}: last frame held {last_ms} ms, composed {want} ms")


def main():
    if len(sys.argv) < 3:
        raise SystemExit(__doc__)
    src, dst = Path(sys.argv[1]), Path(sys.argv[2])
    only = set(sys.argv[3:])
    dst.mkdir(parents=True, exist_ok=True)
    term = Terminal()
    reels = sorted(p.parent for p in src.glob("*/script.json"))
    if not reels:
        raise SystemExit(f"no reels under {src} — render the frames first (see --help)")
    failed = []
    for reel in reels:
        if only and reel.name not in only:
            continue
        script, seq, speed = compose(reel, term)
        out = dst / f"{reel.name}.gif"
        colors = 256
        encode(seq, out, colors)
        while out.stat().st_size > MAX_BYTES and colors > 32:
            colors //= 2
            encode(seq, out, colors)
        size = out.stat().st_size
        total = sum(ms for _, ms in seq) / 1000
        print(f"wrote {out} ({size / 1e6:.2f} MB, {total:.1f} s, {len(script['frames'])} steps, "
              f"{colors} colors, {speed:.2f}x)")
        if size > MAX_BYTES:
            failed.append(out.name)
    if failed:
        raise SystemExit(f"over the {MAX_BYTES / 1e6:.1f} MB budget: {', '.join(failed)}")


if __name__ == "__main__":
    main()
