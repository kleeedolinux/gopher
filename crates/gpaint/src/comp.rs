//! Tile cache of the flattened image (premultiplied). Only invalid tiles that are actually
//! asked for get recomposited, so a brush stroke costs a handful of tiles no matter how big
//! the canvas is. A tile with a single opaque contributor is shared with the layer (no copy).

use crate::doc::Document;
use crate::geom::Rect;
use crate::px::{blend_pp, mul_px, premul, Blend};
use crate::tiles::{try_vec, Surface, TileRef, TLEN, TS, TSHIFT};
use std::sync::Arc;

#[derive(Default)]
pub struct Compositor {
    pub w: i32,
    pub h: i32,
    pub tw: i32,
    pub th: i32,
    tiles: Vec<Option<TileRef>>,
    valid: Vec<bool>,
}

fn op255(opacity: u8) -> u32 {
    (opacity.min(100) as u32 * 255 + 50) / 100
}

/// Compose one tile of the document. `reuse` is a buffer that may be recycled.
fn compose(doc: &Document, ti: usize, reuse: Option<TileRef>) -> Option<TileRef> {
    let mut first = true;
    let mut out: Option<TileRef> = None;
    let mut reuse = reuse;
    let n = doc.layers.iter().filter(|l| l.visible && l.opacity > 0 && l.tiles.get(ti).is_some_and(|t| t.is_some())).count();
    if n == 0 {
        return None;
    }
    for l in doc.layers.iter() {
        if !l.visible || l.opacity == 0 {
            continue;
        }
        let Some(Some(src)) = l.tiles.get(ti) else { continue };
        let op = op255(l.opacity);
        if first {
            first = false;
            // A lone, fully opaque-or-empty tile at 100% is already its own composite.
            if n == 1 && op == 255 && src.iter().all(|&p| p >> 24 == 255 || p == 0) {
                return Some(src.clone());
            }
            let mut buf = match reuse.take().and_then(|a| Arc::try_unwrap(a).ok()) {
                Some(v) if v.len() == TLEN => v,
                _ => try_vec(TLEN, 0u32)?,
            };
            for (d, &s) in buf.iter_mut().zip(src.iter()) {
                *d = mul_px(premul(s), op);
            }
            out = Some(Arc::new(buf));
        } else if let Some(buf) = out.as_mut().and_then(Arc::get_mut) {
            let mode = l.blend;
            if mode == Blend::Normal && op == 255 {
                for (d, &s) in buf.iter_mut().zip(src.iter()) {
                    let a = s >> 24;
                    if a == 255 {
                        *d = s;
                    } else if a != 0 {
                        *d = crate::px::over_pp(*d, premul(s));
                    }
                }
            } else {
                for (d, &s) in buf.iter_mut().zip(src.iter()) {
                    if s >> 24 != 0 {
                        *d = blend_pp(mode, *d, mul_px(premul(s), op));
                    }
                }
            }
        }
    }
    out
}

impl Compositor {
    pub fn new() -> Compositor {
        Compositor::default()
    }

    /// Match the document's size; drops the cache when it changed.
    pub fn fit(&mut self, doc: &Document) {
        if self.w == doc.w && self.h == doc.h && !self.valid.is_empty() {
            return;
        }
        let (tw, th) = (crate::tiles::tiles_for(doc.w), crate::tiles::tiles_for(doc.h));
        let n = (tw * th) as usize;
        self.tiles = try_vec(n, None).unwrap_or_default();
        self.valid = try_vec(self.tiles.len(), false).unwrap_or_default();
        if self.valid.len() != self.tiles.len() {
            self.tiles.clear();
            self.valid.clear();
        }
        (self.w, self.h, self.tw, self.th) = (doc.w, doc.h, tw, th);
    }

    pub fn invalidate_all(&mut self) {
        for v in self.valid.iter_mut() {
            *v = false;
        }
    }

    pub fn invalidate(&mut self, r: Rect) {
        let r = r.intersect(Rect::new(0, 0, self.w, self.h));
        if r.is_empty() {
            return;
        }
        for ty in (r.y0 >> TSHIFT)..=((r.y1 - 1) >> TSHIFT) {
            for tx in (r.x0 >> TSHIFT)..=((r.x1 - 1) >> TSHIFT) {
                if let Some(v) = self.valid.get_mut((ty * self.tw + tx) as usize) {
                    *v = false;
                }
            }
        }
    }

    /// Bring every tile under `r` up to date.
    pub fn ensure(&mut self, doc: &Document, r: Rect) {
        self.fit(doc);
        let r = r.intersect(Rect::new(0, 0, self.w, self.h));
        if r.is_empty() {
            return;
        }
        for ty in (r.y0 >> TSHIFT)..=((r.y1 - 1) >> TSHIFT) {
            for tx in (r.x0 >> TSHIFT)..=((r.x1 - 1) >> TSHIFT) {
                let i = (ty * self.tw + tx) as usize;
                if self.valid.get(i).copied() != Some(false) {
                    continue;
                }
                let old = self.tiles.get_mut(i).and_then(|t| t.take());
                let new = compose(doc, i, old);
                if let Some(t) = self.tiles.get_mut(i) {
                    *t = new;
                }
                self.valid[i] = true;
            }
        }
    }

    /// Cached tile (P pixels); `None` = transparent. Call `ensure` first.
    #[inline]
    pub fn peek(&self, tx: i32, ty: i32) -> Option<&[u32]> {
        if tx < 0 || ty < 0 || tx >= self.tw || ty >= self.th {
            return None;
        }
        self.tiles.get((ty * self.tw + tx) as usize)?.as_ref().map(|t| t.as_slice())
    }

    /// Composite colour (P) at one pixel.
    pub fn px(&mut self, doc: &Document, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= doc.w || y >= doc.h {
            return 0;
        }
        self.ensure(doc, Rect::new(x, y, x + 1, y + 1));
        match self.peek(x >> TSHIFT, y >> TSHIFT) {
            Some(t) => t.get(((y & 255) << 8 | (x & 255)) as usize).copied().unwrap_or(0),
            None => 0,
        }
    }

    /// Flattened copy (P) of the canvas region `r`.
    pub fn flatten(&mut self, doc: &Document, r: Rect) -> Option<Surface> {
        let mut out = Surface::new(r.w(), r.h())?;
        self.ensure(doc, r);
        let c = r.intersect(Rect::new(0, 0, self.w, self.h));
        if c.is_empty() {
            return Some(out);
        }
        for ty in (c.y0 >> TSHIFT)..=((c.y1 - 1) >> TSHIFT) {
            for tx in (c.x0 >> TSHIFT)..=((c.x1 - 1) >> TSHIFT) {
                let Some(t) = self.peek(tx, ty) else { continue };
                let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
                let k = c.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
                let n = k.w() as usize;
                for y in k.y0..k.y1 {
                    let s0 = (((y - oy) << 8) + (k.x0 - ox)) as usize;
                    let d0 = (y - r.y0) as usize * out.w as usize + (k.x0 - r.x0) as usize;
                    if let (Some(s), Some(d)) = (t.get(s0..s0 + n), out.px.get_mut(d0..d0 + n)) {
                        d.copy_from_slice(s);
                    }
                }
            }
        }
        Some(out)
    }

    #[cfg(test)]
    /// Bytes held by tiles the cache owns exclusively (diagnostics).
    pub fn own_bytes(&self) -> usize {
        self.tiles.iter().flatten().filter(|t| Arc::strong_count(t) == 1).count() * crate::tiles::TILE_BYTES
    }
}

/// Flatten a whole document without keeping a cache around (P pixels).
pub fn flatten_doc(doc: &Document) -> Option<Surface> {
    let mut c = Compositor::new();
    c.flatten(doc, doc.rect())
}
