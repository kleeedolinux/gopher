//! Tests for the editor (including a randomized fuzz of whole operation sequences), the
//! transparency guarantees, PSD, and the Windows I/O paths (WIC, clipboard blocks, recovery).

use crate::adjust::Adjust;
use crate::doc::Document;
use crate::editor::{Editor, Mods, Opts, TextLayout, TextRaster, Tool, TOOLS};
use crate::geom::Rect;
use crate::io::{self, Fmt};
use crate::psd;
use crate::px::*;
use crate::tests::{doc_bytes, Rng};
use crate::tiles::{Surface, TLEN};
use crate::xform::Filter;
use std::collections::HashMap;

const NONE: Mods = Mods { shift: false, ctrl: false, alt: false };

/// Stand-in for GDI text in tests: every character is a solid 6x10 block.
struct BlockText;
impl TextRaster for BlockText {
    fn layout(&mut self, text: &str, caret: usize, _o: &Opts) -> Option<TextLayout> {
        let lines: Vec<&str> = text.split('\n').collect();
        let w = (lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as i32 * 6).max(1);
        let h = lines.len() as i32 * 10;
        let mut cov = vec![0u8; (w * h) as usize];
        for (j, l) in lines.iter().enumerate() {
            for i in 0..l.chars().count() {
                for y in 0..9 {
                    for x in 0..5 {
                        cov[((j as i32 * 10 + y) * w + i as i32 * 6 + x) as usize] = 255;
                    }
                }
            }
        }
        Some(TextLayout { w, h, cov, caret_x: caret as i32 * 6, caret_y: 0, line_h: 10 })
    }
}

fn editor(w: i32, h: i32, bg: u32) -> Editor {
    let mut ed = Editor::new(Document::new(w, h, bg).unwrap());
    ed.text_raster = Some(Box::new(BlockText));
    ed
}

fn drag(ed: &mut Editor, a: (f32, f32), b: (f32, f32)) {
    ed.pointer_down(a, false, NONE, 1.0);
    for i in 1..=6 {
        let t = i as f32 / 6.0;
        ed.pointer_move((a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t), NONE, 1.0);
    }
    ed.pointer_up(b, NONE);
}

fn px(ed: &mut Editor, x: i32, y: i32) -> u32 {
    ed.take_dirty();
    unpremul(ed.comp.px(&ed.doc, x, y))
}

// ---------- transparency ----------

#[test]
fn eraser_delete_cut_and_fill_make_real_transparency() {
    let mut ed = editor(200, 150, 0xFFFF_FFFF);
    // Eraser: hard core fully transparent, soft edge partially, colour untouched.
    ed.set_tool(Tool::Eraser);
    ed.opts.eraser_size = 30;
    ed.opts.eraser_hard = 50;
    drag(&mut ed, (20.0, 30.0), (180.0, 30.0));
    assert_eq!(px(&mut ed, 100, 30), 0, "eraser must leave alpha 0, not white");
    let edge = ed.doc.layers[0].get(100, 42);
    assert!(edge >> 24 > 0 && edge >> 24 < 255, "soft eraser edge {edge:08x}");
    assert_eq!(edge & 0xFF_FFFF, 0xFF_FFFF, "erasing must not change the colour");
    assert_eq!(px(&mut ed, 100, 80), 0xFFFF_FFFF);
    // Delete on a selection.
    ed.set_tool(Tool::SelRect);
    drag(&mut ed, (50.0, 60.0), (99.0, 99.0));
    assert_eq!(ed.doc.sel.as_ref().unwrap().bounds(), Some(Rect::new(50, 60, 100, 100)));
    ed.delete();
    assert_eq!(px(&mut ed, 60, 70), 0);
    assert_eq!(px(&mut ed, 49, 70), 0xFFFF_FFFF);
    assert_eq!(px(&mut ed, 100, 70), 0xFFFF_FFFF);
    // Cut returns the pixels and leaves a hole.
    ed.set_tool(Tool::SelRect);
    drag(&mut ed, (120.0, 60.0), (159.0, 99.0));
    let (s, x, y) = ed.cut().unwrap();
    assert_eq!((s.w, s.h, x, y), (40, 40, 120, 60));
    assert!(s.px.iter().all(|&p| p == 0xFFFF_FFFF));
    assert_eq!(px(&mut ed, 130, 70), 0);
    ed.deselect();
    // Fill bucket in "transparency" mode.
    ed.set_tool(Tool::Fill);
    ed.opts.fill_erase = true;
    ed.pointer_down((5.0, 140.0), false, NONE, 1.0);
    ed.pointer_up((5.0, 140.0), NONE);
    assert_eq!(px(&mut ed, 5, 140), 0);
    assert_eq!(px(&mut ed, 199, 0), 0);
    assert_eq!(px(&mut ed, 110, 80), 0);
    // Only the soft rim of the eraser stroke (a different colour: partly transparent) is left.
    let left = ed.doc.layers[0].bounds();
    assert_eq!(left.union(Rect::new(4, 14, 196, 46)), Rect::new(4, 14, 196, 46), "{left:?}");
    // All of it is undoable back to the white canvas.
    while ed.hist.can_undo() {
        ed.undo();
    }
    assert!(ed.doc.layers[0].to_surface().unwrap().px.iter().all(|&p| p == 0xFFFF_FFFF));
    assert!(!ed.modified());
}

#[test]
fn magic_wand_delete_and_color_to_alpha_remove_backgrounds() {
    let mut ed = editor(120, 90, 0xFFFF_FFFF);
    ed.set_tool(Tool::Ellipse);
    ed.opts.shape_mode = 1;
    ed.fg = 0xFFD0_2010;
    drag(&mut ed, (30.0, 20.0), (90.0, 70.0));
    ed.enter();
    // Wand on the white background, then Delete.
    ed.set_tool(Tool::Wand);
    ed.opts.wand_tol = 20;
    ed.pointer_down((2.0, 2.0), false, NONE, 1.0);
    ed.pointer_up((2.0, 2.0), NONE);
    assert!(ed.doc.sel.is_some());
    ed.delete();
    ed.deselect();
    assert_eq!(px(&mut ed, 2, 2), 0);
    assert_eq!(px(&mut ed, 60, 45), 0xFFD0_2010);
    // Trim transparent borders crops to the ellipse.
    assert!(ed.trim());
    assert!(ed.doc.w <= 63 && ed.doc.h <= 53 && ed.doc.w >= 59, "{}x{}", ed.doc.w, ed.doc.h);
    // Colour to transparent on a fresh copy: the anti-aliased rim is un-mixed, no white halo.
    let mut ed = editor(120, 90, 0xFFFF_FFFF);
    ed.set_tool(Tool::Ellipse);
    ed.opts.shape_mode = 1;
    ed.fg = 0xFF00_0000;
    drag(&mut ed, (30.0, 20.0), (90.0, 70.0));
    ed.enter();
    assert!(ed.adjust(&Adjust::ColorToAlpha(0xFFFFFF, 8)));
    assert_eq!(px(&mut ed, 2, 2), 0);
    assert_eq!(px(&mut ed, 60, 45), 0xFF00_0000);
    for &p in &ed.doc.layers[0].to_surface().unwrap().px {
        let a = p >> 24;
        if a > 0 && a < 255 {
            assert!((p >> 16) & 255 < 90, "rim pixel {p:08x} still carries the white background");
        }
    }
}

#[test]
fn foreground_alpha_lock_transparency_and_transparent_documents() {
    // A new transparent image really is empty.
    let mut ed = editor(100, 100, 0);
    assert_eq!(ed.doc.layers[0].tile_count(), 0);
    assert_eq!(px(&mut ed, 50, 50), 0);
    // Brush, shape and text respect the foreground alpha.
    ed.fg = 0x80FF_0000;
    ed.set_tool(Tool::Brush);
    ed.opts.brush_size = 20;
    ed.opts.brush_hard = 100;
    drag(&mut ed, (10.0, 20.0), (90.0, 20.0));
    assert_eq!(ed.doc.layers[0].get(50, 20), 0x80FF_0000);
    ed.set_tool(Tool::Rect);
    ed.opts.shape_mode = 1;
    drag(&mut ed, (10.0, 40.0), (89.0, 59.0));
    ed.enter();
    assert_eq!(ed.doc.layers[0].get(50, 50), 0x80FF_0000);
    ed.set_tool(Tool::Text);
    ed.pointer_down((10.0, 70.0), false, NONE, 1.0);
    ed.pointer_up((10.0, 70.0), NONE);
    ed.text_input('A');
    ed.commit_pending();
    assert_eq!(ed.doc.layers.len(), 2);
    assert_eq!(ed.doc.layers[1].get(12, 72), 0x80FF_0000);
    assert_eq!(ed.doc.layers[1].name, "A");
    // Lock transparency: painting recolours existing pixels only.
    ed.select_layer(0);
    ed.toggle_lock(0);
    ed.fg = 0xFF00_00FF;
    ed.set_tool(Tool::Brush);
    ed.opts.brush_size = 60;
    drag(&mut ed, (10.0, 30.0), (90.0, 30.0));
    assert_eq!(ed.doc.layers[0].get(50, 20), 0x8000_00FF, "alpha kept, colour replaced");
    assert_eq!(ed.doc.layers[0].get(50, 34), 0, "transparent pixels stay transparent");
    // Eraser on a locked layer paints the background colour instead of erasing.
    ed.bg = 0xFF00_FF00;
    ed.set_tool(Tool::Eraser);
    ed.opts.eraser_hard = 100;
    drag(&mut ed, (10.0, 50.0), (90.0, 50.0));
    assert_eq!(ed.doc.layers[0].get(50, 50), 0x8000_FF00);
    // Gradient that erases: fully removed at the start, untouched at the end.
    let mut ed = editor(100, 20, 0xFF10_2030);
    ed.set_tool(Tool::Gradient);
    ed.opts.grad_kind = 2;
    drag(&mut ed, (0.0, 10.0), (100.0, 10.0));
    assert!(ed.doc.layers[0].get(0, 10) >> 24 <= 2);
    assert!(ed.doc.layers[0].get(99, 10) >> 24 >= 253);
    let mid = ed.doc.layers[0].get(50, 10);
    assert!((mid >> 24).abs_diff(128) <= 3 && mid & 0xFF_FFFF == 0x10_2030);
}

#[test]
fn paste_keeps_alpha_and_moving_a_selection_is_exact() {
    let mut r = Rng(4242);
    let mut s = Surface::new(40, 30).unwrap();
    for p in s.px.iter_mut() {
        *p = r.next(); // every alpha level, including hidden colour under alpha 0
    }
    let mut ed = editor(100, 80, 0);
    assert!(ed.paste(s.clone(), Some((10, 20)), (0.0, 0.0)));
    ed.enter();
    assert_eq!(ed.doc.layers.len(), 2);
    let got = ed.doc.layers[1].read_rect(Rect::new(10, 20, 50, 50)).unwrap();
    for (a, b) in got.px.iter().zip(s.px.iter()) {
        // Visible pixels arrive bit-exact; invisible ones stay invisible.
        assert!(a == b || (a >> 24 == 0 && b >> 24 == 0), "{a:08x} vs {b:08x}");
    }
    assert_eq!(ed.doc.sel.as_ref().unwrap().bounds(), Some(Rect::new(10, 20, 50, 50)));
    // Move the (still selected) pixels by a whole number of pixels: again exact.
    ed.set_tool(Tool::Move);
    drag(&mut ed, (20.0, 30.0), (37.0, 41.0));
    ed.enter();
    let moved = ed.doc.layers[1].read_rect(Rect::new(27, 31, 67, 61)).unwrap();
    for (a, b) in moved.px.iter().zip(s.px.iter()) {
        assert!(a == b || (a >> 24 == 0 && b >> 24 == 0));
    }
    assert_eq!(ed.doc.layers[1].get(12, 22), 0, "the old place is empty");
    // Copy gives the same pixels back; a larger image grows the canvas like Paint does.
    let (c, x, y) = ed.copy(false).unwrap();
    assert_eq!((c.w, c.h, x, y), (40, 30, 27, 31));
    let big = Surface::new(300, 200).unwrap();
    assert!(ed.paste(big, None, (50.0, 40.0)));
    assert_eq!((ed.doc.w, ed.doc.h), (300, 200));
    ed.undo(); // cancels the pending paste, including the canvas growth
    assert_eq!((ed.doc.w, ed.doc.h, ed.doc.layers.len()), (100, 80, 2));
}

#[test]
fn floating_selection_transforms_and_cancel() {
    let mut ed = editor(200, 200, 0);
    ed.fg = 0xFF20_40C0;
    ed.set_tool(Tool::Rect);
    ed.opts.shape_mode = 1;
    drag(&mut ed, (50.0, 80.0), (149.0, 119.0)); // 100 x 40 block
    ed.enter();
    let before = doc_bytes(&ed.doc);
    ed.select_all();
    // Rotating by 90 degrees turns the 100x40 block into a 40x100 one around the centre.
    ed.rotate_selection(90.0);
    assert!(ed.floating());
    ed.enter();
    assert_eq!(ed.doc.layers[0].bounds(), Rect::new(80, 50, 120, 150));
    assert_eq!(ed.doc.layers[0].get(100, 100), 0xFF20_40C0);
    // Flip + scale, then Escape restores the committed picture exactly.
    let committed = doc_bytes(&ed.doc);
    ed.flip_selection(true);
    ed.scale_selection(0.5, 2.0);
    ed.nudge(13, -7);
    assert!(ed.floating());
    ed.escape();
    assert!(!ed.floating());
    assert!(doc_bytes(&ed.doc) == committed);
    // Undo back to before the rotation.
    ed.undo();
    ed.undo();
    assert!(doc_bytes(&ed.doc) == before);
    // Ctrl-drag duplicates instead of moving.
    ed.deselect();
    ed.set_tool(Tool::SelRect);
    drag(&mut ed, (50.0, 80.0), (69.0, 99.0));
    ed.pointer_down((55.0, 85.0), false, Mods { ctrl: true, ..NONE }, 1.0);
    ed.pointer_move((55.0, 25.0), NONE, 1.0);
    ed.pointer_up((55.0, 25.0), NONE);
    ed.enter();
    assert_eq!(ed.doc.layers[0].get(55, 85), 0xFF20_40C0, "original stays");
    assert_eq!(ed.doc.layers[0].get(55, 25), 0xFF20_40C0, "copy arrived");
}

// ---------- fuzz ----------

fn check(ed: &mut Editor, what: &str) {
    let d = &ed.doc;
    assert!(crate::tiles::size_ok(d.w, d.h), "{what}: size {}x{}", d.w, d.h);
    assert!(!d.layers.is_empty() && d.active_index() < d.layers.len(), "{what}: layers");
    for l in &d.layers {
        assert_eq!((l.w, l.h), (d.w, d.h), "{what}: layer size");
        assert_eq!(l.tiles.len(), (l.tw * l.th) as usize, "{what}: tile table");
        assert!(l.opacity <= 100);
        for (i, t) in l.tiles.iter().enumerate() {
            let Some(t) = t else { continue };
            assert_eq!(t.len(), TLEN, "{what}: tile length");
            // Pixels of edge tiles outside the canvas must stay 0.
            let (tx, ty) = (i as i32 % l.tw, i as i32 / l.tw);
            let (cw, ch) = ((l.w - tx * 256).min(256) as usize, (l.h - ty * 256).min(256) as usize);
            if cw < 256 || ch < 256 {
                for (y, row) in t.chunks_exact(256).enumerate() {
                    let bad = if y >= ch { row.iter().any(|&p| p != 0) } else { row[cw..].iter().any(|&p| p != 0) };
                    assert!(!bad, "{what}: pixels outside the canvas in tile {i}");
                }
            }
        }
    }
    if let Some(m) = &d.sel {
        assert_eq!((m.w, m.h, m.a.len()), (d.w, d.h, (d.w * d.h) as usize), "{what}: selection size");
        assert!(m.a.iter().any(|&v| v != 0), "{what}: empty selection must be None");
    }
    ed.take_dirty();
    let rect = ed.doc.rect();
    let flat = ed.comp.flatten(&ed.doc, rect).unwrap();
    assert!(flat.px.iter().all(|&p| valid_p(p)), "{what}: composite is not valid premultiplied");
    // The incremental compositor cache must agree with a from-scratch composite.
    let fresh = crate::comp::flatten_doc(&ed.doc).unwrap();
    assert!(flat.px == fresh.px, "{what}: stale compositor cache");
    ed.error = None;
}

fn fuzz(seed: u64, steps: usize) {
    let mut r = Rng(seed);
    let (w, h) = (r.range(40, 330), r.range(40, 300));
    let mut ed = editor(w, h, if r.below(2) == 0 { 0xFFFF_FFFF } else { 0 });
    let mut seen: HashMap<u64, (i32, i32, Vec<Vec<u32>>)> = HashMap::new();
    let pt = |r: &mut Rng, ed: &Editor| (r.f(-30.0, ed.doc.w as f32 + 30.0), r.f(-30.0, ed.doc.h as f32 + 30.0));
    let rmods = |r: &mut Rng| Mods { shift: r.below(4) == 0, ctrl: r.below(6) == 0, alt: r.below(6) == 0 };
    for step in 0..steps {
        let op = r.below(44);
        match op {
            0..=8 => {
                ed.set_tool([Tool::Brush, Tool::Pencil, Tool::Eraser][r.below(3) as usize]);
                ed.opts.brush_size = r.range(1, 60);
                ed.opts.brush_hard = r.range(0, 101);
                ed.opts.brush_opacity = r.range(1, 101);
                ed.opts.pencil_size = r.range(1, 12);
                ed.opts.eraser_size = r.range(1, 50);
                ed.opts.eraser_opacity = r.range(1, 101);
                let p = pt(&mut r, &ed);
                ed.pointer_down(p, r.below(3) == 0, rmods(&mut r), r.f(0.0, 1.0));
                for _ in 0..r.below(8) {
                    let p = pt(&mut r, &ed);
                    ed.pointer_move(p, NONE, r.f(0.0, 1.0));
                }
                if r.below(12) != 0 {
                    let p = pt(&mut r, &ed);
                    ed.pointer_up(p, NONE);
                }
            }
            9..=13 => {
                ed.set_tool([Tool::Line, Tool::Rect, Tool::RoundRect, Tool::Ellipse][r.below(4) as usize]);
                ed.opts.shape_mode = r.range(0, 3);
                ed.opts.shape_width = r.range(1, 30);
                ed.opts.shape_aa = r.below(3) != 0;
                ed.opts.round_radius = r.range(0, 60);
                let (a, b) = (pt(&mut r, &ed), pt(&mut r, &ed));
                ed.pointer_down(a, r.below(4) == 0, NONE, 1.0);
                ed.pointer_move(b, rmods(&mut r), 1.0);
                ed.pointer_up(b, NONE);
                // Adjust: grab around a corner, move, change options, nudge.
                for _ in 0..r.below(3) {
                    let g = (b.0 + r.f(-3.0, 3.0), b.1 + r.f(-3.0, 3.0));
                    ed.pointer_down(g, false, NONE, 1.0);
                    let p = pt(&mut r, &ed);
                    ed.pointer_move(p, rmods(&mut r), 1.0);
                    ed.pointer_up(p, NONE);
                }
                ed.opts.shape_width = r.range(1, 30);
                ed.refresh_pending();
                ed.nudge(r.range(-5, 6), r.range(-5, 6));
                match r.below(4) {
                    0 => {
                        ed.escape();
                    }
                    1 => {}
                    _ => {
                        ed.enter();
                    }
                }
            }
            14 => {
                ed.set_tool(Tool::Polygon);
                let n = r.range(1, 7);
                for _ in 0..n {
                    let p = pt(&mut r, &ed);
                    ed.pointer_down(p, false, NONE, 1.0);
                    if r.below(4) == 0 {
                        let q = pt(&mut r, &ed);
                        ed.pointer_move(q, NONE, 1.0);
                        let q = pt(&mut r, &ed);
                        ed.pointer_move(q, NONE, 1.0);
                    }
                    ed.pointer_up(p, NONE);
                    let hov = pt(&mut r, &ed);
                    ed.pointer_hover(hov);
                }
                let p = pt(&mut r, &ed);
                match r.below(3) {
                    0 => ed.double_click(p),
                    1 => {
                        ed.enter();
                        ed.enter();
                    }
                    _ => {}
                }
            }
            15..=16 => {
                ed.set_tool(Tool::Fill);
                ed.opts.fill_tol = r.range(0, 101);
                ed.opts.fill_contig = r.below(2) == 0;
                ed.opts.fill_erase = r.below(4) == 0;
                ed.opts.sample_all = r.below(2) == 0;
                let p = pt(&mut r, &ed);
                ed.pointer_down(p, r.below(2) == 0, NONE, 1.0);
                ed.pointer_up(p, NONE);
            }
            17..=20 => {
                ed.set_tool([Tool::SelRect, Tool::SelEllipse, Tool::Lasso, Tool::Wand][r.below(4) as usize]);
                ed.opts.wand_tol = r.range(0, 101);
                ed.opts.wand_contig = r.below(2) == 0;
                let m = rmods(&mut r);
                let p = pt(&mut r, &ed);
                ed.pointer_down(p, false, m, 1.0);
                for _ in 0..r.below(6) {
                    let q = pt(&mut r, &ed);
                    ed.pointer_move(q, m, 1.0);
                }
                let q = pt(&mut r, &ed);
                ed.pointer_up(q, m);
            }
            21 => match r.below(3) {
                0 => ed.select_all(),
                1 => ed.deselect(),
                _ => ed.invert_selection(),
            },
            22..=24 => {
                ed.set_tool(Tool::Move);
                let p = pt(&mut r, &ed);
                ed.pointer_down(p, false, rmods(&mut r), 1.0);
                let q = pt(&mut r, &ed);
                ed.pointer_move(q, NONE, 1.0);
                ed.pointer_up(q, NONE);
                match r.below(6) {
                    0 => ed.rotate_selection(r.f(-200.0, 200.0)),
                    1 => ed.scale_selection(r.f(0.1, 3.0), r.f(0.1, 3.0)),
                    2 => ed.flip_selection(r.below(2) == 0),
                    3 => {
                        ed.nudge(r.range(-20, 20), r.range(-20, 20));
                    }
                    _ => {}
                }
                // Grab somewhere (maybe a handle) and drag.
                let g = pt(&mut r, &ed);
                ed.pointer_down(g, false, NONE, 1.0);
                let q = pt(&mut r, &ed);
                ed.pointer_move(q, rmods(&mut r), 1.0);
                ed.pointer_up(q, NONE);
                match r.below(4) {
                    0 => {
                        ed.escape();
                    }
                    1 => ed.delete(),
                    2 => {}
                    _ => {
                        ed.enter();
                    }
                }
            }
            25 => ed.delete(),
            26 => {
                ed.set_tool(Tool::Gradient);
                ed.opts.grad_kind = r.range(0, 3);
                ed.opts.grad_radial = r.below(2) == 0;
                let (a, b) = (pt(&mut r, &ed), pt(&mut r, &ed));
                ed.pointer_down(a, r.below(3) == 0, NONE, 1.0);
                ed.pointer_move(b, rmods(&mut r), 1.0);
                ed.pointer_up(b, NONE);
            }
            27 => {
                ed.set_tool(Tool::Crop);
                let (a, b) = (pt(&mut r, &ed), pt(&mut r, &ed));
                ed.pointer_down(a, false, NONE, 1.0);
                ed.pointer_move(b, NONE, 1.0);
                ed.pointer_up(b, NONE);
                if r.below(2) == 0 {
                    ed.enter();
                } else {
                    ed.escape();
                }
            }
            28..=30 => {
                let n = ed.doc.layers.len();
                let i = r.below(n as u32) as usize;
                match r.below(12) {
                    0 | 1 => {
                        if n < 6 {
                            ed.add_layer();
                        }
                    }
                    2 => {
                        if n < 6 {
                            ed.duplicate_layer();
                        }
                    }
                    3 => {
                        ed.delete_layer();
                    }
                    4 => {
                        ed.merge_down();
                    }
                    5 => {
                        ed.flatten();
                    }
                    6 => {
                        ed.move_layer(i, r.below(n as u32) as usize);
                    }
                    7 => ed.toggle_visible(i),
                    8 => ed.toggle_lock(i),
                    9 => ed.set_layer_opacity(i, r.range(0, 101), r.below(2) == 0),
                    10 => ed.set_layer_blend(i, BLENDS[r.below(8) as usize]),
                    _ => ed.select_layer(i),
                }
            }
            31 => match r.below(8) {
                0 => {
                    ed.resize_image(r.range(8, 340), r.range(8, 300), [Filter::Nearest, Filter::Bilinear, Filter::Bicubic][r.below(3) as usize]);
                }
                1 => {
                    ed.canvas_size(r.range(8, 340), r.range(8, 300), r.below(9) as u8);
                }
                2 => {
                    ed.rotate_image(r.range(1, 4) as u32);
                }
                3 => {
                    ed.flip_image(r.below(2) == 0);
                }
                4 => {
                    ed.trim();
                }
                5 => {
                    ed.crop_to_selection();
                }
                _ => {
                    // Absurd sizes are refused, not a crash.
                    assert!(!ed.resize_image(r.range(-5, 1), 50, Filter::Bilinear));
                    assert!(!ed.canvas_size(100_000, 100_000, 4));
                }
            },
            32..=33 => {
                let adj = match r.below(9) {
                    0 => Adjust::BrightnessContrast(r.range(-120, 120), r.range(-120, 120)),
                    1 => Adjust::HueSat(r.range(-200, 200), r.range(-120, 120), r.range(-120, 120)),
                    2 => Adjust::Invert,
                    3 => Adjust::Grayscale,
                    4 => Adjust::AutoContrast,
                    5 => Adjust::Levels(r.range(-10, 270), r.range(-10, 270), r.range(0, 600)),
                    6 => Adjust::Blur(r.range(-2, 30)),
                    7 => Adjust::Sharpen(r.range(-10, 400)),
                    _ => Adjust::ColorToAlpha(r.next() & 0xFF_FFFF, r.range(-10, 120)),
                };
                if r.below(4) == 0 {
                    ed.adjust_preview(&adj);
                    ed.adjust_preview(&Adjust::Invert);
                    if r.below(2) == 0 {
                        ed.adjust_cancel();
                    } else {
                        ed.adjust_commit("Adjust");
                    }
                } else {
                    ed.adjust(&adj);
                }
            }
            34..=36 => match r.below(5) {
                0 | 1 => ed.undo(),
                2 => ed.redo(),
                3 => {
                    for _ in 0..r.below(6) {
                        ed.undo();
                    }
                }
                _ => {
                    let n = ed.hist.states.len();
                    ed.jump_history(r.below(n as u32 + 2) as usize);
                }
            },
            37 => {
                if let Some((s, x, y)) = if r.below(3) == 0 { ed.cut() } else { ed.copy(r.below(2) == 0) } {
                    if s.w <= 400 && s.h <= 400 {
                        let at = if r.below(2) == 0 { Some((x + r.range(-40, 40), y + r.range(-40, 40))) } else { None };
                        ed.paste(s, at, pt(&mut r, &ed));
                        if r.below(2) == 0 {
                            ed.enter();
                        }
                    }
                }
            }
            38 => {
                ed.set_tool(Tool::Text);
                let p = pt(&mut r, &ed);
                ed.pointer_down(p, false, NONE, 1.0);
                ed.pointer_up(p, NONE);
                for _ in 0..r.below(8) {
                    match r.below(8) {
                        0 => ed.text_input('\n'),
                        1 => ed.text_input('\u{8}'),
                        2 => ed.text_caret(r.range(-3, 4), r.below(5) == 0, r.below(5) == 0),
                        3 => ed.delete(),
                        _ => ed.text_input(char::from_u32(0x41 + r.below(26)).unwrap_or('x')),
                    }
                }
                ed.opts.font_size = r.range(4, 80);
                ed.refresh_pending();
                match r.below(3) {
                    0 => {
                        ed.escape();
                    }
                    1 => ed.commit_pending(),
                    _ => {}
                }
            }
            39 => {
                ed.fg = r.next();
                ed.bg = r.next();
                if r.below(3) == 0 {
                    ed.fg |= 0xFF00_0000;
                }
                ed.set_tool(Tool::Picker);
                let p = pt(&mut r, &ed);
                ed.pointer_down(p, r.below(2) == 0, NONE, 1.0);
                ed.pointer_up(p, NONE);
                ed.swap_colors();
            }
            40 => match r.below(4) {
                0 => {
                    ed.escape();
                }
                1 => {
                    ed.enter();
                }
                2 => ed.commit_pending(),
                _ => ed.cancel(),
            },
            _ => {
                // Unbalanced pointer events and tool switches at any moment.
                ed.set_tool(TOOLS[r.below(TOOLS.len() as u32) as usize].0);
                for _ in 0..r.below(5) {
                    let p = pt(&mut r, &ed);
                    match r.below(5) {
                        0 => ed.pointer_down(p, r.below(2) == 0, rmods(&mut r), 1.0),
                        1 => ed.pointer_move((f32::NAN, f32::INFINITY), NONE, f32::NAN),
                        2 => ed.pointer_up(p, NONE),
                        3 => ed.double_click(p),
                        _ => ed.pointer_move((1.0e30, -1.0e30), rmods(&mut r), 1.0),
                    }
                }
            }
        }
        check(&mut ed, &format!("seed {seed} step {step} op {op}"));
        // Remember what every committed state looked like when it was first seen.
        if !ed.busy() {
            let id = ed.hist.cur_id();
            let cur = ed.hist.current();
            let entry = (cur.w, cur.h, doc_bytes(cur));
            match seen.get(&id) {
                Some(old) => assert!(*old == entry, "seed {seed} step {step}: history state {id} changed after the fact"),
                None => {
                    seen.insert(id, entry);
                }
            }
            assert!(doc_bytes(&ed.doc) == seen[&id].2, "seed {seed} step {step} op {op}: live document differs from the committed state while idle");
        }
    }
    // Every state still in the history must restore exactly the bytes it had.
    ed.commit_pending();
    for i in (0..ed.hist.states.len()).rev() {
        ed.jump_history(i);
        let id = ed.hist.cur_id();
        if let Some(old) = seen.get(&id) {
            let cur = ed.hist.current();
            assert!((cur.w, cur.h) == (old.0, old.1) && doc_bytes(cur) == old.2, "seed {seed}: undo to state {i} is not byte-identical");
            assert!(doc_bytes(&ed.doc) == old.2);
        }
    }
    check(&mut ed, "end");
}

#[test]
fn fuzz_random_operation_sequences() {
    for seed in 1..=10u64 {
        fuzz(seed * 7919, 260);
    }
}

#[test]
fn fuzz_long_single_session() {
    fuzz(0xC0FFEE, 1200);
}

// ---------- PSD ----------

fn sample_layered_doc() -> Document {
    let mut ed = editor(300, 270, 0xFFFF_FFFF);
    ed.add_layer();
    ed.fg = 0xC020_80F0;
    ed.set_tool(Tool::Brush);
    ed.opts.brush_size = 40;
    ed.opts.brush_hard = 20;
    drag(&mut ed, (40.0, 60.0), (260.0, 200.0));
    ed.rename_layer(1, "Pinsel \u{00fc}ber \u{4e2d}\u{6587} \u{2713}");
    ed.set_layer_opacity(1, 62, true);
    ed.set_layer_blend(1, Blend::Multiply);
    ed.add_layer();
    ed.fg = 0xFF10_A040;
    ed.set_tool(Tool::Ellipse);
    ed.opts.shape_mode = 2;
    drag(&mut ed, (120.0, 20.0), (280.0, 120.0));
    ed.enter();
    ed.toggle_visible(2);
    ed.toggle_lock(2);
    ed.set_layer_blend(2, Blend::Screen);
    ed.add_layer(); // stays empty
    ed.rename_layer(3, "Empty");
    ed.add_layer();
    ed.set_tool(Tool::Pencil);
    ed.fg = 0xFF00_0000;
    drag(&mut ed, (5.0, 265.0), (295.0, 262.0));
    ed.set_layer_blend(4, Blend::Add);
    ed.commit_pending();
    ed.doc.clone()
}

#[test]
fn psd_round_trip_keeps_layers_and_pixels() {
    let doc = sample_layered_doc();
    let bytes = psd::encode(&doc).unwrap();
    assert!(psd::is_psd(&bytes));
    let back = psd::decode(&bytes).unwrap();
    assert_eq!((back.w, back.h, back.layers.len()), (doc.w, doc.h, doc.layers.len()));
    for (a, b) in back.layers.iter().zip(doc.layers.iter()) {
        assert_eq!((a.name.as_str(), a.visible, a.opacity, a.blend, a.lock_alpha), (b.name.as_str(), b.visible, b.opacity, b.blend, b.lock_alpha));
        assert_eq!(a.bounds(), b.bounds(), "layer {} moved", b.name);
    }
    assert!(doc_bytes(&back) == doc_bytes(&doc), "pixels (including partial alpha) must survive exactly");
    assert_eq!(back.layers[3].tile_count(), 0);
    // The composite section alone gives the flattened picture (what plain viewers show).
    let flat = psd::decode_flat(&bytes).unwrap();
    assert_eq!(flat.layers.len(), 1);
    let want = io::flat_surface(&doc).unwrap();
    let got = flat.layers[0].to_surface().unwrap();
    assert!(got.px == want.px, "composite differs from the flattened document");
    // Every blend mode gpaint has survives; a transparent document writes an alpha composite.
    let mut d = Document::new(40, 30, 0).unwrap();
    for (i, b) in BLENDS.iter().enumerate() {
        if i > 0 {
            assert!(d.add_layer(&format!("L{i}")));
        }
        let l = d.layer_mut().unwrap();
        l.blend = *b;
        let mut s = Surface::new(10, 10).unwrap();
        s.px.fill(0x6000_FF00 | (i as u32) << 20);
        assert!(l.write_rect(3 * i as i32, 2 * i as i32, &s));
    }
    let bytes = psd::encode(&d).unwrap();
    let back = psd::decode(&bytes).unwrap();
    assert!(back.layers.iter().zip(BLENDS.iter()).all(|(l, b)| l.blend == *b));
    assert!(doc_bytes(&back) == doc_bytes(&d));
    let flat = psd::decode_flat(&bytes).unwrap().layers[0].to_surface().unwrap();
    assert_eq!(flat.get(39, 29) >> 24, 0, "composite keeps transparency");
    assert!(flat.get(5, 5) >> 24 > 0);
    // Also through the file API, by extension.
    let dir = std::env::temp_dir().join("gpaint-test-psd");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("round.psd").to_string_lossy().into_owned();
    io::save_document(&doc, &path, Fmt::from_path(&path).unwrap(), 90, 0xFFFFFF).unwrap();
    let (again, _) = io::open_document(&path).unwrap();
    assert!(doc_bytes(&again) == doc_bytes(&doc));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn psd_fixtures_made_by_an_independent_writer_open() {
    // See tools/make_psd_fixtures.py for what is in these files.
    let d = psd::decode(include_bytes!("fixtures/two_layers.psd")).unwrap();
    assert_eq!((d.w, d.h, d.layers.len()), (12, 8, 2), "group markers must not become layers");
    let (base, top) = (&d.layers[0], &d.layers[1]);
    assert_eq!((base.name.as_str(), base.visible, base.opacity, base.blend), ("Base", true, 100, Blend::Normal));
    assert!(base.to_surface().unwrap().px.iter().all(|&p| p == 0xFF14_283C));
    assert_eq!(top.name, "\u{dc}n\u{ef}code \u{2713}", "the Unicode name wins over the Pascal name");
    assert_eq!((top.visible, top.opacity, top.blend), (false, 50, Blend::Multiply));
    assert_eq!(top.bounds(), Rect::new(3, 2, 9, 6));
    assert_eq!(top.get(3, 2) >> 24, 0, "alpha 0 at the first pixel of the layer rect");
    for y in 0..4u32 {
        for x in 0..6u32 {
            let want = (40 * x + 15 * y) << 24 | 200 << 16 | (10 * x) << 8 | (255 - 30 * y);
            assert_eq!(top.get(3 + x as i32, 2 + y as i32), want, "ZIP channel pixel {x},{y}");
        }
    }
    assert_eq!(top.get(2, 2), 0);
    // 16-bit greyscale with the layers in an "Lr16" block, ZIP with prediction.
    let d = psd::decode(include_bytes!("fixtures/gray16.psd")).unwrap();
    assert_eq!((d.w, d.h, d.layers.len()), (6, 4, 1));
    let g = &d.layers[0];
    assert_eq!(g.name, "G");
    for x in 0..4 {
        let v = 0x10 * (x as u32 + 1);
        assert_eq!(g.get(1 + x, 1), 0xFF00_0000 | v << 16 | v << 8 | v);
        assert_eq!(g.get(1 + x, 2), 0xFF00_0000 | v << 16 | v << 8 | v);
    }
    assert_eq!(g.get(0, 0), 0);
    // Flattened CMYK without a layer section: composite fallback, converted to RGB.
    let d = psd::decode(include_bytes!("fixtures/flat_cmyk.psd")).unwrap();
    assert_eq!((d.w, d.h, d.layers.len()), (4, 2, 1));
    assert!(d.layers[0].to_surface().unwrap().px.iter().all(|&p| p == 0xFFFF_00FF));
}

#[test]
fn psd_corrupt_input_never_panics() {
    let good = psd::encode(&sample_layered_doc()).unwrap();
    let fixtures: [&[u8]; 3] = [include_bytes!("fixtures/two_layers.psd"), include_bytes!("fixtures/gray16.psd"), include_bytes!("fixtures/flat_cmyk.psd")];
    let mut r = Rng(99);
    for data in fixtures.iter().copied().chain([good.as_slice()]) {
        // Every truncation of the small files, a sample of the big one.
        let step = (data.len() / 400).max(1);
        for n in (0..data.len()).step_by(step) {
            let _ = psd::decode(&data[..n]);
        }
        for _ in 0..600 {
            let mut bad = data.to_vec();
            for _ in 0..r.range(1, 4) {
                let i = r.below(bad.len().min(4000) as u32) as usize;
                bad[i] = r.next() as u8;
            }
            if let Ok(d) = psd::decode(&bad) {
                assert!(crate::tiles::size_ok(d.w, d.h) && !d.layers.is_empty());
            }
        }
    }
    assert!(psd::decode(b"8BPS").is_err());
    assert!(psd::decode(b"").is_err());
    assert!(psd::decode(&[0u8; 100]).is_err());
}

// ---------- WIC: PNG and friends ----------

fn alpha_test_image() -> Surface {
    let mut r = Rng(31337);
    let mut s = Surface::new(67, 41).unwrap();
    for (i, p) in s.px.iter_mut().enumerate() {
        *p = match i % 5 {
            0 => r.next(),                    // any alpha, any colour
            1 => r.next() & 0x00FF_FFFF,      // fully transparent with hidden colour
            2 => r.next() | 0xFF00_0000,      // opaque
            3 => (r.below(4) + 1) << 24 | (r.next() & 0xFF_FFFF), // barely visible: the hard case
            _ => 0,
        };
    }
    s
}

#[test]
fn png_open_save_open_is_lossless_including_alpha() {
    let s = alpha_test_image();
    // Memory round trip (also what the clipboard "PNG" format uses).
    let bytes = io::encode_bytes(&s, Fmt::Png, 0).expect("WIC PNG encoder");
    let back = io::decode_bytes(&bytes).expect("WIC PNG decoder");
    assert_eq!((back.w, back.h), (s.w, s.h));
    assert!(back.px == s.px, "PNG must keep straight RGBA exactly, even under alpha 0");
    // File: open -> save -> open through the document path.
    let dir = std::env::temp_dir().join("gpaint-test-png");
    let _ = std::fs::create_dir_all(&dir);
    let p1 = dir.join("a.png").to_string_lossy().into_owned();
    let p2 = dir.join("b.png").to_string_lossy().into_owned();
    io::save_image(&s, &p1, Fmt::Png, 0).unwrap();
    let (doc, _) = io::open_document(&p1).unwrap();
    assert_eq!(doc.layers.len(), 1);
    io::save_document(&doc, &p2, Fmt::Png, 90, 0xFFFFFF).unwrap();
    let (doc2, _) = io::open_document(&p2).unwrap();
    assert!(doc_bytes(&doc2) == doc_bytes(&doc));
    assert!(io::load_image(&p2).unwrap().px == s.px, "open -> save -> open changed pixels");
    // After an edit elsewhere, untouched pixels are still exact (only painted pixels change).
    let mut ed = Editor::new(doc);
    ed.set_tool(Tool::Pencil);
    ed.pointer_down((3.0, 3.0), false, NONE, 1.0);
    ed.pointer_up((3.0, 3.0), NONE);
    io::save_document(&ed.doc, &p2, Fmt::Png, 90, 0xFFFFFF).unwrap();
    let edited = io::load_image(&p2).unwrap();
    let diff = edited.px.iter().zip(s.px.iter()).filter(|(a, b)| a != b).count();
    assert!(diff <= 1, "{diff} pixels changed by a one-pixel edit");
    // TIFF keeps alpha too.
    let p3 = dir.join("c.tif").to_string_lossy().into_owned();
    io::save_image(&s, &p3, Fmt::Tiff, 0).unwrap();
    assert!(io::load_image(&p3).unwrap().px == s.px);
    for p in [p1, p2, p3] {
        let _ = std::fs::remove_file(p);
    }
}

#[test]
fn formats_without_alpha_get_the_matte_and_gif_keeps_holes() {
    let mut s = Surface::new(32, 16).unwrap();
    for y in 0..16 {
        for x in 0..32 {
            // left half transparent, right half opaque blue; one half-transparent column
            s.set(x, y, if x < 15 { 0 } else if x == 15 { 0x8000_00FF } else { 0xFF00_00FF });
        }
    }
    assert!(io::has_transparency(&s));
    let dir = std::env::temp_dir().join("gpaint-test-matte");
    let _ = std::fs::create_dir_all(&dir);
    let doc = Document::from_surface(&s).unwrap();
    for (name, matte, want) in [("w.bmp", 0xFFFFFFu32, 0xFFFF_FFFFu32), ("k.bmp", 0x000000, 0xFF00_0000), ("g.bmp", 0x20C040, 0xFF20_C040)] {
        let p = dir.join(name).to_string_lossy().into_owned();
        io::save_document(&doc, &p, Fmt::Bmp, 90, matte).unwrap();
        let b = io::load_image(&p).unwrap();
        assert_eq!(b.get(3, 3), want, "{name}: transparent area must become the matte");
        assert_eq!(b.get(25, 3), 0xFF00_00FF);
        // The half-transparent column is a true mix of matte and colour (no fringe).
        let mix = paint_s(0xFF00_0000 | matte, 0x0000FF, 0x80);
        assert_eq!(b.get(15, 3), mix);
        let _ = std::fs::remove_file(p);
    }
    let p = dir.join("q.jpg").to_string_lossy().into_owned();
    io::save_document(&doc, &p, Fmt::Jpeg, 95, 0xFFFFFF).unwrap();
    let j = io::load_image(&p).unwrap();
    assert!(j.px.iter().all(|p| p >> 24 == 255));
    let c = j.get(3, 8);
    assert!((c >> 16) & 255 > 240 && (c >> 8) & 255 > 240 && c & 255 > 240, "JPEG matte {c:08x}");
    let _ = std::fs::remove_file(p);
    // GIF: 1-bit transparency survives.
    let p = dir.join("t.gif").to_string_lossy().into_owned();
    io::save_document(&doc, &p, Fmt::Gif, 90, 0xFFFFFF).unwrap();
    let g = io::load_image(&p).unwrap();
    assert_eq!(g.get(3, 3) >> 24, 0, "GIF transparent pixel");
    assert_eq!(g.get(25, 3), 0xFF00_00FF);
    let _ = std::fs::remove_file(p);
    // The native format through the file API.
    let p = dir.join("n.gpaint").to_string_lossy().into_owned();
    io::save_document(&doc, &p, Fmt::Gpaint, 90, 0).unwrap();
    let (n, _) = io::open_document(&p).unwrap();
    assert!(doc_bytes(&n) == doc_bytes(&doc));
    let _ = std::fs::remove_file(p);
    assert!(io::open_document(&dir.join("missing.png").to_string_lossy()).is_err());
}

// ---------- clipboard blocks (no real clipboard is touched) ----------

#[test]
fn clipboard_dib_blocks() {
    let s = alpha_test_image();
    let block = io::dibv5_pack(&s).unwrap();
    let back = io::dib_unpack(&block).unwrap();
    assert_eq!((back.w, back.h), (s.w, s.h));
    assert!(back.px == s.px, "CF_DIBV5 round trip must keep alpha and colour");
    // A 32-bit DIBV5 whose alpha channel is all zero (many programs) is opaque.
    let mut opaque = s.clone();
    for p in opaque.px.iter_mut() {
        *p &= 0x00FF_FFFF;
    }
    let got = io::dib_unpack(&io::dibv5_pack(&opaque).unwrap()).unwrap();
    assert!(got.px.iter().zip(opaque.px.iter()).all(|(g, o)| *g == (o | 0xFF00_0000)));
    // A plain 40-byte BI_RGB 32-bit CF_DIB has no alpha by definition, whatever the 4th byte says.
    let (w, h) = (5i32, 3i32);
    let mut dib = vec![0u8; 40 + (w * h * 4) as usize];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&w.to_le_bytes());
    dib[8..12].copy_from_slice(&h.to_le_bytes());
    dib[12..16].copy_from_slice(&(1u32 | 32 << 16).to_le_bytes());
    for (i, c) in dib[40..].chunks_exact_mut(4).enumerate() {
        c.copy_from_slice(&(0x7F00_0000u32 | i as u32).to_le_bytes());
    }
    let got = io::dib_unpack(&dib).unwrap();
    assert!(got.px.iter().all(|p| p >> 24 == 255));
    // Bottom-up: the first stored row is the bottom row.
    assert_eq!(got.get(0, 2) & 0xFF_FFFF, 0);
    assert_eq!(got.get(0, 0) & 0xFF_FFFF, 10);
    // Top-down variant (negative height).
    dib[8..12].copy_from_slice(&(-h).to_le_bytes());
    assert_eq!(io::dib_unpack(&dib).unwrap().get(0, 0) & 0xFF_FFFF, 0);
    // Garbage and truncations are refused.
    let mut r = Rng(5);
    for n in 0..block.len().min(300) {
        let _ = io::dib_unpack(&block[..n]);
    }
    for _ in 0..500 {
        let mut bad = block.clone();
        let i = r.below(124) as usize;
        bad[i] = r.next() as u8;
        let _ = io::dib_unpack(&bad);
    }
    assert!(io::dib_unpack(&[]).is_none());
}

// ---------- recovery files ----------

#[test]
fn recovery_file_round_trip() {
    let dir = std::env::temp_dir().join("gpaint-test-recovery");
    let _ = std::fs::remove_dir_all(&dir);
    std::env::set_var("LOCALAPPDATA", &dir);
    let doc = sample_layered_doc();
    assert!(io::write_recovery(&doc, "D:\\pics\\holiday.png"));
    let mine = io::recovery_path().unwrap();
    assert!(mine.exists());
    let (back, meta) = io::open_document(&mine.to_string_lossy()).unwrap();
    assert_eq!(meta, "D:\\pics\\holiday.png");
    assert!(doc_bytes(&back) == doc_bytes(&doc));
    // Our own (live) file is not an orphan; one from a dead process is.
    assert!(io::orphaned_recoveries().is_empty());
    let dead = mine.with_file_name("4294967290.gpaint");
    std::fs::copy(&mine, &dead).unwrap();
    assert_eq!(io::orphaned_recoveries(), vec![dead.clone()]);
    io::delete_recovery();
    assert!(!mine.exists());
    let _ = std::fs::remove_dir_all(&dir);
}
