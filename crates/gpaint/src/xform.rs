//! Geometry on flat surfaces: resampling, quarter turns, flips and the affine "floating
//! selection" transform. Everything that interpolates works on premultiplied (P) pixels so
//! transparent edges stay free of dark or white fringes.

use crate::geom::{Pt, Rect};
use crate::tiles::{try_vec, Surface};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Filter {
    Nearest,
    Bilinear,
    Bicubic,
}

fn kernel(f: Filter, x: f32) -> f32 {
    let x = x.abs();
    match f {
        Filter::Nearest => {
            if x <= 0.5 {
                1.0
            } else {
                0.0
            }
        }
        Filter::Bilinear => (1.0 - x).max(0.0),
        Filter::Bicubic => {
            // Catmull-Rom
            if x < 1.0 {
                1.5 * x * x * x - 2.5 * x * x + 1.0
            } else if x < 2.0 {
                -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
            } else {
                0.0
            }
        }
    }
}

struct Taps {
    n: usize,
    idx: Vec<u32>,
    wt: Vec<f32>,
}

/// Per-output-pixel source indices and normalized weights. When minifying, the kernel is
/// stretched by the scale factor so every source pixel contributes (no aliasing).
fn taps(src: i32, dst: i32, f: Filter) -> Option<Taps> {
    let scale = src as f32 / dst as f32;
    let fs = scale.max(1.0);
    let sup = match f {
        Filter::Nearest => 0.5,
        Filter::Bilinear => 1.0,
        Filter::Bicubic => 2.0,
    } * fs;
    let n = (sup * 2.0).ceil() as usize + 1;
    let total = (dst as usize).checked_mul(n)?;
    let mut idx = try_vec(total, 0u32)?;
    let mut wt = try_vec(total, 0f32)?;
    for i in 0..dst as usize {
        let center = (i as f32 + 0.5) * scale;
        let left = (center - sup).floor() as i32;
        let mut sum = 0.0;
        for k in 0..n {
            let sx = left + k as i32;
            let w = kernel(f, (sx as f32 + 0.5 - center) / fs);
            idx[i * n + k] = sx.clamp(0, src - 1) as u32;
            wt[i * n + k] = w;
            sum += w;
        }
        if sum.abs() < 1e-6 {
            // Degenerate: fall back to the nearest source pixel.
            for k in 0..n {
                wt[i * n + k] = 0.0;
            }
            idx[i * n] = (center as i32).clamp(0, src - 1) as u32;
            wt[i * n] = 1.0;
        } else {
            for k in 0..n {
                wt[i * n + k] /= sum;
            }
        }
    }
    Some(Taps { n, idx, wt })
}

#[inline]
fn pack(a: f32, r: f32, g: f32, b: f32) -> u32 {
    let q = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
    let a = q(a);
    a << 24 | q(r).min(a) << 16 | q(g).min(a) << 8 | q(b).min(a)
}

/// Resample a P surface to nw x nh. `Nearest` copies pixels exactly (and is therefore also
/// safe on S data).
pub fn resample(s: &Surface, nw: i32, nh: i32, f: Filter) -> Option<Surface> {
    if nw <= 0 || nh <= 0 || s.w <= 0 || s.h <= 0 {
        return None;
    }
    if nw == s.w && nh == s.h {
        return s.try_clone();
    }
    if f == Filter::Nearest {
        let mut out = Surface::new(nw, nh)?;
        let xs: Vec<usize> = (0..nw).map(|x| ((((x as i64) * 2 + 1) * s.w as i64) / (2 * nw as i64)).clamp(0, s.w as i64 - 1) as usize).collect();
        for y in 0..nh {
            let sy = ((((y as i64) * 2 + 1) * s.h as i64) / (2 * nh as i64)).clamp(0, s.h as i64 - 1) as i32;
            let src = s.row(sy);
            for (d, &sx) in out.row_mut(y).iter_mut().zip(xs.iter()) {
                *d = src.get(sx).copied().unwrap_or(0);
            }
        }
        return Some(out);
    }
    // Horizontal pass: s.w x s.h -> nw x s.h
    let tx = taps(s.w, nw, f)?;
    let mut tmp = Surface::new(nw, s.h)?;
    for y in 0..s.h {
        let src = s.row(y);
        let dst = tmp.row_mut(y);
        for (x, d) in dst.iter_mut().enumerate() {
            let (mut a, mut r, mut g, mut b) = (0f32, 0f32, 0f32, 0f32);
            let base = x * tx.n;
            for k in 0..tx.n {
                let w = tx.wt[base + k];
                if w == 0.0 {
                    continue;
                }
                let p = src.get(tx.idx[base + k] as usize).copied().unwrap_or(0);
                a += w * (p >> 24) as f32;
                r += w * ((p >> 16) & 255) as f32;
                g += w * ((p >> 8) & 255) as f32;
                b += w * (p & 255) as f32;
            }
            *d = pack(a, r, g, b);
        }
    }
    // Vertical pass: nw x s.h -> nw x nh
    let ty = taps(s.h, nh, f)?;
    let mut out = Surface::new(nw, nh)?;
    let mut acc = try_vec(nw as usize * 4, 0f32)?;
    for y in 0..nh as usize {
        acc.fill(0.0);
        let base = y * ty.n;
        for k in 0..ty.n {
            let w = ty.wt[base + k];
            if w == 0.0 {
                continue;
            }
            let src = tmp.row(ty.idx[base + k] as i32);
            for (c, &p) in acc.chunks_exact_mut(4).zip(src.iter()) {
                c[0] += w * (p >> 24) as f32;
                c[1] += w * ((p >> 16) & 255) as f32;
                c[2] += w * ((p >> 8) & 255) as f32;
                c[3] += w * (p & 255) as f32;
            }
        }
        for (d, c) in out.row_mut(y as i32).iter_mut().zip(acc.chunks_exact(4)) {
            *d = pack(c[0], c[1], c[2], c[3]);
        }
    }
    Some(out)
}

/// Rotate by `turns` quarter turns clockwise (1, 2 or 3). Exact pixel moves.
pub fn rotate_quarter(s: &Surface, turns: u32) -> Option<Surface> {
    let (w, h) = (s.w, s.h);
    let t = turns % 4;
    if t == 0 {
        return s.try_clone();
    }
    let (dw, dh) = if t == 2 { (w, h) } else { (h, w) };
    let mut out = Surface::new(dw, dh)?;
    for y in 0..dh {
        let row = out.row_mut(y);
        for (x, d) in row.iter_mut().enumerate() {
            let x = x as i32;
            let (sx, sy) = match t {
                1 => (y, h - 1 - x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            *d = s.get(sx, sy);
        }
    }
    Some(out)
}

/// Mirror left-right (`horizontal`) or top-bottom. Exact pixel moves.
pub fn flip(s: &Surface, horizontal: bool) -> Option<Surface> {
    let mut out = s.try_clone()?;
    if horizontal {
        for y in 0..out.h {
            out.row_mut(y).reverse();
        }
    } else {
        let w = out.w as usize;
        let h = out.h as usize;
        for y in 0..h / 2 {
            let (a, b) = out.px.split_at_mut((h - 1 - y) * w);
            if let (Some(top), Some(bot)) = (a.get_mut(y * w..y * w + w), b.get_mut(..w)) {
                top.swap_with_slice(bot);
            }
        }
    }
    Some(out)
}

// ---------- floating selection transform ----------

/// Placement of a floating `w x h` image: centre, signed scale (negative = mirrored), rotation.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct FloatXf {
    pub cx: f32,
    pub cy: f32,
    pub sx: f32,
    pub sy: f32,
    pub rot: f32,
}

impl FloatXf {
    pub fn identity_at(x: f32, y: f32, w: i32, h: i32) -> FloatXf {
        FloatXf { cx: x + w as f32 / 2.0, cy: y + h as f32 / 2.0, sx: 1.0, sy: 1.0, rot: 0.0 }
    }

    /// Local point (u, v), measured from the image centre in source pixels, to canvas space.
    pub fn to_canvas(&self, u: f32, v: f32) -> Pt {
        let (s, c) = self.rot.sin_cos();
        let (x, y) = (u * self.sx, v * self.sy);
        (self.cx + x * c - y * s, self.cy + x * s + y * c)
    }

    /// Canvas point to the rotated, unscaled frame around the centre.
    pub fn to_frame(&self, p: Pt) -> Pt {
        let (s, c) = self.rot.sin_cos();
        let (dx, dy) = (p.0 - self.cx, p.1 - self.cy);
        (dx * c + dy * s, -dx * s + dy * c)
    }

    pub fn quad(&self, w: i32, h: i32) -> [Pt; 4] {
        let (hw, hh) = (w as f32 / 2.0, h as f32 / 2.0);
        [self.to_canvas(-hw, -hh), self.to_canvas(hw, -hh), self.to_canvas(hw, hh), self.to_canvas(-hw, hh)]
    }

    pub fn bounds(&self, w: i32, h: i32) -> Rect {
        Rect::of_pts(&self.quad(w, h), 1.0)
    }

    /// Integer translation only? Then pixels can be copied 1:1.
    pub fn pure_offset(&self, w: i32, h: i32) -> Option<(i32, i32)> {
        if self.rot != 0.0 || self.sx != 1.0 || self.sy != 1.0 {
            return None;
        }
        let (x, y) = (self.cx - w as f32 / 2.0, self.cy - h as f32 / 2.0);
        if (x - x.round()).abs() < 1e-3 && (y - y.round()).abs() < 1e-3 {
            Some((x.round() as i32, y.round() as i32))
        } else {
            None
        }
    }
}

#[inline]
fn bilinear(s: &Surface, u: f32, v: f32) -> [u32; 4] {
    // (u, v) are continuous source coordinates; texel centres sit at +0.5.
    let (fu, fv) = (u - 0.5, v - 0.5);
    let (x0, y0) = (fu.floor(), fv.floor());
    let (wx, wy) = (((fu - x0) * 256.0) as u32, ((fv - y0) * 256.0) as u32);
    let (x0, y0) = (x0 as i32, y0 as i32);
    let p = [s.get(x0, y0), s.get(x0 + 1, y0), s.get(x0, y0 + 1), s.get(x0 + 1, y0 + 1)];
    let w = [(256 - wx) * (256 - wy), wx * (256 - wy), (256 - wx) * wy, wx * wy];
    let mut out = [0u32; 4];
    for (i, sh) in [24u32, 16, 8, 0].iter().enumerate() {
        let mut acc = 0u32;
        for k in 0..4 {
            acc += ((p[k] >> sh) & 255) * w[k];
        }
        out[i] = acc; // scaled by 65536
    }
    out
}

/// Render the transformed P image `src` for the canvas region `r`. Returns a P surface of
/// r's size. Bilinear, supersampled when shrinking; exact copy for pure integer offsets.
pub fn render_float(src: &Surface, xf: &FloatXf, r: Rect) -> Option<Surface> {
    let mut out = Surface::new(r.w(), r.h())?;
    if let Some((ox, oy)) = xf.pure_offset(src.w, src.h) {
        let k = r.intersect(Rect::new(ox, oy, ox + src.w, oy + src.h));
        for y in k.y0..k.y1 {
            let srow = src.row(y - oy);
            let n = k.w() as usize;
            let s0 = (k.x0 - ox) as usize;
            let d0 = (k.x0 - r.x0) as usize;
            if let (Some(s), Some(d)) = (srow.get(s0..s0 + n), out.row_mut(y - r.y0).get_mut(d0..d0 + n)) {
                d.copy_from_slice(s);
            }
        }
        return Some(out);
    }
    let sx = if xf.sx.abs() < 1e-3 { 1e-3f32.copysign(xf.sx) } else { xf.sx };
    let sy = if xf.sy.abs() < 1e-3 { 1e-3f32.copysign(xf.sy) } else { xf.sy };
    let (sn, cs) = xf.rot.sin_cos();
    let (hw, hh) = (src.w as f32 / 2.0, src.h as f32 / 2.0);
    let nx = (1.0 / sx.abs()).ceil().clamp(1.0, 4.0) as i32;
    let ny = (1.0 / sy.abs()).ceil().clamp(1.0, 4.0) as i32;
    let norm = (nx * ny) as u32;
    // Source-space step for one canvas pixel in x.
    let (dux, dvx) = (cs / sx, -sn / sy);
    for y in 0..out.h {
        let row = out.row_mut(y);
        for (x, d) in row.iter_mut().enumerate() {
            let mut acc = [0u64; 4];
            for j in 0..ny {
                for i in 0..nx {
                    let px = (r.x0 + x as i32) as f32 + (i as f32 + 0.5) / nx as f32 - xf.cx;
                    let py = (r.y0 + y) as f32 + (j as f32 + 0.5) / ny as f32 - xf.cy;
                    let u = (px * cs + py * sn) / sx + hw;
                    let v = (-px * sn + py * cs) / sy + hh;
                    if u < -1.0 || v < -1.0 || u > src.w as f32 + 1.0 || v > src.h as f32 + 1.0 {
                        continue;
                    }
                    let s = bilinear(src, u, v);
                    for c in 0..4 {
                        acc[c] += s[c] as u64;
                    }
                }
            }
            let q = |v: u64| ((v / norm as u64 + 32768) >> 16).min(255) as u32;
            let a = q(acc[0]);
            if a != 0 {
                *d = a << 24 | q(acc[1]).min(a) << 16 | q(acc[2]).min(a) << 8 | q(acc[3]).min(a);
            }
        }
    }
    let _ = (dux, dvx);
    Some(out)
}
