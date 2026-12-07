//! Adobe Photoshop `.psd` / `.psb` reading and `.psd` writing, hand-written from the public
//! file format specification. No Win32 types.
//!
//! **Reading** (`decode`): PSD and PSB, 8 and 16 bits per channel (16 is reduced to 8),
//! RGB, Grayscale/Duotone and CMYK layers (converted to RGB); Indexed files via their
//! composite. Every pixel layer becomes a gpaint layer with its name (Unicode `luni` name
//! preferred), position, transparency channel, visibility, opacity, "lock transparency"
//! flag and blend mode (norm, mul, scrn, over, dark, lite, diff, lddg; anything else becomes
//! Normal). Channel data may be raw, PackBits, ZIP or ZIP with prediction. Group markers
//! (`lsct`) are dropped and their children stay in order; a hidden group hides its children
//! and a group's opacity is multiplied into them. If the file has no layer section, or it
//! cannot be parsed, the merged composite is loaded as a single layer.
//!
//! **Not supported** (ignored on reading): layer masks and vector masks, clipping groups,
//! adjustment / fill layers (they arrive as empty layers), layer effects, smart-object and
//! text data (their rasterized pixels are used), 32-bit float, Lab and Multichannel layers,
//! pixels of a layer that lie outside the canvas, blend modes gpaint does not have.
//!
//! **Writing** (`encode`): 8-bit RGB, one PSD layer per gpaint layer (Pascal + `luni` name,
//! opacity, visibility, lock-transparency flag, blend key, transparency channel, PackBits),
//! followed by the flattened composite (with an alpha channel when the picture has
//! transparency), so Photoshop, GIMP, Krita, Photopea and viewers that only read the
//! composite all open it.

use crate::doc::Document;
use crate::geom::Rect;
use crate::px::Blend;
use crate::tiles::{size_ok, try_vec, Layer, Surface, MAX_PIXELS};
use std::sync::Arc;

// ---------- big-endian reader ----------

struct Rd<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.d.get(self.p..self.p.checked_add(n)?)?;
        self.p += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]))
    }
    fn i16(&mut self) -> Option<i16> {
        self.u16().map(|v| v as i16)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    fn u64(&mut self) -> Option<u64> {
        let (hi, lo) = (self.u32()? as u64, self.u32()? as u64);
        Some(hi << 32 | lo)
    }
    /// Section length: u32 in PSD, u64 in PSB.
    fn len(&mut self, big: bool) -> Option<usize> {
        if big {
            usize::try_from(self.u64()?).ok()
        } else {
            Some(self.u32()? as usize)
        }
    }
    /// A sub-reader over the next `n` bytes (and skip them here).
    fn sub(&mut self, n: usize) -> Option<Rd<'a>> {
        Some(Rd { d: self.take(n)?, p: 0 })
    }
    fn left(&self) -> usize {
        self.d.len().saturating_sub(self.p)
    }
}

/// PackBits: fill `out` from `src`. `None` when `src` runs out or a run overruns `out`.
fn unpackbits(src: &[u8], out: &mut [u8]) -> Option<()> {
    let (mut i, mut o) = (0usize, 0usize);
    while o < out.len() {
        let n = *src.get(i)? as i8;
        i += 1;
        if n >= 0 {
            let len = n as usize + 1;
            out.get_mut(o..o + len)?.copy_from_slice(src.get(i..i + len)?);
            i += len;
            o += len;
        } else if n != -128 {
            let len = (1 - n as i32) as usize;
            out.get_mut(o..o + len)?.fill(*src.get(i)?);
            i += 1;
            o += len;
        }
    }
    Some(())
}

/// PackBits encoder for one row.
fn packbits(row: &[u8], out: &mut Vec<u8>) {
    let n = row.len();
    let mut i = 0;
    while i < n {
        // Length of the run starting at i.
        let mut run = 1;
        while i + run < n && run < 128 && row[i + run] == row[i] {
            run += 1;
        }
        if run >= 3 {
            out.push((257 - run) as u8);
            out.push(row[i]);
            i += run;
        } else {
            // Literal stretch up to the next run of 3 or more.
            let start = i;
            while i < n && i - start < 128 {
                if i + 2 < n && row[i] == row[i + 1] && row[i] == row[i + 2] {
                    break;
                }
                i += 1;
            }
            out.push((i - start - 1) as u8);
            out.extend_from_slice(&row[start..i]);
        }
    }
}

// ---------- inflate (for ZIP-compressed channels) ----------

struct Bits<'a> {
    d: &'a [u8],
    p: usize,
    buf: u32,
    n: u32,
}

impl Bits<'_> {
    fn bits(&mut self, need: u32) -> Option<u32> {
        while self.n < need {
            self.buf |= (*self.d.get(self.p)? as u32) << self.n;
            self.p += 1;
            self.n += 8;
        }
        let v = self.buf & ((1u32 << need) - 1);
        self.buf >>= need;
        self.n -= need;
        Some(v)
    }
}

struct Huff {
    count: [u16; 16],
    symbol: Vec<u16>,
}

fn huff(lengths: &[u8]) -> Huff {
    let mut count = [0u16; 16];
    for &l in lengths {
        count[(l & 15) as usize] += 1;
    }
    count[0] = 0;
    let mut offs = [0u16; 16];
    for i in 1..16 {
        offs[i] = offs[i - 1] + count[i - 1];
    }
    let mut symbol = vec![0u16; lengths.len()];
    for (s, &l) in lengths.iter().enumerate() {
        if l != 0 {
            if let Some(slot) = symbol.get_mut(offs[(l & 15) as usize] as usize) {
                *slot = s as u16;
            }
            offs[(l & 15) as usize] += 1;
        }
    }
    Huff { count, symbol }
}

fn sym(b: &mut Bits, h: &Huff) -> Option<u16> {
    let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
    for len in 1..16 {
        code |= b.bits(1)? as i32;
        let count = h.count[len] as i32;
        if code - count < first {
            return h.symbol.get((index + (code - first)) as usize).copied();
        }
        index += count;
        first += count;
        first <<= 1;
        code <<= 1;
    }
    None
}

/// Decompress a zlib stream into exactly `want` bytes (more output is an error, which also
/// bounds memory for hostile input).
fn inflate(src: &[u8], want: usize) -> Option<Vec<u8>> {
    const LBASE: [u16; 29] = [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
    const LEXT: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
    const DBASE: [u16; 30] = [1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577];
    const DEXT: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(want).ok()?;
    let mut b = Bits { d: src.get(2..)?, p: 0, buf: 0, n: 0 };
    loop {
        let last = b.bits(1)?;
        match b.bits(2)? {
            0 => {
                b.buf = 0;
                b.n = 0;
                let len = *b.d.get(b.p)? as usize | (*b.d.get(b.p + 1)? as usize) << 8;
                b.p += 4;
                let chunk = b.d.get(b.p..b.p + len)?;
                if out.len() + len > want {
                    return None;
                }
                out.extend_from_slice(chunk);
                b.p += len;
            }
            t @ (1 | 2) => {
                let (lh, dh) = if t == 1 {
                    let mut l = [8u8; 288];
                    l[144..256].fill(9);
                    l[256..280].fill(7);
                    (huff(&l), huff(&[5u8; 30]))
                } else {
                    let (nl, nd, nc) = (b.bits(5)? as usize + 257, b.bits(5)? as usize + 1, b.bits(4)? as usize + 4);
                    if nl > 286 || nd > 30 {
                        return None;
                    }
                    let mut cl = [0u8; 19];
                    for &o in ORDER.iter().take(nc) {
                        cl[o] = b.bits(3)? as u8;
                    }
                    let ch = huff(&cl);
                    let mut l = [0u8; 316];
                    let mut i = 0;
                    while i < nl + nd {
                        let s = sym(&mut b, &ch)?;
                        let (val, rep) = match s {
                            0..=15 => (s as u8, 1),
                            16 => (*l.get(i.checked_sub(1)?)?, 3 + b.bits(2)? as usize),
                            17 => (0, 3 + b.bits(3)? as usize),
                            _ => (0, 11 + b.bits(7)? as usize),
                        };
                        l.get_mut(i..i + rep)?.fill(val);
                        i += rep;
                    }
                    if i != nl + nd {
                        return None;
                    }
                    (huff(&l[..nl]), huff(&l[nl..nl + nd]))
                };
                loop {
                    let s = sym(&mut b, &lh)? as usize;
                    if s < 256 {
                        if out.len() >= want {
                            return None;
                        }
                        out.push(s as u8);
                    } else if s == 256 {
                        break;
                    } else {
                        let k = s - 257;
                        let len = *LBASE.get(k)? as usize + b.bits(*LEXT.get(k)? as u32)? as usize;
                        let ds = sym(&mut b, &dh)? as usize;
                        let dist = *DBASE.get(ds)? as usize + b.bits(*DEXT.get(ds)? as u32)? as usize;
                        if dist > out.len() || out.len() + len > want {
                            return None;
                        }
                        let start = out.len() - dist;
                        for i in 0..len {
                            let v = out[start + i];
                            out.push(v);
                        }
                    }
                }
            }
            _ => return None,
        }
        if last == 1 {
            break;
        }
    }
    (out.len() == want).then_some(out)
}

// ---------- reading ----------

const BLEND_KEYS: [(&[u8; 4], Blend); 8] =
    [(b"norm", Blend::Normal), (b"mul ", Blend::Multiply), (b"scrn", Blend::Screen), (b"over", Blend::Overlay), (b"dark", Blend::Darken), (b"lite", Blend::Lighten), (b"diff", Blend::Difference), (b"lddg", Blend::Add)];

struct Rec {
    rect: Rect,
    /// (channel id, byte length of its data)
    chans: Vec<(i16, usize)>,
    blend: Blend,
    opacity: u8,
    flags: u8,
    name: String,
    /// 0 = normal layer, 1/2 = group header, 3 = group end marker
    divider: u32,
}

/// One channel's pixels as 8-bit samples, `w * h` bytes.
fn read_plane(data: &[u8], w: usize, h: usize, bps: usize, big: bool) -> Option<Vec<u8>> {
    let mut r = Rd { d: data, p: 0 };
    let comp = r.u16()?;
    let row = w.checked_mul(bps)?;
    let total = row.checked_mul(h)?;
    let mut raw = try_vec(total, 0u8)?;
    match comp {
        0 => raw.copy_from_slice(r.take(total)?),
        1 => {
            let mut sizes = Vec::new();
            sizes.try_reserve_exact(h).ok()?;
            for _ in 0..h {
                sizes.push(if big { r.u32()? as usize } else { r.u16()? as usize });
            }
            for (y, &n) in sizes.iter().enumerate() {
                unpackbits(r.take(n)?, raw.get_mut(y * row..(y + 1) * row)?)?;
            }
        }
        2 | 3 => {
            raw = inflate(r.take(r.left())?, total)?;
            if comp == 3 {
                // Undo the horizontal delta prediction, row by row.
                for line in raw.chunks_exact_mut(row.max(1)) {
                    if bps == 1 {
                        for i in 1..line.len() {
                            line[i] = line[i].wrapping_add(line[i - 1]);
                        }
                    } else {
                        for i in 1..w {
                            let prev = u16::from_be_bytes([line[i * 2 - 2], line[i * 2 - 1]]);
                            let cur = u16::from_be_bytes([line[i * 2], line[i * 2 + 1]]).wrapping_add(prev);
                            line[i * 2..i * 2 + 2].copy_from_slice(&cur.to_be_bytes());
                        }
                    }
                }
            }
        }
        _ => return None,
    }
    if bps == 1 {
        return Some(raw);
    }
    // 16 bits per sample, big-endian: keep the high byte.
    let mut out = try_vec(w.checked_mul(h)?, 0u8)?;
    for (o, s) in out.iter_mut().zip(raw.chunks_exact(bps)) {
        *o = s[0];
    }
    Some(out)
}

/// Combine colour planes into straight 0xAARRGGBB pixels. `mode`: 1 grey, 3 RGB, 4 CMYK.
fn combine(mode: u16, planes: &[Option<Vec<u8>>; 4], alpha: Option<&Vec<u8>>, n: usize, out: &mut [u32]) {
    let at = |p: &Option<Vec<u8>>, i: usize, def: u8| p.as_ref().and_then(|v| v.get(i)).copied().unwrap_or(def) as u32;
    for (i, o) in out.iter_mut().enumerate().take(n) {
        let a = alpha.and_then(|v| v.get(i)).copied().unwrap_or(255) as u32;
        let (r, g, b) = match mode {
            1 | 8 => {
                let v = at(&planes[0], i, 0);
                (v, v, v)
            }
            4 => {
                // Stored inverted: 255 = no ink.
                let k = at(&planes[3], i, 255);
                (at(&planes[0], i, 255) * k / 255, at(&planes[1], i, 255) * k / 255, at(&planes[2], i, 255) * k / 255)
            }
            _ => (at(&planes[0], i, 0), at(&planes[1], i, 0), at(&planes[2], i, 0)),
        };
        *o = a << 24 | r << 16 | g << 8 | b;
    }
}

/// Parse a "layer info" block (records + channel data) into gpaint layers.
fn read_layers(r: &mut Rd, big: bool, bps: usize, mode: u16, cw: i32, ch: i32) -> Option<Vec<Layer>> {
    let count = r.i16()?.unsigned_abs() as usize;
    if count == 0 || count > 8192 {
        return None;
    }
    let mut recs: Vec<Rec> = Vec::new();
    for _ in 0..count {
        let (top, left, bottom, right) = (r.i32()?, r.i32()?, r.i32()?, r.i32()?);
        let nch = r.u16()? as usize;
        if nch > 64 {
            return None;
        }
        let mut chans = Vec::new();
        for _ in 0..nch {
            chans.push((r.i16()?, r.len(big)?));
        }
        let sig = r.take(4)?;
        if sig != b"8BIM" {
            return None;
        }
        let key = r.take(4)?;
        let blend = BLEND_KEYS.iter().find(|k| k.0 == key).map(|k| k.1).unwrap_or(Blend::Normal);
        let (opacity, _clip, flags, _fill) = (r.u8()?, r.u8()?, r.u8()?, r.u8()?);
        let extra_len = r.u32()? as usize;
        let mut ex = r.sub(extra_len)?;
        let n = ex.u32()? as usize;
        ex.take(n)?; // layer mask data (ignored)
        let n = ex.u32()? as usize;
        ex.take(n)?; // blending ranges
        let nlen = ex.u8()? as usize;
        let mut name: String = ex.take(nlen)?.iter().map(|&b| b as char).collect();
        ex.take((4 - (nlen + 1) % 4) % 4)?;
        let mut divider = 0;
        // Tagged blocks: Unicode name, group markers.
        while ex.left() >= 12 {
            let s = ex.take(4)?;
            if s != b"8BIM" && s != b"8B64" {
                break;
            }
            let key = ex.take(4)?;
            let wide = big && matches!(key, b"LMsk" | b"Lr16" | b"Lr32" | b"Layr" | b"Mt16" | b"Mt32" | b"Mtrn" | b"Alph" | b"FMsk" | b"lnk2" | b"FEid" | b"FXid" | b"PxSD");
            let len = if wide { usize::try_from(ex.u64()?).ok()? } else { ex.u32()? as usize };
            let Some(mut body) = ex.sub(len.min(ex.left())) else { break };
            match key {
                b"luni" => {
                    let n = body.u32()? as usize;
                    if let Some(raw) = body.take(n.checked_mul(2)?) {
                        let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).take_while(|&u| u != 0).collect();
                        let s = String::from_utf16_lossy(&units);
                        if !s.is_empty() {
                            name = s;
                        }
                    }
                }
                b"lsct" | b"lsdk" => divider = body.u32().unwrap_or(0),
                _ => {}
            }
        }
        // i32 arithmetic on file values: go through i64.
        let (lw, lh) = (right as i64 - left as i64, bottom as i64 - top as i64);
        if lw < 0 || lh < 0 || lw > 300_000 || lh > 300_000 || lw * lh > MAX_PIXELS {
            return None;
        }
        recs.push(Rec { rect: Rect::new(left, top, right, bottom), chans, blend, opacity, flags, name, divider });
    }
    // Channel image data, in record order.
    let mut out: Vec<Layer> = Vec::new();
    // Group bookkeeping: index in `out` where each open group started.
    let mut groups: Vec<usize> = Vec::new();
    for rec in &recs {
        let (lw, lh) = (rec.rect.w() as usize, rec.rect.h() as usize);
        let mut planes: [Option<Vec<u8>>; 4] = [None, None, None, None];
        let mut alpha: Option<Vec<u8>> = None;
        for &(id, len) in &rec.chans {
            let data = r.take(len)?;
            if rec.divider != 0 || lw == 0 || lh == 0 || !(-1..=3).contains(&id) {
                continue; // group markers, empty layers, masks
            }
            let p = read_plane(data, lw, lh, bps, big)?;
            if id == -1 {
                alpha = Some(p);
            } else {
                planes[id as usize] = Some(p);
            }
        }
        match rec.divider {
            3 => {
                groups.push(out.len());
                continue;
            }
            1 | 2 => {
                // Group header (stored above its children): apply its visibility and opacity.
                let start = groups.pop().unwrap_or(out.len());
                for l in out.iter_mut().skip(start) {
                    if rec.flags & 2 != 0 {
                        l.visible = false;
                    }
                    l.opacity = ((l.opacity as u32 * rec.opacity as u32 + 127) / 255) as u8;
                }
                continue;
            }
            _ => {}
        }
        let mut l = Layer::new(cw, ch, &rec.name)?;
        l.visible = rec.flags & 2 == 0;
        l.lock_alpha = rec.flags & 1 != 0;
        l.opacity = ((rec.opacity as u32 * 100 + 127) / 255) as u8;
        l.blend = rec.blend;
        if lw > 0 && lh > 0 {
            let mut s = Surface::new(lw as i32, lh as i32)?;
            let n = s.px.len();
            combine(mode, &planes, alpha.as_ref(), n, &mut s.px);
            if !l.write_rect(rec.rect.x0, rec.rect.y0, &s) {
                return None;
            }
        }
        out.push(l);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// The merged composite as a straight-alpha surface.
fn read_composite(r: &mut Rd, big: bool, nch: usize, w: i32, h: i32, bps: usize, mode: u16, palette: &[u8]) -> Option<Surface> {
    let rle = match r.u16()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let colors = match mode {
        1 | 2 | 8 => 1,
        3 => 3,
        4 => 4,
        _ => return None,
    };
    if nch < colors {
        return None;
    }
    // One spare channel is taken as transparency (not for indexed images).
    let used = if nch > colors && mode != 2 { colors + 1 } else { colors };
    let (wu, hu) = (w as usize, h as usize);
    let row = wu.checked_mul(bps)?;
    let mut sizes = Vec::new();
    if rle {
        let rows = nch.checked_mul(hu)?;
        sizes.try_reserve_exact(rows).ok()?;
        for _ in 0..rows {
            sizes.push(if big { r.u32()? as usize } else { r.u16()? as usize });
        }
    }
    let mut planes: [Option<Vec<u8>>; 4] = [None, None, None, None];
    let mut alpha: Option<Vec<u8>> = None;
    let mut line = try_vec(row, 0u8)?;
    for c in 0..used {
        let mut plane = try_vec(wu.checked_mul(hu)?, 0u8)?;
        for y in 0..hu {
            let src = if rle {
                unpackbits(r.take(*sizes.get(c * hu + y)?)?, &mut line)?;
                &line[..]
            } else {
                r.take(row)?
            };
            for (d, s) in plane.get_mut(y * wu..(y + 1) * wu)?.iter_mut().zip(src.chunks_exact(bps)) {
                *d = s[0];
            }
        }
        if c < colors {
            planes[c] = Some(plane);
        } else {
            alpha = Some(plane);
        }
    }
    let mut s = Surface::new(w, h)?;
    let n = s.px.len();
    if mode == 2 {
        if palette.len() < 768 {
            return None;
        }
        let idx = planes[0].as_ref()?;
        for (o, &i) in s.px.iter_mut().zip(idx.iter()) {
            let i = i as usize;
            *o = 0xFF00_0000 | (palette[i] as u32) << 16 | (palette[256 + i] as u32) << 8 | palette[512 + i] as u32;
        }
    } else {
        combine(mode, &planes, alpha.as_ref(), n, &mut s.px);
    }
    Some(s)
}

pub fn is_psd(data: &[u8]) -> bool {
    data.starts_with(b"8BPS")
}

/// Read a PSD/PSB file into a layered document.
pub fn decode(data: &[u8]) -> Result<Document, &'static str> {
    decode_impl(data, true)
}

/// Read only the merged composite (what viewers that ignore layers see).
#[cfg(test)]
pub fn decode_flat(data: &[u8]) -> Result<Document, &'static str> {
    decode_impl(data, false)
}

fn decode_impl(data: &[u8], want_layers: bool) -> Result<Document, &'static str> {
    const TRUNC: &str = "the file is damaged or incomplete";
    let mut r = Rd { d: data, p: 0 };
    if r.take(4) != Some(b"8BPS") {
        return Err("not a Photoshop file");
    }
    let big = match r.u16() {
        Some(1) => false,
        Some(2) => true,
        _ => return Err("unknown Photoshop file version"),
    };
    r.take(6).ok_or(TRUNC)?;
    let nch = r.u16().ok_or(TRUNC)? as usize;
    let (h, w) = (r.u32().ok_or(TRUNC)?, r.u32().ok_or(TRUNC)?);
    let (depth, mode) = (r.u16().ok_or(TRUNC)?, r.u16().ok_or(TRUNC)?);
    if w > i32::MAX as u32 || h > i32::MAX as u32 || !size_ok(w as i32, h as i32) {
        return Err("the image is larger than gpaint can edit");
    }
    let (w, h) = (w as i32, h as i32);
    let bps = match depth {
        8 => 1,
        16 => 2,
        _ => return Err("only 8 and 16 bits per channel are supported"),
    };
    let n = r.u32().ok_or(TRUNC)? as usize;
    let palette = r.take(n).ok_or(TRUNC)?;
    let n = r.u32().ok_or(TRUNC)? as usize;
    r.take(n).ok_or(TRUNC)?; // image resources
    let n = r.len(big).ok_or(TRUNC)?;
    let mut lm = r.sub(n).ok_or(TRUNC)?;
    // Layers: in the layer info block, or (16-bit files) in an "Lr16" tagged block after it.
    let mut layers: Option<Vec<Layer>> = None;
    if want_layers && matches!(mode, 1 | 3 | 4 | 8) && lm.left() > 0 {
        layers = (|| {
            let n = lm.len(big)?;
            if n > 0 {
                let mut li = lm.sub(n)?;
                return read_layers(&mut li, big, bps, mode, w, h);
            }
            let n = lm.u32()? as usize;
            lm.take(n)?; // global layer mask info
            while lm.left() >= 12 {
                let s = lm.take(4)?;
                if s != b"8BIM" && s != b"8B64" {
                    return None;
                }
                let key = lm.take(4)?;
                let wide = big && matches!(key, b"LMsk" | b"Lr16" | b"Lr32" | b"Layr" | b"Mt16" | b"Mt32" | b"Mtrn" | b"Alph" | b"FMsk" | b"lnk2" | b"FEid" | b"FXid" | b"PxSD");
                let len = if wide { usize::try_from(lm.u64()?).ok()? } else { lm.u32()? as usize };
                let mut body = lm.sub(len)?;
                lm.take((4 - len % 4) % 4);
                if key == b"Lr16" || key == b"Layr" {
                    return read_layers(&mut body, big, bps, mode, w, h);
                }
            }
            None
        })();
    }
    let layers = match layers {
        Some(l) => l,
        None => {
            let s = read_composite(&mut r, big, nch, w, h, bps, mode, palette).ok_or(match mode {
                1..=4 | 8 => TRUNC,
                _ => "this color mode (Lab, Multichannel, Bitmap) is not supported",
            })?;
            vec![Layer::from_surface(&s, "Background").ok_or("not enough memory")?]
        }
    };
    let active = layers.len() - 1;
    Ok(Document { w, h, layers: layers.into_iter().map(Arc::new).collect(), active, sel: None })
}

// ---------- writing ----------

struct Wr {
    b: Vec<u8>,
    ok: bool,
}

impl Wr {
    fn put(&mut self, d: &[u8]) {
        if !self.ok {
            return;
        }
        if self.b.capacity() - self.b.len() < d.len() && self.b.try_reserve(d.len().max(1 << 16)).is_err() {
            self.ok = false;
            return;
        }
        self.b.extend_from_slice(d);
    }
    fn u16(&mut self, v: u16) {
        self.put(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.put(&v.to_be_bytes());
    }
    fn patch_u32(&mut self, at: usize, v: u32) {
        if let Some(d) = self.b.get_mut(at..at + 4) {
            d.copy_from_slice(&v.to_be_bytes());
        }
    }
    fn patch_u16(&mut self, at: usize, v: u16) {
        if let Some(d) = self.b.get_mut(at..at + 2) {
            d.copy_from_slice(&v.to_be_bytes());
        }
    }
}

/// Write one channel of `s` (shift selects the byte) as PackBits: the compression word, the
/// row length table, then the rows. Returns false when a row does not fit the format.
fn write_channel(out: &mut Wr, s: &Surface, shift: u32) -> bool {
    let (w, h) = (s.w as usize, s.h as usize);
    out.u16(1);
    let table = out.b.len();
    for _ in 0..h {
        out.u16(0);
    }
    let mut row = vec![0u8; w];
    let mut packed: Vec<u8> = Vec::new();
    for y in 0..h {
        for (d, p) in row.iter_mut().zip(s.row(y as i32).iter()) {
            *d = (p >> shift) as u8;
        }
        packed.clear();
        packbits(&row, &mut packed);
        if packed.len() > u16::MAX as usize {
            return false;
        }
        out.patch_u16(table + y * 2, packed.len() as u16);
        out.put(&packed);
    }
    out.ok
}

/// Serialize the document as an 8-bit RGB PSD. `None` if memory ran out or it cannot be
/// represented (more than 30000 pixels on a side).
pub fn encode(doc: &Document) -> Option<Vec<u8>> {
    if doc.w > 30000 || doc.h > 30000 || doc.layers.is_empty() {
        return None;
    }
    let mut flat = crate::comp::flatten_doc(doc)?;
    flat.unpremultiply();
    let transparent = flat.px.iter().any(|&p| p >> 24 != 255);
    if transparent {
        // Viewers that ignore the alpha channel should see white, not black.
        for p in flat.px.iter_mut() {
            if *p >> 24 == 0 {
                *p = 0x00FF_FFFF;
            }
        }
    }
    let mut o = Wr { b: Vec::new(), ok: true };
    o.put(b"8BPS");
    o.u16(1);
    o.put(&[0; 6]);
    o.u16(if transparent { 4 } else { 3 });
    o.u32(doc.h as u32);
    o.u32(doc.w as u32);
    o.u16(8);
    o.u16(3); // RGB
    o.u32(0); // colour mode data
    o.u32(0); // image resources
    let lm_len_at = o.b.len();
    o.u32(0);
    let li_len_at = o.b.len();
    o.u32(0);
    // A negative count says: the composite's first alpha channel is its transparency.
    let n = doc.layers.len().min(8000) as i16;
    o.u16((if transparent { -n } else { n }) as u16);
    // Layer records.
    let mut bounds = Vec::new();
    let mut len_slots = Vec::new();
    for l in doc.layers.iter().take(n as usize) {
        let b = l.bounds();
        bounds.push(b);
        for v in [b.y0, b.x0, b.y1, b.x1] {
            o.u32(v as u32);
        }
        o.u16(4);
        let mut slots = [0usize; 4];
        for (k, id) in [-1i16, 0, 1, 2].iter().enumerate() {
            o.u16(*id as u16);
            slots[k] = o.b.len();
            o.u32(0);
        }
        len_slots.push(slots);
        o.put(b"8BIM");
        o.put(BLEND_KEYS.iter().find(|k| k.1 == l.blend).map(|k| k.0).unwrap_or(b"norm"));
        o.put(&[((l.opacity.min(100) as u32 * 255 + 50) / 100) as u8, 0, (l.lock_alpha as u8) | if l.visible { 0 } else { 2 } | 8, 0]);
        let extra_at = o.b.len();
        o.u32(0);
        o.u32(0); // no layer mask
        // Blending ranges: composite grey + 4 channels, each "source 0..255, destination 0..255".
        o.u32(40);
        for _ in 0..5 {
            o.put(&[0, 0, 255, 255, 0, 0, 255, 255]);
        }
        // Pascal name (ASCII fallback), padded to a multiple of 4 including the length byte.
        let ascii: Vec<u8> = l.name.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c as u8 } else { b'?' }).take(255).collect();
        o.put(&[ascii.len() as u8]);
        o.put(&ascii);
        for _ in 0..(4 - (ascii.len() + 1) % 4) % 4 {
            o.put(&[0]);
        }
        // Unicode name.
        let units: Vec<u16> = l.name.encode_utf16().take(1000).collect();
        let body = 4 + units.len() * 2;
        let pad = (4 - body % 4) % 4;
        o.put(b"8BIMluni");
        o.u32((body + pad) as u32);
        o.u32(units.len() as u32);
        for u in &units {
            o.u16(*u);
        }
        for _ in 0..pad {
            o.put(&[0]);
        }
        let extra = o.b.len() - extra_at - 4;
        o.patch_u32(extra_at, extra as u32);
    }
    // Channel image data.
    for (i, l) in doc.layers.iter().take(n as usize).enumerate() {
        let b = bounds[i];
        let s = if b.is_empty() { None } else { Some(l.read_rect(b)?) };
        for (k, shift) in [24u32, 16, 8, 0].iter().enumerate() {
            let start = o.b.len();
            match &s {
                Some(s) => {
                    if !write_channel(&mut o, s, *shift) {
                        return None;
                    }
                }
                None => o.u16(0),
            }
            let len = o.b.len() - start;
            o.patch_u32(len_slots[i][k], len as u32);
        }
    }
    if (o.b.len() - li_len_at - 4) % 2 == 1 {
        o.put(&[0]);
    }
    let li_len = o.b.len() - li_len_at - 4;
    o.patch_u32(li_len_at, u32::try_from(li_len).ok()?);
    o.u32(0); // global layer mask info
    let lm_len = o.b.len() - lm_len_at - 4;
    o.patch_u32(lm_len_at, u32::try_from(lm_len).ok()?);
    // Composite: one compression word, all row tables, then all rows, channel by channel.
    o.u16(1);
    let shifts: &[u32] = if transparent { &[16, 8, 0, 24] } else { &[16, 8, 0] };
    let (w, h) = (doc.w as usize, doc.h as usize);
    let table = o.b.len();
    for _ in 0..shifts.len() * h {
        o.u16(0);
    }
    let mut row = vec![0u8; w];
    let mut packed: Vec<u8> = Vec::new();
    for (c, shift) in shifts.iter().enumerate() {
        for y in 0..h {
            for (d, p) in row.iter_mut().zip(flat.row(y as i32).iter()) {
                *d = (p >> shift) as u8;
            }
            packed.clear();
            packbits(&row, &mut packed);
            if packed.len() > u16::MAX as usize {
                return None;
            }
            o.patch_u16(table + (c * h + y) * 2, packed.len() as u16);
            o.put(&packed);
        }
    }
    o.ok.then_some(o.b)
}
