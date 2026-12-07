//! `--script <file>`: replay tool actions from a small text script, for verification
//! without touching the real mouse or keyboard. Each line is one command; `#` starts a comment.
//! The commands call the same `Editor` entry points as the window does.
//!
//! ```text
//! new W H [white|transparent|#RRGGBB[AA]]     open PATH
//! tool NAME            fg #HEX      bg #HEX     set OPTION VALUE
//! down X Y [right] [shift] [ctrl] [alt]        move X Y [mods]       up X Y
//! drag X0 Y0 X1 Y1 [STEPS] [right] [mods]      click X Y [mods]      dblclick X Y     hover X Y
//! key enter|esc|delete|backspace|left|right|up|down|home|end        type TEXT (\n = newline)
//! cmd NAME   (undo redo select_all deselect invert_sel delete crop_sel trim add_layer dup_layer
//!             del_layer merge_down flatten rot90 rot270 rot180 flip_h flip_v swap reset commit cancel)
//! layer I   opacity V   blend NAME   visible I   lock I   rename I NAME   movelayer FROM TO   jump I
//! resize W H [nearest|bilinear|bicubic]        canvas W H [ANCHOR 0..8]
//! adjust brightness B C | huesat H S L | invert | grayscale | autocontrast | levels B W G
//!        | blur R | sharpen A | color2alpha #HEX TOL
//! paste PATH [X Y]     copypaste [X Y]     flipsel h|v     rotsel DEG     scalesel KX KY
//! save PATH [QUALITY] [#MATTE]      export PATH      view PATH W H ZOOM SX SY [grid]
//! expect_size W H      expect_px X Y #AARRGGBB [TOL]      expect_layers N      expect_modified 0|1
//! expect_sel none|X0 Y0 X1 Y1
//! ```

use crate::adjust::Adjust;
use crate::editor::{Editor, Mods, Tool, TOOLS};
use crate::geom::Rect;
use crate::io::{self, Fmt};
use crate::px::{parse_hex, unpremul, BLENDS, BLEND_NAMES};
use crate::tiles::Surface;
use crate::xform::Filter;

fn mods(args: &[&str]) -> (Mods, bool) {
    let has = |k: &str| args.iter().any(|a| a.eq_ignore_ascii_case(k));
    (Mods { shift: has("shift"), ctrl: has("ctrl"), alt: has("alt") }, has("right"))
}

fn num(args: &[&str], i: usize) -> Option<f32> {
    args.get(i)?.parse::<f32>().ok().filter(|v| v.is_finite())
}

fn int(args: &[&str], i: usize) -> Option<i32> {
    args.get(i)?.parse::<i32>().ok()
}

/// Set a tool option by name. Returns false for an unknown name or a bad value.
pub fn set_option(ed: &mut Editor, name: &str, val: &str) -> bool {
    let o = &mut ed.opts;
    let n = val.parse::<i32>().ok();
    let b = matches!(val, "1" | "true" | "on" | "yes");
    macro_rules! num {
        ($f:expr, $lo:expr, $hi:expr) => {
            match n {
                Some(v) => {
                    $f = v.clamp($lo, $hi);
                    true
                }
                None => false,
            }
        };
    }
    let ok = match name {
        "pencil_size" => num!(o.pencil_size, 1, 64),
        "brush_size" => num!(o.brush_size, 1, 500),
        "brush_hard" => num!(o.brush_hard, 0, 100),
        "brush_opacity" => num!(o.brush_opacity, 1, 100),
        "eraser_size" => num!(o.eraser_size, 1, 500),
        "eraser_hard" => num!(o.eraser_hard, 0, 100),
        "eraser_opacity" => num!(o.eraser_opacity, 1, 100),
        "fill_tol" => num!(o.fill_tol, 0, 100),
        "shape_width" => num!(o.shape_width, 1, 200),
        "shape_mode" => num!(o.shape_mode, 0, 2),
        "round_radius" => num!(o.round_radius, 0, 500),
        "wand_tol" => num!(o.wand_tol, 0, 100),
        "grad_kind" => num!(o.grad_kind, 0, 2),
        "font_size" => num!(o.font_size, 4, 1000),
        "fill_contig" => {
            o.fill_contig = b;
            true
        }
        "fill_erase" => {
            o.fill_erase = b;
            true
        }
        "sample_all" => {
            o.sample_all = b;
            true
        }
        "shape_aa" => {
            o.shape_aa = b;
            true
        }
        "wand_contig" => {
            o.wand_contig = b;
            true
        }
        "grad_radial" => {
            o.grad_radial = b;
            true
        }
        "bold" => {
            o.bold = b;
            true
        }
        "italic" => {
            o.italic = b;
            true
        }
        "font" => {
            o.font = val.to_string();
            true
        }
        _ => false,
    };
    if ok {
        ed.refresh_pending();
    }
    ok
}

/// Current value of a tool option (booleans as 0/1; unknown names give 0).
pub fn get_option(ed: &Editor, name: &str) -> i32 {
    let o = &ed.opts;
    match name {
        "pencil_size" => o.pencil_size,
        "brush_size" => o.brush_size,
        "brush_hard" => o.brush_hard,
        "brush_opacity" => o.brush_opacity,
        "eraser_size" => o.eraser_size,
        "eraser_hard" => o.eraser_hard,
        "eraser_opacity" => o.eraser_opacity,
        "fill_tol" => o.fill_tol,
        "shape_width" => o.shape_width,
        "shape_mode" => o.shape_mode,
        "round_radius" => o.round_radius,
        "wand_tol" => o.wand_tol,
        "grad_kind" => o.grad_kind,
        "font_size" => o.font_size,
        "fill_contig" => o.fill_contig as i32,
        "fill_erase" => o.fill_erase as i32,
        "sample_all" => o.sample_all as i32,
        "shape_aa" => o.shape_aa as i32,
        "wand_contig" => o.wand_contig as i32,
        "grad_radial" => o.grad_radial as i32,
        "bold" => o.bold as i32,
        "italic" => o.italic as i32,
        _ => 0,
    }
}

/// The flattened image as straight alpha (exactly the layer when there is only one).
pub fn flat_image(ed: &mut Editor) -> Option<Surface> {
    io::flat_surface(&ed.doc)
}

/// Run one command by name (shared with the menu-less test switches).
fn command(ed: &mut Editor, name: &str) -> bool {
    match name {
        "undo" => ed.undo(),
        "redo" => ed.redo(),
        "select_all" => ed.select_all(),
        "deselect" => ed.deselect(),
        "invert_sel" => ed.invert_selection(),
        "delete" => ed.delete(),
        "crop_sel" => return ed.crop_to_selection(),
        "trim" => return ed.trim(),
        "add_layer" => return ed.add_layer(),
        "dup_layer" => return ed.duplicate_layer(),
        "del_layer" => return ed.delete_layer(),
        "merge_down" => return ed.merge_down(),
        "flatten" => return ed.flatten(),
        "rot90" => return ed.rotate_image(1),
        "rot270" => return ed.rotate_image(3),
        "rot180" => return ed.rotate_image(2),
        "flip_h" => return ed.flip_image(true),
        "flip_v" => return ed.flip_image(false),
        "swap" => ed.swap_colors(),
        "reset" => ed.reset_colors(),
        "commit" => ed.commit_pending(),
        "cancel" => ed.cancel(),
        _ => return false,
    }
    true
}

/// Execute a script. Returns the number of failed lines; messages go to `log`.
pub fn run(ed: &mut Editor, text: &str, log: &mut Vec<String>) -> u32 {
    let mut fails = 0;
    for (ln, raw) in text.lines().enumerate() {
        // A line starting with '#' is a comment ('#' elsewhere introduces a colour).
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(cmd) = parts.next() else { continue };
        let args: Vec<&str> = parts.collect();
        let rest = line[cmd.len()..].trim();
        let r = step(ed, cmd, &args, rest);
        if let Some(e) = ed.error.take() {
            log.push(format!("line {}: editor reported: {e}", ln + 1));
        }
        if let Err(e) = r {
            fails += 1;
            log.push(format!("FAIL line {}: {line}: {e}", ln + 1));
        }
    }
    fails
}

fn step(ed: &mut Editor, cmd: &str, a: &[&str], rest: &str) -> Result<(), String> {
    let bad = || "bad arguments".to_string();
    let pt = |i: usize| -> Result<(f32, f32), String> { Ok((num(a, i).ok_or_else(bad)?, num(a, i + 1).ok_or_else(bad)?)) };
    match cmd {
        "new" => {
            let (w, h) = (int(a, 0).ok_or_else(bad)?, int(a, 1).ok_or_else(bad)?);
            let bg = match a.get(2).copied().unwrap_or("white") {
                "white" => 0xFFFF_FFFF,
                "transparent" => 0,
                hex => parse_hex(hex).ok_or_else(bad)?,
            };
            let doc = crate::doc::Document::new(w, h, bg).ok_or("cannot create that size")?;
            ed.reset(doc, "New");
        }
        "open" => {
            let (doc, _) = io::open_document(rest)?;
            ed.reset(doc, "Open");
        }
        "tool" => {
            let t = TOOLS.iter().find(|t| t.3 == a.first().copied().unwrap_or("")).ok_or("unknown tool")?;
            ed.set_tool(t.0);
        }
        "fg" | "bg" => {
            let c = parse_hex(a.first().copied().unwrap_or("")).ok_or_else(bad)?;
            if cmd == "fg" {
                ed.fg = c;
            } else {
                ed.bg = c;
            }
            ed.refresh_pending();
        }
        "set" => {
            let name = a.first().copied().ok_or_else(bad)?;
            let val = rest[name.len()..].trim();
            if !set_option(ed, name, val) {
                return Err("unknown option or bad value".into());
            }
        }
        "down" => {
            let (m, right) = mods(a);
            ed.pointer_down(pt(0)?, right, m, 1.0);
        }
        "move" => ed.pointer_move(pt(0)?, mods(a).0, 1.0),
        "hover" => ed.pointer_hover(pt(0)?),
        "up" => ed.pointer_up(pt(0)?, mods(a).0),
        "click" => {
            let (m, right) = mods(a);
            let p = pt(0)?;
            ed.pointer_down(p, right, m, 1.0);
            ed.pointer_up(p, m);
        }
        "dblclick" => {
            let p = pt(0)?;
            ed.pointer_down(p, false, Mods::default(), 1.0);
            ed.pointer_up(p, Mods::default());
            ed.pointer_down(p, false, Mods::default(), 1.0);
            ed.double_click(p);
            ed.pointer_up(p, Mods::default());
        }
        "drag" => {
            let (p0, p1) = (pt(0)?, pt(2)?);
            let steps = int(a, 4).unwrap_or(8).clamp(1, 10000);
            let (m, right) = mods(a);
            ed.pointer_down(p0, right, m, 1.0);
            for i in 1..=steps {
                let t = i as f32 / steps as f32;
                ed.pointer_move((p0.0 + (p1.0 - p0.0) * t, p0.1 + (p1.1 - p0.1) * t), m, 1.0);
            }
            ed.pointer_up(p1, m);
        }
        "key" => match a.first().copied().unwrap_or("") {
            "enter" => {
                ed.enter();
            }
            "esc" => {
                ed.escape();
            }
            "delete" => ed.delete(),
            "backspace" => ed.text_input('\u{8}'),
            k @ ("left" | "right" | "up" | "down") => {
                if ed.text_active() && (k == "left" || k == "right") {
                    ed.text_caret(if k == "left" { -1 } else { 1 }, false, false);
                } else {
                    let n = int(a, 1).unwrap_or(1);
                    let (dx, dy) = match k {
                        "left" => (-n, 0),
                        "right" => (n, 0),
                        "up" => (0, -n),
                        _ => (0, n),
                    };
                    ed.nudge(dx, dy);
                }
            }
            "home" => ed.text_caret(0, true, false),
            "end" => ed.text_caret(0, false, true),
            _ => return Err("unknown key".into()),
        },
        "type" => {
            for c in rest.replace("\\n", "\n").chars() {
                ed.text_input(c);
            }
        }
        "cmd" => {
            if !command(ed, a.first().copied().unwrap_or("")) {
                return Err("command failed or unknown".into());
            }
        }
        "layer" => ed.select_layer(int(a, 0).ok_or_else(bad)? as usize),
        "opacity" => {
            let i = ed.doc.active_index();
            ed.set_layer_opacity(i, int(a, 0).ok_or_else(bad)?, true);
        }
        "blend" => {
            let k = BLEND_NAMES.iter().position(|n| n.eq_ignore_ascii_case(a.first().copied().unwrap_or(""))).ok_or("unknown blend mode")?;
            let i = ed.doc.active_index();
            ed.set_layer_blend(i, BLENDS[k]);
        }
        "visible" => ed.toggle_visible(int(a, 0).ok_or_else(bad)? as usize),
        "lock" => ed.toggle_lock(int(a, 0).ok_or_else(bad)? as usize),
        "rename" => {
            let i = a.first().copied().ok_or_else(bad)?;
            ed.rename_layer(i.parse::<usize>().map_err(|_| bad())?, rest[i.len()..].trim());
        }
        "movelayer" => {
            if !ed.move_layer(int(a, 0).ok_or_else(bad)? as usize, int(a, 1).ok_or_else(bad)? as usize) {
                return Err("cannot move layer".into());
            }
        }
        "jump" => ed.jump_history(int(a, 0).ok_or_else(bad)? as usize),
        "resize" => {
            let f = match a.get(2).copied().unwrap_or("bilinear") {
                "nearest" => Filter::Nearest,
                "bicubic" => Filter::Bicubic,
                _ => Filter::Bilinear,
            };
            if !ed.resize_image(int(a, 0).ok_or_else(bad)?, int(a, 1).ok_or_else(bad)?, f) {
                return Err("resize failed".into());
            }
        }
        "canvas" => {
            if !ed.canvas_size(int(a, 0).ok_or_else(bad)?, int(a, 1).ok_or_else(bad)?, int(a, 2).unwrap_or(0).clamp(0, 8) as u8) {
                return Err("canvas size failed".into());
            }
        }
        "adjust" => {
            let p = |i: usize| int(a, i).unwrap_or(0);
            let adj = match a.first().copied().unwrap_or("") {
                "brightness" => Adjust::BrightnessContrast(p(1), p(2)),
                "huesat" => Adjust::HueSat(p(1), p(2), p(3)),
                "invert" => Adjust::Invert,
                "grayscale" => Adjust::Grayscale,
                "autocontrast" => Adjust::AutoContrast,
                "levels" => Adjust::Levels(p(1), p(2), p(3)),
                "blur" => Adjust::Blur(p(1)),
                "sharpen" => Adjust::Sharpen(p(1)),
                "color2alpha" => Adjust::ColorToAlpha(parse_hex(a.get(1).copied().unwrap_or("")).ok_or_else(bad)? & 0xFF_FFFF, p(2)),
                _ => return Err("unknown adjustment".into()),
            };
            if !ed.adjust(&adj) {
                return Err("adjustment failed".into());
            }
        }
        "paste" => {
            let path = a.first().copied().ok_or_else(bad)?;
            let s = io::load_image(path)?;
            let at = match (int(a, 1), int(a, 2)) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            };
            let c = (ed.doc.w as f32 / 2.0, ed.doc.h as f32 / 2.0);
            if !ed.paste(s, at, c) {
                return Err("paste failed".into());
            }
        }
        "copypaste" => {
            let (s, x, y) = ed.copy(false).ok_or("nothing to copy")?;
            let at = match (int(a, 0), int(a, 1)) {
                (Some(px), Some(py)) => (px, py),
                _ => (x, y),
            };
            if !ed.paste(s, Some(at), (0.0, 0.0)) {
                return Err("paste failed".into());
            }
        }
        "flipsel" => ed.flip_selection(a.first().copied() == Some("h")),
        "rotsel" => ed.rotate_selection(num(a, 0).ok_or_else(bad)?),
        "scalesel" => ed.scale_selection(num(a, 0).ok_or_else(bad)?, num(a, 1).ok_or_else(bad)?),
        "save" => {
            let path = a.first().copied().ok_or_else(bad)?;
            let fmt = Fmt::from_path(path).ok_or("unknown file type")?;
            let q = int(a, 1).unwrap_or(90).clamp(1, 100) as u8;
            let matte = a.get(2).and_then(|h| parse_hex(h)).unwrap_or(0xFFFF_FFFF) & 0xFF_FFFF;
            ed.commit_pending();
            io::save_document(&ed.doc, path, fmt, q, matte)?;
            ed.mark_saved();
        }
        "export" => {
            let s = flat_image(ed).ok_or("out of memory")?;
            io::save_image(&s, rest, Fmt::Png, 0)?;
        }
        "view" => {
            let path = a.first().copied().ok_or_else(bad)?;
            let (w, h) = (int(a, 1).ok_or_else(bad)?.clamp(1, 8000), int(a, 2).ok_or_else(bad)?.clamp(1, 8000));
            let zoom = (num(a, 3).ok_or_else(bad)? as f64).clamp(crate::view::ZOOM_MIN, crate::view::ZOOM_MAX);
            let xf = crate::view::ViewXf { zoom, sx: int(a, 4).unwrap_or(0) as i64, sy: int(a, 5).unwrap_or(0) as i64 };
            let st = crate::view::ViewStyle { bg: 0x2B2B2B, chk_a: 0xFFFFFF, chk_b: 0xD0D0D0, grid: a.contains(&"grid"), grid_rgb: 0x808080 };
            let mut out = Surface::new(w, h).ok_or("out of memory")?;
            ed.take_dirty();
            crate::view::render(&mut ed.comp, &ed.doc, &xf, &mut out.px, w, h, Rect::new(0, 0, w, h), &st);
            if let Some(m) = &ed.doc.sel {
                crate::view::draw_ants(m, &xf, &mut out.px, w, h, Rect::new(0, 0, w, h), 0);
            }
            io::save_image(&out, path, Fmt::Png, 0)?;
        }
        "expect_size" => {
            let want = (int(a, 0).ok_or_else(bad)?, int(a, 1).ok_or_else(bad)?);
            if (ed.doc.w, ed.doc.h) != want {
                return Err(format!("size is {} x {}", ed.doc.w, ed.doc.h));
            }
        }
        "expect_px" => {
            let (x, y) = (int(a, 0).ok_or_else(bad)?, int(a, 1).ok_or_else(bad)?);
            let want = parse_hex_argb(a.get(2).copied().unwrap_or("")).ok_or_else(bad)?;
            let tol = int(a, 3).unwrap_or(0).max(0) as u32;
            ed.take_dirty();
            let got = unpremul(ed.comp.px(&ed.doc, x, y));
            let close = [0, 8, 16, 24].iter().all(|&sh| ((got >> sh) & 255).abs_diff((want >> sh) & 255) <= tol);
            // Colour of a fully transparent pixel does not matter.
            if !(close || (got >> 24 == 0 && want >> 24 == 0)) {
                return Err(format!("pixel is #{got:08X}"));
            }
        }
        "expect_layers" => {
            if ed.doc.layers.len() as i32 != int(a, 0).ok_or_else(bad)? {
                return Err(format!("{} layers", ed.doc.layers.len()));
            }
        }
        "expect_layer" => {
            let i = a.first().copied().ok_or_else(bad)?;
            let want = rest[i.len()..].trim();
            let got = ed.doc.layers.get(i.parse::<usize>().map_err(|_| bad())?).map(|l| l.name.clone()).unwrap_or_default();
            if got != want {
                return Err(format!("layer is named {got:?}"));
            }
        }
        "expect_modified" => {
            if ed.modified() != (a.first().copied() == Some("1")) {
                return Err(format!("modified = {}", ed.modified()));
            }
        }
        "expect_sel" => {
            let got = ed.doc.sel.as_ref().and_then(|m| m.bounds());
            let want = if a.first().copied() == Some("none") {
                None
            } else {
                Some(Rect::new(int(a, 0).ok_or_else(bad)?, int(a, 1).ok_or_else(bad)?, int(a, 2).ok_or_else(bad)?, int(a, 3).ok_or_else(bad)?))
            };
            if got != want {
                return Err(format!("selection is {got:?}"));
            }
        }
        "echo" => {}
        _ => return Err("unknown command".into()),
    }
    Ok(())
}

/// "#AARRGGBB" (as printed by expect_px failures).
fn parse_hex_argb(s: &str) -> Option<u32> {
    let t = s.trim_start_matches('#');
    if t.len() == 8 && t.is_ascii() {
        u32::from_str_radix(t, 16).ok()
    } else {
        parse_hex(s)
    }
}

pub fn tool_by_key(c: char) -> Option<Tool> {
    TOOLS.iter().find(|t| t.2 == c.to_ascii_uppercase()).map(|t| t.0)
}
