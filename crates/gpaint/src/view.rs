//! Viewport rendering: the composited image to a screen-space pixel buffer.
//! Crisp nearest-neighbour (with an optional pixel grid) when zoomed in, exact box filtering of
//! premultiplied pixels when zoomed out, a checkerboard behind anything transparent.
//! Pure CPU and free of Win32 types, so it is testable and exportable.

use crate::comp::Compositor;
use crate::doc::Document;
use crate::geom::Rect;
use crate::px::mul_px;
use crate::tiles::{Mask, TSHIFT};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewXf {
    pub zoom: f64,
    /// Scroll offset in screen pixels: screen = canvas * zoom - (sx, sy).
    pub sx: i64,
    pub sy: i64,
}

pub const ZOOM_MIN: f64 = 0.05;
pub const ZOOM_MAX: f64 = 64.0;

impl ViewXf {
    pub fn to_canvas(&self, x: f64, y: f64) -> (f64, f64) {
        ((x + self.sx as f64) / self.zoom, (y + self.sy as f64) / self.zoom)
    }

    pub fn to_screen(&self, cx: f64, cy: f64) -> (f64, f64) {
        (cx * self.zoom - self.sx as f64, cy * self.zoom - self.sy as f64)
    }

    /// Screen rect covering the canvas rect `r`.
    pub fn rect_to_screen(&self, r: Rect) -> Rect {
        if r.is_empty() {
            return Rect::EMPTY;
        }
        let (x0, y0) = self.to_screen(r.x0 as f64, r.y0 as f64);
        let (x1, y1) = self.to_screen(r.x1 as f64, r.y1 as f64);
        let c = |v: f64| v.clamp(-1.0e9, 1.0e9);
        Rect::new(c(x0).floor() as i32, c(y0).floor() as i32, c(x1).ceil() as i32, c(y1).ceil() as i32)
    }

}

#[derive(Clone, Copy)]
pub struct ViewStyle {
    /// Colour around the canvas, 0x00RRGGBB.
    pub bg: u32,
    pub chk_a: u32,
    pub chk_b: u32,
    /// Draw the pixel grid (only takes effect at zoom >= 8).
    pub grid: bool,
    pub grid_rgb: u32,
}

/// Canvas pixel ranges [c0, c1) per screen coordinate in [a, b); c0 = i32::MIN marks "outside".
fn spans(a: i32, b: i32, scroll: i64, zoom: f64, size: i32) -> Vec<(i32, i32)> {
    (a..b)
        .map(|s| {
            let c0 = ((s as i64 + scroll) as f64 / zoom).floor();
            let c1 = ((s as i64 + 1 + scroll) as f64 / zoom).floor();
            let c0 = c0.clamp(-2.0e9, 2.0e9) as i64;
            let c1 = (c1.clamp(-2.0e9, 2.0e9) as i64).max(c0 + 1);
            let (c0, c1) = (c0.max(0), c1.min(size as i64));
            if c0 >= c1 {
                (i32::MIN, i32::MIN)
            } else {
                (c0 as i32, c1 as i32)
            }
        })
        .collect()
}

fn fetch<'a>(comp: &'a Compositor, trow: &mut [Option<&'a [u32]>], tx0: i32, cy: i32) {
    let ty = cy >> TSHIFT;
    let base = ((cy & 255) << 8) as usize;
    for (k, slot) in trow.iter_mut().enumerate() {
        *slot = comp.peek(tx0 + k as i32, ty).and_then(|t| t.get(base..base + 256));
    }
}

/// Render the screen rect `r` of the view into `out` (`ow` x `oh`, 0xFFRRGGBB).
#[allow(clippy::too_many_arguments)]
pub fn render(comp: &mut Compositor, doc: &Document, xf: &ViewXf, out: &mut [u32], ow: i32, oh: i32, r: Rect, st: &ViewStyle) {
    let r = r.intersect(Rect::new(0, 0, ow, oh));
    if r.is_empty() || out.len() < ow as usize * oh as usize || !(xf.zoom > 0.0) {
        return;
    }
    let cols = spans(r.x0, r.x1, xf.sx, xf.zoom, doc.w);
    let rows = spans(r.y0, r.y1, xf.sy, xf.zoom, doc.h);
    // Canvas area needed, then make sure it is composited.
    let mut need = Rect::EMPTY;
    let xr = cols.iter().filter(|c| c.0 != i32::MIN).fold((i32::MAX, i32::MIN), |a, c| (a.0.min(c.0), a.1.max(c.1)));
    let yr = rows.iter().filter(|c| c.0 != i32::MIN).fold((i32::MAX, i32::MIN), |a, c| (a.0.min(c.0), a.1.max(c.1)));
    if xr.0 < xr.1 && yr.0 < yr.1 {
        need = Rect::new(xr.0, yr.0, xr.1, yr.1);
        comp.ensure(doc, need);
    }
    let bg = 0xFF00_0000 | st.bg;
    let grid = st.grid && xf.zoom >= 8.0;
    let (tx0, tx1) = if need.is_empty() { (0, -1) } else { (need.x0 >> TSHIFT, (need.x1 - 1) >> TSHIFT) };
    let ntx = (tx1 - tx0 + 1).max(0) as usize;
    let mut trow: Vec<Option<&[u32]>> = vec![None; ntx];
    let zoomed_out = xf.zoom < 1.0;
    let mut acc: Vec<[u32; 4]> = if zoomed_out { vec![[0; 4]; cols.len()] } else { Vec::new() };
    let comp = &*comp;
    let edge_of = |s: i32, scroll: i64| ((s as i64 - 1 + scroll) as f64 / xf.zoom).floor() != ((s as i64 + scroll) as f64 / xf.zoom).floor();
    let col_edge: Vec<bool> = if grid { (r.x0..r.x1).map(|x| edge_of(x, xf.sx)).collect() } else { Vec::new() };
    for (j, &(cy0, cy1)) in rows.iter().enumerate() {
        let y = r.y0 + j as i32;
        let o0 = y as usize * ow as usize + r.x0 as usize;
        let Some(orow) = out.get_mut(o0..o0 + cols.len()) else { return };
        if cy0 == i32::MIN {
            orow.fill(bg);
            continue;
        }
        let chk_y = (y as i64 + xf.sy) >> 3;
        if !zoomed_out {
            fetch(comp, &mut trow, tx0, cy0);
            let grid_row = grid && edge_of(y, xf.sy);
            for (i, (o, &(cx, _))) in orow.iter_mut().zip(cols.iter()).enumerate() {
                if cx == i32::MIN {
                    *o = bg;
                    continue;
                }
                let p = match trow.get(((cx >> TSHIFT) - tx0) as usize) {
                    Some(Some(t)) => t[(cx & 255) as usize],
                    _ => 0,
                };
                let a = p >> 24;
                let mut v = if a == 255 {
                    p
                } else {
                    let x = r.x0 + i as i32;
                    let c = if (((x as i64 + xf.sx) >> 3) ^ chk_y) & 1 == 0 { st.chk_a } else { st.chk_b };
                    0xFF00_0000 | p.wrapping_add(mul_px(c, 255 - a))
                };
                if grid && (grid_row || col_edge.get(i).copied().unwrap_or(false)) {
                    v = 0xFF00_0000 | crate::px::lerp_px(v & 0x00FF_FFFF, st.grid_rgb, 72);
                }
                *o = v;
            }
        } else {
            for a in acc.iter_mut() {
                *a = [0; 4];
            }
            for cy in cy0..cy1 {
                fetch(comp, &mut trow, tx0, cy);
                for (a, &(cx0, cx1)) in acc.iter_mut().zip(cols.iter()) {
                    if cx0 == i32::MIN {
                        continue;
                    }
                    for cx in cx0..cx1 {
                        if let Some(Some(t)) = trow.get(((cx >> TSHIFT) - tx0) as usize) {
                            let p = t[(cx & 255) as usize];
                            a[0] += p >> 24;
                            a[1] += (p >> 16) & 255;
                            a[2] += (p >> 8) & 255;
                            a[3] += p & 255;
                        }
                    }
                }
            }
            let ny = (cy1 - cy0) as u32;
            for (i, ((o, a), &(cx0, cx1))) in orow.iter_mut().zip(acc.iter()).zip(cols.iter()).enumerate() {
                if cx0 == i32::MIN {
                    *o = bg;
                    continue;
                }
                let n = (cx1 - cx0) as u32 * ny;
                let q = |v: u32| ((v + n / 2) / n).min(255);
                let al = q(a[0]);
                let p = al << 24 | q(a[1]).min(al) << 16 | q(a[2]).min(al) << 8 | q(a[3]).min(al);
                *o = if al == 255 {
                    p
                } else {
                    let x = r.x0 + i as i32;
                    let c = if (((x as i64 + xf.sx) >> 3) ^ chk_y) & 1 == 0 { st.chk_a } else { st.chk_b };
                    0xFF00_0000 | p.wrapping_add(mul_px(c, 255 - al))
                };
            }
        }
    }
}

/// Marching ants: mark screen pixels of `r` that sit on the selection boundary, straight into
/// the pixel buffer. Cost is proportional to the screen area, not to the selection's complexity.
#[allow(clippy::too_many_arguments)]
pub fn draw_ants(mask: &Mask, xf: &ViewXf, out: &mut [u32], ow: i32, oh: i32, r: Rect, phase: i32) {
    let r = r.intersect(Rect::new(0, 0, ow, oh));
    if r.is_empty() || out.len() < ow as usize * oh as usize || !(xf.zoom > 0.0) {
        return;
    }
    // Canvas x per screen column, one extra on each side; -1 = outside the canvas.
    let map = |s: i32, scroll: i64, size: i32| -> i32 {
        let c = ((s as i64 + scroll) as f64 / xf.zoom).floor();
        if c < 0.0 || c >= size as f64 {
            -1
        } else {
            c as i32
        }
    };
    let xs: Vec<i32> = (r.x0 - 1..=r.x1).map(|x| map(x, xf.sx, mask.w)).collect();
    let empty: &[u8] = &[];
    let sel = |row: &[u8], cx: i32| cx >= 0 && row.get(cx as usize).is_some_and(|&v| v >= 128);
    for y in r.y0..r.y1 {
        let cy = map(y, xf.sy, mask.h);
        let cy_up = map(y - 1, xf.sy, mask.h);
        let row = if cy >= 0 { mask.row(cy) } else { empty };
        let up = if cy_up >= 0 { mask.row(cy_up) } else { empty };
        if row.is_empty() && up.is_empty() {
            continue;
        }
        let o0 = y as usize * ow as usize;
        for x in r.x0..r.x1 {
            let i = (x - r.x0 + 1) as usize;
            let (c, l) = (xs[i], xs[i - 1]);
            let here = sel(row, c);
            // On the boundary when the pixel to the left or above differs.
            if here != sel(row, l) || here != sel(up, c) {
                if let Some(o) = out.get_mut(o0 + x as usize) {
                    *o = if ((x + y + phase) >> 2) & 1 == 0 { 0xFF00_0000 } else { 0xFFFF_FFFF };
                }
            }
        }
    }
}
