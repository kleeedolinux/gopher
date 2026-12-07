//! Flood fill / magic wand region finding and selection-mask construction.

use crate::geom::{Pt, Rect};
use crate::raster::poly_cov;
use crate::tiles::{Mask, Surface};

#[inline]
fn dist(a: u32, b: u32) -> u32 {
    let d = |sh: u32| ((a >> sh) & 255).abs_diff((b >> sh) & 255);
    d(24).max(d(16)).max(d(8)).max(d(0))
}

/// Region of `src` (premultiplied pixels) matching the pixel at (x, y) within `tol` (0..=255,
/// largest channel difference). `contiguous` = only pixels connected to the seed.
/// The result has 255 where matched. `None` on allocation failure or a seed outside the image.
pub fn flood(src: &Surface, x: i32, y: i32, tol: u32, contiguous: bool) -> Option<Mask> {
    if x < 0 || y < 0 || x >= src.w || y >= src.h {
        return None;
    }
    let mut m = Mask::new(src.w, src.h)?;
    let seed = src.get(x, y);
    let w = src.w as usize;
    if !contiguous {
        for (d, &p) in m.a.iter_mut().zip(src.px.iter()) {
            if dist(p, seed) <= tol {
                *d = 255;
            }
        }
        return Some(m);
    }
    let ok = |px: &[u32], i: usize| px.get(i).is_some_and(|&p| dist(p, seed) <= tol);
    let mut stack: Vec<(i32, i32)> = Vec::new();
    stack.push((x, y));
    while let Some((sx, sy)) = stack.pop() {
        let row = sy as usize * w;
        if m.a.get(row + sx as usize).copied() != Some(0) || !ok(&src.px, row + sx as usize) {
            continue;
        }
        let (mut l, mut r) = (sx, sx);
        while l > 0 && m.a.get(row + l as usize - 1).copied() == Some(0) && ok(&src.px, row + l as usize - 1) {
            l -= 1;
        }
        while r + 1 < src.w && m.a.get(row + r as usize + 1).copied() == Some(0) && ok(&src.px, row + r as usize + 1) {
            r += 1;
        }
        if let Some(s) = m.a.get_mut(row + l as usize..row + r as usize + 1) {
            s.fill(255);
        }
        for ny in [sy - 1, sy + 1] {
            if ny < 0 || ny >= src.h {
                continue;
            }
            let nrow = ny as usize * w;
            let mut in_run = false;
            for cx in l..=r {
                let i = nrow + cx as usize;
                let fillable = m.a.get(i).copied() == Some(0) && ok(&src.px, i);
                if fillable && !in_run {
                    if stack.try_reserve(1).is_err() {
                        return None;
                    }
                    stack.push((cx, ny));
                }
                in_run = fillable;
            }
        }
    }
    Some(m)
}

// ---------- selection masks ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SelMode {
    Replace,
    Add,
    Subtract,
    Intersect,
}

pub fn rect_mask(w: i32, h: i32, r: Rect) -> Option<Mask> {
    let mut m = Mask::new(w, h)?;
    let r = r.intersect(m.rect());
    for y in r.y0..r.y1 {
        if let Some(s) = m.row_mut(y).get_mut(r.x0 as usize..r.x1 as usize) {
            s.fill(255);
        }
    }
    Some(m)
}

/// Anti-aliased ellipse inscribed in the float box.
pub fn ellipse_mask(w: i32, h: i32, x0: f32, y0: f32, x1: f32, y1: f32) -> Option<Mask> {
    let mut m = Mask::new(w, h)?;
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (a, b) = ((x1 - x0).abs() / 2.0, (y1 - y0).abs() / 2.0);
    if a <= 0.0 || b <= 0.0 {
        return Some(m);
    }
    let r = Rect::from_f(x0, y0, x1, y1, 1.0).intersect(m.rect());
    for y in r.y0..r.y1 {
        let row = m.row_mut(y);
        for x in r.x0..r.x1 {
            let (px, py) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let (ux, uy) = (px / a, py / b);
            let k0 = (ux * ux + uy * uy).sqrt();
            let (gx, gy) = (px / (a * a), py / (b * b));
            let k1 = (gx * gx + gy * gy).sqrt();
            let d = if k1 < 1e-9 { -a.min(b) } else { k0 * (k0 - 1.0) / k1 };
            if let Some(v) = row.get_mut(x as usize) {
                *v = ((0.5 - d).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }
    Some(m)
}

/// Anti-aliased polygon (lasso) mask.
pub fn poly_mask(w: i32, h: i32, pts: &[Pt]) -> Option<Mask> {
    let mut m = Mask::new(w, h)?;
    let r = Rect::of_pts(pts, 1.0).intersect(m.rect());
    if r.is_empty() || pts.len() < 3 {
        return Some(m);
    }
    let cov = poly_cov(pts, r)?;
    let cw = r.w() as usize;
    for y in r.y0..r.y1 {
        let s0 = (y - r.y0) as usize * cw;
        if let (Some(src), Some(dst)) = (cov.get(s0..s0 + cw), m.row_mut(y).get_mut(r.x0 as usize..r.x1 as usize)) {
            dst.copy_from_slice(src);
        }
    }
    Some(m)
}

/// Combine a new mask with the current selection. `None` = nothing selected.
pub fn combine(base: Option<&Mask>, mut new: Mask, mode: SelMode) -> Option<Mask> {
    match (base, mode) {
        (_, SelMode::Replace) | (None, SelMode::Add) => {}
        (None, _) => return None,
        (Some(b), _) if b.a.len() != new.a.len() => {}
        (Some(b), SelMode::Add) => {
            for (n, &o) in new.a.iter_mut().zip(b.a.iter()) {
                *n = (*n).max(o);
            }
        }
        (Some(b), SelMode::Subtract) => {
            for (n, &o) in new.a.iter_mut().zip(b.a.iter()) {
                *n = o.min(255 - *n);
            }
        }
        (Some(b), SelMode::Intersect) => {
            for (n, &o) in new.a.iter_mut().zip(b.a.iter()) {
                *n = (*n).min(o);
            }
        }
    }
    if new.a.iter().all(|&v| v == 0) {
        None
    } else {
        Some(new)
    }
}

/// Inverted selection (`None` in = nothing selected, so everything becomes selected).
pub fn invert(base: Option<&Mask>, w: i32, h: i32) -> Option<Mask> {
    let mut m = Mask::new(w, h)?;
    match base {
        Some(b) if b.a.len() == m.a.len() => {
            for (n, &o) in m.a.iter_mut().zip(b.a.iter()) {
                *n = 255 - o;
            }
        }
        _ => m.a.fill(255),
    }
    if m.a.iter().all(|&v| v == 0) {
        None
    } else {
        Some(m)
    }
}
