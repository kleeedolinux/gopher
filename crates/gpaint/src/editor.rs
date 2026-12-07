//! The editor: document + history + tools, driven by canvas-space pointer and key events.
//! No Win32 types, so the UI, the `--script` runner and the fuzz test all drive exactly the
//! same code.
//!
//! Model: `doc` is the live document, `hist.current()` the last committed one. An operation
//! in progress (a stroke, an adjustable shape, a floating selection, text being typed, ...)
//! lives in `pending` and is always rendered from the committed state, so it can be redrawn
//! or cancelled at any time. Committing pushes one history state; cancelling restores the
//! committed document.

use crate::adjust::{self, Adjust};
use crate::comp::Compositor;
use crate::doc::{Document, History};
use crate::fill::{self, SelMode};
use crate::geom::{clamp_pt, Pt, Rect};
use crate::px::{erase_s, mix_s, premul, unpremul};
use crate::raster::{self, Cov, GradKind, Mode, PaintSpec, ShapeKind, ShapeStyle};
use crate::tiles::{Layer, Mask, Surface};
use crate::xform::{self, Filter, FloatXf};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    SelRect,
    SelEllipse,
    Lasso,
    Wand,
    Move,
    Crop,
    Pencil,
    Brush,
    Eraser,
    Fill,
    Picker,
    Gradient,
    Text,
    Line,
    Rect,
    RoundRect,
    Ellipse,
    Polygon,
}

/// (tool, label, shortcut key, script name) in toolbar order.
pub const TOOLS: [(Tool, &str, char, &str); 18] = [
    (Tool::SelRect, "Rectangle select", 'S', "select"),
    (Tool::SelEllipse, "Ellipse select", 'Q', "select_ellipse"),
    (Tool::Lasso, "Lasso select", 'A', "lasso"),
    (Tool::Wand, "Magic wand", 'W', "wand"),
    (Tool::Move, "Move", 'V', "move"),
    (Tool::Crop, "Crop", 'C', "crop"),
    (Tool::Pencil, "Pencil", 'P', "pencil"),
    (Tool::Brush, "Brush", 'B', "brush"),
    (Tool::Eraser, "Eraser", 'E', "eraser"),
    (Tool::Fill, "Fill", 'F', "fill"),
    (Tool::Picker, "Color picker", 'I', "picker"),
    (Tool::Gradient, "Gradient", 'G', "gradient"),
    (Tool::Text, "Text", 'T', "text"),
    (Tool::Line, "Line", 'L', "line"),
    (Tool::Rect, "Rectangle", 'R', "rect"),
    (Tool::RoundRect, "Rounded rectangle", 'U', "roundrect"),
    (Tool::Ellipse, "Ellipse", 'O', "ellipse"),
    (Tool::Polygon, "Polygon / freeform", 'Y', "polygon"),
];

#[derive(Clone, Debug)]
pub struct Opts {
    pub pencil_size: i32,
    pub brush_size: i32,
    pub brush_hard: i32,
    pub brush_opacity: i32,
    pub eraser_size: i32,
    pub eraser_hard: i32,
    pub eraser_opacity: i32,
    pub fill_tol: i32,
    pub fill_contig: bool,
    /// Fill bucket removes pixels instead of painting them.
    pub fill_erase: bool,
    pub sample_all: bool,
    pub shape_width: i32,
    /// 0 outline, 1 filled, 2 outline + fill
    pub shape_mode: i32,
    pub shape_aa: bool,
    pub round_radius: i32,
    pub wand_tol: i32,
    pub wand_contig: bool,
    pub grad_radial: bool,
    /// 0 foreground to background, 1 foreground to transparent, 2 erase
    pub grad_kind: i32,
    pub font: String,
    pub font_size: i32,
    pub bold: bool,
    pub italic: bool,
}

impl Default for Opts {
    fn default() -> Opts {
        Opts {
            pencil_size: 1,
            brush_size: 8,
            brush_hard: 80,
            brush_opacity: 100,
            eraser_size: 24,
            eraser_hard: 80,
            eraser_opacity: 100,
            fill_tol: 15,
            fill_contig: true,
            fill_erase: false,
            sample_all: false,
            shape_width: 3,
            shape_mode: 0,
            shape_aa: true,
            round_radius: 16,
            wand_tol: 15,
            wand_contig: true,
            grad_radial: false,
            grad_kind: 0,
            font: "Segoe UI".to_string(),
            font_size: 32,
            bold: false,
            italic: false,
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// Rendered text: coverage bitmap plus where the caret sits inside it.
pub struct TextLayout {
    pub w: i32,
    pub h: i32,
    pub cov: Vec<u8>,
    pub caret_x: i32,
    pub caret_y: i32,
    pub line_h: i32,
}

/// Text rasterizer supplied by the platform layer (GDI on Windows).
pub trait TextRaster {
    fn layout(&mut self, text: &str, caret: usize, opts: &Opts) -> Option<TextLayout>;
}

/// Things the UI draws on top of the canvas, in canvas coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum Ov {
    Rect(Pt, Pt),
    Ellipse(Pt, Pt),
    Poly(Vec<Pt>, bool),
    Handles(Vec<Pt>),
    Line(Pt, Pt),
    /// Everything outside this rect is dimmed (crop preview).
    Shade(Pt, Pt),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Drag {
    None,
    Create,
    Handle(usize),
    Move(Pt, Pt, Pt),
}

struct Stroke {
    cov: Cov,
    spec: PaintSpec,
    base: Arc<Layer>,
    pencil: bool,
    radius: f32,
    hard: f32,
    prev: Pt,
    mid: Pt,
    prev_r: f32,
    name: &'static str,
}

struct Shape {
    kind: ShapeKind,
    a: Pt,
    b: Pt,
    /// Polygon vertices (current), and the originals with their box for drift-free scaling.
    pts: Vec<Pt>,
    orig: Vec<Pt>,
    orig_box: (Pt, Pt),
    building: bool,
    freehand: bool,
    hover: Option<Pt>,
    drag: Drag,
    swap: bool,
    drawn: Rect,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum FDrag {
    None,
    Move(Pt, FloatXf),
    Scale(i32, i32, FloatXf, Pt),
    Rotate(FloatXf, f32),
}

struct Float {
    /// Lifted pixels, straight alpha.
    src: Surface,
    /// Same pixels premultiplied, built on first use by a real transform.
    src_p: Option<Surface>,
    /// Selection shape that travels with the pixels (src-sized).
    sel: Option<Mask>,
    xf: FloatXf,
    /// Active layer without the lifted pixels.
    base: Arc<Layer>,
    drag: FDrag,
    drawn: Rect,
    name: &'static str,
}

struct TextEdit {
    x: i32,
    y: i32,
    text: String,
    /// Caret position in chars.
    caret: usize,
    base: Arc<Layer>,
    layout: Option<TextLayout>,
    drag: Option<(Pt, i32, i32)>,
    drawn: Rect,
}

enum Pending {
    None,
    Stroke(Box<Stroke>),
    Shape(Box<Shape>),
    Float(Box<Float>),
    Text(Box<TextEdit>),
    Gradient(Pt, Pt, bool),
    Crop(Pt, Pt, Drag),
    SelDrag(bool, Pt, Pt, SelMode),
    Lasso(Vec<Pt>, SelMode),
    Pick(bool),
    Adjust,
    /// A layer property being dragged (opacity slider); committed under this name.
    Prop(&'static str),
}

pub struct Editor {
    pub doc: Document,
    pub hist: History,
    pub comp: Compositor,
    pub tool: Tool,
    prev_tool: Option<Tool>,
    /// Foreground / background colours, straight 0xAARRGGBB.
    pub fg: u32,
    pub bg: u32,
    pub opts: Opts,
    pending: Pending,
    /// Handle hit radius in canvas pixels (the UI sets it from the zoom).
    pub handle_r: f32,
    dirty: Rect,
    full_dirty: bool,
    /// Set whenever overlays (selection outline, handles, caret) may have changed.
    pub overlay_dirty: bool,
    /// Set whenever layers, history, tool or colours changed (side panels need a repaint).
    pub ui_dirty: bool,
    pub text_raster: Option<Box<dyn TextRaster>>,
    last_pt: Option<Pt>,
    pub saved_id: u64,
    /// Last failure, for the UI to report once.
    pub error: Option<&'static str>,
    pub cursor: Pt,
}

const OOM: &str = "Not enough memory for this operation.";

fn norm(a: Pt, b: Pt) -> (Pt, Pt) {
    ((a.0.min(b.0), a.1.min(b.1)), (a.0.max(b.0), a.1.max(b.1)))
}

fn dist(a: Pt, b: Pt) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

const BOX_HANDLES: [(f32, f32); 8] = [(0.0, 0.0), (0.5, 0.0), (1.0, 0.0), (1.0, 0.5), (1.0, 1.0), (0.5, 1.0), (0.0, 1.0), (0.0, 0.5)];

fn box_handles(a: Pt, b: Pt) -> Vec<Pt> {
    BOX_HANDLES.iter().map(|&(hx, hy)| (a.0 + (b.0 - a.0) * hx, a.1 + (b.1 - a.1) * hy)).collect()
}

/// Snap `b` so the a->b direction is a multiple of 45 degrees.
fn snap45(a: Pt, b: Pt) -> Pt {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-3 {
        return b;
    }
    let step = std::f32::consts::FRAC_PI_4;
    let ang = (dy.atan2(dx) / step).round() * step;
    ((a.0 + len * ang.cos()).round(), (a.1 + len * ang.sin()).round())
}

/// Make the a->b box square (keeping the drag direction).
fn snap_square(a: Pt, b: Pt) -> Pt {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let s = dx.abs().max(dy.abs());
    (a.0 + s.copysign(dx), a.1 + s.copysign(dy))
}

impl Editor {
    pub fn new(doc: Document) -> Editor {
        let hist = History::new(doc.clone(), "New");
        let saved_id = hist.cur_id();
        Editor {
            doc,
            hist,
            comp: Compositor::new(),
            tool: Tool::Brush,
            prev_tool: None,
            fg: 0xFF00_0000,
            bg: 0xFFFF_FFFF,
            opts: Opts::default(),
            pending: Pending::None,
            handle_r: 6.0,
            dirty: Rect::EMPTY,
            full_dirty: true,
            overlay_dirty: true,
            ui_dirty: true,
            text_raster: None,
            last_pt: None,
            saved_id,
            error: None,
            cursor: (0.0, 0.0),
        }
    }

    /// Replace the document (open / new). History starts over.
    pub fn reset(&mut self, doc: Document, name: &str) {
        self.pending = Pending::None;
        self.hist = History::new(doc.clone(), name);
        self.saved_id = self.hist.cur_id();
        self.doc = doc;
        self.last_pt = None;
        self.mark_all();
    }

    pub fn modified(&self) -> bool {
        self.hist.cur_id() != self.saved_id || self.busy()
    }

    pub fn mark_saved(&mut self) {
        self.saved_id = self.hist.cur_id();
        self.ui_dirty = true;
    }

    /// An operation is in progress (not yet in history).
    pub fn busy(&self) -> bool {
        !matches!(self.pending, Pending::None)
    }

    pub fn text_active(&self) -> bool {
        matches!(self.pending, Pending::Text(_))
    }

    pub fn floating(&self) -> bool {
        matches!(self.pending, Pending::Float(_))
    }

    // ----- dirty tracking -----

    fn mark(&mut self, r: Rect) {
        self.dirty = self.dirty.union(r.intersect(self.doc.rect()));
        self.overlay_dirty = true;
    }

    fn mark_all(&mut self) {
        self.full_dirty = true;
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    /// Canvas area whose pixels changed since the last call: (everything?, rect). Also
    /// invalidates the compositor cache accordingly.
    pub fn take_dirty(&mut self) -> (bool, Rect) {
        let out = (self.full_dirty, self.dirty);
        if self.full_dirty {
            self.comp.fit(&self.doc);
            self.comp.invalidate_all();
        } else if !self.dirty.is_empty() {
            self.comp.fit(&self.doc);
            self.comp.invalidate(self.dirty);
        }
        self.full_dirty = false;
        self.dirty = Rect::EMPTY;
        out
    }

    fn set_doc(&mut self, new: Document) {
        let d = Document::diff(&self.doc, &new);
        self.doc = new;
        if d.full {
            self.mark_all();
        } else {
            self.mark(d.rect);
        }
        self.overlay_dirty = true;
        self.ui_dirty = true;
    }

    fn fail(&mut self, why: &'static str) {
        self.error = Some(why);
    }

    fn push(&mut self, name: &str) {
        self.hist.push(name, self.doc.clone());
        self.ui_dirty = true;
        self.overlay_dirty = true;
    }

    fn revert(&mut self) {
        let cur = self.hist.current().clone();
        self.set_doc(cur);
    }

    fn base_layer(&self) -> Option<Arc<Layer>> {
        let cur = self.hist.current();
        cur.layers.get(cur.active_index()).cloned()
    }

    /// Restore the active layer's pixels from the committed state (start of a redraw).
    fn restore_layer(&mut self) -> Option<Arc<Layer>> {
        let base = self.base_layer()?;
        let i = self.doc.active_index();
        let slot = self.doc.layers.get_mut(i)?;
        if slot.id != base.id {
            return None;
        }
        *slot = base.clone();
        Some(base)
    }

    fn paint_mode(&self) -> Mode {
        if self.doc.layer().is_some_and(|l| l.lock_alpha) {
            Mode::Tint
        } else {
            Mode::Over
        }
    }

    fn can_paint(&mut self) -> bool {
        match self.doc.layer() {
            Some(l) if l.visible => true,
            Some(_) => {
                self.fail("The active layer is hidden. Show it (eye icon) to edit it.");
                false
            }
            None => false,
        }
    }

    // ----- tool selection / options -----

    pub fn set_tool(&mut self, t: Tool) {
        if t == self.tool {
            return;
        }
        let keep_float = matches!(t, Tool::Move | Tool::SelRect | Tool::SelEllipse | Tool::Lasso | Tool::Wand);
        match self.pending {
            Pending::Float(_) if keep_float => {}
            Pending::Crop(..) => self.cancel(),
            Pending::None => {}
            _ => self.commit_pending(),
        }
        self.prev_tool = Some(self.tool);
        self.tool = t;
        self.ui_dirty = true;
        self.overlay_dirty = true;
    }

    /// Call after changing colours or options: adjustable shapes and text follow.
    pub fn refresh_pending(&mut self) {
        match self.pending {
            Pending::Shape(_) => self.redraw_shape(),
            Pending::Text(_) => self.redraw_text(),
            _ => {}
        }
        self.ui_dirty = true;
    }

    pub fn swap_colors(&mut self) {
        std::mem::swap(&mut self.fg, &mut self.bg);
        self.refresh_pending();
    }

    pub fn reset_colors(&mut self) {
        self.fg = 0xFF00_0000;
        self.bg = 0xFFFF_FFFF;
        self.refresh_pending();
    }

    // ----- pointer input -----

    pub fn pointer_down(&mut self, p: Pt, right: bool, m: Mods, pressure: f32) {
        let p = clamp_pt(p);
        self.cursor = p;
        // Adjustable things first: grab a handle, move, or commit by clicking elsewhere.
        match &mut self.pending {
            Pending::Float(f) => {
                let hr = self.handle_r;
                if let Some(d) = float_hit(f, p, hr, m) {
                    f.drag = d;
                    return;
                }
                self.commit_pending();
                if self.tool == Tool::Move {
                    return;
                }
            }
            Pending::Shape(s) if s.building => {
                let close = s.pts.len() >= 3 && s.pts.first().is_some_and(|&f| dist(f, p) <= self.handle_r * 1.5);
                if close {
                    self.close_polygon();
                } else {
                    if s.pts.last().is_none_or(|&l| dist(l, p) > 0.01) {
                        s.pts.push(p);
                    }
                    s.drag = Drag::Create;
                    s.freehand = false;
                    self.redraw_shape();
                }
                return;
            }
            Pending::Shape(s) => {
                let hs = if s.kind == ShapeKind::Line { vec![s.a, s.b] } else { box_handles(s.a, s.b) };
                if let Some(i) = hs.iter().position(|&h| dist(h, p) <= self.handle_r) {
                    s.drag = Drag::Handle(i);
                    return;
                }
                let (lo, hi) = norm(s.a, s.b);
                let pad = self.handle_r;
                if p.0 >= lo.0 - pad && p.0 <= hi.0 + pad && p.1 >= lo.1 - pad && p.1 <= hi.1 + pad {
                    s.drag = Drag::Move(p, s.a, s.b);
                    return;
                }
                self.commit_pending();
            }
            Pending::Text(t) => {
                let (w, h) = t.layout.as_ref().map(|l| (l.w.max(40), l.h.max(l.line_h))).unwrap_or((40, 20));
                let pad = self.handle_r as i32 + 4;
                if Rect::new(t.x - pad, t.y - pad, t.x + w + pad, t.y + h + pad).contains(p.0 as i32, p.1 as i32) {
                    t.drag = Some((p, t.x, t.y));
                    return;
                }
                self.commit_pending();
            }
            Pending::Crop(a, b, drag) => {
                if let Some(i) = box_handles(*a, *b).iter().position(|&h| dist(h, p) <= self.handle_r) {
                    *drag = Drag::Handle(i);
                    return;
                }
                let (lo, hi) = norm(*a, *b);
                if p.0 >= lo.0 && p.0 <= hi.0 && p.1 >= lo.1 && p.1 <= hi.1 {
                    *drag = Drag::Move(p, *a, *b);
                    return;
                }
                self.pending = Pending::None;
                self.overlay_dirty = true;
            }
            Pending::None => {}
            _ => self.commit_pending(),
        }

        let paint_tool = matches!(self.tool, Tool::Pencil | Tool::Brush | Tool::Eraser | Tool::Fill | Tool::Line | Tool::Rect | Tool::RoundRect | Tool::Ellipse | Tool::Polygon | Tool::Gradient);
        if (m.alt && paint_tool) || self.tool == Tool::Picker {
            self.pick(p, right);
            self.pending = Pending::Pick(right);
            return;
        }
        let pf = (p.0.floor(), p.1.floor());
        match self.tool {
            Tool::Pencil | Tool::Brush | Tool::Eraser => self.begin_stroke(p, right, m, pressure),
            Tool::Fill => self.bucket(p, right),
            Tool::Picker => {}
            Tool::Line | Tool::Rect | Tool::RoundRect | Tool::Ellipse | Tool::Polygon => {
                if !self.can_paint() {
                    return;
                }
                let kind = match self.tool {
                    Tool::Line => ShapeKind::Line,
                    Tool::Rect => ShapeKind::Rect,
                    Tool::RoundRect => ShapeKind::RoundRect,
                    Tool::Ellipse => ShapeKind::Ellipse,
                    _ => ShapeKind::Polygon,
                };
                let poly = kind == ShapeKind::Polygon;
                self.pending = Pending::Shape(Box::new(Shape {
                    kind,
                    a: pf,
                    b: pf,
                    pts: if poly { vec![p] } else { Vec::new() },
                    orig: Vec::new(),
                    orig_box: (pf, pf),
                    building: poly,
                    freehand: false,
                    hover: None,
                    drag: Drag::Create,
                    swap: right,
                    drawn: Rect::EMPTY,
                }));
                self.overlay_dirty = true;
            }
            Tool::Text => self.begin_text(p),
            Tool::SelRect | Tool::SelEllipse | Tool::Lasso => {
                let mode = sel_mode(m);
                if mode == SelMode::Replace && self.doc.sel.as_ref().is_some_and(|s| s.get(p.0 as i32, p.1 as i32) >= 128) {
                    if self.begin_float(m.ctrl, "Move selection") {
                        if let Pending::Float(f) = &mut self.pending {
                            f.drag = FDrag::Move(p, f.xf);
                        }
                    }
                    return;
                }
                self.pending = if self.tool == Tool::Lasso { Pending::Lasso(vec![p], mode) } else { Pending::SelDrag(self.tool == Tool::SelEllipse, pf, pf, mode) };
                self.overlay_dirty = true;
            }
            Tool::Wand => self.wand(p, sel_mode(m)),
            Tool::Move => {
                if self.begin_float(m.ctrl, if self.doc.sel.is_some() { "Move selection" } else { "Move layer" }) {
                    if let Pending::Float(f) = &mut self.pending {
                        f.drag = FDrag::Move(p, f.xf);
                    }
                }
            }
            Tool::Crop => {
                self.pending = Pending::Crop(pf, pf, Drag::Create);
                self.overlay_dirty = true;
            }
            Tool::Gradient => {
                if self.can_paint() {
                    self.pending = Pending::Gradient(p, p, right);
                }
            }
        }
    }

    pub fn pointer_move(&mut self, p: Pt, m: Mods, pressure: f32) {
        let p = clamp_pt(p);
        self.cursor = p;
        let pf = (p.0.floor(), p.1.floor());
        let mut pending = std::mem::replace(&mut self.pending, Pending::None);
        match &mut pending {
            Pending::Stroke(s) => self.stroke_to(s, p, pressure),
            Pending::Shape(s) => {
                match s.drag {
                    Drag::Create if s.building => {
                        if s.pts.last().is_some_and(|&l| dist(l, p) >= 1.5) {
                            s.freehand = true;
                            s.pts.push(p);
                        }
                    }
                    Drag::Create => {
                        s.b = match s.kind {
                            ShapeKind::Line if m.shift => snap45(s.a, pf),
                            ShapeKind::Line => pf,
                            _ if m.shift => snap_square(s.a, pf),
                            _ => pf,
                        };
                    }
                    Drag::Handle(i) => {
                        if s.kind == ShapeKind::Line {
                            if i == 0 {
                                s.a = if m.shift { snap45(s.b, pf) } else { pf };
                            } else {
                                s.b = if m.shift { snap45(s.a, pf) } else { pf };
                            }
                        } else if let Some(&(hx, hy)) = BOX_HANDLES.get(i) {
                            drag_box(&mut s.a, &mut s.b, hx, hy, pf);
                        }
                        fit_polygon(s);
                    }
                    Drag::Move(start, a0, b0) => {
                        let (dx, dy) = ((p.0 - start.0).round(), (p.1 - start.1).round());
                        s.a = (a0.0 + dx, a0.1 + dy);
                        s.b = (b0.0 + dx, b0.1 + dy);
                        fit_polygon(s);
                    }
                    Drag::None => {}
                }
                if s.drag != Drag::None {
                    self.pending = pending;
                    self.redraw_shape();
                    return;
                }
            }
            Pending::Float(f) => {
                if float_drag(f, p, m) {
                    self.pending = pending;
                    self.redraw_float();
                    return;
                }
            }
            Pending::Text(t) => {
                if let Some((start, x0, y0)) = t.drag {
                    t.x = x0 + (p.0 - start.0).round() as i32;
                    t.y = y0 + (p.1 - start.1).round() as i32;
                    self.pending = pending;
                    self.redraw_text();
                    return;
                }
            }
            Pending::Gradient(a, b, _) => {
                *b = if m.shift { snap45(*a, p) } else { p };
                self.pending = pending;
                self.redraw_gradient();
                return;
            }
            Pending::Crop(a, b, drag) => {
                match *drag {
                    Drag::Create => *b = pf,
                    Drag::Handle(i) => {
                        if let Some(&(hx, hy)) = BOX_HANDLES.get(i) {
                            drag_box(a, b, hx, hy, pf);
                        }
                    }
                    Drag::Move(start, a0, b0) => {
                        let (dx, dy) = ((p.0 - start.0).round(), (p.1 - start.1).round());
                        *a = (a0.0 + dx, a0.1 + dy);
                        *b = (b0.0 + dx, b0.1 + dy);
                    }
                    Drag::None => {}
                }
                self.overlay_dirty = true;
            }
            Pending::SelDrag(_, _, b, _) => {
                *b = pf;
                self.overlay_dirty = true;
            }
            Pending::Lasso(pts, _) => {
                if pts.last().is_none_or(|&l| dist(l, p) >= 1.0) && pts.len() < 200_000 {
                    pts.push(p);
                    self.overlay_dirty = true;
                }
            }
            Pending::Pick(right) => {
                let r = *right;
                self.pick(p, r);
            }
            Pending::None | Pending::Adjust | Pending::Prop(_) => {}
        }
        self.pending = pending;
    }

    /// Pointer moved with no button down.
    pub fn pointer_hover(&mut self, p: Pt) {
        let p = clamp_pt(p);
        self.cursor = p;
        if let Pending::Shape(s) = &mut self.pending {
            if s.building && s.drag == Drag::None {
                s.hover = Some(p);
                self.redraw_shape();
            }
        }
    }

    pub fn pointer_up(&mut self, p: Pt, m: Mods) {
        let p = clamp_pt(p);
        self.cursor = p;
        let pending = std::mem::replace(&mut self.pending, Pending::None);
        match pending {
            Pending::Stroke(mut s) => {
                self.stroke_end(&mut s);
            }
            Pending::Shape(mut s) => {
                let was = s.drag;
                s.drag = Drag::None;
                if s.building {
                    if s.freehand {
                        self.pending = Pending::Shape(s);
                        self.close_polygon();
                    } else {
                        self.pending = Pending::Shape(s);
                    }
                } else if was == Drag::Create && s.a == s.b {
                    // A click without a drag draws nothing.
                    self.revert();
                } else {
                    self.pending = Pending::Shape(s);
                    self.overlay_dirty = true;
                }
            }
            Pending::Float(mut f) => {
                f.drag = FDrag::None;
                self.pending = Pending::Float(f);
                self.overlay_dirty = true;
            }
            Pending::Text(mut t) => {
                t.drag = None;
                self.pending = Pending::Text(t);
            }
            Pending::Gradient(a, b, _) => {
                if dist(a, b) < 1.0 {
                    self.revert();
                } else {
                    self.push("Gradient");
                }
            }
            Pending::Crop(a, b, _) => {
                if (a.0 - b.0).abs() >= 1.0 && (a.1 - b.1).abs() >= 1.0 {
                    self.pending = Pending::Crop(a, b, Drag::None);
                }
                self.overlay_dirty = true;
            }
            Pending::SelDrag(ellipse, a, b, mode) => {
                self.overlay_dirty = true;
                if a == b {
                    if mode == SelMode::Replace && self.doc.sel.is_some() {
                        self.doc.sel = None;
                        self.push("Deselect");
                    }
                    return;
                }
                let (lo, hi) = norm(a, b);
                let (w, h) = (self.doc.w, self.doc.h);
                let mask = if ellipse {
                    fill::ellipse_mask(w, h, lo.0, lo.1, hi.0 + 1.0, hi.1 + 1.0)
                } else {
                    fill::rect_mask(w, h, Rect::new(lo.0 as i32, lo.1 as i32, hi.0 as i32 + 1, hi.1 as i32 + 1))
                };
                self.apply_selection(mask, mode, if ellipse { "Ellipse select" } else { "Rectangle select" });
            }
            Pending::Lasso(pts, mode) => {
                self.overlay_dirty = true;
                if pts.len() >= 3 {
                    let mask = fill::poly_mask(self.doc.w, self.doc.h, &pts);
                    self.apply_selection(mask, mode, "Lasso select");
                } else if mode == SelMode::Replace && self.doc.sel.is_some() {
                    self.doc.sel = None;
                    self.push("Deselect");
                }
            }
            Pending::Pick(_) => {
                // Like Paint: after picking with the picker tool, go back to the previous tool.
                if self.tool == Tool::Picker {
                    if let Some(t) = self.prev_tool.take() {
                        self.tool = t;
                    }
                }
                self.ui_dirty = true;
            }
            Pending::Adjust => self.pending = Pending::Adjust,
            Pending::Prop(n) => self.pending = Pending::Prop(n),
            Pending::None => {}
        }
        let _ = m;
    }

    pub fn double_click(&mut self, p: Pt) {
        let p = clamp_pt(p);
        match &self.pending {
            Pending::Shape(s) if s.building => self.close_polygon(),
            Pending::Crop(a, b, _) => {
                let (lo, hi) = norm(*a, *b);
                if p.0 >= lo.0 && p.0 <= hi.0 && p.1 >= lo.1 && p.1 <= hi.1 {
                    self.enter();
                }
            }
            _ => {}
        }
    }

    // ----- keys -----

    /// Enter: commit whatever is adjustable. Returns true if it did something.
    pub fn enter(&mut self) -> bool {
        match &self.pending {
            Pending::Shape(s) if s.building => {
                self.close_polygon();
                true
            }
            Pending::Shape(_) | Pending::Float(_) => {
                self.commit_pending();
                true
            }
            Pending::Text(_) => {
                self.text_input('\n');
                true
            }
            Pending::Crop(a, b, _) => {
                let (lo, hi) = norm(*a, *b);
                let r = Rect::new(lo.0 as i32, lo.1 as i32, hi.0 as i32 + 1, hi.1 as i32 + 1).intersect(self.doc.rect());
                self.pending = Pending::None;
                self.crop_to(r, "Crop");
                true
            }
            _ => false,
        }
    }

    /// Escape: cancel the operation in progress, else drop the selection.
    pub fn escape(&mut self) -> bool {
        if self.busy() {
            self.cancel();
            return true;
        }
        if self.doc.sel.is_some() {
            self.doc.sel = None;
            self.push("Deselect");
            return true;
        }
        false
    }

    pub fn cancel(&mut self) {
        if !self.busy() {
            return;
        }
        self.pending = Pending::None;
        self.revert();
    }

    /// Finish the operation in progress and record it.
    pub fn commit_pending(&mut self) {
        let pending = std::mem::replace(&mut self.pending, Pending::None);
        match pending {
            Pending::None => {}
            Pending::Stroke(mut s) => self.stroke_end(&mut s),
            Pending::Shape(s) => {
                if s.building {
                    self.pending = Pending::Shape(s);
                    self.close_polygon();
                    if let Pending::Shape(s) = std::mem::replace(&mut self.pending, Pending::None) {
                        self.finish_shape(&s);
                    }
                } else {
                    self.finish_shape(&s);
                }
            }
            Pending::Float(f) => self.commit_float(*f),
            Pending::Text(t) => {
                if t.text.trim().is_empty() {
                    self.revert();
                } else {
                    let name: String = t.text.lines().next().unwrap_or("Text").chars().take(24).collect();
                    if let Some(l) = self.doc.layer_mut() {
                        l.name = if name.trim().is_empty() { "Text".to_string() } else { name };
                    }
                    self.push("Text");
                }
            }
            Pending::Gradient(a, b, _) => {
                if dist(a, b) < 1.0 {
                    self.revert();
                } else {
                    self.push("Gradient");
                }
            }
            Pending::Adjust => self.push("Adjustment"),
            Pending::Prop(n) => self.push(n),
            Pending::Crop(..) | Pending::SelDrag(..) | Pending::Lasso(..) | Pending::Pick(_) => self.overlay_dirty = true,
        }
    }

    fn finish_shape(&mut self, s: &Shape) {
        if s.drawn.is_empty() {
            self.revert();
        } else {
            self.push(match s.kind {
                ShapeKind::Line => "Line",
                ShapeKind::Rect => "Rectangle",
                ShapeKind::RoundRect => "Rounded rectangle",
                ShapeKind::Ellipse => "Ellipse",
                ShapeKind::Polygon => "Polygon",
            });
        }
    }

    /// Delete key.
    pub fn delete(&mut self) {
        match std::mem::replace(&mut self.pending, Pending::None) {
            Pending::Float(f) => {
                // Drop the lifted pixels: what stays is the layer with the hole.
                let i = self.doc.active_index();
                if let Some(slot) = self.doc.layers.get_mut(i) {
                    *slot = f.base.clone();
                }
                self.mark(f.drawn);
                self.push("Delete");
            }
            Pending::Text(mut t) => {
                let n = t.text.chars().count();
                if t.caret < n {
                    remove_char(&mut t.text, t.caret);
                }
                self.pending = Pending::Text(t);
                self.redraw_text();
            }
            Pending::None => {
                let Some(sel) = self.doc.sel.clone() else { return };
                if !self.can_paint() {
                    return;
                }
                let r = sel.bounds().unwrap_or(Rect::EMPTY);
                let ok = self.doc.layer_mut().is_some_and(|l| raster::clear_sel(l, r, Some(&sel)));
                if !ok {
                    self.fail(OOM);
                    self.revert();
                    return;
                }
                self.mark(r);
                self.push("Delete");
            }
            other => self.pending = other,
        }
    }

    /// Arrow keys: move the floating selection / shape / text / crop box by (dx, dy) pixels.
    pub fn nudge(&mut self, dx: i32, dy: i32) -> bool {
        let (fx, fy) = (dx as f32, dy as f32);
        match &mut self.pending {
            Pending::Float(f) => {
                f.xf.cx += fx;
                f.xf.cy += fy;
                self.redraw_float();
                true
            }
            Pending::Shape(s) if !s.building => {
                s.a = (s.a.0 + fx, s.a.1 + fy);
                s.b = (s.b.0 + fx, s.b.1 + fy);
                fit_polygon(s);
                self.redraw_shape();
                true
            }
            Pending::Crop(a, b, _) => {
                *a = (a.0 + fx, a.1 + fy);
                *b = (b.0 + fx, b.1 + fy);
                self.overlay_dirty = true;
                true
            }
            Pending::None if matches!(self.tool, Tool::Move | Tool::SelRect | Tool::SelEllipse | Tool::Lasso | Tool::Wand) => {
                if !(self.tool == Tool::Move || self.doc.sel.is_some()) {
                    return false;
                }
                if self.begin_float(false, if self.doc.sel.is_some() { "Move selection" } else { "Move layer" }) {
                    if let Pending::Float(f) = &mut self.pending {
                        f.xf.cx += fx;
                        f.xf.cy += fy;
                    }
                    self.redraw_float();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    // ----- strokes -----

    fn begin_stroke(&mut self, p: Pt, right: bool, m: Mods, pressure: f32) {
        if !self.can_paint() {
            return;
        }
        let Some(base) = self.base_layer() else { return };
        let Some(cov) = Cov::new(self.doc.w, self.doc.h) else { return self.fail(OOM) };
        let color = if right { self.bg } else { self.fg };
        let o = &self.opts;
        let lock = base.lock_alpha;
        let (spec, size, hard, pencil, name) = match self.tool {
            Tool::Pencil => (PaintSpec { rgb: color & 0xFF_FFFF, alpha: color >> 24, erase: false, lock_alpha: lock }, o.pencil_size, 1.0, true, "Pencil"),
            Tool::Eraser => {
                let a = (o.eraser_opacity.clamp(1, 100) as u32 * 255 + 50) / 100;
                // On a transparency-locked layer the eraser paints the background colour instead.
                let spec = if lock {
                    PaintSpec { rgb: self.bg & 0xFF_FFFF, alpha: a, erase: false, lock_alpha: true }
                } else {
                    PaintSpec { rgb: 0, alpha: a, erase: true, lock_alpha: false }
                };
                (spec, o.eraser_size, o.eraser_hard.clamp(0, 100) as f32 / 100.0, false, "Eraser")
            }
            _ => {
                let a = ((color >> 24) * (o.brush_opacity.clamp(1, 100) as u32 * 255 + 50) / 100 + 127) / 255;
                (PaintSpec { rgb: color & 0xFF_FFFF, alpha: a, erase: false, lock_alpha: lock }, o.brush_size, o.brush_hard.clamp(0, 100) as f32 / 100.0, false, "Brush")
            }
        };
        let radius = size.clamp(1, 2000) as f32 / 2.0;
        let pr = pressure_radius(radius, pressure);
        let start = match self.last_pt {
            Some(l) if m.shift => l,
            _ => p,
        };
        let mut s = Box::new(Stroke { cov, spec, base, pencil, radius, hard, prev: start, mid: start, prev_r: pr, name });
        // The first dab (a click leaves a dot); with Shift, a straight line from the last stroke.
        let mut r = self.segment(&mut s, start, pr, start, pr);
        if start != p {
            r = r.union(self.segment(&mut s, start, pr, p, pr));
            s.prev = p;
            s.mid = p;
        }
        self.apply_stroke(&s, r);
        self.pending = Pending::Stroke(s);
    }

    fn segment(&mut self, s: &mut Stroke, a: Pt, ra: f32, b: Pt, rb: f32) -> Rect {
        if s.pencil {
            let d = (s.radius * 2.0).round() as i32;
            raster::pencil_line(&mut s.cov, a.0.floor() as i32, a.1.floor() as i32, b.0.floor() as i32, b.1.floor() as i32, d)
        } else {
            raster::stroke_segment(&mut s.cov, a, ra, b, rb, s.hard)
        }
    }

    fn apply_stroke(&mut self, s: &Stroke, r: Rect) {
        if r.is_empty() {
            return;
        }
        let sel = self.doc.sel.clone();
        let ok = match self.doc.layer_mut() {
            Some(l) => raster::apply_cov(l, &s.base, &s.cov, r, &s.spec, sel.as_deref()),
            None => true,
        };
        if !ok {
            self.fail(OOM);
        }
        self.mark(r);
    }

    fn stroke_to(&mut self, s: &mut Stroke, p: Pt, pressure: f32) {
        if p == s.prev {
            return;
        }
        let r1 = pressure_radius(s.radius, pressure);
        let mut dirty = Rect::EMPTY;
        if s.pencil {
            dirty = self.segment(s, s.prev, r1, p, r1);
            s.prev = p;
            s.mid = p;
        } else {
            // Smooth the polyline of pointer samples: quadratic Bezier from the last midpoint
            // to the new midpoint with the previous sample as control point.
            let new_mid = ((s.prev.0 + p.0) / 2.0, (s.prev.1 + p.1) / 2.0);
            let (p0, c, p2) = (s.mid, s.prev, new_mid);
            let len = dist(p0, c) + dist(c, p2);
            let n = ((len / 3.0).ceil() as i32).clamp(1, 64);
            let (r0, rm) = (s.prev_r, (s.prev_r + r1) / 2.0);
            let mut last = p0;
            let mut last_r = r0;
            for i in 1..=n {
                let t = i as f32 / n as f32;
                let u = 1.0 - t;
                let q = (u * u * p0.0 + 2.0 * u * t * c.0 + t * t * p2.0, u * u * p0.1 + 2.0 * u * t * c.1 + t * t * p2.1);
                let qr = r0 + (rm - r0) * t;
                dirty = dirty.union(self.segment(s, last, last_r, q, qr));
                last = q;
                last_r = qr;
            }
            s.mid = new_mid;
            s.prev = p;
            s.prev_r = rm;
        }
        self.apply_stroke(s, dirty);
    }

    fn stroke_end(&mut self, s: &mut Stroke) {
        if !s.pencil && s.mid != s.prev {
            let r = self.segment(s, s.mid, s.prev_r, s.prev, s.prev_r);
            self.apply_stroke(s, r);
        }
        self.last_pt = Some(s.prev);
        if s.spec.erase {
            let r = self.doc.rect();
            if let Some(l) = self.doc.layer_mut() {
                l.compact(r);
            }
        }
        self.push(s.name);
    }

    // ----- fill / picker / wand -----

    fn sample_source(&mut self) -> Option<Surface> {
        if self.opts.sample_all {
            self.comp.fit(&self.doc);
            let (full, d) = (self.full_dirty, self.dirty);
            if full {
                self.comp.invalidate_all();
            } else {
                self.comp.invalidate(d);
            }
            self.comp.flatten(&self.doc, self.doc.rect())
        } else {
            let mut s = self.doc.layer()?.to_surface()?;
            s.premultiply();
            Some(s)
        }
    }

    fn bucket(&mut self, p: Pt, right: bool) {
        if !self.can_paint() {
            return;
        }
        let (x, y) = (p.0.floor() as i32, p.1.floor() as i32);
        if !self.doc.rect().contains(x, y) {
            return;
        }
        let Some(src) = self.sample_source() else { return self.fail(OOM) };
        let tol = (self.opts.fill_tol.clamp(0, 100) * 255 + 50) / 100;
        let Some(mask) = fill::flood(&src, x, y, tol as u32, self.opts.fill_contig) else { return self.fail(OOM) };
        drop(src);
        let Some(r) = mask.bounds() else { return };
        let Some(base) = self.base_layer() else { return };
        let color = if right { self.bg } else { self.fg };
        let mode = if self.opts.fill_erase { Mode::Erase } else { self.paint_mode() };
        let c = if self.opts.fill_erase { 0xFF00_0000 } else { premul(color) };
        let sel = self.doc.sel.clone();
        let (w, a) = (mask.w as usize, &mask.a);
        let ok = self.doc.layer_mut().is_some_and(|l| {
            let ok = raster::paint_fn(l, &base, r, sel.as_deref(), mode, |px, py| if a.get(py as usize * w + px as usize).copied().unwrap_or(0) != 0 { c } else { 0 });
            if mode == Mode::Erase {
                l.compact(r);
            }
            ok
        });
        if !ok {
            self.fail(OOM);
        }
        self.mark(r);
        self.push("Fill");
    }

    fn pick(&mut self, p: Pt, right: bool) {
        let (x, y) = (p.0.floor() as i32, p.1.floor() as i32);
        if !self.doc.rect().contains(x, y) {
            return;
        }
        // Flush pending pixel changes into the compositor before sampling it.
        let (full, d) = (self.full_dirty, self.dirty);
        self.comp.fit(&self.doc);
        if full {
            self.comp.invalidate_all();
        } else {
            self.comp.invalidate(d);
        }
        let c = unpremul(self.comp.px(&self.doc, x, y));
        if c >> 24 == 0 {
            return;
        }
        if right {
            self.bg = c;
        } else {
            self.fg = c;
        }
        self.ui_dirty = true;
    }

    fn wand(&mut self, p: Pt, mode: SelMode) {
        let (x, y) = (p.0.floor() as i32, p.1.floor() as i32);
        if !self.doc.rect().contains(x, y) {
            return;
        }
        let Some(src) = self.sample_source() else { return self.fail(OOM) };
        let tol = (self.opts.wand_tol.clamp(0, 100) * 255 + 50) / 100;
        let mask = fill::flood(&src, x, y, tol as u32, self.opts.wand_contig);
        drop(src);
        self.apply_selection(mask, mode, "Magic wand");
    }

    fn apply_selection(&mut self, mask: Option<Mask>, mode: SelMode, name: &str) {
        let Some(mask) = mask else { return self.fail(OOM) };
        let new = fill::combine(self.doc.sel.as_deref(), mask, mode).map(Arc::new);
        if new.is_none() && self.doc.sel.is_none() {
            return;
        }
        self.doc.sel = new;
        self.push(name);
    }

    // ----- shapes -----

    fn shape_style(&self, swap: bool) -> ShapeStyle {
        let (c1, c2) = if swap { (self.bg, self.fg) } else { (self.fg, self.bg) };
        let (outline, fill) = match self.opts.shape_mode {
            1 => (None, Some(c1)),
            2 => (Some(c1), Some(c2)),
            _ => (Some(c1), None),
        };
        ShapeStyle { width: self.opts.shape_width.clamp(1, 500) as f32, outline, fill, aa: self.opts.shape_aa, radius: self.opts.round_radius.clamp(0, 2000) as f32, mode: self.paint_mode() }
    }

    fn redraw_shape(&mut self) {
        let Pending::Shape(mut s) = std::mem::replace(&mut self.pending, Pending::None) else { return };
        let Some(base) = self.restore_layer() else {
            self.pending = Pending::Shape(s);
            return;
        };
        let mut st = self.shape_style(s.swap);
        let sel = self.doc.sel.clone();
        let sel = sel.as_deref();
        let mut r = Rect::EMPTY;
        if let Some(l) = self.doc.layer_mut() {
            r = match s.kind {
                ShapeKind::Line => {
                    if st.outline.is_none() {
                        st.outline = st.fill;
                    }
                    raster::draw_line(l, &base, sel, (s.a.0 + 0.5, s.a.1 + 0.5), (s.b.0 + 0.5, s.b.1 + 0.5), &st)
                }
                ShapeKind::Polygon => {
                    if s.building {
                        // Preview: open outline through the points placed so far (+ the cursor).
                        let mut pts = s.pts.clone();
                        if let Some(h) = s.hover {
                            pts.push(h);
                        }
                        if st.outline.is_none() {
                            st.outline = st.fill;
                            st.width = 1.0;
                        }
                        st.fill = None;
                        raster::draw_polygon(l, &base, sel, &pts, false, &st)
                    } else {
                        raster::draw_polygon(l, &base, sel, &s.pts, true, &st)
                    }
                }
                kind => {
                    let (lo, hi) = norm(s.a, s.b);
                    raster::draw_box_shape(l, &base, sel, kind, lo.0, lo.1, hi.0 + 1.0, hi.1 + 1.0, &st)
                }
            };
        }
        let d = s.drawn.union(r);
        s.drawn = r;
        self.pending = Pending::Shape(s);
        self.mark(d);
    }

    fn close_polygon(&mut self) {
        let Pending::Shape(mut s) = std::mem::replace(&mut self.pending, Pending::None) else { return };
        s.hover = None;
        s.drag = Drag::None;
        if s.pts.len() < 3 {
            self.pending = Pending::None;
            self.revert();
            return;
        }
        s.building = false;
        let b = Rect::of_pts(&s.pts, 0.0);
        let (lo, hi) = s.pts.iter().fold(((f32::MAX, f32::MAX), (f32::MIN, f32::MIN)), |(lo, hi), p| ((lo.0.min(p.0), lo.1.min(p.1)), (hi.0.max(p.0), hi.1.max(p.1))));
        let _ = b;
        s.a = lo;
        s.b = hi;
        s.orig = s.pts.clone();
        s.orig_box = (lo, hi);
        self.pending = Pending::Shape(s);
        self.redraw_shape();
    }

    // ----- floating selection -----

    /// Lift the selection (or the whole layer content) into a floating image.
    fn begin_float(&mut self, copy: bool, name: &'static str) -> bool {
        if self.busy() {
            self.commit_pending();
        }
        if !self.can_paint() {
            return false;
        }
        let i = self.doc.active_index();
        let Some(layer) = self.doc.layers.get(i).cloned() else { return false };
        let sel = self.doc.sel.clone();
        let r = match &sel {
            Some(m) => m.bounds().unwrap_or(Rect::EMPTY),
            None => layer.bounds(),
        };
        if r.is_empty() {
            return false;
        }
        let Some(mut src) = layer.read_rect(r) else {
            self.fail(OOM);
            return false;
        };
        let mut sub = None;
        if let Some(m) = &sel {
            let Some(mut sm) = Mask::new(r.w(), r.h()) else {
                self.fail(OOM);
                return false;
            };
            for y in 0..r.h() {
                let mrow = m.row(r.y0 + y);
                let Some(ms) = mrow.get(r.x0 as usize..r.x1 as usize) else { continue };
                sm.row_mut(y).copy_from_slice(ms);
                for (p, &k) in src.row_mut(y).iter_mut().zip(ms.iter()) {
                    *p = erase_s(*p, 255 - k as u32);
                }
            }
            sub = Some(sm);
        }
        let mut base = Layer::clone(&layer);
        if !copy && !raster::clear_sel(&mut base, r, sel.as_deref()) {
            self.fail(OOM);
            return false;
        }
        self.doc.sel = None;
        let f = Float { xf: FloatXf::identity_at(r.x0 as f32, r.y0 as f32, src.w, src.h), src, src_p: None, sel: sub, base: Arc::new(base), drag: FDrag::None, drawn: r, name };
        self.pending = Pending::Float(Box::new(f));
        self.redraw_float();
        true
    }

    fn redraw_float(&mut self) {
        let Pending::Float(mut f) = std::mem::replace(&mut self.pending, Pending::None) else { return };
        let i = self.doc.active_index();
        let r = f.xf.bounds(f.src.w, f.src.h).intersect(self.doc.rect());
        let mut ok = true;
        if let Some(slot) = self.doc.layers.get_mut(i) {
            *slot = f.base.clone();
            if !r.is_empty() {
                let layer = Arc::make_mut(slot);
                if let Some((ox, oy)) = f.xf.pure_offset(f.src.w, f.src.h) {
                    let src = &f.src;
                    ok = raster::paint_fn(layer, &f.base, r, None, Mode::OverS, |x, y| src.get(x - ox, y - oy));
                } else {
                    if f.src_p.is_none() {
                        f.src_p = f.src.try_clone().map(|mut s| {
                            s.premultiply();
                            s
                        });
                    }
                    match f.src_p.as_ref().and_then(|sp| xform::render_float(sp, &f.xf, r)) {
                        Some(img) => ok = raster::paint_fn(layer, &f.base, r, None, Mode::Over, |x, y| img.get(x - r.x0, y - r.y0)),
                        None => ok = false,
                    }
                }
            }
        }
        if !ok {
            self.fail(OOM);
        }
        let d = f.drawn.union(r);
        f.drawn = r;
        self.pending = Pending::Float(f);
        self.mark(d);
    }

    fn commit_float(&mut self, f: Float) {
        // The selection follows the pixels.
        if let Some(m) = &f.sel {
            let r = f.xf.bounds(m.w, m.h).intersect(self.doc.rect());
            let mut new = Mask::new(self.doc.w, self.doc.h);
            if let (Some(nm), false) = (new.as_mut(), r.is_empty()) {
                let img = Surface::new(m.w, m.h).and_then(|mut s| {
                    for (d, &a) in s.px.iter_mut().zip(m.a.iter()) {
                        *d = (a as u32) * 0x0101_0101;
                    }
                    xform::render_float(&s, &f.xf, r)
                });
                if let Some(img) = img {
                    for y in r.y0..r.y1 {
                        let src = img.row(y - r.y0);
                        if let Some(dst) = nm.row_mut(y).get_mut(r.x0 as usize..r.x1 as usize) {
                            for (d, &s) in dst.iter_mut().zip(src.iter()) {
                                *d = (s >> 24) as u8;
                            }
                        }
                    }
                }
            }
            self.doc.sel = new.filter(|m| m.a.iter().any(|&v| v != 0)).map(Arc::new);
        }
        let r = self.doc.rect();
        if let Some(l) = self.doc.layer_mut() {
            l.compact(r);
        }
        self.push(f.name);
    }

    /// Mirror the floating selection (lifting the selection / layer first if needed).
    pub fn flip_selection(&mut self, horizontal: bool) {
        if !self.floating() && !self.begin_float(false, "Flip") {
            return;
        }
        if let Pending::Float(f) = &mut self.pending {
            if horizontal {
                f.xf.sx = -f.xf.sx;
            } else {
                f.xf.sy = -f.xf.sy;
            }
        }
        self.redraw_float();
    }

    /// Rotate the floating selection by `deg` degrees (lifting first if needed).
    pub fn rotate_selection(&mut self, deg: f32) {
        if !self.floating() && !self.begin_float(false, "Rotate") {
            return;
        }
        if let Pending::Float(f) = &mut self.pending {
            f.xf.rot += deg.to_radians();
        }
        self.redraw_float();
    }

    /// Scale the floating selection by (kx, ky) around its centre (lifting first if needed).
    pub fn scale_selection(&mut self, kx: f32, ky: f32) {
        if !(kx.is_finite() && ky.is_finite()) || (!self.floating() && !self.begin_float(false, "Scale")) {
            return;
        }
        if let Pending::Float(f) = &mut self.pending {
            f.xf.sx = (f.xf.sx * kx).clamp(-1000.0, 1000.0);
            f.xf.sy = (f.xf.sy * ky).clamp(-1000.0, 1000.0);
        }
        self.redraw_float();
    }

    // ----- clipboard -----

    /// Pixels to copy (straight alpha) and their canvas position: the floating image, else the
    /// selected part of the active layer, else the whole layer. `merged` copies all layers.
    pub fn copy(&mut self, merged: bool) -> Option<(Surface, i32, i32)> {
        if let Pending::Float(f) = &self.pending {
            let r = f.xf.bounds(f.src.w, f.src.h);
            return Some((f.src.try_clone()?, r.x0, r.y0));
        }
        let sel = self.doc.sel.clone();
        let r = match &sel {
            Some(m) => m.bounds()?,
            None => self.doc.rect(),
        };
        let mut s = if merged {
            let _ = self.take_dirty_keep();
            let mut s = self.comp.flatten(&self.doc, r)?;
            s.unpremultiply();
            s
        } else {
            self.doc.layer()?.read_rect(r)?
        };
        if let Some(m) = &sel {
            for y in 0..r.h() {
                let mrow = m.row(r.y0 + y);
                if let Some(ms) = mrow.get(r.x0 as usize..r.x1 as usize) {
                    for (p, &k) in s.row_mut(y).iter_mut().zip(ms.iter()) {
                        *p = erase_s(*p, 255 - k as u32);
                    }
                }
            }
        }
        Some((s, r.x0, r.y0))
    }

    /// Bring the compositor up to date without consuming the UI's dirty state.
    fn take_dirty_keep(&mut self) {
        self.comp.fit(&self.doc);
        if self.full_dirty {
            self.comp.invalidate_all();
        } else if !self.dirty.is_empty() {
            self.comp.invalidate(self.dirty);
        }
    }

    pub fn cut(&mut self) -> Option<(Surface, i32, i32)> {
        let out = self.copy(false)?;
        if self.floating() {
            self.delete();
        } else if self.doc.sel.is_some() {
            self.delete();
        } else {
            // No selection: cut the whole layer's content.
            if !self.can_paint() {
                return None;
            }
            let r = self.doc.rect();
            if let Some(l) = self.doc.layer_mut() {
                raster::clear_sel(l, r, None);
            }
            self.mark(r);
            self.push("Cut");
        }
        Some(out)
    }

    /// Paste a straight-alpha image as a new layer, floating so it can be placed and
    /// transformed. `at` = top-left position; `None` centres it on `center`.
    pub fn paste(&mut self, s: Surface, at: Option<(i32, i32)>, center: Pt) -> bool {
        self.commit_pending();
        // Like Paint: an image larger than the canvas grows the canvas.
        if s.w > self.doc.w || s.h > self.doc.h {
            match self.doc.canvas_size(s.w.max(self.doc.w), s.h.max(self.doc.h), 0) {
                Some(d) => self.set_doc(d),
                None => {
                    self.fail("The pasted image is too large.");
                    return false;
                }
            }
        }
        let name = self.doc.unique_name("Pasted");
        if !self.doc.add_layer(&name) {
            self.fail(OOM);
            self.revert();
            return false;
        }
        self.mark_all();
        let (x, y) = match at {
            Some(p) => p,
            None => {
                let c = clamp_pt(center);
                let x = (c.0 - s.w as f32 / 2.0).round() as i32;
                let y = (c.1 - s.h as f32 / 2.0).round() as i32;
                (x.clamp(0, (self.doc.w - s.w).max(0)), y.clamp(0, (self.doc.h - s.h).max(0)))
            }
        };
        let (Some(mut m), Some(base)) = (Mask::new(s.w, s.h), self.doc.layers.get(self.doc.active_index()).cloned()) else {
            self.fail(OOM);
            self.revert();
            return false;
        };
        m.a.fill(255);
        self.doc.sel = None;
        let f = Float { xf: FloatXf::identity_at(x as f32, y as f32, s.w, s.h), src: s, src_p: None, sel: Some(m), base, drag: FDrag::None, drawn: Rect::EMPTY, name: "Paste" };
        self.pending = Pending::Float(Box::new(f));
        if !matches!(self.tool, Tool::Move | Tool::SelRect | Tool::SelEllipse | Tool::Lasso | Tool::Wand) {
            self.prev_tool = Some(self.tool);
            self.tool = Tool::Move;
        }
        self.redraw_float();
        self.ui_dirty = true;
        true
    }

    // ----- text -----

    fn begin_text(&mut self, p: Pt) {
        if self.text_raster.is_none() {
            return;
        }
        let name = self.doc.unique_name("Text");
        if !self.doc.add_layer(&name) {
            return self.fail(OOM);
        }
        let Some(base) = self.doc.layers.get(self.doc.active_index()).cloned() else { return };
        self.mark_all();
        self.pending = Pending::Text(Box::new(TextEdit { x: p.0.floor() as i32, y: p.1.floor() as i32, text: String::new(), caret: 0, base, layout: None, drag: None, drawn: Rect::EMPTY }));
        self.redraw_text();
    }

    fn redraw_text(&mut self) {
        let Pending::Text(mut t) = std::mem::replace(&mut self.pending, Pending::None) else { return };
        let layout = match self.text_raster.as_mut() {
            Some(r) => r.layout(&t.text, t.caret, &self.opts),
            None => None,
        };
        let i = self.doc.active_index();
        let mut r = Rect::EMPTY;
        if let Some(slot) = self.doc.layers.get_mut(i) {
            *slot = t.base.clone();
            if let Some(l) = &layout {
                if l.w > 0 && l.h > 0 && !t.text.is_empty() {
                    r = raster::draw_cov(Arc::make_mut(slot), &t.base, None, &l.cov, l.w, l.h, t.x, t.y, self.fg, Mode::Over);
                }
            }
        }
        t.layout = layout;
        let d = t.drawn.union(r);
        t.drawn = r;
        self.pending = Pending::Text(t);
        self.mark(d);
        self.overlay_dirty = true;
    }

    /// Typed character while the text tool is editing ('\n' = new line, '\u{8}' = backspace).
    pub fn text_input(&mut self, ch: char) {
        let Pending::Text(t) = &mut self.pending else { return };
        match ch {
            '\u{8}' => {
                if t.caret > 0 {
                    t.caret -= 1;
                    remove_char(&mut t.text, t.caret);
                }
            }
            '\r' => return,
            c if c == '\n' || c == '\t' || !c.is_control() => {
                if t.text.len() < 20_000 {
                    let at = t.text.char_indices().nth(t.caret).map(|(i, _)| i).unwrap_or(t.text.len());
                    t.text.insert(at, c);
                    t.caret += 1;
                }
            }
            _ => return,
        }
        self.redraw_text();
    }

    /// Caret movement: -1 / +1 char, `home`/`end` of the text.
    pub fn text_caret(&mut self, delta: i32, home: bool, end: bool) {
        let Pending::Text(t) = &mut self.pending else { return };
        let n = t.text.chars().count();
        t.caret = if home {
            0
        } else if end {
            n
        } else {
            (t.caret as i64 + delta as i64).clamp(0, n as i64) as usize
        };
        self.redraw_text();
    }

    // ----- gradient -----

    fn redraw_gradient(&mut self) {
        let Pending::Gradient(a, b, right) = self.pending else { return };
        let Some(base) = self.restore_layer() else { return };
        let r = match &self.doc.sel {
            Some(m) => m.bounds().unwrap_or(Rect::EMPTY),
            None => self.doc.rect(),
        };
        let kind = match self.opts.grad_kind {
            1 => GradKind::FgTransparent,
            2 => GradKind::Erase,
            _ => GradKind::FgBg,
        };
        let (fg, bg) = if right { (self.bg, self.fg) } else { (self.fg, self.bg) };
        let (radial, lock) = (self.opts.grad_radial, base.lock_alpha);
        let sel = self.doc.sel.clone();
        if let Some(l) = self.doc.layer_mut() {
            raster::draw_gradient(l, &base, sel.as_deref(), r, a, b, radial, kind, fg, bg, lock);
        }
        self.mark(r);
    }

    // ----- commands -----

    pub fn undo(&mut self) {
        if self.busy() {
            // Undo during an operation cancels just that operation.
            return self.cancel();
        }
        if let Some(d) = self.hist.undo().cloned() {
            self.set_doc(d);
        }
    }

    pub fn redo(&mut self) {
        if self.busy() {
            return;
        }
        if let Some(d) = self.hist.redo().cloned() {
            self.set_doc(d);
        }
    }

    pub fn jump_history(&mut self, i: usize) {
        self.commit_pending();
        if let Some(d) = self.hist.jump(i).cloned() {
            self.set_doc(d);
        }
    }

    pub fn select_all(&mut self) {
        self.commit_pending();
        match fill::rect_mask(self.doc.w, self.doc.h, self.doc.rect()) {
            Some(m) => {
                self.doc.sel = Some(Arc::new(m));
                self.push("Select all");
            }
            None => self.fail(OOM),
        }
    }

    pub fn deselect(&mut self) {
        self.commit_pending();
        if self.doc.sel.is_some() {
            self.doc.sel = None;
            self.push("Deselect");
        }
    }

    pub fn invert_selection(&mut self) {
        self.commit_pending();
        self.doc.sel = fill::invert(self.doc.sel.as_deref(), self.doc.w, self.doc.h).map(Arc::new);
        self.push("Invert selection");
    }

    fn replace_doc(&mut self, new: Option<Document>, name: &str) -> bool {
        match new {
            Some(d) => {
                self.set_doc(d);
                self.mark_all();
                self.push(name);
                true
            }
            None => {
                self.fail("That size is not possible (too large, or not enough memory).");
                false
            }
        }
    }

    fn crop_to(&mut self, r: Rect, name: &str) -> bool {
        if r.is_empty() {
            return false;
        }
        if r == self.doc.rect() {
            self.overlay_dirty = true;
            return true;
        }
        let d = self.doc.crop(r);
        self.replace_doc(d, name)
    }

    pub fn crop_to_selection(&mut self) -> bool {
        self.commit_pending();
        let Some(r) = self.doc.sel.as_ref().and_then(|m| m.bounds()) else { return false };
        self.crop_to(r, "Crop to selection")
    }

    /// Autocrop: remove fully transparent borders.
    pub fn trim(&mut self) -> bool {
        self.commit_pending();
        let r = self.doc.content_bounds();
        self.crop_to(r, "Trim")
    }

    pub fn resize_image(&mut self, w: i32, h: i32, f: Filter) -> bool {
        self.commit_pending();
        if (w, h) == (self.doc.w, self.doc.h) {
            return true;
        }
        let d = self.doc.resize(w, h, f);
        self.replace_doc(d, "Resize image")
    }

    pub fn canvas_size(&mut self, w: i32, h: i32, anchor: u8) -> bool {
        self.commit_pending();
        if (w, h) == (self.doc.w, self.doc.h) {
            return true;
        }
        let d = self.doc.canvas_size(w, h, anchor);
        self.replace_doc(d, "Canvas size")
    }

    pub fn rotate_image(&mut self, turns: u32) -> bool {
        self.commit_pending();
        let d = self.doc.rotate(turns);
        self.replace_doc(d, if turns % 4 == 2 { "Rotate 180" } else { "Rotate 90" })
    }

    pub fn flip_image(&mut self, horizontal: bool) -> bool {
        self.commit_pending();
        let d = self.doc.flip(horizontal);
        self.replace_doc(d, if horizontal { "Flip horizontal" } else { "Flip vertical" })
    }

    // ----- layers -----

    fn layer_op(&mut self, name: &str, f: impl FnOnce(&mut Document) -> bool) -> bool {
        self.commit_pending();
        if f(&mut self.doc) {
            self.mark_all();
            self.push(name);
            true
        } else {
            false
        }
    }

    pub fn add_layer(&mut self) -> bool {
        let name = self.doc.unique_name("Layer");
        let ok = self.layer_op("Add layer", |d| d.add_layer(&name));
        if !ok {
            self.fail(OOM);
        }
        ok
    }

    pub fn duplicate_layer(&mut self) -> bool {
        self.layer_op("Duplicate layer", |d| d.duplicate_layer())
    }

    pub fn delete_layer(&mut self) -> bool {
        self.layer_op("Delete layer", |d| d.delete_layer())
    }

    pub fn merge_down(&mut self) -> bool {
        self.layer_op("Merge down", |d| d.merge_down())
    }

    pub fn flatten(&mut self) -> bool {
        self.layer_op("Flatten", |d| d.layers.len() > 1 && d.flatten())
    }

    pub fn move_layer(&mut self, from: usize, to: usize) -> bool {
        self.layer_op("Reorder layers", |d| d.move_layer(from, to))
    }

    pub fn select_layer(&mut self, i: usize) {
        if i >= self.doc.layers.len() || i == self.doc.active_index() {
            return;
        }
        self.commit_pending();
        // Which layer is active is part of the state (not an undo step of its own).
        self.doc.active = i;
        self.ui_dirty = true;
    }

    fn layer_prop(&mut self, i: usize, name: &str, f: impl FnOnce(&mut Layer)) {
        self.commit_pending();
        let Some(slot) = self.doc.layers.get_mut(i) else { return };
        f(Arc::make_mut(slot));
        self.mark_all();
        self.push(name);
    }

    pub fn toggle_visible(&mut self, i: usize) {
        self.layer_prop(i, "Layer visibility", |l| l.visible = !l.visible);
    }

    pub fn toggle_lock(&mut self, i: usize) {
        self.layer_prop(i, "Lock transparency", |l| l.lock_alpha = !l.lock_alpha);
    }

    /// Opacity 0..=100. `commit` = false while a slider is being dragged (the change then
    /// stays pending and becomes one undo step when the drag ends or anything else happens).
    pub fn set_layer_opacity(&mut self, i: usize, v: i32, commit: bool) {
        const NAME: &str = "Layer opacity";
        if !matches!(self.pending, Pending::Prop(_)) {
            self.commit_pending();
        }
        let Some(slot) = self.doc.layers.get_mut(i) else { return };
        Arc::make_mut(slot).opacity = v.clamp(0, 100) as u8;
        self.mark_all();
        if commit {
            self.pending = Pending::None;
            self.push(NAME);
        } else {
            self.pending = Pending::Prop(NAME);
        }
    }

    pub fn set_layer_blend(&mut self, i: usize, b: crate::px::Blend) {
        self.layer_prop(i, "Blend mode", |l| l.blend = b);
    }

    pub fn rename_layer(&mut self, i: usize, name: &str) {
        let name: String = name.chars().filter(|c| !c.is_control()).take(64).collect();
        if name.trim().is_empty() {
            return;
        }
        self.layer_prop(i, "Rename layer", |l| l.name = name);
    }

    // ----- adjustments -----

    /// Show `adj` applied to the selection / active layer without recording it yet.
    pub fn adjust_preview(&mut self, adj: &Adjust) -> bool {
        if !matches!(self.pending, Pending::None | Pending::Adjust) {
            self.commit_pending();
        }
        if !self.can_paint() {
            return false;
        }
        let Some(base) = self.restore_layer() else { return false };
        self.pending = Pending::Adjust;
        let sel = self.doc.sel.clone();
        let region = match &sel {
            Some(m) => m.bounds().unwrap_or(Rect::EMPTY),
            None if adj.spatial() => self.doc.rect(),
            None => base.bounds(),
        };
        if region.is_empty() {
            return true;
        }
        let done = (|| {
            let orig = base.read_rect(region)?;
            let mut s = orig.try_clone()?;
            if !adjust::apply(adj, &mut s) {
                return None;
            }
            if let Some(m) = &sel {
                for y in 0..region.h() {
                    let mrow = m.row(region.y0 + y);
                    let ms = mrow.get(region.x0 as usize..region.x1 as usize)?;
                    for ((d, &o), &k) in s.row_mut(y).iter_mut().zip(orig.row(y).iter()).zip(ms.iter()) {
                        *d = mix_s(o, *d, k as u32);
                    }
                }
            }
            let l = self.doc.layer_mut()?;
            if !l.write_rect(region.x0, region.y0, &s) {
                return None;
            }
            l.compact(region);
            Some(())
        })();
        if done.is_none() {
            self.fail(OOM);
        }
        self.mark(region);
        done.is_some()
    }

    pub fn adjust_commit(&mut self, name: &str) {
        if matches!(self.pending, Pending::Adjust) {
            self.pending = Pending::None;
            self.push(name);
        }
    }

    pub fn adjust_cancel(&mut self) {
        if matches!(self.pending, Pending::Adjust) {
            self.cancel();
        }
    }

    /// Apply an adjustment in one step.
    pub fn adjust(&mut self, adj: &Adjust) -> bool {
        if self.adjust_preview(adj) {
            self.adjust_commit(adj.name());
            true
        } else {
            self.adjust_cancel();
            false
        }
    }

    // ----- overlays -----

    /// What to draw on top of the canvas for the current state.
    pub fn overlays(&self) -> Vec<Ov> {
        let mut out = Vec::new();
        match &self.pending {
            Pending::Shape(s) if !s.building => {
                if s.kind == ShapeKind::Line {
                    out.push(Ov::Handles(vec![(s.a.0 + 0.5, s.a.1 + 0.5), (s.b.0 + 0.5, s.b.1 + 0.5)]));
                } else {
                    let (lo, hi) = norm(s.a, s.b);
                    let (a, b) = (lo, (hi.0 + 1.0, hi.1 + 1.0));
                    out.push(Ov::Rect(a, b));
                    out.push(Ov::Handles(box_handles(a, b)));
                }
            }
            Pending::Shape(s) => out.push(Ov::Handles(s.pts.first().map(|&p| vec![p]).unwrap_or_default())),
            Pending::Float(f) => {
                let q = f.xf.quad(f.src.w, f.src.h);
                out.push(Ov::Poly(q.to_vec(), true));
                let (hs, rot) = float_handles(f, self.handle_r);
                out.push(Ov::Line(hs[1], rot));
                let mut all = hs.to_vec();
                all.push(rot);
                out.push(Ov::Handles(all));
            }
            Pending::Text(t) => {
                let (w, h, lh) = t.layout.as_ref().map(|l| (l.w.max(40), l.h.max(l.line_h), l.line_h)).unwrap_or((40, 20, 20));
                out.push(Ov::Rect((t.x as f32 - 3.0, t.y as f32 - 3.0), ((t.x + w) as f32 + 3.0, (t.y + h) as f32 + 3.0)));
                let (cx, cy) = t.layout.as_ref().map(|l| (l.caret_x, l.caret_y)).unwrap_or((0, 0));
                out.push(Ov::Line(((t.x + cx) as f32, (t.y + cy) as f32), ((t.x + cx) as f32, (t.y + cy + lh) as f32)));
            }
            Pending::Gradient(a, b, _) => {
                out.push(Ov::Line(*a, *b));
                out.push(Ov::Handles(vec![*a, *b]));
            }
            Pending::Crop(a, b, _) => {
                let (lo, hi) = norm(*a, *b);
                let (a, b) = (lo, (hi.0 + 1.0, hi.1 + 1.0));
                out.push(Ov::Shade(a, b));
                out.push(Ov::Rect(a, b));
                out.push(Ov::Handles(box_handles(a, b)));
            }
            Pending::SelDrag(ellipse, a, b, _) => {
                let (lo, hi) = norm(*a, *b);
                let (a, b) = (lo, (hi.0 + 1.0, hi.1 + 1.0));
                out.push(if *ellipse { Ov::Ellipse(a, b) } else { Ov::Rect(a, b) });
            }
            Pending::Lasso(pts, _) => out.push(Ov::Poly(pts.clone(), false)),
            _ => {}
        }
        out
    }

    /// Size of the thing being dragged / selected, for the status bar.
    pub fn selection_size(&self) -> Option<(i32, i32)> {
        match &self.pending {
            Pending::SelDrag(_, a, b, _) | Pending::Crop(a, b, _) => Some(((a.0 - b.0).abs() as i32 + 1, (a.1 - b.1).abs() as i32 + 1)),
            Pending::Shape(s) if !s.building => Some(((s.a.0 - s.b.0).abs() as i32 + 1, (s.a.1 - s.b.1).abs() as i32 + 1)),
            Pending::Float(f) => Some((((f.src.w as f32 * f.xf.sx).abs().round()) as i32, ((f.src.h as f32 * f.xf.sy).abs().round()) as i32)),
            _ => self.doc.sel.as_ref().and_then(|m| m.bounds()).map(|r| (r.w(), r.h())),
        }
    }
}

fn sel_mode(m: Mods) -> SelMode {
    match (m.shift, m.alt) {
        (true, true) => SelMode::Intersect,
        (true, false) => SelMode::Add,
        (false, true) => SelMode::Subtract,
        _ => SelMode::Replace,
    }
}

/// Pen pressure scales the brush between 25 % and 100 % of its size; a mouse sends 1.0.
fn pressure_radius(r: f32, pressure: f32) -> f32 {
    let p = if pressure.is_finite() { pressure.clamp(0.0, 1.0) } else { 1.0 };
    (r * (0.25 + 0.75 * p)).max(0.5)
}

fn remove_char(s: &mut String, char_index: usize) {
    if let Some((i, _)) = s.char_indices().nth(char_index) {
        s.remove(i);
    }
}

/// Move the edges of the a-b box selected by the handle (hx, hy in {0, 0.5, 1}) to `p`.
fn drag_box(a: &mut Pt, b: &mut Pt, hx: f32, hy: f32, p: Pt) {
    if hx == 0.0 {
        a.0 = p.0;
    } else if hx == 1.0 {
        b.0 = p.0;
    }
    if hy == 0.0 {
        a.1 = p.1;
    } else if hy == 1.0 {
        b.1 = p.1;
    }
}

/// Re-derive a closed polygon's points from its original points and the current box.
fn fit_polygon(s: &mut Shape) {
    if s.kind != ShapeKind::Polygon || s.building {
        return;
    }
    let ((ox0, oy0), (ox1, oy1)) = s.orig_box;
    let (w, h) = ((ox1 - ox0).max(1e-3), (oy1 - oy0).max(1e-3));
    s.pts = s.orig.iter().map(|&(x, y)| (s.a.0 + (x - ox0) / w * (s.b.0 - s.a.0), s.a.1 + (y - oy0) / h * (s.b.1 - s.a.1))).collect();
}

const FLOAT_HANDLES: [(i32, i32); 8] = [(-1, -1), (0, -1), (1, -1), (1, 0), (1, 1), (0, 1), (-1, 1), (-1, 0)];

/// The eight scale handles and the rotation handle of a floating image, in canvas space.
fn float_handles(f: &Float, hr: f32) -> ([Pt; 8], Pt) {
    let (hw, hh) = (f.src.w as f32 / 2.0, f.src.h as f32 / 2.0);
    let mut hs = [(0.0, 0.0); 8];
    for (h, &(hx, hy)) in hs.iter_mut().zip(FLOAT_HANDLES.iter()) {
        *h = f.xf.to_canvas(hx as f32 * hw, hy as f32 * hh);
    }
    // Rotation handle: beyond the middle of the top edge, away from the centre.
    let top = hs[1];
    let (dx, dy) = (top.0 - f.xf.cx, top.1 - f.xf.cy);
    let len = (dx * dx + dy * dy).sqrt();
    let (nx, ny) = if len > 1e-3 { (dx / len, dy / len) } else { (0.0, -1.0) };
    (hs, (top.0 + nx * hr * 4.0, top.1 + ny * hr * 4.0))
}

fn float_hit(f: &Float, p: Pt, hr: f32, _m: Mods) -> Option<FDrag> {
    let (hs, rot) = float_handles(f, hr);
    if dist(rot, p) <= hr * 1.3 {
        return Some(FDrag::Rotate(f.xf, (p.1 - f.xf.cy).atan2(p.0 - f.xf.cx)));
    }
    let (hw, hh) = (f.src.w as f32 / 2.0, f.src.h as f32 / 2.0);
    for (h, &(hx, hy)) in hs.iter().zip(FLOAT_HANDLES.iter()) {
        if dist(*h, p) <= hr {
            let anchor = f.xf.to_canvas(-(hx as f32) * hw, -(hy as f32) * hh);
            return Some(FDrag::Scale(hx, hy, f.xf, anchor));
        }
    }
    // Inside the (rotated) box?
    let (u, v) = f.xf.to_frame(p);
    if u.abs() <= hw * f.xf.sx.abs() + hr * 0.5 && v.abs() <= hh * f.xf.sy.abs() + hr * 0.5 {
        return Some(FDrag::Move(p, f.xf));
    }
    None
}

/// Apply the current drag to the float's transform. Returns true if it changed.
fn float_drag(f: &mut Float, p: Pt, m: Mods) -> bool {
    let old = f.xf;
    match f.drag {
        FDrag::None => return false,
        FDrag::Move(start, xf0) => {
            f.xf.cx = xf0.cx + (p.0 - start.0).round();
            f.xf.cy = xf0.cy + (p.1 - start.1).round();
        }
        FDrag::Scale(hx, hy, xf0, anchor) => {
            let (w, h) = (f.src.w.max(1) as f32, f.src.h.max(1) as f32);
            let (s, c) = xf0.rot.sin_cos();
            let (dx, dy) = (p.0 - anchor.0, p.1 - anchor.1);
            let (u, v) = (dx * c + dy * s, -dx * s + dy * c);
            let fix = |val: f32, size: f32| if val.abs() * size < 1.0 { (1.0 / size).copysign(if val == 0.0 { 1.0 } else { val }) } else { val };
            let mut sx = if hx != 0 { fix(u * hx as f32 / w, w) } else { xf0.sx };
            let mut sy = if hy != 0 { fix(v * hy as f32 / h, h) } else { xf0.sy };
            if m.shift && hx != 0 && hy != 0 {
                // Keep the aspect ratio.
                let k = (sx / xf0.sx).abs().max((sy / xf0.sy).abs());
                sx = (xf0.sx.abs() * k).copysign(sx);
                sy = (xf0.sy.abs() * k).copysign(sy);
            }
            let (ox, oy) = (hx as f32 * w / 2.0 * sx, hy as f32 * h / 2.0 * sy);
            f.xf = FloatXf { cx: anchor.0 + ox * c - oy * s, cy: anchor.1 + ox * s + oy * c, sx, sy, rot: xf0.rot };
        }
        FDrag::Rotate(xf0, a0) => {
            let mut rot = xf0.rot + (p.1 - xf0.cy).atan2(p.0 - xf0.cx) - a0;
            if m.shift {
                let step = 15f32.to_radians();
                rot = (rot / step).round() * step;
            }
            f.xf.rot = rot;
        }
    }
    f.xf != old
}
