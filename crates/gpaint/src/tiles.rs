//! Pixel storage: flat `Surface`/`Mask` buffers and the sparse, copy-on-write tiled `Layer`.
//!
//! A layer is a grid of 256x256 tiles. A missing tile is fully transparent; tiles are `Arc`s,
//! so history snapshots, the compositor cache and the autosave thread share them for free and
//! a brush stroke only ever copies the tiles it touches. Layer pixels are straight alpha (S).
//! Pixels of edge tiles that lie outside the canvas are always 0.
//!
//! Every large allocation goes through `try_reserve`; failure is reported as `None`/`false`.

use crate::geom::Rect;
use crate::px::Blend;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub const TS: i32 = 256;
pub const TSHIFT: i32 = 8;
pub const TLEN: usize = 65536;
pub const TILE_BYTES: usize = TLEN * 4;
pub type TileRef = Arc<Vec<u32>>;

/// Largest canvas side and pixel count gpaint will create.
pub const MAX_DIM: i32 = 20000;
pub const MAX_PIXELS: i64 = 200_000_000;

pub fn size_ok(w: i32, h: i32) -> bool {
    w >= 1 && h >= 1 && w <= MAX_DIM && h <= MAX_DIM && (w as i64) * (h as i64) <= MAX_PIXELS
}

pub fn try_vec<T: Clone>(n: usize, v: T) -> Option<Vec<T>> {
    let mut b = Vec::new();
    b.try_reserve_exact(n).ok()?;
    b.resize(n, v);
    Some(b)
}

pub fn try_copy<T: Copy>(src: &[T]) -> Option<Vec<T>> {
    let mut b = Vec::new();
    b.try_reserve_exact(src.len()).ok()?;
    b.extend_from_slice(src);
    Some(b)
}

// ---------- flat buffers ----------

#[derive(Clone)]
pub struct Surface {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u32>,
}

impl Surface {
    pub fn new(w: i32, h: i32) -> Option<Surface> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let n = (w as usize).checked_mul(h as usize)?;
        Some(Surface { w, h, px: try_vec(n, 0u32)? })
    }

    pub fn try_clone(&self) -> Option<Surface> {
        Some(Surface { w: self.w, h: self.h, px: try_copy(&self.px)? })
    }

    #[inline]
    pub fn get(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0;
        }
        self.px.get(y as usize * self.w as usize + x as usize).copied().unwrap_or(0)
    }

    pub fn set(&mut self, x: i32, y: i32, v: u32) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        if let Some(p) = self.px.get_mut(y as usize * self.w as usize + x as usize) {
            *p = v;
        }
    }

    pub fn row(&self, y: i32) -> &[u32] {
        if y < 0 || y >= self.h {
            return &[];
        }
        let w = self.w as usize;
        self.px.get(y as usize * w..(y as usize + 1) * w).unwrap_or(&[])
    }

    pub fn row_mut(&mut self, y: i32) -> &mut [u32] {
        if y < 0 || y >= self.h {
            return &mut [];
        }
        let w = self.w as usize;
        self.px.get_mut(y as usize * w..(y as usize + 1) * w).unwrap_or(&mut [])
    }

    pub fn rect(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    /// S -> P in place.
    pub fn premultiply(&mut self) {
        for p in self.px.iter_mut() {
            *p = crate::px::premul(*p);
        }
    }

    /// P -> S in place.
    pub fn unpremultiply(&mut self) {
        for p in self.px.iter_mut() {
            *p = crate::px::unpremul(*p);
        }
    }

    /// Copy of a sub-rectangle (clipped; `None` if nothing is left).
    pub fn sub(&self, r: Rect) -> Option<Surface> {
        let r = r.intersect(self.rect());
        let mut out = Surface::new(r.w(), r.h())?;
        for y in 0..r.h() {
            let src = self.row(r.y0 + y);
            let s = src.get(r.x0 as usize..r.x1 as usize)?;
            out.row_mut(y).copy_from_slice(s);
        }
        Some(out)
    }
}

/// 8-bit selection / coverage mask, same size as the canvas (or a sub-rect when noted).
#[derive(Clone)]
pub struct Mask {
    pub w: i32,
    pub h: i32,
    pub a: Vec<u8>,
}

impl Mask {
    pub fn new(w: i32, h: i32) -> Option<Mask> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let n = (w as usize).checked_mul(h as usize)?;
        Some(Mask { w, h, a: try_vec(n, 0u8)? })
    }

    #[inline]
    pub fn get(&self, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0;
        }
        self.a.get(y as usize * self.w as usize + x as usize).copied().unwrap_or(0)
    }

    pub fn row(&self, y: i32) -> &[u8] {
        if y < 0 || y >= self.h {
            return &[];
        }
        let w = self.w as usize;
        self.a.get(y as usize * w..(y as usize + 1) * w).unwrap_or(&[])
    }

    pub fn row_mut(&mut self, y: i32) -> &mut [u8] {
        if y < 0 || y >= self.h {
            return &mut [];
        }
        let w = self.w as usize;
        self.a.get_mut(y as usize * w..(y as usize + 1) * w).unwrap_or(&mut [])
    }

    pub fn rect(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    /// Bounding box of non-zero values, `None` when the mask is empty.
    pub fn bounds(&self) -> Option<Rect> {
        let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, -1, -1);
        for y in 0..self.h {
            let row = self.row(y);
            let Some(first) = row.iter().position(|&v| v != 0) else { continue };
            let last = row.iter().rposition(|&v| v != 0).unwrap_or(first);
            x0 = x0.min(first as i32);
            x1 = x1.max(last as i32);
            if y0 == i32::MAX {
                y0 = y;
            }
            y1 = y;
        }
        if x1 < 0 {
            None
        } else {
            Some(Rect::new(x0, y0, x1 + 1, y1 + 1))
        }
    }

    pub fn bytes(&self) -> usize {
        self.a.len()
    }
}

// ---------- tiled layer ----------

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone)]
pub struct Layer {
    pub id: u64,
    pub name: String,
    pub visible: bool,
    /// 0..=100
    pub opacity: u8,
    pub blend: Blend,
    pub lock_alpha: bool,
    pub w: i32,
    pub h: i32,
    pub tw: i32,
    pub th: i32,
    pub tiles: Vec<Option<TileRef>>,
}

pub fn tiles_for(v: i32) -> i32 {
    (v.max(1) + TS - 1) >> TSHIFT
}

impl Layer {
    pub fn new(w: i32, h: i32, name: &str) -> Option<Layer> {
        if !size_ok(w, h) {
            return None;
        }
        let (tw, th) = (tiles_for(w), tiles_for(h));
        let tiles = try_vec((tw * th) as usize, None)?;
        Some(Layer { id: next_id(), name: name.to_string(), visible: true, opacity: 100, blend: Blend::Normal, lock_alpha: false, w, h, tw, th, tiles })
    }

    /// Same metadata and id, no pixels.
    pub fn cleared(&self) -> Option<Layer> {
        let tiles = try_vec(self.tiles.len(), None)?;
        Some(Layer {
            id: self.id,
            name: self.name.clone(),
            visible: self.visible,
            opacity: self.opacity,
            blend: self.blend,
            lock_alpha: self.lock_alpha,
            w: self.w,
            h: self.h,
            tw: self.tw,
            th: self.th,
            tiles,
        })
    }

    pub fn rect(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    #[inline]
    pub fn tidx(&self, tx: i32, ty: i32) -> Option<usize> {
        if tx < 0 || ty < 0 || tx >= self.tw || ty >= self.th {
            None
        } else {
            Some((ty * self.tw + tx) as usize)
        }
    }

    pub fn tile(&self, tx: i32, ty: i32) -> Option<&[u32]> {
        let i = self.tidx(tx, ty)?;
        self.tiles.get(i)?.as_ref().map(|t| t.as_slice())
    }

    /// Mutable tile, allocated or un-shared on demand. `None` = out of range or out of memory.
    pub fn tile_mut(&mut self, tx: i32, ty: i32) -> Option<&mut [u32]> {
        let i = self.tidx(tx, ty)?;
        let slot = self.tiles.get_mut(i)?;
        match slot {
            None => *slot = Some(Arc::new(try_vec(TLEN, 0u32)?)),
            Some(a) => {
                if Arc::get_mut(a).is_none() {
                    let copy = try_copy(a.as_slice())?;
                    *a = Arc::new(copy);
                }
            }
        }
        slot.as_mut().and_then(Arc::get_mut).map(|v| v.as_mut_slice())
    }

    #[inline]
    pub fn get(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0;
        }
        match self.tile(x >> TSHIFT, y >> TSHIFT) {
            Some(t) => t.get(((y & 255) << 8 | (x & 255)) as usize).copied().unwrap_or(0),
            None => 0,
        }
    }

    /// Tile index ranges (inclusive) touched by `r` after clipping to the layer; `None` if empty.
    pub fn tile_span(&self, r: Rect) -> Option<(Rect, i32, i32, i32, i32)> {
        let r = r.intersect(self.rect());
        if r.is_empty() {
            return None;
        }
        Some((r, r.x0 >> TSHIFT, r.y0 >> TSHIFT, (r.x1 - 1) >> TSHIFT, (r.y1 - 1) >> TSHIFT))
    }

    /// Run `f(tile, tile_x0, tile_y0, clip)` for every tile under `r`; `clip` is the part of `r`
    /// inside that tile, in canvas coordinates. Returns false if a tile could not be allocated.
    pub fn edit_tiles(&mut self, r: Rect, mut f: impl FnMut(&mut [u32], i32, i32, Rect)) -> bool {
        let Some((r, tx0, ty0, tx1, ty1)) = self.tile_span(r) else { return true };
        let mut ok = true;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
                let clip = r.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
                if clip.is_empty() {
                    continue;
                }
                match self.tile_mut(tx, ty) {
                    Some(t) => f(t, ox, oy, clip),
                    None => ok = false,
                }
            }
        }
        ok
    }

    /// Fill the whole layer with one S pixel. Interior tiles share a single allocation.
    pub fn fill_all(&mut self, px: u32) -> bool {
        if px == 0 {
            for t in self.tiles.iter_mut() {
                *t = None;
            }
            return true;
        }
        let Some(full) = try_vec(TLEN, px) else { return false };
        let full = Arc::new(full);
        let (w, h) = (self.w, self.h);
        for ty in 0..self.th {
            for tx in 0..self.tw {
                let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
                let Some(i) = self.tidx(tx, ty) else { continue };
                if ox + TS <= w && oy + TS <= h {
                    self.tiles[i] = Some(full.clone());
                } else {
                    let Some(mut t) = try_vec(TLEN, 0u32) else { return false };
                    let (cw, ch) = ((w - ox).min(TS) as usize, (h - oy).min(TS) as usize);
                    for row in t.chunks_exact_mut(256).take(ch) {
                        row[..cw].fill(px);
                    }
                    self.tiles[i] = Some(Arc::new(t));
                }
            }
        }
        true
    }

    /// Flat copy of `r` (which may extend past the layer: those pixels are 0).
    pub fn read_rect(&self, r: Rect) -> Option<Surface> {
        let mut out = Surface::new(r.w(), r.h())?;
        let Some((c, tx0, ty0, tx1, ty1)) = self.tile_span(r) else { return Some(out) };
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let Some(t) = self.tile(tx, ty) else { continue };
                let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
                let k = c.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
                for y in k.y0..k.y1 {
                    let s0 = (((y - oy) << 8) + (k.x0 - ox)) as usize;
                    let d0 = ((y - r.y0) as usize) * out.w as usize + (k.x0 - r.x0) as usize;
                    let n = k.w() as usize;
                    if let (Some(s), Some(d)) = (t.get(s0..s0 + n), out.px.get_mut(d0..d0 + n)) {
                        d.copy_from_slice(s);
                    }
                }
            }
        }
        Some(out)
    }

    /// Replace the pixels at (x, y) with `s` (clipped). Tiles that would not change are left
    /// shared, tiles that stay empty are not allocated.
    pub fn write_rect(&mut self, x: i32, y: i32, s: &Surface) -> bool {
        let r = Rect::new(x, y, x.saturating_add(s.w), y.saturating_add(s.h));
        let Some((c, tx0, ty0, tx1, ty1)) = self.tile_span(r) else { return true };
        let mut ok = true;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
                let k = c.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
                if k.is_empty() {
                    continue;
                }
                let n = k.w() as usize;
                let src_row = |yy: i32| -> &[u32] {
                    let s0 = ((yy - y) as usize) * s.w as usize + (k.x0 - x) as usize;
                    s.px.get(s0..s0 + n).unwrap_or(&[])
                };
                // Skip tiles whose content would be identical.
                let same = match self.tile(tx, ty) {
                    Some(t) => (k.y0..k.y1).all(|yy| {
                        let d0 = (((yy - oy) << 8) + (k.x0 - ox)) as usize;
                        t.get(d0..d0 + n).is_some_and(|d| d == src_row(yy))
                    }),
                    None => (k.y0..k.y1).all(|yy| src_row(yy).iter().all(|&p| p == 0)),
                };
                if same {
                    continue;
                }
                let Some(t) = self.tile_mut(tx, ty) else {
                    ok = false;
                    continue;
                };
                for yy in k.y0..k.y1 {
                    let d0 = (((yy - oy) << 8) + (k.x0 - ox)) as usize;
                    let sr = src_row(yy);
                    if let Some(d) = t.get_mut(d0..d0 + n) {
                        if sr.len() == n {
                            d.copy_from_slice(sr);
                        }
                    }
                }
            }
        }
        ok
    }

    /// Drop tiles under `r` that no longer hold any visible pixel (alpha 0 everywhere).
    pub fn compact(&mut self, r: Rect) {
        let Some((_, tx0, ty0, tx1, ty1)) = self.tile_span(r) else { return };
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let Some(i) = self.tidx(tx, ty) else { continue };
                if let Some(Some(t)) = self.tiles.get(i) {
                    if t.iter().all(|&p| p >> 24 == 0) {
                        self.tiles[i] = None;
                    }
                }
            }
        }
    }

    /// Bounding box of pixels with alpha > 0 (empty rect for a blank layer).
    pub fn bounds(&self) -> Rect {
        let mut out = Rect::EMPTY;
        for ty in 0..self.th {
            for tx in 0..self.tw {
                let Some(t) = self.tile(tx, ty) else { continue };
                let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
                // Already inside the box found so far? Then this tile cannot grow it.
                if !out.is_empty() && out.x0 <= ox && out.y0 <= oy && out.x1 >= ox + TS && out.y1 >= oy + TS {
                    continue;
                }
                let (mut x0, mut y0, mut x1, mut y1) = (i32::MAX, i32::MAX, -1, -1);
                for (y, row) in t.chunks_exact(256).enumerate() {
                    let Some(first) = row.iter().position(|&p| p >> 24 != 0) else { continue };
                    let last = row.iter().rposition(|&p| p >> 24 != 0).unwrap_or(first);
                    x0 = x0.min(first as i32);
                    x1 = x1.max(last as i32);
                    if y0 == i32::MAX {
                        y0 = y as i32;
                    }
                    y1 = y as i32;
                }
                if x1 >= 0 {
                    out = out.union(Rect::new(ox + x0, oy + y0, ox + x1 + 1, oy + y1 + 1));
                }
            }
        }
        out.intersect(self.rect())
    }

    /// Whole layer as a flat surface.
    pub fn to_surface(&self) -> Option<Surface> {
        self.read_rect(self.rect())
    }

    pub fn from_surface(s: &Surface, name: &str) -> Option<Layer> {
        let mut l = Layer::new(s.w, s.h, name)?;
        if l.write_rect(0, 0, s) {
            Some(l)
        } else {
            None
        }
    }

    /// Number of allocated tiles (shared ones count once per slot).
    pub fn tile_count(&self) -> usize {
        self.tiles.iter().filter(|t| t.is_some()).count()
    }
}
