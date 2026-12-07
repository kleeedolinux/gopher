"""Generate the PSD test fixtures in ../src/fixtures (independent of gpaint's own writer).

Run:  python make_psd_fixtures.py

two_layers.psd   8-bit RGB, 12x8 canvas. Bottom to top:
                 "Base"      full canvas, opaque (20,40,60), raw channels
                 group end marker + "Ünïcode ✓" (luni name) at (3,2)-(9,6), ZIP channels,
                 alpha gradient, opacity 128, blend "mul ", hidden  + group header (visible)
gray16.psd       16-bit Grayscale, 6x4 canvas, layers in an "Lr16" block, ZIP with prediction,
                 one layer "G" at (1,1)-(5,3) with value = 0x1000 * (x + 1), alpha 0xFFFF
flat_cmyk.psd    8-bit CMYK, 4x2, no layers, RLE composite (C=255 M=0 Y=255 K=255 -> RGB 255,0,255)
"""
import os
import struct
import zlib

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "src", "fixtures")


def be(fmt, *v):
    return struct.pack(">" + fmt, *v)


def pascal4(name):
    b = bytes([len(name)]) + name
    return b + b"\0" * ((4 - len(b) % 4) % 4)


def block(key, data):
    data += b"\0" * (len(data) % 2)
    return b"8BIM" + key + be("I", len(data)) + data


def luni(name):
    u = name.encode("utf-16-be")
    return block(b"luni", be("I", len(u) // 2) + u)


def record(top, left, bottom, right, chans, key, opacity, flags, name, extra=b""):
    """chans: list of (id, data bytes including the 2-byte compression)."""
    out = be("iiii", top, left, bottom, right) + be("H", len(chans))
    for cid, data in chans:
        out += be("hI", cid, len(data))
    ex = be("I", 0) + be("I", 0) + pascal4(name) + extra
    out += b"8BIM" + key + bytes([opacity, 0, flags, 0]) + be("I", len(ex)) + ex
    return out


def layer_info(records, chan_data, count=None):
    body = be("h", count if count is not None else len(records)) + b"".join(records) + b"".join(chan_data)
    body += b"\0" * (len(body) % 2)
    return body


def header(channels, h, w, depth, mode):
    return b"8BPS" + be("H", 1) + b"\0" * 6 + be("HIIHH", channels, h, w, depth, mode)


def packbits_row(row):
    # Literal-only PackBits (valid, just not compact).
    out = b""
    for i in range(0, len(row), 128):
        chunk = row[i:i + 128]
        out += bytes([len(chunk) - 1]) + chunk
    return out


def two_layers():
    w, h = 12, 8
    raw = lambda v, n: be("H", 0) + bytes([v]) * n
    base = record(0, 0, h, w, [(0, raw(20, w * h)), (1, raw(40, w * h)), (2, raw(60, w * h))], b"norm", 255, 8, b"Base")
    base_data = [raw(20, w * h), raw(40, w * h), raw(60, w * h)]
    lw, lh = 6, 4
    plane = lambda f: bytes(f(x, y) for y in range(lh) for x in range(lw))
    z = lambda p: be("H", 2) + zlib.compress(p, 9)
    a = z(plane(lambda x, y: 40 * x + 15 * y))
    r = z(plane(lambda x, y: 200))
    g = z(plane(lambda x, y: 10 * x))
    b = z(plane(lambda x, y: 255 - 30 * y))
    top = record(2, 3, 2 + lh, 3 + lw, [(-1, a), (0, r), (1, g), (2, b)], b"mul ", 128, 8 | 2, b"Unicode ?", luni("Ünïcode ✓"))
    end = record(0, 0, 0, 0, [(-1, be("H", 0)), (0, be("H", 0)), (1, be("H", 0)), (2, be("H", 0))], b"norm", 255, 8, b"</Layer group>", block(b"lsct", be("I", 3)))
    grp = record(0, 0, 0, 0, [(-1, be("H", 0)), (0, be("H", 0)), (1, be("H", 0)), (2, be("H", 0))], b"pass", 255, 8, b"Group 1", block(b"lsct", be("I", 1) + b"8BIMpass"))
    empty = [be("H", 0)] * 4
    li = layer_info([base, end, top, grp], base_data + empty + [a, r, g, b] + empty)
    lm = be("I", len(li)) + li + be("I", 0)
    # Composite: raw, just the base colour (readers that parse layers never look at it).
    comp = be("H", 0) + bytes([20]) * (w * h) + bytes([40]) * (w * h) + bytes([60]) * (w * h)
    return header(3, h, w, 8, 3) + be("I", 0) + be("I", 0) + be("I", len(lm)) + lm + comp


def gray16():
    w, h = 6, 4
    lw, lh = 4, 2

    def zpred(vals):
        # ZIP with prediction: per row, big-endian 16-bit deltas.
        rows = b""
        for y in range(lh):
            prev = 0
            for x in range(lw):
                v = vals(x, y)
                rows += be("H", (v - prev) & 0xFFFF)
                prev = v
        return be("H", 3) + zlib.compress(rows, 9)

    g = zpred(lambda x, y: 0x1000 * (x + 1))
    a = zpred(lambda x, y: 0xFFFF)
    rec = record(1, 1, 1 + lh, 1 + lw, [(-1, a), (0, g)], b"norm", 255, 8, b"G")
    li = layer_info([rec], [a, g])
    li += b"\0" * ((4 - len(li) % 4) % 4)
    lm = be("I", 0) + be("I", 0) + b"8BIMLr16" + be("I", len(li)) + li
    comp = be("H", 0) + be("H", 0x8000) * (w * h)
    return header(1, h, w, 16, 1) + be("I", 0) + be("I", 0) + be("I", len(lm)) + lm + comp


def flat_cmyk():
    w, h = 4, 2
    rows = []
    for v in (255, 0, 255, 255):
        for _ in range(h):
            rows.append(packbits_row(bytes([v]) * w))
    comp = be("H", 1) + b"".join(be("H", len(r)) for r in rows) + b"".join(rows)
    return header(4, h, w, 8, 4) + be("I", 0) + be("I", 0) + be("I", 0) + comp


os.makedirs(HERE, exist_ok=True)
for name, data in (("two_layers.psd", two_layers()), ("gray16.psd", gray16()), ("flat_cmyk.psd", flat_cmyk())):
    with open(os.path.join(HERE, name), "wb") as fh:
        fh.write(data)
    print(name, len(data), "bytes")
