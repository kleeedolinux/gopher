//! The native layered `.gpaint` format: every layer, lossless, in one small self-describing file.
//!
//! All integers are little-endian.
//!
//! ```text
//! offset size  field
//! 0      8     magic  "GPAINT" 0x01 0x00            (0x01 = format version)
//! 8      4     canvas width   (1..=20000)
//! 12     4     canvas height  (1..=20000)
//! 16     4     layer count N  (1..=4096)
//! 20     4     index of the active layer
//! 24     4     M = length of the meta string, followed by M bytes of UTF-8
//!              (free-form; recovery files keep the original file path here)
//! then N layer records, bottom layer first:
//!        4     L = name length, followed by L bytes of UTF-8
//!        1     visible (0/1)
//!        1     opacity (0..=100)
//!        1     blend mode (0 Normal, 1 Multiply, 2 Screen, 3 Overlay, 4 Darken, 5 Lighten,
//!              6 Difference, 7 Add)
//!        1     lock transparency (0/1)
//!        4     reserved, 0
//!        8     P = payload length in bytes
//!        P     pixel stream
//! ```
//!
//! The pixel stream holds the layer's width*height pixels, row by row from the top-left, each
//! pixel being 4 bytes B, G, R, A with **straight** (non-premultiplied) alpha. It is a sequence
//! of packets; runs may cross row boundaries:
//!
//! ```text
//! c = 0..=127    c+1 literal pixels follow (4 bytes each)
//! c = 128..=254  the following pixel repeats c-126 times (2..=128)
//! c = 255        a u32 count follows, then one pixel repeated `count` times
//! ```
//!
//! A stream must decode to exactly width*height pixels. No compression library is involved, so
//! any language can read the file in a few lines; flat areas (and empty layers) cost almost
//! nothing, photographs cost about 4 bytes per pixel.

use crate::doc::Document;
use crate::px::Blend;
use crate::tiles::{size_ok, Layer, Surface};
use std::sync::Arc;

pub const MAGIC: &[u8; 8] = b"GPAINT\x01\x00";

struct Out {
    buf: Vec<u8>,
    ok: bool,
}

impl Out {
    fn put(&mut self, b: &[u8]) {
        if !self.ok {
            return;
        }
        if self.buf.capacity() - self.buf.len() < b.len() && self.buf.try_reserve(b.len().max(1 << 16)).is_err() {
            self.ok = false;
            return;
        }
        self.buf.extend_from_slice(b);
    }
    fn u32(&mut self, v: u32) {
        self.put(&v.to_le_bytes());
    }
}

/// Run-length encoder fed one pixel run at a time.
struct Rle<'a> {
    out: &'a mut Out,
    lit: Vec<u32>,
    run_px: u32,
    run_n: u64,
}

impl Rle<'_> {
    fn flush_lit(&mut self) {
        for chunk in self.lit.chunks(128) {
            self.out.put(&[(chunk.len() - 1) as u8]);
            for p in chunk {
                self.out.put(&p.to_le_bytes());
            }
        }
        self.lit.clear();
    }

    fn flush_run(&mut self) {
        let (p, n) = (self.run_px, self.run_n);
        self.run_n = 0;
        if n == 0 {
            return;
        }
        if n == 1 {
            self.lit.push(p);
            if self.lit.len() >= 4096 {
                self.flush_lit();
            }
            return;
        }
        self.flush_lit();
        let mut left = n;
        while left > 0 {
            if left <= 128 {
                if left == 1 {
                    self.lit.push(p);
                } else {
                    self.out.put(&[(left + 126) as u8]);
                    self.out.put(&p.to_le_bytes());
                }
                left = 0;
            } else {
                let k = left.min(u32::MAX as u64);
                self.out.put(&[255]);
                self.out.u32(k as u32);
                self.out.put(&p.to_le_bytes());
                left -= k;
            }
        }
    }

    fn push(&mut self, p: u32, n: u64) {
        if n == 0 {
            return;
        }
        if self.run_n > 0 && self.run_px == p {
            self.run_n += n;
        } else {
            self.flush_run();
            self.run_px = p;
            self.run_n = n;
        }
    }

    fn finish(&mut self) {
        self.flush_run();
        self.flush_lit();
    }
}

fn encode_layer(l: &Layer, out: &mut Out) {
    let mut rle = Rle { out, lit: Vec::new(), run_px: 0, run_n: 0 };
    for y in 0..l.h {
        let ty = y >> 8;
        let row = ((y & 255) << 8) as usize;
        for tx in 0..l.tw {
            let n = (l.w - (tx << 8)).min(256) as usize;
            match l.tile(tx, ty).and_then(|t| t.get(row..row + n)) {
                None => rle.push(0, n as u64),
                Some(px) => {
                    for &p in px {
                        rle.push(p, 1);
                    }
                }
            }
        }
    }
    rle.finish();
}

/// Serialize the document. `None` if memory ran out.
pub fn encode(doc: &Document, meta: &str) -> Option<Vec<u8>> {
    let mut out = Out { buf: Vec::new(), ok: true };
    out.put(MAGIC);
    out.u32(doc.w as u32);
    out.u32(doc.h as u32);
    out.u32(doc.layers.len() as u32);
    out.u32(doc.active_index() as u32);
    out.u32(meta.len() as u32);
    out.put(meta.as_bytes());
    for l in &doc.layers {
        out.u32(l.name.len() as u32);
        out.put(l.name.as_bytes());
        out.put(&[l.visible as u8, l.opacity.min(100), l.blend.index() as u8, l.lock_alpha as u8]);
        out.u32(0);
        let len_at = out.buf.len();
        out.put(&[0u8; 8]);
        let start = out.buf.len();
        encode_layer(l, &mut out);
        if !out.ok {
            return None;
        }
        let plen = (out.buf.len() - start) as u64;
        out.buf.get_mut(len_at..len_at + 8)?.copy_from_slice(&plen.to_le_bytes());
    }
    if out.ok {
        Some(out.buf)
    } else {
        None
    }
}

struct In<'a> {
    d: &'a [u8],
    pos: usize,
}

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], &'static str> {
        let end = self.pos.checked_add(n).ok_or("file is truncated")?;
        let s = self.d.get(self.pos..end).ok_or("file is truncated")?;
        self.pos = end;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, &'static str> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32, &'static str> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, &'static str> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    fn px(&mut self) -> Result<u32, &'static str> {
        self.u32()
    }
}

fn decode_layer(inp: &mut In, w: i32, h: i32, l: &mut Layer) -> Result<(), &'static str> {
    const OOM: &str = "not enough memory";
    const BAD: &str = "pixel data is corrupt";
    let total = w as u64 * h as u64;
    // Decode in bands of up to 256 rows so empty tiles are never allocated.
    let mut done = 0u64; // pixels in flushed bands
    let mut y = 0;
    let mut bh = h.min(256);
    let mut n = w as usize * bh as usize;
    let mut band = Surface::new(w, bh).ok_or(OOM)?;
    let mut i = 0usize;
    while done + (i as u64) < total {
        let c = inp.u8()?;
        let (p, count, literal) = if c < 128 {
            (0, c as u64 + 1, true)
        } else if c == 255 {
            let k = inp.u32()? as u64;
            (inp.px()?, k, false)
        } else {
            (inp.px()?, c as u64 - 126, false)
        };
        if count == 0 || done + i as u64 + count > total {
            return Err(BAD);
        }
        let mut left = count;
        while left > 0 {
            if i == n {
                if !l.write_rect(0, y, &band) {
                    return Err(OOM);
                }
                done += n as u64;
                y += bh;
                bh = (h - y).min(256);
                if bh <= 0 {
                    return Err(BAD);
                }
                n = w as usize * bh as usize;
                band = Surface::new(w, bh).ok_or(OOM)?;
                i = 0;
            }
            let k = left.min((n - i) as u64) as usize;
            if literal {
                for j in 0..k {
                    *band.px.get_mut(i + j).ok_or(BAD)? = inp.px()?;
                }
            } else if p != 0 {
                band.px.get_mut(i..i + k).ok_or(BAD)?.fill(p);
            }
            i += k;
            left -= k as u64;
        }
    }
    if i != n || !l.write_rect(0, y, &band) {
        return Err(if i != n { BAD } else { OOM });
    }
    Ok(())
}

/// Parse a `.gpaint` file. Returns the document and the meta string.
pub fn decode(data: &[u8]) -> Result<(Document, String), &'static str> {
    let mut inp = In { d: data, pos: 0 };
    if inp.take(8)? != MAGIC {
        return Err("not a gpaint file");
    }
    let (w, h) = (inp.u32()?, inp.u32()?);
    if w > i32::MAX as u32 || h > i32::MAX as u32 || !size_ok(w as i32, h as i32) {
        return Err("unsupported image size");
    }
    let (w, h) = (w as i32, h as i32);
    let count = inp.u32()?;
    if count == 0 || count > 4096 {
        return Err("bad layer count");
    }
    let active = inp.u32()? as usize;
    let mlen = inp.u32()? as usize;
    let meta = String::from_utf8_lossy(inp.take(mlen)?).into_owned();
    let mut layers = Vec::new();
    for _ in 0..count {
        let nlen = inp.u32()? as usize;
        let name = String::from_utf8_lossy(inp.take(nlen)?).into_owned();
        let (visible, opacity, blend, lock) = (inp.u8()?, inp.u8()?, inp.u8()?, inp.u8()?);
        let _reserved = inp.u32()?;
        let plen = inp.u64()?;
        let plen = usize::try_from(plen).map_err(|_| "file is truncated")?;
        let payload = inp.take(plen)?;
        let mut l = Layer::new(w, h, &name).ok_or("not enough memory")?;
        l.visible = visible != 0;
        l.opacity = opacity.min(100);
        l.blend = Blend::from_index(blend as usize);
        l.lock_alpha = lock != 0;
        let mut sub = In { d: payload, pos: 0 };
        decode_layer(&mut sub, w, h, &mut l)?;
        if sub.pos != payload.len() {
            return Err("pixel data is corrupt");
        }
        layers.push(Arc::new(l));
    }
    let active = active.min(layers.len() - 1);
    Ok((Document { w, h, layers, active, sel: None }, meta))
}
