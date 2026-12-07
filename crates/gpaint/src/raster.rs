//! Rasterization into layers: brush/pencil strokes through a coverage mask, anti-aliased
//! shapes via signed distance functions, polygons via exact-area scanline accumulation,
//! gradients. Everything writes straight-alpha (S) layer pixels and clips to the canvas.
//!
//! Strokes and adjustable shapes are always computed from the *base* layer (the last
//! committed state), never from what is already on screen, so re-drawing a preview or
//! overlapping a stroke with itself cannot accumulate.

use crate::geom::{Pt, Rect};
use crate::px::{div255, erase_s, mul_px, over_sp, paint_s, premul, tint_s, unpremul};
use crate::tiles::{tiles_for, try_vec, Layer, Mask, TLEN, TS, TSHIFT};

// ---------- sparse coverage mask ----------

/// Per-stroke coverage, 0..=255 per pixel, in sparse 256x256 tiles.
pub struct Cov {
    pub w: i32,
    pub h: i32,
    pub tw: i32,
    pub th: i32,
    pub tiles: Vec<Option<Vec<u8>>>,
}

impl Cov {
    pub fn new(w: i32, h: i32) -> Option<Cov> {
        let (tw, th) = (tiles_for(w), tiles_for(h));
        Some(Cov { w, h, tw, th, tiles: try_vec((tw * th) as usize, None)? })
    }

    pub fn rect(&self) -> Rect {
        Rect::new(0, 0, self.w, self.h)
    }

    pub fn tile(&self, tx: i32, ty: i32) -> Option<&[u8]> {
        if tx < 0 || ty < 0 || tx >= self.tw || ty >= self.th {
            return None;
        }
        self.tiles.get((ty * self.tw + tx) as usize)?.as_deref()
    }

    pub fn tile_mut(&mut self, tx: i32, ty: i32) -> Option<&mut [u8]> {
        if tx < 0 || ty < 0 || tx >= self.tw || ty >= self.th {
            return None;
        }
        let slot = self.tiles.get_mut((ty * self.tw + tx) as usize)?;
        if slot.is_none() {
            *slot = Some(try_vec(TLEN, 0u8)?);
        }
        slot.as_deref_mut()
    }

    #[cfg(test)]
    pub fn get(&self, x: i32, y: i32) -> u8 {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return 0;
        }
        self.tile(x >> TSHIFT, y >> TSHIFT).and_then(|t| t.get(((y & 255) << 8 | (x & 255)) as usize)).copied().unwrap_or(0)
    }

    /// Set coverage 255 on the horizontal span [x0, x1) of row y (clipped).
    pub fn set_span(&mut self, y: i32, x0: i32, x1: i32) {
        if y < 0 || y >= self.h {
            return;
        }
        let (x0, x1) = (x0.max(0), x1.min(self.w));
        let mut x = x0;
        while x < x1 {
            let tx = x >> TSHIFT;
            let end = ((tx + 1) << TSHIFT).min(x1);
            if let Some(t) = self.tile_mut(tx, y >> TSHIFT) {
                let base = ((y & 255) << 8) as usize;
                if let Some(s) = t.get_mut(base + (x & 255) as usize..base + ((end - 1) & 255) as usize + 1) {
                    s.fill(255);
                }
            }
            x = end;
        }
    }
}

/// Coverage of a round brush of radius `r` at distance `d` from the stroke centre line.
/// `hard` in 0..=1: 1 = solid disc with a one-pixel anti-aliased rim, 0 = fully feathered.
#[inline]
pub fn brush_cov(d: f32, r: f32, hard: f32) -> f32 {
    let edge = (r + 0.5 - d).clamp(0.0, 1.0);
    if hard >= 0.999 {
        return edge;
    }
    let ri = r * hard;
    if d <= ri {
        return edge;
    }
    let t = ((d - ri) / (r - ri).max(1e-3)).clamp(0.0, 1.0);
    let s = 1.0 - t;
    edge.min(s * s * (3.0 - 2.0 * s))
}

/// Add the capsule from `a` (radius ra) to `b` (radius rb) to the mask (max). Returns the
/// touched canvas rect.
pub fn stroke_segment(cov: &mut Cov, a: Pt, ra: f32, b: Pt, rb: f32, hard: f32) -> Rect {
    let rmax = ra.max(rb).max(0.0);
    let bb = Rect::from_f(a.0, a.1, b.0, b.1, rmax + 1.5).intersect(cov.rect());
    if bb.is_empty() {
        return Rect::EMPTY;
    }
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let inv = if len2 > 1e-9 { 1.0 / len2 } else { 0.0 };
    let reach = rmax + 1.0;
    for ty in (bb.y0 >> TSHIFT)..=((bb.y1 - 1) >> TSHIFT) {
        for tx in (bb.x0 >> TSHIFT)..=((bb.x1 - 1) >> TSHIFT) {
            let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
            let k = bb.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
            if k.is_empty() {
                continue;
            }
            let mut tile: Option<&mut [u8]> = None;
            let mut failed = false;
            for y in k.y0..k.y1 {
                let fy = y as f32 + 0.5;
                // Columns of this row that can lie within `reach` of the segment.
                let (lo, hi) = if dy.abs() < 1e-6 {
                    (a.0.min(b.0) - reach, a.0.max(b.0) + reach)
                } else {
                    let t0 = ((fy - reach - a.1) / dy).clamp(0.0, 1.0);
                    let t1 = ((fy + reach - a.1) / dy).clamp(0.0, 1.0);
                    let (xa, xb) = (a.0 + dx * t0, a.0 + dx * t1);
                    (xa.min(xb) - reach, xa.max(xb) + reach)
                };
                let x0 = (lo.floor() as i32).max(k.x0);
                let x1 = (hi.ceil() as i32).min(k.x1);
                for x in x0..x1 {
                    let (px, py) = (x as f32 + 0.5 - a.0, fy - a.1);
                    let t = ((px * dx + py * dy) * inv).clamp(0.0, 1.0);
                    let (qx, qy) = (px - t * dx, py - t * dy);
                    let d2 = qx * qx + qy * qy;
                    let r = ra + (rb - ra) * t;
                    if d2 >= (r + 0.5) * (r + 0.5) {
                        continue;
                    }
                    let c = (brush_cov(d2.sqrt(), r, hard) * 255.0 + 0.5) as u8;
                    if c == 0 {
                        continue;
                    }
                    if tile.is_none() && !failed {
                        tile = cov.tile_mut(tx, ty);
                        failed = tile.is_none();
                    }
                    if let Some(t) = tile.as_deref_mut() {
                        if let Some(v) = t.get_mut((((y - oy) << 8) + (x - ox)) as usize) {
                            if c > *v {
                                *v = c;
                            }
                        }
                    }
                }
            }
        }
    }
    bb
}

/// Hard-edged pencil line from pixel (x0, y0) to (x1, y1) with a `size`-pixel stamp.
pub fn pencil_line(cov: &mut Cov, x0: i32, y0: i32, x1: i32, y1: i32, size: i32) -> Rect {
    let size = size.clamp(1, 256);
    let off = size / 2;
    // Stamp rows as [start, end) spans: square up to 2 px, a pixel disc above.
    let c = size as f32 / 2.0;
    let spans: Vec<(i32, i32)> = (0..size)
        .map(|j| {
            if size <= 2 {
                return (0, size);
            }
            let dy = j as f32 + 0.5 - c;
            let half = (c * c + 0.25 - dy * dy).max(0.0).sqrt();
            (((c - half).round() as i32).max(0), ((c + half).round() as i32).min(size))
        })
        .collect();
    let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
    let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
    let (mut x, mut y, mut err) = (x0, y0, dx + dy);
    // Bound the work for absurd inputs; the canvas is at most MAX_DIM wide.
    let mut guard = 0;
    loop {
        if x + size >= 0 && y + size >= 0 && x - size < cov.w && y - size < cov.h {
            for (j, &(s0, s1)) in spans.iter().enumerate() {
                cov.set_span(y - off + j as i32, x - off + s0, x - off + s1);
            }
        }
        if (x == x1 && y == y1) || guard > 4_000_000 {
            break;
        }
        guard += 1;
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
    Rect::new(x0.min(x1) - off, y0.min(y1) - off, x0.max(x1) - off + size, y0.max(y1) - off + size).intersect(cov.rect())
}

// ---------- applying coverage ----------

#[derive(Clone, Copy)]
pub struct PaintSpec {
    /// 0x00RRGGBB
    pub rgb: u32,
    /// Colour alpha times tool opacity, 0..=255.
    pub alpha: u32,
    pub erase: bool,
    pub lock_alpha: bool,
}

/// Recompute the layer under `r` as `base` + paint through `cov` (and the selection).
pub fn apply_cov(layer: &mut Layer, base: &Layer, cov: &Cov, r: Rect, spec: &PaintSpec, sel: Option<&Mask>) -> bool {
    let Some((r, tx0, ty0, tx1, ty1)) = layer.tile_span(r) else { return true };
    let mut ok = true;
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let Some(ct) = cov.tile(tx, ty) else { continue };
            let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
            let k = r.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
            if k.is_empty() {
                continue;
            }
            let bt = base.tile(tx, ty);
            let Some(lt) = layer.tile_mut(tx, ty) else {
                ok = false;
                continue;
            };
            for y in k.y0..k.y1 {
                let row = ((y - oy) << 8) as usize;
                let srow = sel.map(|m| m.row(y));
                for x in k.x0..k.x1 {
                    let i = row + (x - ox) as usize;
                    let c = ct.get(i).copied().unwrap_or(0) as u32;
                    if c == 0 {
                        continue;
                    }
                    let mut a = div255(c * spec.alpha);
                    if let Some(sr) = srow {
                        a = div255(a * sr.get(x as usize).copied().unwrap_or(0) as u32);
                    }
                    let b = bt.and_then(|t| t.get(i)).copied().unwrap_or(0);
                    let v = if spec.erase {
                        erase_s(b, a)
                    } else if spec.lock_alpha {
                        tint_s(b, spec.rgb, a)
                    } else {
                        paint_s(b, spec.rgb, a)
                    };
                    if let Some(d) = lt.get_mut(i) {
                        *d = v;
                    }
                }
            }
        }
    }
    ok
}

/// How `paint_fn` combines its source with the layer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Source-over.
    Over,
    /// Recolour only, alpha untouched (lock transparency).
    Tint,
    /// The source's alpha removes the layer's alpha.
    Erase,
    /// Source-over where `f` returns a *straight* pixel: fully covered or previously empty
    /// pixels receive the source bit-exactly (moving a selection never degrades it).
    OverS,
}

/// Recompute the layer under `r` as `base` combined with the premultiplied source colour
/// `f(x, y)` (already weighted by coverage). Tiles the source does not touch are left alone.
pub fn paint_fn(layer: &mut Layer, base: &Layer, r: Rect, sel: Option<&Mask>, mode: Mode, mut f: impl FnMut(i32, i32) -> u32) -> bool {
    let Some((r, tx0, ty0, tx1, ty1)) = layer.tile_span(r) else { return true };
    let Some(mut scratch) = try_vec(TLEN, 0u32) else { return false };
    let mut ok = true;
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
            let k = r.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
            if k.is_empty() {
                continue;
            }
            let mut any = false;
            for y in k.y0..k.y1 {
                let row = ((y - oy) << 8) as usize;
                let srow = sel.map(|m| m.row(y));
                for x in k.x0..k.x1 {
                    let mut s = f(x, y);
                    if mode == Mode::OverS {
                        if let Some(sr) = srow {
                            s = erase_s(s, 255 - sr.get(x as usize).copied().unwrap_or(0) as u32);
                        }
                        if s >> 24 == 0 {
                            s = 0;
                        }
                    } else if s != 0 {
                        if let Some(sr) = srow {
                            s = mul_px(s, sr.get(x as usize).copied().unwrap_or(0) as u32);
                        }
                    }
                    any |= s != 0;
                    if let Some(d) = scratch.get_mut(row + (x - ox) as usize) {
                        *d = s;
                    }
                }
            }
            if !any {
                continue;
            }
            let bt = base.tile(tx, ty);
            let Some(lt) = layer.tile_mut(tx, ty) else {
                ok = false;
                continue;
            };
            for y in k.y0..k.y1 {
                let row = ((y - oy) << 8) as usize;
                for x in k.x0..k.x1 {
                    let i = row + (x - ox) as usize;
                    let s = scratch.get(i).copied().unwrap_or(0);
                    let b = bt.and_then(|t| t.get(i)).copied().unwrap_or(0);
                    let v = if s == 0 {
                        b
                    } else {
                        match mode {
                            Mode::Over => over_sp(b, s),
                            Mode::Tint => tint_s(b, unpremul(s) & 0x00FF_FFFF, s >> 24),
                            Mode::Erase => erase_s(b, s >> 24),
                            Mode::OverS => {
                                if b >> 24 == 0 {
                                    s
                                } else {
                                    paint_s(b, s & 0x00FF_FFFF, s >> 24)
                                }
                            }
                        }
                    };
                    if let Some(d) = lt.get_mut(i) {
                        *d = v;
                    }
                }
            }
        }
    }
    ok
}

/// Multiply the layer's alpha under `r` by (255 - selection): "delete selection".
/// With no selection the whole rect is cleared.
pub fn clear_sel(layer: &mut Layer, r: Rect, sel: Option<&Mask>) -> bool {
    let Some((r, tx0, ty0, tx1, ty1)) = layer.tile_span(r) else { return true };
    let mut ok = true;
    for ty in ty0..=ty1 {
        for tx in tx0..=tx1 {
            if layer.tile(tx, ty).is_none() {
                continue;
            }
            let (ox, oy) = (tx << TSHIFT, ty << TSHIFT);
            let k = r.intersect(Rect::new(ox, oy, ox + TS, oy + TS));
            if k.is_empty() {
                continue;
            }
            let Some(lt) = layer.tile_mut(tx, ty) else {
                ok = false;
                continue;
            };
            for y in k.y0..k.y1 {
                let row = ((y - oy) << 8) as usize;
                let srow = sel.map(|m| m.row(y));
                for x in k.x0..k.x1 {
                    let a = match srow {
                        Some(sr) => sr.get(x as usize).copied().unwrap_or(0) as u32,
                        None => 255,
                    };
                    if let Some(d) = lt.get_mut(row + (x - ox) as usize) {
                        *d = erase_s(*d, a);
                    }
                }
            }
        }
    }
    layer.compact(r);
    ok
}

// ---------- shapes ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShapeKind {
    Line,
    Rect,
    RoundRect,
    Ellipse,
    Polygon,
}

#[derive(Clone, Copy)]
pub struct ShapeStyle {
    /// Outline width in pixels.
    pub width: f32,
    /// Outline colour (S, 0xAARRGGBB), `None` = no outline.
    pub outline: Option<u32>,
    /// Fill colour (S), `None` = hollow.
    pub fill: Option<u32>,
    pub aa: bool,
    /// Corner radius for rounded rectangles.
    pub radius: f32,
    pub mode: Mode,
}

#[inline]
fn cov_of(d: f32, aa: bool) -> u32 {
    if aa {
        ((0.5 - d).clamp(0.0, 1.0) * 255.0 + 0.5) as u32
    } else if d <= 0.0 {
        255
    } else {
        0
    }
}

/// Premultiplied source for outline coverage `co` and fill coverage `cf` (fill sits under the outline).
#[inline]
fn mix_src(oc: u32, co: u32, fc: u32, cf: u32) -> u32 {
    let o = if co == 0 { 0 } else { mul_px(oc, co) };
    let f = if cf == 0 { 0 } else { mul_px(fc, div255(cf * (255 - co))) };
    o.wrapping_add(f)
}

#[inline]
fn sd_round_box(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let (qx, qy) = (px.abs() - (hx - r), py.abs() - (hy - r));
    let outside = (qx.max(0.0) * qx.max(0.0) + qy.max(0.0) * qy.max(0.0)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Approximate signed distance to an axis-aligned ellipse (exact on the axes, good near the rim).
#[inline]
fn sd_ellipse(px: f32, py: f32, a: f32, b: f32) -> f32 {
    let (a, b) = (a.max(0.01), b.max(0.01));
    let (x, y) = (px / a, py / b);
    let k0 = (x * x + y * y).sqrt();
    let (gx, gy) = (px / (a * a), py / (b * b));
    let k1 = (gx * gx + gy * gy).sqrt();
    if k1 < 1e-9 {
        return -a.min(b);
    }
    k0 * (k0 - 1.0) / k1
}

/// Draw a rectangle, rounded rectangle or ellipse filling the box (x0, y0)-(x1, y1); the
/// outline grows inwards from the box edge so integer boxes give crisp edges.
#[allow(clippy::too_many_arguments)]
pub fn draw_box_shape(layer: &mut Layer, base: &Layer, sel: Option<&Mask>, kind: ShapeKind, x0: f32, y0: f32, x1: f32, y1: f32, st: &ShapeStyle) -> Rect {
    let (x0, x1) = (x0.min(x1), x0.max(x1));
    let (y0, y1) = (y0.min(y1), y0.max(y1));
    let (hx, hy) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
    if hx <= 0.0 || hy <= 0.0 {
        return Rect::EMPTY;
    }
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let w = st.width.max(0.0);
    let has_inner = hx > w && hy > w;
    let r_out = if kind == ShapeKind::RoundRect { st.radius.clamp(0.0, hx.min(hy)) } else { 0.0 };
    let r_in = (r_out - w).max(0.0);
    let oc = st.outline.map(premul).unwrap_or(0);
    let fc = st.fill.map(premul).unwrap_or(0);
    let (outline, fill, aa) = (st.outline.is_some(), st.fill.is_some(), st.aa);
    let dist = move |px: f32, py: f32, hx: f32, hy: f32, r: f32| -> f32 {
        if kind == ShapeKind::Ellipse {
            sd_ellipse(px, py, hx, hy)
        } else {
            sd_round_box(px, py, hx, hy, r)
        }
    };
    // Nothing is ever drawn outside the box itself.
    let bb = Rect::from_f(x0, y0, x1, y1, 0.0);
    paint_fn(layer, base, bb, sel, st.mode, |x, y| {
        let (px, py) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
        let c_out = cov_of(dist(px, py, hx, hy, r_out), aa);
        if c_out == 0 {
            return 0;
        }
        if !outline {
            return if fill { mul_px(fc, c_out) } else { 0 };
        }
        let c_in = if has_inner { cov_of(dist(px, py, hx - w, hy - w, r_in), aa).min(c_out) } else { 0 };
        mix_src(oc, c_out - c_in, fc, if fill { c_in } else { 0 })
    });
    bb.intersect(layer.rect())
}

#[inline]
fn seg_dist(px: f32, py: f32, a: Pt, b: Pt) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let (qx, qy) = (px - a.0, py - a.1);
    let t = if len2 > 1e-9 { ((qx * dx + qy * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let (ex, ey) = (qx - t * dx, qy - t * dy);
    (ex * ex + ey * ey).sqrt()
}

/// Straight line with round caps.
pub fn draw_line(layer: &mut Layer, base: &Layer, sel: Option<&Mask>, a: Pt, b: Pt, st: &ShapeStyle) -> Rect {
    let Some(c) = st.outline.or(st.fill) else { return Rect::EMPTY };
    let c = premul(c);
    let hw = st.width.max(1.0) / 2.0;
    let aa = st.aa;
    let bb = Rect::from_f(a.0, a.1, b.0, b.1, hw + 1.0);
    paint_fn(layer, base, bb, sel, st.mode, |x, y| {
        let d = seg_dist(x as f32 + 0.5, y as f32 + 0.5, a, b) - hw;
        mul_px(c, cov_of(d, aa))
    });
    bb.intersect(layer.rect())
}

/// Coverage (0..=255) of the polygon `pts` for the canvas region `r`, non-zero winding,
/// by exact signed-area accumulation. `None` on allocation failure.
pub fn poly_cov(pts: &[Pt], r: Rect) -> Option<Vec<u8>> {
    let (w, h) = (r.w() as usize, r.h() as usize);
    let stride = w + 2;
    let mut acc = try_vec(stride.checked_mul(h)?, 0f32)?;
    let mut out = try_vec(w.checked_mul(h)?, 0u8)?;
    if pts.len() < 3 || w == 0 || h == 0 {
        return Some(out);
    }
    let (fw, fh) = (w as f32, h as f32);
    let mut edge = |p0: Pt, p1: Pt| {
        // Local coordinates, sorted top to bottom.
        let (mut a, mut b) = ((p0.0 - r.x0 as f32, p0.1 - r.y0 as f32), (p1.0 - r.x0 as f32, p1.1 - r.y0 as f32));
        if !(a.0.is_finite() && a.1.is_finite() && b.0.is_finite() && b.1.is_finite()) || a.1 == b.1 {
            return;
        }
        let dir = if a.1 < b.1 { 1.0 } else { -1.0 };
        if a.1 > b.1 {
            std::mem::swap(&mut a, &mut b);
        }
        if b.1 <= 0.0 || a.1 >= fh {
            return;
        }
        let dxdy = (b.0 - a.0) / (b.1 - a.1);
        // Clip to the rows of the buffer.
        if a.1 < 0.0 {
            a = (a.0 - a.1 * dxdy, 0.0);
        }
        if b.1 > fh {
            b = (b.0 - (b.1 - fh) * dxdy, fh);
        }
        let mut y = a.1.floor() as usize;
        let mut cur = a;
        while cur.1 < b.1 && y < h {
            let ny = ((y + 1) as f32).min(b.1);
            let nx = cur.0 + dxdy * (ny - cur.1);
            let d = (ny - cur.1) * dir;
            // Clamp to the buffer columns: left of it counts fully, right of it not at all.
            let (xa, xb) = (cur.0.clamp(0.0, fw), nx.clamp(0.0, fw));
            let (x0, x1) = if xa < xb { (xa, xb) } else { (xb, xa) };
            let row = y * stride;
            let x0i = x0.floor() as usize;
            let x1c = x1.ceil() as usize;
            if x1c <= x0i + 1 {
                // The piece stays inside one pixel column.
                let xm = 0.5 * (x0 + x1) - x0i as f32;
                if let Some(v) = acc.get_mut(row + x0i) {
                    *v += d * (1.0 - xm);
                }
                if let Some(v) = acc.get_mut(row + x0i + 1) {
                    *v += d * xm;
                }
            } else {
                // Spread over several columns: exact trapezoid areas.
                let s = 1.0 / (x1 - x0);
                let x0f = x0 - x0i as f32;
                let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
                let x1f = x1 - x1c as f32 + 1.0;
                let am = 0.5 * s * x1f * x1f;
                if let Some(v) = acc.get_mut(row + x0i) {
                    *v += d * a0;
                }
                if x1c == x0i + 2 {
                    if let Some(v) = acc.get_mut(row + x0i + 1) {
                        *v += d * (1.0 - a0 - am);
                    }
                } else {
                    let a1 = s * (1.5 - x0f);
                    if let Some(v) = acc.get_mut(row + x0i + 1) {
                        *v += d * (a1 - a0);
                    }
                    for xi in x0i + 2..x1c - 1 {
                        if let Some(v) = acc.get_mut(row + xi) {
                            *v += d * s;
                        }
                    }
                    let a2 = a1 + (x1c - x0i - 3) as f32 * s;
                    if let Some(v) = acc.get_mut(row + x1c - 1) {
                        *v += d * (1.0 - a2 - am);
                    }
                }
                if let Some(v) = acc.get_mut(row + x1c) {
                    *v += d * am;
                }
            }
            cur = (nx, ny);
            y += 1;
        }
    };
    for i in 0..pts.len() {
        edge(pts[i], pts[(i + 1) % pts.len()]);
    }
    for y in 0..h {
        let mut sum = 0.0f32;
        let arow = acc.get(y * stride..y * stride + w)?;
        let orow = out.get_mut(y * w..(y + 1) * w)?;
        for (o, a) in orow.iter_mut().zip(arow.iter()) {
            sum += *a;
            *o = (sum.abs().min(1.0) * 255.0 + 0.5) as u8;
        }
    }
    Some(out)
}

/// Polygon / polyline: fill by exact coverage, outline as round-joined segments.
pub fn draw_polygon(layer: &mut Layer, base: &Layer, sel: Option<&Mask>, pts: &[Pt], closed: bool, st: &ShapeStyle) -> Rect {
    if pts.len() < 2 {
        return Rect::EMPTY;
    }
    let hw = st.width.max(1.0) / 2.0;
    let bb = Rect::of_pts(pts, hw + 1.5).intersect(layer.rect());
    if bb.is_empty() {
        return Rect::EMPTY;
    }
    let (w, h) = (bb.w() as usize, bb.h() as usize);
    let fill = if closed && st.fill.is_some() && pts.len() >= 3 { poly_cov(pts, bb) } else { None };
    let mut out_cov: Option<Vec<u8>> = None;
    if st.outline.is_some() {
        let Some(mut oc) = try_vec(w * h, 0u8) else { return Rect::EMPTY };
        let n = if closed { pts.len() } else { pts.len() - 1 };
        for i in 0..n {
            let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
            let eb = Rect::from_f(a.0, a.1, b.0, b.1, hw + 1.0).intersect(bb);
            for y in eb.y0..eb.y1 {
                let row = (y - bb.y0) as usize * w;
                for x in eb.x0..eb.x1 {
                    let d = seg_dist(x as f32 + 0.5, y as f32 + 0.5, a, b) - hw;
                    let c = cov_of(d, st.aa) as u8;
                    if c != 0 {
                        if let Some(v) = oc.get_mut(row + (x - bb.x0) as usize) {
                            if c > *v {
                                *v = c;
                            }
                        }
                    }
                }
            }
        }
        out_cov = Some(oc);
    }
    let oc = st.outline.map(premul).unwrap_or(0);
    let fc = st.fill.map(premul).unwrap_or(0);
    let aa = st.aa;
    paint_fn(layer, base, bb, sel, st.mode, |x, y| {
        let i = (y - bb.y0) as usize * w + (x - bb.x0) as usize;
        let co = out_cov.as_ref().and_then(|v| v.get(i)).copied().unwrap_or(0) as u32;
        let mut cf = fill.as_ref().and_then(|v| v.get(i)).copied().unwrap_or(0) as u32;
        if !aa {
            cf = if cf >= 128 { 255 } else { 0 };
        }
        mix_src(oc, co, fc, cf)
    });
    bb
}

/// Paint a flat coverage buffer (`cw` x `ch`, placed at (x, y)) with one S colour.
#[allow(clippy::too_many_arguments)]
pub fn draw_cov(layer: &mut Layer, base: &Layer, sel: Option<&Mask>, cov: &[u8], cw: i32, ch: i32, x: i32, y: i32, color: u32, mode: Mode) -> Rect {
    if cw <= 0 || ch <= 0 {
        return Rect::EMPTY;
    }
    let bb = Rect::new(x, y, x.saturating_add(cw), y.saturating_add(ch));
    let c = premul(color);
    paint_fn(layer, base, bb, sel, mode, |px, py| {
        let i = (py - y) as usize * cw as usize + (px - x) as usize;
        mul_px(c, cov.get(i).copied().unwrap_or(0) as u32)
    });
    bb.intersect(layer.rect())
}

// ---------- gradients ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GradKind {
    /// Foreground to background colour.
    FgBg,
    /// Foreground fading to nothing.
    FgTransparent,
    /// Erases: fully at the start, nothing at the end.
    Erase,
}

/// Linear or radial gradient from `a` to `b` over `r` (S colours `fg`, `bg`).
#[allow(clippy::too_many_arguments)]
pub fn draw_gradient(layer: &mut Layer, base: &Layer, sel: Option<&Mask>, r: Rect, a: Pt, b: Pt, radial: bool, kind: GradKind, fg: u32, bg: u32, lock: bool) -> Rect {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = (dx * dx + dy * dy).max(1e-6);
    let len = len2.sqrt();
    // 256-step ramp of premultiplied colours.
    let (pf, pb) = (premul(fg), premul(bg));
    let ramp: Vec<u32> = (0..256u32)
        .map(|t| match kind {
            GradKind::FgBg => crate::px::lerp_px(pf, pb, t),
            GradKind::FgTransparent => mul_px(pf, 255 - t),
            GradKind::Erase => (255 - t) << 24,
        })
        .collect();
    let mode = match kind {
        GradKind::Erase => Mode::Erase,
        _ if lock => Mode::Tint,
        _ => Mode::Over,
    };
    paint_fn(layer, base, r, sel, mode, |x, y| {
        let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
        let t = if radial { (px * px + py * py).sqrt() / len } else { (px * dx + py * dy) / len2 };
        let i = (t.clamp(0.0, 1.0) * 255.0 + 0.5) as usize;
        ramp.get(i).copied().unwrap_or(0)
    });
    r.intersect(layer.rect())
}
