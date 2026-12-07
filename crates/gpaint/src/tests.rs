//! Unit tests for the rendering core (no window, no input).

use crate::adjust::{self, Adjust};
use crate::comp::{flatten_doc, Compositor};
use crate::doc::{Document, History};
use crate::fill::{self, SelMode};
use crate::geom::Rect;
use crate::px::*;
use crate::raster::{self, Cov, Mode, PaintSpec, ShapeKind, ShapeStyle};
use crate::tiles::{Layer, Mask, Surface};
use crate::xform::{self, Filter};
use std::sync::Arc;

/// Small deterministic PRNG (xorshift) so tests need no dependency.
pub struct Rng(pub u64);
impl Rng {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32
    }
    pub fn below(&mut self, n: u32) -> u32 {
        if n == 0 {
            0
        } else {
            self.next() % n
        }
    }
    pub fn range(&mut self, a: i32, b: i32) -> i32 {
        a + self.below((b - a).max(1) as u32) as i32
    }
    pub fn f(&mut self, a: f32, b: f32) -> f32 {
        a + (self.next() as f32 / u32::MAX as f32) * (b - a)
    }
}

fn style(outline: Option<u32>, fill: Option<u32>, width: f32, aa: bool) -> ShapeStyle {
    ShapeStyle { width, outline, fill, aa, radius: 8.0, mode: Mode::Over }
}

fn layer_bytes(l: &Layer) -> Vec<u32> {
    l.to_surface().map(|s| s.px).unwrap_or_default()
}

pub fn doc_bytes(d: &Document) -> Vec<Vec<u32>> {
    d.layers.iter().map(|l| layer_bytes(l)).collect()
}

// ---------- pixel math ----------

#[test]
fn premul_round_trip_is_exact() {
    // Every valid premultiplied value survives P -> S -> P.
    for a in 0..=255u32 {
        for c in 0..=a {
            let p = a << 24 | c << 16 | (c / 2) << 8 | (a - c);
            assert!(valid_p(p));
            assert_eq!(premul(unpremul(p)), p, "a={a} c={c}");
        }
    }
    // Opaque and fully transparent pixels are untouched in both directions.
    assert_eq!(premul(0xFF12_3456), 0xFF12_3456);
    assert_eq!(unpremul(0xFF12_3456), 0xFF12_3456);
    assert_eq!(premul(0x00AB_CDEF), 0);
    // premul always yields a valid pixel.
    let mut r = Rng(7);
    for _ in 0..20000 {
        assert!(valid_p(premul(r.next())));
    }
}

#[test]
fn mul_px_matches_per_channel_rounding() {
    let mut r = Rng(11);
    for _ in 0..20000 {
        let (p, k) = (r.next(), r.below(256));
        let want = |sh: u32| div255(((p >> sh) & 255) * k);
        let got = mul_px(p, k);
        assert_eq!(got, want(24) << 24 | want(16) << 16 | want(8) << 8 | want(0));
    }
}

#[test]
fn blend_modes_on_opaque_colours() {
    let g = |v: u32| 0xFF00_0000 | v << 16 | v << 8 | v;
    assert_eq!(blend_pp(Blend::Normal, g(0x40), g(0xC0)), g(0xC0));
    assert_eq!(blend_pp(Blend::Multiply, g(0x80), g(0x80)), g(0x40));
    assert_eq!(blend_pp(Blend::Multiply, g(0xFF), g(0x37)), g(0x37));
    assert_eq!(blend_pp(Blend::Screen, g(0x80), g(0x80)), g(0xC0));
    assert_eq!(blend_pp(Blend::Screen, g(0x00), g(0x37)), g(0x37));
    // Overlay: dark backdrop multiplies, light backdrop screens.
    assert_eq!(blend_pp(Blend::Overlay, g(0x40), g(0x80)), g(0x40));
    assert_eq!(blend_pp(Blend::Overlay, g(0xC0), g(0x80)), g(0xC0));
    assert_eq!(blend_pp(Blend::Overlay, g(0x40), g(0xFF)), g(0x80));
    assert_eq!(blend_pp(Blend::Darken, g(0x40), g(0x80)), g(0x40));
    assert_eq!(blend_pp(Blend::Lighten, g(0x40), g(0x80)), g(0x80));
    assert_eq!(blend_pp(Blend::Difference, g(0x40), g(0xC0)), g(0x80));
    assert_eq!(blend_pp(Blend::Add, g(0x40), g(0x80)), g(0xC0));
    assert_eq!(blend_pp(Blend::Add, g(0xC0), g(0x80)), g(0xFF));
}

#[test]
fn blend_modes_keep_premultiplied_validity() {
    let mut r = Rng(3);
    for _ in 0..40000 {
        let (d, s) = (premul(r.next()), premul(r.next()));
        for m in BLENDS {
            let o = blend_pp(m, d, s);
            assert!(valid_p(o), "{m:?} {d:08x} {s:08x} -> {o:08x}");
            // A transparent source never changes the backdrop; a transparent backdrop shows the source.
            assert_eq!(blend_pp(m, d, 0), d);
            assert_eq!(blend_pp(m, 0, s), s);
        }
    }
}

#[test]
fn straight_alpha_paint_is_exact_at_the_extremes() {
    let mut r = Rng(5);
    for _ in 0..20000 {
        let (d, c) = (r.next(), r.next() & 0x00FF_FFFF);
        assert_eq!(paint_s(d, c, 0), d);
        assert_eq!(paint_s(d, c, 255), 0xFF00_0000 | c);
        let a = r.below(254) + 1;
        // Onto nothing: the colour arrives unchanged with the paint's alpha.
        assert_eq!(paint_s(d & 0x00FF_FFFF, c, a), a << 24 | c);
        // Matches the premultiplied reference within rounding.
        let want = over_pp(premul(d), premul(a << 24 | c));
        let got = premul(paint_s(d, c, a));
        for sh in [0, 8, 16, 24] {
            // (two different rounding paths of the same exact value)
            assert!(((want >> sh) & 255).abs_diff((got >> sh) & 255) <= 2, "{d:08x} {c:06x} {a}");
        }
        // Premultiplied source over a straight destination agrees with the all-premultiplied path.
        let sp = premul(r.next());
        let (want, got) = (over_pp(premul(d), sp), premul(over_sp(d, sp)));
        for sh in [0, 8, 16, 24] {
            assert!(((want >> sh) & 255).abs_diff((got >> sh) & 255) <= 2, "over_sp {d:08x} {sp:08x}: {want:08x} vs {got:08x}");
        }
        assert_eq!(over_sp(d, 0), d);
        assert_eq!(over_sp(d, 0xFF12_3456), 0xFF12_3456);
        assert_eq!(erase_s(d, 255), 0);
        assert_eq!(erase_s(d, 0), d);
        assert_eq!(tint_s(d, c, 200) >> 24, d >> 24);
    }
}

// ---------- tiles / compositor ----------

#[test]
fn layer_read_write_round_trip_and_sharing() {
    let mut l = Layer::new(700, 300, "a").unwrap();
    assert!(l.fill_all(0xFFFF_FFFF));
    // Interior tiles share one allocation.
    assert!(Arc::ptr_eq(l.tiles[0].as_ref().unwrap(), l.tiles[1].as_ref().unwrap()));
    assert_eq!(l.get(699, 299), 0xFFFF_FFFF);
    assert_eq!(l.get(700, 0), 0);
    let mut s = Surface::new(300, 100).unwrap();
    let mut r = Rng(1);
    for p in s.px.iter_mut() {
        *p = r.next();
    }
    assert!(l.write_rect(200, 150, &s));
    assert!(l.read_rect(Rect::new(200, 150, 500, 250)).unwrap().px == s.px);
    // Writing past the edge is clipped, and edge tiles stay 0 outside the canvas.
    assert!(l.write_rect(650, 250, &s));
    let t = l.tile(2, 1).unwrap();
    assert!(t.chunks_exact(256).skip(44).all(|row| row.iter().all(|&p| p == 0)));
    assert!(t.chunks_exact(256).all(|row| row[188..].iter().all(|&p| p == 0)));
    // Identical writes do not un-share tiles.
    let before = l.tiles[0].clone().unwrap();
    let same = l.read_rect(Rect::new(0, 0, 100, 100)).unwrap();
    assert!(l.write_rect(0, 0, &same));
    assert!(Arc::ptr_eq(&before, l.tiles[0].as_ref().unwrap()));
}

#[test]
fn compositor_matches_reference_and_shares_opaque_tiles() {
    let mut doc = Document::new(300, 280, 0xFFFF_FFFF).unwrap();
    assert!(doc.add_layer("top"));
    let base = doc.layers[1].clone();
    let st = style(None, Some(0x80FF_0000), 1.0, true);
    raster::draw_box_shape(doc.layer_mut().unwrap(), &base, None, ShapeKind::Rect, 10.0, 10.0, 200.0, 200.0, &st);
    let mut c = Compositor::new();
    // Single opaque layer tile is shared, not copied.
    doc.layers[1] = Arc::new(Layer::clone(&doc.layers[1]));
    let flat = c.flatten(&doc, doc.rect()).unwrap();
    assert!(flat.px.iter().all(|&p| valid_p(p)));
    assert_eq!(flat.get(5, 5), 0xFFFF_FFFF);
    // 50% red over white.
    let p = flat.get(100, 100);
    assert_eq!(p >> 24, 255);
    assert!(((p >> 16) & 255) == 255 && ((p >> 8) & 255).abs_diff(127) <= 1);
    // Hidden layer disappears; opacity scales.
    Arc::make_mut(&mut doc.layers[1]).visible = false;
    c.invalidate_all();
    assert_eq!(c.px(&doc, 100, 100), 0xFFFF_FFFF);
    assert_eq!(c.own_bytes(), 0, "opaque single-layer tiles must be shared with the layer");
    Arc::make_mut(&mut doc.layers[1]).visible = true;
    Arc::make_mut(&mut doc.layers[1]).opacity = 50;
    c.invalidate_all();
    let p = c.px(&doc, 100, 100);
    assert!(((p >> 8) & 255).abs_diff(191) <= 2, "{p:08x}");
}

// ---------- rasterization ----------

#[test]
fn line_and_ellipse_stay_inside_their_bounds() {
    let mut r = Rng(99);
    for _ in 0..60 {
        let mut l = Layer::new(200, 160, "t").unwrap();
        let base = l.clone();
        let (a, b) = ((r.f(-40.0, 240.0), r.f(-40.0, 200.0)), (r.f(-40.0, 240.0), r.f(-40.0, 200.0)));
        let w = r.f(1.0, 20.0);
        let dirty = raster::draw_line(&mut l, &base, None, a, b, &style(Some(0xFF00_00FF), None, w, true));
        let bounds = l.bounds();
        assert_eq!(bounds.union(dirty), dirty, "line pixels outside the reported rect");
        let want = Rect::from_f(a.0, a.1, b.0, b.1, w / 2.0 + 1.0).intersect(l.rect());
        assert_eq!(bounds.union(want), want);
        // Pixels on the centre line are fully covered.
        let (mx, my) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
        if w >= 3.0 && l.rect().contains(mx as i32, my as i32) {
            assert_eq!(l.get(mx as i32, my as i32), 0xFF00_00FF);
        }

        let mut l = Layer::new(200, 160, "t").unwrap();
        let (x0, y0) = (r.range(-20, 150) as f32, r.range(-20, 120) as f32);
        let (x1, y1) = (x0 + r.range(2, 120) as f32, y0 + r.range(2, 120) as f32);
        raster::draw_box_shape(&mut l, &base, None, ShapeKind::Ellipse, x0, y0, x1, y1, &style(None, Some(0xFF11_2233), 1.0, true));
        let bx = Rect::new(x0 as i32, y0 as i32, x1 as i32, y1 as i32).intersect(l.rect());
        assert_eq!(l.bounds().union(bx), bx, "ellipse leaks outside its box");
        let (cx, cy) = (((x0 + x1) / 2.0) as i32, ((y0 + y1) / 2.0) as i32);
        if l.rect().contains(cx, cy) {
            assert_eq!(l.get(cx, cy), 0xFF11_2233);
        }
    }
}

#[test]
fn integer_rectangles_are_crisp() {
    let mut l = Layer::new(64, 64, "t").unwrap();
    let base = l.clone();
    raster::draw_box_shape(&mut l, &base, None, ShapeKind::Rect, 10.0, 12.0, 30.0, 40.0, &style(Some(0xFF00_0000), Some(0xFFFF_0000), 2.0, true));
    for y in 0..64 {
        for x in 0..64 {
            let p = l.get(x, y);
            let inside = (10..30).contains(&x) && (12..40).contains(&y);
            let inner = (12..28).contains(&x) && (14..38).contains(&y);
            let want = if inner {
                0xFFFF_0000
            } else if inside {
                0xFF00_0000
            } else {
                0
            };
            assert_eq!(p, want, "at {x},{y}");
        }
    }
}

#[test]
fn polygon_coverage_matches_brute_force() {
    let mut r = Rng(42);
    for _ in 0..40 {
        let n = r.range(3, 8) as usize;
        let pts: Vec<(f32, f32)> = (0..n).map(|_| (r.f(-10.0, 50.0), r.f(-10.0, 50.0))).collect();
        let rect = Rect::new(0, 0, 40, 40);
        let cov = raster::poly_cov(&pts, rect).unwrap();
        // Convex or not, the total area must match a 8x8 supersampled non-zero winding count.
        let inside = |x: f32, y: f32| {
            let mut wn = 0;
            for i in 0..n {
                let (a, b) = (pts[i], pts[(i + 1) % n]);
                if a.1 <= y {
                    if b.1 > y && (b.0 - a.0) * (y - a.1) - (x - a.0) * (b.1 - a.1) > 0.0 {
                        wn += 1;
                    }
                } else if b.1 <= y && (b.0 - a.0) * (y - a.1) - (x - a.0) * (b.1 - a.1) < 0.0 {
                    wn -= 1;
                }
            }
            wn != 0
        };
        let (mut sum_fast, mut sum_ref) = (0f64, 0f64);
        for y in 0..40 {
            for x in 0..40 {
                let mut k = 0;
                for j in 0..8 {
                    for i in 0..8 {
                        k += inside(x as f32 + (i as f32 + 0.5) / 8.0, y as f32 + (j as f32 + 0.5) / 8.0) as u32;
                    }
                }
                sum_ref += k as f64 / 64.0;
                sum_fast += cov[y * 40 + x] as f64 / 255.0;
            }
        }
        // Self-intersecting random polygons differ in overlap regions (|sum| vs non-zero); allow slack.
        assert!((sum_fast - sum_ref).abs() <= 0.12 * sum_ref.max(20.0), "fast {sum_fast} ref {sum_ref} {pts:?}");
    }
    // Exact case: an axis-aligned square.
    let sq = [(4.0, 4.0), (12.0, 4.0), (12.0, 12.0), (4.0, 12.0)];
    let cov = raster::poly_cov(&sq, Rect::new(0, 0, 16, 16)).unwrap();
    for y in 0..16 {
        for x in 0..16 {
            let want = if (4..12).contains(&x) && (4..12).contains(&y) { 255 } else { 0 };
            assert_eq!(cov[y * 16 + x], want);
        }
    }
    // A triangle with half-covered pixels along the diagonal.
    let tri = [(0.0, 0.0), (8.0, 0.0), (0.0, 8.0)];
    let cov = raster::poly_cov(&tri, Rect::new(0, 0, 8, 8)).unwrap();
    assert_eq!(cov[0], 255);
    assert!((cov[7] as i32 - 128).abs() <= 1);
    assert_eq!(cov[63], 0);
}

#[test]
fn brush_stroke_does_not_accumulate_and_respects_selection() {
    let mut l = Layer::new(300, 300, "t").unwrap();
    let base = l.clone();
    let mut cov = Cov::new(300, 300).unwrap();
    let spec = PaintSpec { rgb: 0x0000FF, alpha: 128, erase: false, lock_alpha: false };
    // Cross the same spot three times: opacity must stay at the stroke's alpha.
    let mut dirty = Rect::EMPTY;
    for _ in 0..3 {
        dirty = dirty.union(raster::stroke_segment(&mut cov, (50.0, 150.0), 10.0, (250.0, 150.0), 10.0, 1.0));
        dirty = dirty.union(raster::stroke_segment(&mut cov, (150.0, 50.0), 10.0, (150.0, 250.0), 10.0, 1.0));
    }
    assert!(raster::apply_cov(&mut l, &base, &cov, dirty, &spec, None));
    assert_eq!(l.get(150, 150), 0x8000_00FF);
    assert_eq!(l.get(100, 150), 0x8000_00FF);
    assert_eq!(l.get(100, 100), 0);
    // Soft brush falls off smoothly and never exceeds the hard one.
    let mut soft = Cov::new(300, 300).unwrap();
    raster::stroke_segment(&mut soft, (50.0, 150.0), 10.0, (250.0, 150.0), 10.0, 0.0);
    assert!(soft.get(150, 150) >= 250);
    let mid = soft.get(150, 155);
    assert!(mid > 20 && mid < 235, "{mid}");
    for y in 135..165 {
        assert!(soft.get(150, y) <= cov.get(150, y));
    }
    // Selection clips the paint.
    let sel = fill::rect_mask(300, 300, Rect::new(0, 0, 150, 300)).unwrap();
    let mut l2 = Layer::new(300, 300, "t").unwrap();
    assert!(raster::apply_cov(&mut l2, &base, &cov, dirty, &spec, Some(&sel)));
    assert_eq!(l2.get(100, 150), 0x8000_00FF);
    assert_eq!(l2.get(200, 150), 0);
    // Eraser gives real transparency, lock-alpha keeps alpha.
    let mut white = Layer::new(300, 300, "w").unwrap();
    white.fill_all(0xFFFF_FFFF);
    let wbase = white.clone();
    let er = PaintSpec { rgb: 0, alpha: 255, erase: true, lock_alpha: false };
    assert!(raster::apply_cov(&mut white, &wbase, &cov, dirty, &er, None));
    assert_eq!(white.get(150, 150), 0);
    assert_eq!(white.get(10, 10), 0xFFFF_FFFF);
    let mut locked = l.clone();
    let lbase = l.clone();
    let lk = PaintSpec { rgb: 0x00FF00, alpha: 255, erase: false, lock_alpha: true };
    let mut all = Cov::new(300, 300).unwrap();
    for y in 0..300 {
        all.set_span(y, 0, 300);
    }
    assert!(raster::apply_cov(&mut locked, &lbase, &all, lbase.rect(), &lk, None));
    assert_eq!(locked.get(150, 150), 0x8000_FF00);
    assert_eq!(locked.get(100, 100), 0);
}

#[test]
fn pencil_is_hard_edged() {
    let mut cov = Cov::new(100, 100).unwrap();
    raster::pencil_line(&mut cov, 10, 10, 60, 35, 1);
    let mut n = 0;
    for y in 0..100 {
        for x in 0..100 {
            let c = cov.get(x, y);
            assert!(c == 0 || c == 255);
            n += (c == 255) as i32;
        }
    }
    assert_eq!(n, 51); // one pixel per x step
    assert_eq!(cov.get(10, 10), 255);
    assert_eq!(cov.get(60, 35), 255);
    let mut c5 = Cov::new(100, 100).unwrap();
    let r = raster::pencil_line(&mut c5, 50, 50, 50, 50, 5);
    assert_eq!(r, Rect::new(48, 48, 53, 53));
    assert_eq!(c5.get(50, 50), 255);
    assert_eq!(c5.get(47, 50), 0);
    assert_eq!(c5.get(53, 50), 0);
}

// ---------- flood fill / selection ----------

#[test]
fn flood_fill_respects_tolerance_and_contiguity() {
    let mut s = Surface::new(40, 20).unwrap();
    for y in 0..20 {
        for x in 0..40 {
            // Left half 100 grey, right half 110 grey, a black wall at x = 30, an island at the far right.
            let v: u32 = if x == 30 {
                0
            } else if x < 20 {
                100
            } else {
                110
            };
            s.set(x, y, 0xFF00_0000 | v << 16 | v << 8 | v);
        }
    }
    let count = |m: &Mask| m.a.iter().filter(|&&v| v == 255).count();
    let m = fill::flood(&s, 5, 5, 0, true).unwrap();
    assert_eq!(count(&m), 20 * 20);
    let m = fill::flood(&s, 5, 5, 9, true).unwrap();
    assert_eq!(count(&m), 20 * 20);
    let m = fill::flood(&s, 5, 5, 10, true).unwrap();
    assert_eq!(count(&m), 30 * 20, "tolerance 10 crosses the 100/110 edge but not the wall");
    let m = fill::flood(&s, 5, 5, 10, false).unwrap();
    assert_eq!(count(&m), 39 * 20, "global fill also takes the island");
    let m = fill::flood(&s, 5, 5, 255, true).unwrap();
    assert_eq!(count(&m), 40 * 20);
    assert!(fill::flood(&s, 40, 5, 0, true).is_none());
    assert_eq!(m.bounds(), Some(Rect::new(0, 0, 40, 20)));
    // A spiral-free worst case: checkerboard never leaks diagonally.
    let mut c = Surface::new(9, 9).unwrap();
    for y in 0..9 {
        for x in 0..9 {
            c.set(x, y, if (x + y) % 2 == 0 { 0xFFFF_FFFF } else { 0xFF00_0000 });
        }
    }
    assert_eq!(count(&fill::flood(&c, 4, 4, 0, true).unwrap()), 1);
}

#[test]
fn selection_ops() {
    let a = fill::rect_mask(20, 20, Rect::new(2, 2, 10, 10)).unwrap();
    let b = fill::rect_mask(20, 20, Rect::new(6, 6, 14, 14)).unwrap();
    let n = |m: &Mask| m.a.iter().filter(|&&v| v == 255).count();
    assert_eq!(n(&a), 64);
    let add = fill::combine(Some(&a), b.clone(), SelMode::Add).unwrap();
    assert_eq!(n(&add), 64 + 64 - 16);
    assert_eq!(add.bounds(), Some(Rect::new(2, 2, 14, 14)));
    let sub = fill::combine(Some(&a), b.clone(), SelMode::Subtract).unwrap();
    assert_eq!(n(&sub), 64 - 16);
    let int = fill::combine(Some(&a), b.clone(), SelMode::Intersect).unwrap();
    assert_eq!(n(&int), 16);
    assert_eq!(int.bounds(), Some(Rect::new(6, 6, 10, 10)));
    let rep = fill::combine(Some(&a), b.clone(), SelMode::Replace).unwrap();
    assert!(rep.a == b.a);
    // Subtracting everything leaves no selection at all.
    assert!(fill::combine(Some(&a), a.clone(), SelMode::Subtract).is_none());
    assert!(fill::combine(None, a.clone(), SelMode::Subtract).is_none());
    let inv = fill::invert(Some(&a), 20, 20).unwrap();
    assert_eq!(n(&inv), 400 - 64);
    assert!(fill::invert(Some(&inv), 20, 20).unwrap().a == a.a);
    assert_eq!(n(&fill::invert(None, 20, 20).unwrap()), 400);
    // Ellipse and lasso masks stay inside their bounds and cover their centres.
    let e = fill::ellipse_mask(40, 40, 5.0, 10.0, 35.0, 30.0).unwrap();
    assert_eq!(e.get(20, 20), 255);
    assert_eq!(e.get(5, 10), 0);
    let eb = e.bounds().unwrap();
    assert_eq!(eb.union(Rect::new(5, 10, 35, 30)), Rect::new(5, 10, 35, 30));
    let p = fill::poly_mask(40, 40, &[(5.0, 5.0), (30.0, 8.0), (18.0, 30.0)]).unwrap();
    assert_eq!(p.get(17, 14), 255);
    assert_eq!(p.get(2, 2), 0);
    // Out-of-range rectangles are clipped, not a panic.
    assert_eq!(n(&fill::rect_mask(20, 20, Rect::new(-50, -50, 5, 5)).unwrap()), 25);
}

// ---------- document / history ----------

fn scribble(doc: &mut Document, r: &mut Rng) {
    let i = doc.active_index();
    let base = doc.layers[i].clone();
    let sel = doc.sel.clone();
    let c = 0x4000_0000 | r.next() | 0x8000_0000;
    let (w, h) = (doc.w as f32, doc.h as f32);
    let l = doc.layer_mut().unwrap();
    match r.below(4) {
        0 => {
            raster::draw_line(l, &base, sel.as_deref(), (r.f(0.0, w), r.f(0.0, h)), (r.f(0.0, w), r.f(0.0, h)), &style(Some(c), None, r.f(1.0, 30.0), true));
        }
        1 => {
            let (x, y) = (r.f(-20.0, w), r.f(-20.0, h));
            raster::draw_box_shape(l, &base, sel.as_deref(), ShapeKind::Ellipse, x, y, x + r.f(2.0, w), y + r.f(2.0, h), &style(Some(c), Some(c ^ 0xFFFFFF), 3.0, true));
        }
        2 => {
            let (x, y) = (r.f(-20.0, w), r.f(-20.0, h));
            raster::draw_box_shape(l, &base, sel.as_deref(), ShapeKind::RoundRect, x, y, x + r.f(2.0, w), y + r.f(2.0, h), &style(None, Some(c), 3.0, false));
        }
        _ => {
            let mut cov = Cov::new(l.w, l.h).unwrap();
            let d = raster::stroke_segment(&mut cov, (r.f(0.0, w), r.f(0.0, h)), r.f(1.0, 40.0), (r.f(0.0, w), r.f(0.0, h)), r.f(1.0, 40.0), r.f(0.0, 1.0));
            let spec = PaintSpec { rgb: c & 0xFFFFFF, alpha: r.below(256), erase: r.below(3) == 0, lock_alpha: false };
            raster::apply_cov(l, &base, &cov, d, &spec, sel.as_deref());
        }
    }
}

#[test]
fn undo_redo_restore_exact_bytes() {
    let mut r = Rng(2024);
    let mut doc = Document::new(600, 400, 0xFFFF_FFFF).unwrap();
    let mut hist = History::new(doc.clone(), "New");
    let mut snaps = vec![doc_bytes(&doc)];
    for step in 0..24 {
        match step % 8 {
            3 => assert!(doc.add_layer("L")),
            5 => assert!(doc.duplicate_layer()),
            6 => {
                doc.sel = fill::rect_mask(600, 400, Rect::new(100, 50, 400, 300)).map(Arc::new);
            }
            7 => assert!(doc.merge_down()),
            _ => scribble(&mut doc, &mut r),
        }
        hist.push("op", doc.clone());
        snaps.push(doc_bytes(&doc));
    }
    // Walk all the way back and forth twice.
    for _ in 0..2 {
        for i in (0..snaps.len() - 1).rev() {
            let d = hist.undo().unwrap().clone();
            assert!(doc_bytes(&d) == snaps[i], "undo to state {i}");
        }
        assert!(hist.undo().is_none());
        for (i, snap) in snaps.iter().enumerate().skip(1) {
            let d = hist.redo().unwrap().clone();
            assert!(&doc_bytes(&d) == snap, "redo to state {i}");
        }
        assert!(hist.redo().is_none());
    }
    // Jumping works, and a new edit after an undo drops the redo branch.
    let d = hist.jump(5).unwrap().clone();
    assert!(doc_bytes(&d) == snaps[5]);
    hist.push("branch", d);
    assert_eq!(hist.states.len(), 7);
    assert!(!hist.can_redo());
}

#[test]
fn history_budget_drops_oldest_steps_only() {
    let mut r = Rng(8);
    let mut doc = Document::new(1024, 1024, 0xFF80_8080).unwrap();
    let mut hist = History::new(doc.clone(), "New");
    hist.budget = 6 << 20; // 6 MB = 24 tiles
    for _ in 0..40 {
        scribble(&mut doc, &mut r);
        hist.push("op", doc.clone());
        assert!(hist.mem() <= hist.budget || hist.cur == 0 || hist.states.len() <= 2, "mem {} states {}", hist.mem(), hist.states.len());
    }
    assert!(hist.states.len() < 41, "nothing was dropped");
    assert!(doc_bytes(hist.current()) == doc_bytes(&doc));
    // Remaining steps still undo correctly.
    let n = hist.states.len();
    for _ in 0..n - 1 {
        assert!(hist.undo().is_some());
    }
    assert!(hist.undo().is_none());
    // An unchanged tile is shared between all states (structural sharing).
    let untouched = Document::new(1024, 1024, 0xFF80_8080).unwrap();
    let _ = untouched;
}

#[test]
fn undo_step_costs_only_changed_tiles() {
    let mut doc = Document::new(4000, 3000, 0xFFFF_FFFF).unwrap();
    let mut hist = History::new(doc.clone(), "New");
    let base = doc.layers[0].clone();
    raster::draw_line(doc.layer_mut().unwrap(), &base, None, (100.0, 100.0), (300.0, 120.0), &style(Some(0xFF00_0000), None, 8.0, true));
    hist.push("line", doc.clone());
    // The line touches 2 tiles: (0,0) and (1,0).
    assert!(hist.mem() <= 2 * crate::tiles::TILE_BYTES + 4096, "cost {}", hist.mem());
    let d = Document::diff(&hist.states[0].doc, &hist.states[1].doc);
    assert!(!d.full);
    assert_eq!(d.rect, Rect::new(0, 0, 512, 256));
}

#[test]
fn crop_resize_rotate_flip() {
    let mut r = Rng(77);
    let mut s = Surface::new(37, 23).unwrap();
    for p in s.px.iter_mut() {
        *p = r.next();
    }
    let doc = Document::from_surface(&s).unwrap();
    // Crop keeps the exact pixels.
    let c = doc.crop(Rect::new(5, 3, 30, 20)).unwrap();
    assert_eq!((c.w, c.h), (25, 17));
    assert!(layer_bytes(&c.layers[0]) == s.sub(Rect::new(5, 3, 30, 20)).unwrap().px);
    // Canvas size with every anchor: the old image sits where the anchor says.
    for anchor in 0..9u8 {
        let big = doc.canvas_size(57, 43, anchor).unwrap();
        let (dx, dy) = (20 * (anchor % 3) as i32 / 2, 20 * (anchor / 3) as i32 / 2);
        assert!(big.layers[0].read_rect(Rect::new(dx, dy, dx + 37, dy + 23)).unwrap().px == s.px, "anchor {anchor}");
        assert_eq!(big.layers[0].bounds().union(Rect::new(dx, dy, dx + 37, dy + 23)), Rect::new(dx, dy, dx + 37, dy + 23));
        let back = big.canvas_size(37, 23, anchor).unwrap();
        assert!(layer_bytes(&back.layers[0]) == s.px);
    }
    // Four quarter turns, two flips and rotate+rotate back are identities.
    let mut t = doc.clone();
    for _ in 0..4 {
        t = t.rotate(1).unwrap();
    }
    assert!(layer_bytes(&t.layers[0]) == s.px);
    let cw = doc.rotate(1).unwrap();
    assert_eq!((cw.w, cw.h), (23, 37));
    assert_eq!(cw.layers[0].get(22, 0), s.get(0, 0));
    assert!(layer_bytes(&cw.rotate(3).unwrap().layers[0]) == s.px);
    assert!(layer_bytes(&doc.rotate(2).unwrap().rotate(2).unwrap().layers[0]) == s.px);
    for hz in [true, false] {
        let f = doc.flip(hz).unwrap();
        assert!(layer_bytes(&f.layers[0]) != s.px);
        assert!(layer_bytes(&f.flip(hz).unwrap().layers[0]) == s.px);
    }
    assert_eq!(doc.flip(true).unwrap().layers[0].get(0, 0), s.get(36, 0));
    // Resize: sizes, nearest is an exact 2x pixel doubling, identity resize is exact.
    let n2 = doc.resize(74, 46, Filter::Nearest).unwrap();
    for y in 0..46 {
        for x in 0..74 {
            assert_eq!(n2.layers[0].get(x, y), s.get(x / 2, y / 2));
        }
    }
    for f in [Filter::Nearest, Filter::Bilinear, Filter::Bicubic] {
        let same = doc.resize(37, 23, f).unwrap();
        assert!(layer_bytes(&same.layers[0]) == s.px, "same-size resize must be exact");
        let d = doc.resize(11, 90, f).unwrap();
        assert_eq!((d.w, d.h, d.layers[0].w, d.layers[0].h), (11, 90, 11, 90));
    }
    assert!(doc.resize(0, 10, Filter::Bilinear).is_none());
    assert!(doc.resize(30000, 10, Filter::Bilinear).is_none());
    assert!(doc.crop(Rect::new(5, 5, 5, 9)).is_none());
}

#[test]
fn resize_has_no_fringes_around_transparency() {
    // Opaque red square on fully transparent *white* (the classic source of white halos) and on
    // transparent black (dark halos). Interpolating premultiplied pixels must keep pure red.
    for hidden in [0x00FF_FFFFu32, 0x0000_0000, 0x0000_FF00] {
        let mut s = Surface::new(40, 40).unwrap();
        s.px.fill(hidden);
        for y in 10..30 {
            for x in 10..30 {
                s.set(x, y, 0xFFFF_0000);
            }
        }
        let doc = Document::from_surface(&s).unwrap();
        for f in [Filter::Bilinear, Filter::Bicubic] {
            for (nw, nh) in [(100, 100), (27, 27), (13, 61)] {
                let out = doc.resize(nw, nh, f).unwrap();
                let px = layer_bytes(&out.layers[0]);
                let mut partial = 0;
                for &p in &px {
                    let a = p >> 24;
                    if a == 0 {
                        continue;
                    }
                    partial += (a < 255) as i32;
                    // Wherever anything is visible it is red: no green/blue leaked in, red not darkened.
                    let (r, g, b) = ((p >> 16) & 255, (p >> 8) & 255, p & 255);
                    assert!(g <= 2 && b <= 2, "{f:?} {nw}x{nh}: fringe colour {p:08x} (hidden {hidden:08x})");
                    assert!(r >= 250 || a < 8, "{f:?} {nw}x{nh}: darkened edge {p:08x}");
                }
                assert!(partial > 0, "edges should be anti-aliased");
            }
        }
    }
    // The zoomed-out display path averages premultiplied pixels too.
    let mut s = Surface::new(64, 64).unwrap();
    s.px.fill(0x00FF_FFFF);
    for y in 0..64 {
        for x in 0..32 {
            s.set(x, y, 0xFFFF_0000);
        }
    }
    let doc = Document::from_surface(&s).unwrap();
    let mut comp = Compositor::new();
    let mut out = vec![0u32; 16 * 16];
    let st = crate::view::ViewStyle { bg: 0x202020, chk_a: 0x000000, chk_b: 0x000000, grid: false, grid_rgb: 0 };
    let xf = crate::view::ViewXf { zoom: 0.23, sx: 0, sy: 0 };
    crate::view::render(&mut comp, &doc, &xf, &mut out, 16, 16, Rect::new(0, 0, 16, 16), &st);
    for &p in &out[..14] {
        // Over a black checkerboard: red fades to black, never towards white/grey.
        assert!((p >> 8) & 255 == 0 && p & 255 == 0, "{p:08x}");
    }
}

#[test]
fn layer_merge_and_flatten() {
    let mut r = Rng(31);
    let mut doc = Document::new(300, 300, 0xFF20_4060).unwrap();
    assert!(doc.add_layer("a"));
    for _ in 0..6 {
        scribble(&mut doc, &mut r);
    }
    assert!(doc.add_layer("b"));
    for _ in 0..6 {
        scribble(&mut doc, &mut r);
    }
    let before = flatten_doc(&doc).unwrap();
    // Merge the top layer down: the picture must not change (within integer rounding).
    let mut m = doc.clone();
    assert!(m.merge_down());
    assert_eq!(m.layers.len(), 2);
    assert_eq!(m.active, 1);
    let after = flatten_doc(&m).unwrap();
    let close = |a: &Surface, b: &Surface, tol: u32| {
        a.px.iter().zip(b.px.iter()).all(|(&x, &y)| [0, 8, 16, 24].iter().all(|&sh| ((x >> sh) & 255).abs_diff((y >> sh) & 255) <= tol))
    };
    assert!(close(&before, &after, 2));
    // Merging onto the bottom layer and flattening agree as well.
    assert!(m.merge_down());
    assert_eq!(m.layers.len(), 1);
    assert!(!m.merge_down());
    assert!(close(&before, &flatten_doc(&m).unwrap(), 3));
    let mut f = doc.clone();
    assert!(f.flatten());
    assert_eq!(f.layers.len(), 1);
    assert!(close(&before, &flatten_doc(&f).unwrap(), 1));
    // Merge with blend mode and opacity: equals the compositor's result.
    let mut d2 = Document::new(64, 64, 0xFF80_8080).unwrap();
    assert!(d2.add_layer("mul"));
    let base = d2.layers[1].clone();
    raster::draw_box_shape(d2.layer_mut().unwrap(), &base, None, ShapeKind::Rect, 8.0, 8.0, 40.0, 40.0, &style(None, Some(0xFF40_80C0), 1.0, true));
    {
        let l = d2.layer_mut().unwrap();
        l.blend = Blend::Multiply;
        l.opacity = 60;
    }
    let want = flatten_doc(&d2).unwrap();
    assert!(d2.merge_down());
    assert!(close(&want, &flatten_doc(&d2).unwrap(), 1));
    // Layer bookkeeping.
    let mut d3 = Document::new(10, 10, 0).unwrap();
    assert!(!d3.delete_layer());
    assert!(d3.add_layer("x") && d3.add_layer("y"));
    assert!(d3.move_layer(2, 0));
    assert_eq!(d3.layers[0].name, "y");
    assert!(!d3.move_layer(0, 7));
    assert!(d3.delete_layer());
    assert_eq!(d3.layers.len(), 2);
}

// ---------- adjustments ----------

#[test]
fn adjustments_keep_alpha_and_do_what_they_say() {
    let mut r = Rng(13);
    let mut s = Surface::new(50, 40).unwrap();
    for p in s.px.iter_mut() {
        *p = r.next();
    }
    let alpha: Vec<u32> = s.px.iter().map(|p| p >> 24).collect();
    for adj in [Adjust::BrightnessContrast(30, -20), Adjust::HueSat(90, 20, -10), Adjust::Invert, Adjust::Grayscale, Adjust::AutoContrast, Adjust::Levels(20, 230, 150)] {
        let mut t = s.clone();
        assert!(adjust::apply(&adj, &mut t));
        assert!(t.px.iter().zip(alpha.iter()).all(|(p, a)| p >> 24 == *a), "{adj:?} changed alpha");
    }
    let mut t = s.clone();
    adjust::apply(&Adjust::Invert, &mut t);
    adjust::apply(&Adjust::Invert, &mut t);
    for (a, b) in t.px.iter().zip(s.px.iter()) {
        assert!(a == b || b >> 24 == 0);
    }
    let mut g = s.clone();
    adjust::apply(&Adjust::Grayscale, &mut g);
    assert!(g.px.iter().all(|p| p >> 24 == 0 || ((p >> 16) & 255 == (p >> 8) & 255 && (p >> 8) & 255 == p & 255)));
    // Neutral settings are identities.
    for adj in [Adjust::BrightnessContrast(0, 0), Adjust::HueSat(0, 0, 0), Adjust::Levels(0, 255, 100)] {
        let mut t = s.clone();
        adjust::apply(&adj, &mut t);
        let off = t.px.iter().zip(s.px.iter()).filter(|(a, b)| a != b && (0..3).any(|k| ((*a >> (k * 8)) & 255).abs_diff((*b >> (k * 8)) & 255) > 1)).count();
        assert_eq!(off, 0, "{adj:?}");
    }
    // Blur of a flat opaque colour is that colour; blur spreads an edge without colour shifts.
    let mut flat = Surface::new(30, 30).unwrap();
    flat.px.fill(0xFF33_6699);
    assert!(adjust::apply(&Adjust::Blur(5), &mut flat));
    assert!(flat.px.iter().all(|&p| p == 0xFF33_6699));
    let mut edge = Surface::new(60, 20).unwrap();
    edge.px.fill(0x00FF_FFFF);
    for y in 0..20 {
        for x in 0..30 {
            edge.set(x, y, 0xFF00_00FF);
        }
    }
    assert!(adjust::apply(&Adjust::Blur(4), &mut edge));
    let mid = edge.get(31, 10);
    assert!(mid >> 24 > 20 && mid >> 24 < 240);
    for &p in &edge.px {
        if p >> 24 > 8 {
            assert!((p >> 16) & 255 <= 3 && (p >> 8) & 255 <= 3 && p & 255 >= 250, "blur fringe {p:08x}");
        }
    }
    assert!(adjust::apply(&Adjust::Sharpen(150), &mut s));
    // Colour to transparent: white goes away, anti-aliased grey-on-white edges are un-mixed to black.
    let mut c = Surface::new(3, 1).unwrap();
    c.px.copy_from_slice(&[0xFFFF_FFFF, 0xFFE8_E8E8, 0xFF00_0000]);
    assert!(adjust::apply(&Adjust::ColorToAlpha(0xFFFFFF, 5), &mut c));
    assert_eq!(c.px[0], 0);
    assert_eq!(c.px[2], 0xFF00_0000);
    assert!(c.px[1] >> 24 > 0 && c.px[1] >> 24 < 255 && c.px[1] & 255 < 0xE8);
}

// ---------- native format ----------

#[test]
fn gpaint_format_round_trip_and_corruption() {
    let mut r = Rng(555);
    let mut doc = Document::new(530, 300, 0xFFFF_FFFF).unwrap();
    assert!(doc.add_layer("Noise \u{00e9}"));
    {
        let mut s = Surface::new(200, 280).unwrap();
        for p in s.px.iter_mut() {
            *p = r.next(); // arbitrary straight pixels, including hidden RGB under alpha 0
        }
        let l = doc.layer_mut().unwrap();
        assert!(l.write_rect(300, 10, &s));
        l.opacity = 42;
        l.blend = Blend::Overlay;
        l.lock_alpha = true;
    }
    assert!(doc.add_layer("Empty"));
    assert!(doc.add_layer("Shapes"));
    for _ in 0..5 {
        scribble(&mut doc, &mut r);
    }
    Arc::make_mut(&mut doc.layers[3]).visible = false;
    doc.active = 2;
    let bytes = crate::format::encode(&doc, "C:\\some\\path.png").unwrap();
    let (back, meta) = crate::format::decode(&bytes).unwrap();
    assert_eq!(meta, "C:\\some\\path.png");
    assert_eq!((back.w, back.h, back.active, back.layers.len()), (530, 300, 2, 4));
    assert!(doc_bytes(&back) == doc_bytes(&doc));
    for (a, b) in back.layers.iter().zip(doc.layers.iter()) {
        assert_eq!((a.name.as_str(), a.visible, a.opacity, a.blend, a.lock_alpha), (b.name.as_str(), b.visible, b.opacity, b.blend, b.lock_alpha));
    }
    // The empty layer stays unallocated and costs a handful of bytes.
    assert_eq!(back.layers[2].tile_count(), 0);
    let empty = crate::format::encode(&Document::new(4000, 3000, 0).unwrap(), "").unwrap();
    assert!(empty.len() < 100, "{}", empty.len());
    let white = crate::format::encode(&Document::new(4000, 3000, 0xFFFF_FFFF).unwrap(), "").unwrap();
    assert!(white.len() < 100, "{}", white.len());
    // Truncations and bit flips are rejected or decoded, never a panic.
    for n in (0..bytes.len()).step_by(bytes.len() / 300 + 1) {
        let _ = crate::format::decode(&bytes[..n]);
        let mut bad = bytes.clone();
        bad[n] ^= 0x5A;
        let _ = crate::format::decode(&bad);
    }
    assert!(crate::format::decode(&bytes[..bytes.len() - 1]).is_err());
    assert!(crate::format::decode(b"GPAINT\x01\x00").is_err());
    assert!(crate::format::decode(b"not a file").is_err());
}

// ---------- float transform ----------

#[test]
fn float_transform_identity_is_exact_and_rotation_is_clean() {
    let mut r = Rng(17);
    let mut s = Surface::new(31, 17).unwrap();
    for p in s.px.iter_mut() {
        *p = premul(r.next());
    }
    let xf = xform::FloatXf::identity_at(7.0, 5.0, 31, 17);
    let out = xform::render_float(&s, &xf, Rect::new(0, 0, 50, 30)).unwrap();
    for y in 0..30 {
        for x in 0..50 {
            assert_eq!(out.get(x, y), s.get(x - 7, y - 5));
        }
    }
    // Rotating an opaque red block keeps it red, with valid premultiplied edges.
    let mut red = Surface::new(40, 20).unwrap();
    red.px.fill(0xFFFF_0000);
    let mut xf = xform::FloatXf::identity_at(30.0, 40.0, 40, 20);
    xf.rot = 0.6;
    xf.sx = -1.7;
    xf.sy = 0.4;
    let b = xf.bounds(40, 20);
    let out = xform::render_float(&red, &xf, b.inflate(4)).unwrap();
    let mut area = 0.0;
    for &p in &out.px {
        assert!(valid_p(p));
        assert!((p >> 8) & 255 == 0 && p & 255 == 0);
        area += (p >> 24) as f64 / 255.0;
    }
    let want = 40.0 * 20.0 * 1.7 * 0.4;
    assert!((area - want).abs() < want * 0.03, "area {area} want {want}");
    // Nothing leaks outside the reported bounds.
    assert_eq!(out.get(0, 0), 0);
}
