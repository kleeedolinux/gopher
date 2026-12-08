"""Generate the Gopher icon family: <app>.svg + <app>.ico for every app.

One list of primitives per app drives both the SVG source and the Pillow
rasterizer, so the two cannot drift apart.  Run:  python make_icons.py [sheet.png]

Design space is 256x256.  Small sizes (<= 32 px) are rendered from the same
geometry with slightly heavier strokes so the glyph survives at 16 px.
"""
import io
import math
import os
import struct
import sys

from PIL import Image, ImageDraw

BLACK, AMBER, WHITE = "#0E0F11", "#F5A524", "#F4F1EA"
SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
APPS = ["gshell", "gfiles", "gview", "gnote", "gtask", "gsnap", "gflyout", "gplay", "gpaint", "gopen", "gcalc", "gupdate", "gclip", "gcontrol"]
HERE = os.path.dirname(os.path.abspath(__file__))

# ---- primitives -----------------------------------------------------------
# ("rect", x, y, w, h, r, fill)
# ("circle", cx, cy, r, fill)
# ("line", [(x, y), ...], width, color, closed)   round caps + joins
# ("poly", [(x, y), ...], fill, round)            filled, corners rounded by `round`
# ("arc", cx, cy, r, a0, a1, width, color)        degrees, clockwise on screen, round caps


def glyph(app, b=1.0):
    """Primitives for `app`. `b` is the small-size boldness factor."""
    s = 20 * b  # family stroke weight
    if app == "gshell":
        # logo.svg: M190 92 a74 74 0 1 0 12 58 h-66  (centre 129.5,134.7)
        cx, cy, r = 129.53, 134.73, 74.0
        a0 = math.degrees(math.atan2(92 - cy, 190 - cx))
        a1 = math.degrees(math.atan2(150 - cy, 202 - cx))
        w = 30 * (1 + (b - 1) * 0.5)
        return [
            ("arc", cx, cy, r, a1, a0 + 360, w, AMBER),
            ("line", [(202, 150), (136, 150)], w, AMBER, False),
            ("rect", 112, 150, 18, 34, 5, WHITE),
            ("rect", 134, 150, 18, 34, 5, WHITE),
        ]
    if app == "gfiles":
        return [
            ("rect", 48, 62, 84, 60, 16, AMBER),      # tab
            ("rect", 48, 84, 160, 80, 16, AMBER),     # back
            ("rect", 66, 90, 124, 50, 8, WHITE),      # sheet peeking out
            ("rect", 48, 112, 160, 86, 16, AMBER),    # front
        ]
    if app == "gview":
        return [
            ("circle", 172, 86, 24 * (1 + (b - 1) * 0.5), WHITE),
            ("poly", [(48, 192), (104, 104), (160, 192)], AMBER, 14),
            ("poly", [(120, 192), (166, 136), (208, 192)], AMBER, 14),
        ]
    if app == "gnote":
        if b >= 1.25:  # small sizes: two pixel-aligned lines instead of three
            return [
                ("line", [(72, 52), (150, 52), (186, 88), (186, 204), (72, 204)], s, AMBER, True),
                ("line", [(108, 120), (150, 120)], 17, WHITE, False),
                ("line", [(108, 164), (150, 164)], 17, WHITE, False),
            ]
        t = 16 * b
        return [
            ("line", [(72, 52), (150, 52), (186, 88), (186, 204), (72, 204)], s, AMBER, True),
            ("line", [(100, 112), (158, 112)], t, WHITE, False),
            ("line", [(100, 144), (158, 144)], t, WHITE, False),
            ("line", [(100, 176), (136, 176)], t, WHITE, False),
        ]
    if app == "gtask":
        w = 22 * b
        return [
            ("line", [(44, 136), (82, 136), (108, 70), (144, 190), (168, 136), (190, 136)], w, AMBER, False),
            ("circle", 204, 136, 15 * (1 + (b - 1) * 0.5), WHITE),
        ]
    if app == "gsnap":
        w = 22 * b
        a, z, k = 56, 200, 46
        return [
            ("line", [(a, a + k), (a, a), (a + k, a)], w, AMBER, False),
            ("line", [(z - k, a), (z, a), (z, a + k)], w, AMBER, False),
            ("line", [(z, z - k), (z, z), (z - k, z)], w, AMBER, False),
            ("line", [(a + k, z), (a, z), (a, z - k)], w, AMBER, False),
            ("circle", 128, 128, 26 * (1 + (b - 1) * 0.4), WHITE),
        ]
    if app == "gflyout":
        if b >= 1.25:  # small sizes: 2x2 dots
            prims = [
                ("rect", 48, 60, 160, 144, 24, AMBER),
                ("rect", 72, 104, 112, 78, 6, BLACK),
            ]
            for cy in (126, 160):
                for cx in (104, 152):
                    prims.append(("rect", cx - 11, cy - 11, 22, 22, 4, WHITE))
            return prims
        d = 22 * (1 + (b - 1) * 0.6)
        prims = [
            ("rect", 48, 60, 160, 144, 24, AMBER),
            ("rect", 48 + s, 106, 160 - 2 * s, 98 - s, 8, BLACK),
        ]
        for cy in (130, 164):
            for cx in (92, 128, 164):
                prims.append(("rect", cx - d / 2, cy - d / 2, d, d, 5, WHITE))
        return prims
    if app == "gplay":
        return [("poly", [(92, 68), (192, 128), (92, 188)], AMBER, 18)]
    if app == "gpaint":
        # paint brush: amber handle, white bristles with a drop-shaped tip
        w = 30 * (1 + (b - 1) * 0.5)
        return [
            ("line", [(196, 60), (136, 120)], w, AMBER, False),
            ("poly", [(112, 116), (140, 144), (104, 184), (62, 196), (72, 152)], WHITE, 18),
        ]
    if app == "gopen":
        # "open with": amber frame open at the top-right corner, white arrow leaving through it
        w = 24 * (1 + (b - 1) * 0.5)
        return [
            ("line", [(124, 76), (68, 76), (68, 188), (180, 188), (180, 132)], w, AMBER, False),
            ("line", [(118, 138), (192, 64)], w, WHITE, False),
            ("line", [(146, 64), (192, 64), (192, 110)], w, WHITE, False),
        ]
    if app == "gcalc":
        # operator quad: amber + - x, white =
        if b >= 1.25:  # small sizes: one big plus over an equals sign
            w = 24
            return [
                ("line", [(128, 60), (128, 132)], w, AMBER, False),
                ("line", [(92, 96), (164, 96)], w, AMBER, False),
                ("line", [(84, 164), (172, 164)], w, WHITE, False),
                ("line", [(84, 204), (172, 204)], w, WHITE, False),
            ]
        w = 18 * b
        a, z, k = 90, 166, 24  # quadrant centres, half arm
        d = k * 0.78
        return [
            ("line", [(a - k, a), (a + k, a)], w, AMBER, False),
            ("line", [(a, a - k), (a, a + k)], w, AMBER, False),
            ("line", [(z - k, a), (z + k, a)], w, AMBER, False),
            ("line", [(a - d, z - d), (a + d, z + d)], w, AMBER, False),
            ("line", [(a + d, z - d), (a - d, z + d)], w, AMBER, False),
            ("line", [(z - k, z - 13), (z + k, z - 13)], w, WHITE, False),
            ("line", [(z - k, z + 13), (z + k, z + 13)], w, WHITE, False),
        ]
    if app == "gupdate":
        # update: amber circular arrow (open at the top right), white arrowhead closing the turn
        w = 26 * (1 + (b - 1) * 0.5)
        h = 34 * (1 + (b - 1) * 0.3)
        return [
            ("arc", 128, 132, 62, 15, 270, w, AMBER),
            ("poly", [(132, 70 - h), (132 + h * 1.15, 70), (132, 70 + h)], WHITE, 12),
        ]
    if app == "gclip":
        # clipboard: amber board, white clip on top, dark text lines
        prims = [
            ("rect", 60, 62, 136, 150, 22, AMBER),
            ("rect", 94, 40, 68, 48, 14, WHITE),
        ]
        if b >= 1.25:  # small sizes: one heavy line
            return prims + [("line", [(98, 150), (158, 150)], 22, BLACK, False)]
        t = 15 * b
        return prims + [
            ("line", [(92, 124), (164, 124)], t, BLACK, False),
            ("line", [(92, 160), (140, 160)], t, BLACK, False),
        ]
    if app == "gcontrol":
        # sliders: three amber tracks, each with a white knob (black ring keeps the knob readable)
        w = 20 * (1 + (b - 1) * 0.5)
        r = 19 * (1 + (b - 1) * 0.4)
        prims = []
        for y, kx in ((80, 156), (128, 96), (176, 140)):
            prims.append(("line", [(58, y), (198, y)], w, AMBER, False))
            prims.append(("circle", kx, y, r + 9, BLACK))
            prims.append(("circle", kx, y, r, WHITE))
        return prims
    raise KeyError(app)


TILE = ("rect", 0, 0, 256, 256, 56, BLACK)

# ---- SVG ------------------------------------------------------------------


def f(v):
    return ("%.2f" % v).rstrip("0").rstrip(".")


def svg_prim(p):
    k = p[0]
    if k == "rect":
        _, x, y, w, h, r, c = p
        return '<rect x="%s" y="%s" width="%s" height="%s" rx="%s" fill="%s"/>' % (f(x), f(y), f(w), f(h), f(r), c)
    if k == "circle":
        _, cx, cy, r, c = p
        return '<circle cx="%s" cy="%s" r="%s" fill="%s"/>' % (f(cx), f(cy), f(r), c)
    if k == "line":
        _, pts, w, c, closed = p
        d = "M" + " L".join("%s %s" % (f(x), f(y)) for x, y in pts) + (" Z" if closed else "")
        return ('<path d="%s" fill="none" stroke="%s" stroke-width="%s" '
                'stroke-linecap="round" stroke-linejoin="round"/>') % (d, c, f(w))
    if k == "poly":
        _, pts, c, rnd = p
        d = "M" + " L".join("%s %s" % (f(x), f(y)) for x, y in pts) + " Z"
        return ('<path d="%s" fill="%s" stroke="%s" stroke-width="%s" stroke-linejoin="round"/>'
                % (d, c, c, f(rnd)))
    if k == "arc":
        _, cx, cy, r, a0, a1, w, c = p
        x0, y0 = cx + r * math.cos(math.radians(a0)), cy + r * math.sin(math.radians(a0))
        x1, y1 = cx + r * math.cos(math.radians(a1)), cy + r * math.sin(math.radians(a1))
        large = 1 if (a1 - a0) % 360 > 180 else 0
        return ('<path d="M%s %s A%s %s 0 %d 1 %s %s" fill="none" stroke="%s" stroke-width="%s" '
                'stroke-linecap="round"/>') % (f(x0), f(y0), f(r), f(r), large, f(x1), f(y1), c, f(w))
    raise KeyError(k)


def write_svg(app):
    body = "\n".join("  " + svg_prim(p) for p in [TILE] + glyph(app))
    svg = ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 256 256" width="256" height="256">\n'
           "  <!-- Gopher icon family: %s. Generated by make_icons.py; edit the script, not this file. -->\n"
           "%s\n</svg>\n") % (app, body)
    with open(os.path.join(HERE, app + ".svg"), "w", encoding="utf-8", newline="\n") as fh:
        fh.write(svg)

# ---- raster ---------------------------------------------------------------


def stroke(d, pts, w, c, closed=False):
    if closed:
        pts = pts + [pts[0]]
    d.line(pts, fill=c, width=max(1, round(w)), joint="curve")
    for x, y in pts:
        d.ellipse([x - w / 2, y - w / 2, x + w / 2, y + w / 2], fill=c)


def draw_prim(d, p, k_):
    k = p[0]
    if k == "rect":
        _, x, y, w, h, r, c = p
        d.rounded_rectangle([x * k_, y * k_, (x + w) * k_ - 1, (y + h) * k_ - 1], radius=r * k_, fill=c)
    elif k == "circle":
        _, cx, cy, r, c = p
        d.ellipse([(cx - r) * k_, (cy - r) * k_, (cx + r) * k_, (cy + r) * k_], fill=c)
    elif k == "line":
        _, pts, w, c, closed = p
        stroke(d, [(x * k_, y * k_) for x, y in pts], w * k_, c, closed)
    elif k == "poly":
        _, pts, c, rnd = p
        q = [(x * k_, y * k_) for x, y in pts]
        d.polygon(q, fill=c)
        stroke(d, q, rnd * k_, c, True)
    elif k == "arc":
        _, cx, cy, r, a0, a1, w, c = p
        n = 180
        pts = [((cx + r * math.cos(math.radians(a0 + (a1 - a0) * i / n))) * k_,
                (cy + r * math.sin(math.radians(a0 + (a1 - a0) * i / n))) * k_) for i in range(n + 1)]
        stroke(d, pts, w * k_, c)


def boldness(size):
    return 1.45 if size <= 16 else 1.35 if size <= 20 else 1.25 if size <= 24 else 1.12 if size <= 32 else 1.0


def render(app, size):
    ss = 2048 if size >= 128 else size * 32  # supersample
    k = ss / 256.0
    glyphs = Image.new("RGBA", (ss, ss), (0, 0, 0, 0))
    d = ImageDraw.Draw(glyphs)
    draw_prim(d, TILE, k)
    for p in glyph(app, boldness(size)):
        draw_prim(d, p, k)
    return glyphs.resize((size, size), Image.LANCZOS)

# ---- ICO ------------------------------------------------------------------


def dib(img):
    """32-bpp BMP icon image (BITMAPINFOHEADER + XOR bitmap + 1-bpp AND mask)."""
    w, h = img.size
    px = img.transpose(Image.FLIP_TOP_BOTTOM).tobytes("raw", "BGRA")
    row = ((w + 31) // 32) * 4
    mask = bytearray(row * h)
    alpha = img.transpose(Image.FLIP_TOP_BOTTOM).getchannel("A").tobytes()
    for y in range(h):
        for x in range(w):
            if alpha[y * w + x] == 0:
                mask[y * row + x // 8] |= 0x80 >> (x % 8)
    head = struct.pack("<IiiHHIIiiII", 40, w, h * 2, 1, 32, 0, len(px) + len(mask), 0, 0, 0, 0)
    return head + px + bytes(mask)


def write_ico(app, images):
    blobs = []
    for im in images:
        if im.width >= 256:
            buf = io.BytesIO()
            im.save(buf, "PNG", optimize=True)
            blobs.append(buf.getvalue())
        else:
            blobs.append(dib(im))
    out = struct.pack("<HHH", 0, 1, len(images))
    off = 6 + 16 * len(images)
    for im, blob in zip(images, blobs):
        out += struct.pack("<BBBBHHII", im.width & 255, im.height & 255, 0, 0, 1, 32, len(blob), off)
        off += len(blob)
    with open(os.path.join(HERE, app + ".ico"), "wb") as fh:
        fh.write(out + b"".join(blobs))

# ---- contact sheet --------------------------------------------------------


def sheet(path, rendered):
    cell, pad = 272, 16
    rows = [16, 32, 256]
    W = pad + len(APPS) * cell
    band = pad + 16 * 6 + pad + 32 * 3 + pad + 16 + pad + 32 + pad + 256 + pad
    out = Image.new("RGB", (W, band * 2), "#1B1D21")
    ImageDraw.Draw(out).rectangle([0, band, W, band * 2], fill="#E9E9EC")
    for bi in range(2):
        y = bi * band + pad
        # magnified 16 px (x6) and 32 px (x3) so pixel-level legibility can be judged
        for size, mag in ((16, 6), (32, 3)):
            for i, app in enumerate(APPS):
                im = rendered[app][size].resize((size * mag, size * mag), Image.NEAREST)
                out.paste(im, (pad + i * cell, y), im)
            y += size * mag + pad
        for size in rows:
            for i, app in enumerate(APPS):
                im = rendered[app][size]
                out.paste(im, (pad + i * cell, y), im)
            y += size + pad
    out.save(path)


def main():
    # Usage: make_icons.py [app ...] [sheet.png]   (no app names = regenerate every icon)
    only = [a for a in sys.argv[1:] if a in APPS]
    sheets = [a for a in sys.argv[1:] if a not in APPS]
    rendered = {}
    for app in APPS:
        rendered[app] = {s: render(app, s) for s in SIZES}
        if only and app not in only:
            continue
        write_svg(app)
        write_ico(app, [rendered[app][s] for s in SIZES])
    if sheets:
        sheet(sheets[0], rendered)


if __name__ == "__main__":
    main()
