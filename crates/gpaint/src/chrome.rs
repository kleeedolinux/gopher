//! Everything around the canvas: options bar, toolbar, layers and history panels, palette,
//! status bar, and the overlays drawn on top of the canvas. Geometry lives in small `*_rect`
//! helpers shared by painting and hit testing so the two cannot disagree.

use crate::app::{App, Cap, Hit, Lay, ID_FLIPSELH, ID_FLIPSELV, ID_LADD, ID_LDEL, ID_LDOWN, ID_LDUP, ID_LMERGE, ID_LUP, ID_ROTSEL};
use crate::editor::{Ov, Tool, TOOLS};
use crate::px::{BLENDS, BLEND_NAMES};
use crate::raster::{self, Mode, ShapeKind, ShapeStyle};
use crate::script::{get_option, set_option};
use crate::tiles::{Layer, Surface};
use crate::ui::{self, frame, inset, rh, rw, Kind, Widget};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::SetCapture;
use gcore::{pt_in, rect, rgb};

const LAYER_BTNS: [(&str, &str, u32); 6] =
    [("\u{E710}", "New layer (Ctrl+Shift+N)", ID_LADD), ("\u{E8C8}", "Duplicate layer (Ctrl+J)", ID_LDUP), ("\u{E74D}", "Delete layer", ID_LDEL), ("\u{E74A}", "Move layer up", ID_LUP), ("\u{E74B}", "Move layer down", ID_LDOWN), ("\u{E81E}", "Merge down (Ctrl+E)", ID_LMERGE)];

/// Segoe MDL2 glyph for tools that have a good one; the rest are drawn by `tool_icon`.
fn tool_glyph(t: Tool) -> Option<&'static str> {
    Some(match t {
        Tool::Move => "\u{E759}",
        Tool::Crop => "\u{E7A8}",
        Tool::Pencil => "\u{E70F}",
        Tool::Brush => "\u{EE56}",
        Tool::Eraser => "\u{E75C}",
        Tool::Fill => "\u{EB42}",
        Tool::Picker => "\u{EF3C}",
        Tool::Gradient => "\u{E746}",
        Tool::Text => "\u{E8D2}",
        _ => return None,
    })
}

/// Anti-aliased vector icon (coverage in the alpha byte) drawn with gpaint's own rasterizer.
fn tool_icon(t: Tool, size: i32) -> Option<Surface> {
    let mut l = Layer::new(size, size, "")?;
    let base = l.clone();
    let k = size as f32 / 20.0;
    let st = |w: f32| ShapeStyle { width: (w * k).max(1.0), outline: Some(0xFFFF_FFFF), fill: None, aa: true, radius: 4.0 * k, mode: Mode::Over };
    let p = |x: f32, y: f32| (x * k, y * k);
    // Each call draws onto what is already there (base = current content).
    let line = |l: &mut Layer, a: (f32, f32), b: (f32, f32), w: f32| {
        let cur = l.clone();
        raster::draw_line(l, &cur, None, p(a.0, a.1), p(b.0, b.1), &st(w));
    };
    match t {
        Tool::SelRect => {
            // Dashed rectangle.
            for i in 0..4 {
                let (x0, x1) = (3.0 + i as f32 * 3.8, 5.2 + i as f32 * 3.8);
                line(&mut l, (x0, 4.5), (x1, 4.5), 1.3);
                line(&mut l, (x0, 15.5), (x1, 15.5), 1.3);
            }
            for i in 0..3 {
                let (y0, y1) = (7.0 + i as f32 * 3.0, 9.0 + i as f32 * 3.0);
                line(&mut l, (3.0, y0), (3.0, y1), 1.3);
                line(&mut l, (16.6, y0), (16.6, y1), 1.3);
            }
        }
        Tool::SelEllipse => {
            for i in 0..10 {
                let a0 = i as f32 / 10.0 * std::f32::consts::TAU;
                let a1 = a0 + 0.36;
                line(&mut l, (10.0 + 7.3 * a0.cos(), 10.0 + 6.0 * a0.sin()), (10.0 + 7.3 * a1.cos(), 10.0 + 6.0 * a1.sin()), 1.3);
            }
        }
        Tool::Lasso => {
            let pts: Vec<(f32, f32)> = [(6.5, 13.0), (3.5, 10.0), (4.5, 6.0), (9.0, 4.0), (14.5, 4.5), (17.0, 8.0), (15.0, 11.5), (10.0, 12.5), (7.0, 13.5), (6.0, 15.5), (7.5, 17.5)].iter().map(|&(x, y)| p(x, y)).collect();
            raster::draw_polygon(&mut l, &base, None, &pts, false, &st(1.4));
        }
        Tool::Wand => {
            line(&mut l, (4.0, 16.5), (11.5, 9.0), 2.2);
            line(&mut l, (14.5, 2.5), (14.5, 8.5), 1.1);
            line(&mut l, (11.5, 5.5), (17.5, 5.5), 1.1);
            line(&mut l, (12.6, 3.6), (16.4, 7.4), 1.0);
            line(&mut l, (16.4, 3.6), (12.6, 7.4), 1.0);
        }
        Tool::Line => line(&mut l, (4.0, 16.0), (16.0, 4.0), 1.6),
        Tool::Rect => {
            raster::draw_box_shape(&mut l, &base, None, ShapeKind::Rect, 3.0 * k, 5.0 * k, 17.0 * k, 15.0 * k, &st(1.4));
        }
        Tool::RoundRect => {
            raster::draw_box_shape(&mut l, &base, None, ShapeKind::RoundRect, 3.0 * k, 5.0 * k, 17.0 * k, 15.0 * k, &st(1.4));
        }
        Tool::Ellipse => {
            raster::draw_box_shape(&mut l, &base, None, ShapeKind::Ellipse, 2.5 * k, 4.5 * k, 17.5 * k, 15.5 * k, &st(1.4));
        }
        Tool::Polygon => {
            let pts: Vec<(f32, f32)> = [(10.0, 3.0), (17.0, 8.5), (14.0, 17.0), (6.0, 17.0), (3.0, 8.5)].iter().map(|&(x, y)| p(x, y)).collect();
            raster::draw_polygon(&mut l, &base, None, &pts, true, &st(1.4));
        }
        _ => return None,
    }
    l.to_surface()
}

impl App {
    // ----- geometry -----

    fn tool_rect(&self, lay: &Lay, i: usize) -> RECT {
        let b = self.s(34);
        let x = lay.tools.left + self.s(4) + (i as i32 % 2) * b;
        let y = lay.tools.top + self.s(6) + (i as i32 / 2) * b;
        rect(x, y, x + b, y + b)
    }

    fn swatch_rects(&self, lay: &Lay) -> (RECT, RECT, RECT, RECT) {
        let y = self.tool_rect(lay, TOOLS.len() - 1).bottom + self.s(14);
        let x = lay.tools.left + self.s(12);
        let q = self.s(30);
        let fg = rect(x, y, x + q, y + q);
        let bg = rect(x + self.s(18), y + self.s(18), x + self.s(18) + q, y + self.s(18) + q);
        let swap = rect(x + q + self.s(2), y - self.s(2), x + q + self.s(22), y + self.s(16));
        let reset = rect(x - self.s(4), y + q + self.s(2), x + self.s(14), y + q + self.s(20));
        (fg, bg, swap, reset)
    }

    fn palette_rect(&self, lay: &Lay, i: usize) -> RECT {
        let q = self.s(18);
        let x = lay.palette.left + self.s(10) + (i as i32 % 14) * (q + self.s(2));
        let y = lay.palette.top + self.s(5) + (i as i32 / 14) * (q + self.s(2));
        rect(x, y, x + q, y + q)
    }

    fn recent_rect(&self, lay: &Lay, i: usize) -> RECT {
        let q = self.s(18);
        let x0 = self.palette_rect(lay, 13).right + self.s(16);
        let x = x0 + (i as i32 % 7) * (q + self.s(2));
        let y = lay.palette.top + self.s(5) + (i as i32 / 7) * (q + self.s(2));
        rect(x, y, x + q, y + q)
    }

    fn edit_colors_rect(&self, lay: &Lay) -> RECT {
        let x = self.recent_rect(lay, 6).right + self.s(14);
        rect(x, lay.palette.top + self.s(9), x + self.s(96), lay.palette.bottom - self.s(9))
    }

    fn layer_list_rect(&self, lay: &Lay) -> RECT {
        rect(lay.layers.left, lay.layers.top + self.s(28), lay.layers.right, lay.layers.bottom - self.s(72))
    }

    /// Row rect of layer `i` (the top layer is the first row).
    fn layer_row_rect(&self, lay: &Lay, i: usize) -> RECT {
        let list = self.layer_list_rect(lay);
        let n = self.ed.doc.layers.len();
        let row = (n.saturating_sub(1 + i)) as i32;
        let h = self.s(44);
        let y = list.top + row * h - self.layer_scroll;
        rect(list.left, y, list.right, y + h)
    }

    fn layer_opacity_widget(&self, lay: &Lay) -> Widget {
        let v = self.ed.doc.layer().map(|l| l.opacity as i32).unwrap_or(100);
        let mut w = Widget::slider("", "Opacity", v, 0, 100, " %");
        let y = lay.layers.bottom - self.s(66);
        w.r = rect(lay.layers.left + self.s(8), y, lay.layers.left + self.s(8) + self.s(118), y + self.s(26));
        w
    }

    fn layer_blend_widget(&self, lay: &Lay) -> Widget {
        let v = self.ed.doc.layer().map(|l| l.blend.index() as i32).unwrap_or(0);
        let o = self.layer_opacity_widget(lay).r;
        Widget { key: "", label: String::new(), kind: Kind::Choice(BLEND_NAMES.iter().map(|s| s.to_string()).collect()), val: v, r: rect(o.right + self.s(6), o.top, lay.layers.right - self.s(8), o.bottom) }
    }

    fn layer_btn_rect(&self, lay: &Lay, k: usize) -> RECT {
        let b = self.s(30);
        let y = lay.layers.bottom - self.s(34);
        let x = lay.layers.left + self.s(8) + k as i32 * (b + self.s(4));
        rect(x, y, x + b, y + b - self.s(2))
    }

    fn hist_list_rect(&self, lay: &Lay) -> RECT {
        rect(lay.hist.left, lay.hist.top + self.s(28), lay.hist.right, lay.hist.bottom)
    }

    fn hist_scroll_clamped(&self, lay: &Lay) -> i32 {
        let list = self.hist_list_rect(lay);
        let h = self.s(22);
        let total = self.ed.hist.states.len() as i32 * h;
        let max = (total - rh(&list)).max(0);
        if self.hist_follow {
            // Keep the current state in view.
            let cur = self.ed.hist.cur as i32 * h;
            (cur + h - rh(&list)).clamp(0, max)
        } else {
            self.hist_scroll.clamp(0, max)
        }
    }

    fn hist_row_rect(&self, lay: &Lay, i: usize) -> RECT {
        let list = self.hist_list_rect(lay);
        let h = self.s(22);
        let y = list.top + i as i32 * h - self.hist_scroll_clamped(lay);
        rect(list.left, y, list.right, y + h)
    }

    /// Insertion slot (0..=n, in layer-index terms) for a layer dragged to client y.
    pub fn layer_drop_index(&self, lay: &Lay, y: i32) -> usize {
        let list = self.layer_list_rect(lay);
        let n = self.ed.doc.layers.len() as i32;
        let h = self.s(44).max(1);
        let row = ((y - list.top + self.layer_scroll + h / 2) / h).clamp(0, n);
        (n - row) as usize
    }

    // ----- hit testing -----

    pub fn hit(&self, lay: &Lay, x: i32, y: i32) -> Hit {
        if pt_in(&lay.canvas, x, y) {
            return Hit::Canvas;
        }
        if pt_in(&lay.opts, x, y) {
            return self.opts.iter().position(|w| w.kind != Kind::Label && pt_in(&w.r, x, y)).map(Hit::Opt).unwrap_or(Hit::None);
        }
        if pt_in(&lay.tools, x, y) {
            if let Some(i) = (0..TOOLS.len()).find(|&i| pt_in(&self.tool_rect(lay, i), x, y)) {
                return Hit::Tool(i);
            }
            let (fg, bg, swap, reset) = self.swatch_rects(lay);
            return if pt_in(&fg, x, y) {
                Hit::Fg
            } else if pt_in(&bg, x, y) {
                Hit::Bg
            } else if pt_in(&swap, x, y) {
                Hit::Swap
            } else if pt_in(&reset, x, y) {
                Hit::Reset
            } else {
                Hit::None
            };
        }
        if pt_in(&lay.palette, x, y) {
            if let Some(i) = (0..self.palette.len()).find(|&i| pt_in(&self.palette_rect(lay, i), x, y)) {
                return Hit::Palette(i);
            }
            if let Some(i) = (0..self.recent.len()).find(|&i| pt_in(&self.recent_rect(lay, i), x, y)) {
                return Hit::Recent(i);
            }
            if pt_in(&self.edit_colors_rect(lay), x, y) {
                return Hit::EditColors;
            }
            return Hit::None;
        }
        if pt_in(&lay.layers, x, y) {
            if pt_in(&self.layer_list_rect(lay), x, y) {
                for i in 0..self.ed.doc.layers.len() {
                    let r = self.layer_row_rect(lay, i);
                    if pt_in(&r, x, y) {
                        return if x < r.left + self.s(30) {
                            Hit::LayerEye(i)
                        } else if x >= r.right - self.s(28) {
                            Hit::LayerLock(i)
                        } else {
                            Hit::LayerRow(i)
                        };
                    }
                }
                return Hit::None;
            }
            if pt_in(&self.layer_opacity_widget(lay).r, x, y) {
                return Hit::LayerOpacity;
            }
            if pt_in(&self.layer_blend_widget(lay).r, x, y) {
                return Hit::LayerBlend;
            }
            return (0..LAYER_BTNS.len()).find(|&k| pt_in(&self.layer_btn_rect(lay, k), x, y)).map(Hit::LayerBtn).unwrap_or(Hit::None);
        }
        if pt_in(&self.hist_list_rect(lay), x, y) {
            return (0..self.ed.hist.states.len()).find(|&i| pt_in(&self.hist_row_rect(lay, i), x, y)).map(Hit::Hist).unwrap_or(Hit::None);
        }
        Hit::None
    }

    pub fn inval_hit(&self, lay: &Lay, h: Hit) {
        match h {
            Hit::None | Hit::Canvas => {}
            Hit::Tool(_) | Hit::Fg | Hit::Bg | Hit::Swap | Hit::Reset => self.inval(&lay.tools),
            Hit::Opt(_) => self.inval(&lay.opts),
            Hit::Palette(_) | Hit::Recent(_) | Hit::EditColors => self.inval(&lay.palette),
            Hit::Hist(_) => self.inval(&lay.hist),
            _ => self.inval(&lay.layers),
        }
    }

    pub fn tip_text(&self) -> String {
        match self.hot {
            Hit::Tool(i) => TOOLS.get(i).map(|t| format!("{} ({})", t.1, t.2)).unwrap_or_default(),
            Hit::Fg => "Foreground color (left button paints with it) - click to change".into(),
            Hit::Bg => "Background color (right button paints with it) - click to change".into(),
            Hit::Swap => "Swap colors (X)".into(),
            Hit::Reset => "Black and white (D)".into(),
            Hit::Palette(_) | Hit::Recent(_) => "Left click: foreground color, right click: background color".into(),
            Hit::EditColors => "Open the color dialog (right click: background color)".into(),
            Hit::LayerEye(_) => "Show / hide layer".into(),
            Hit::LayerLock(_) => "Lock transparency: painting only recolors existing pixels".into(),
            Hit::LayerRow(_) => "Click to select, drag to reorder, double-click to rename".into(),
            Hit::LayerBtn(k) => LAYER_BTNS.get(k).map(|b| b.1.to_string()).unwrap_or_default(),
            Hit::LayerOpacity => "Layer opacity".into(),
            Hit::LayerBlend => "Blend mode".into(),
            Hit::Hist(_) => "Click to go back (or forward) to this step".into(),
            _ => String::new(),
        }
    }

    // ----- options bar -----

    pub fn build_opts(&mut self) {
        let o = self.ed.opts.clone();
        let t = self.ed.tool;
        if t == Tool::Text && self.fonts.is_empty() {
            self.fonts = crate::textr::font_families();
        }
        let size = |k: &'static str, v: i32, max: i32| Widget::slider(k, "Size", v, 1, max, " px");
        let pct = |k: &'static str, label: &str, v: i32, min: i32| Widget::slider(k, label, v, min, 100, " %");
        let mut ws: Vec<Widget> = match t {
            Tool::Pencil => vec![size("pencil_size", o.pencil_size, 64), Widget::label("Hard-edged pixels. Right button draws with the background color.")],
            Tool::Brush => vec![size("brush_size", o.brush_size, 500), pct("brush_hard", "Hardness", o.brush_hard, 0), pct("brush_opacity", "Opacity", o.brush_opacity, 1)],
            Tool::Eraser => vec![size("eraser_size", o.eraser_size, 500), pct("eraser_hard", "Hardness", o.eraser_hard, 0), pct("eraser_opacity", "Strength", o.eraser_opacity, 1), Widget::label("Erases to transparency.")],
            Tool::Fill => vec![pct("fill_tol", "Tolerance", o.fill_tol, 0), Widget::check("fill_contig", "Connected area only", o.fill_contig), Widget::check("sample_all", "Look at all layers", o.sample_all), Widget::check("fill_erase", "Fill with transparency", o.fill_erase)],
            Tool::Picker => vec![Widget::label("Click to pick the foreground color, right-click for the background color. Alt+click works from any paint tool.")],
            Tool::Line => vec![Widget::slider("shape_width", "Width", o.shape_width, 1, 100, " px"), Widget::check("shape_aa", "Smooth edges", o.shape_aa), Widget::label("Shift: 45\u{b0} steps. Drag the ends to adjust, Enter to apply.")],
            Tool::Rect | Tool::Ellipse | Tool::Polygon | Tool::RoundRect => {
                let mut v = vec![Widget::slider("shape_width", "Outline", o.shape_width, 1, 100, " px"), Widget::choice("shape_mode", "", &["Outline", "Filled", "Outline + fill"], o.shape_mode)];
                if t == Tool::RoundRect {
                    v.push(Widget::slider("round_radius", "Radius", o.round_radius, 0, 200, " px"));
                }
                v.push(Widget::check("shape_aa", "Smooth edges", o.shape_aa));
                v.push(Widget::label(if t == Tool::Polygon { "Click corners (double-click to close) or drag freehand." } else { "Shift: square / circle. Enter applies." }));
                v
            }
            Tool::Text => {
                let cur = self.fonts.iter().position(|f| f.eq_ignore_ascii_case(&o.font)).unwrap_or(0) as i32;
                let mut font = Widget { key: "font", label: String::new(), kind: Kind::Choice(self.fonts.clone()), val: cur, r: RECT::default() };
                if self.fonts.is_empty() {
                    font.kind = Kind::Choice(vec![o.font.clone()]);
                }
                let mut b = Widget::button("bold", "B");
                b.kind = Kind::Toggle;
                b.val = o.bold as i32;
                let mut i = Widget::button("italic", "I");
                i.kind = Kind::Toggle;
                i.val = o.italic as i32;
                vec![font, Widget::slider("font_size", "Size", o.font_size, 6, 400, " px"), b, i, Widget::label("Click, type. Ctrl+Enter or a click elsewhere finishes; Esc cancels.")]
            }
            Tool::SelRect | Tool::SelEllipse | Tool::Lasso => vec![Widget::label("Drag to select. Shift adds, Alt subtracts. Drag inside the selection to move it (Ctrl: copy). Del makes it transparent.")],
            Tool::Wand => vec![pct("wand_tol", "Tolerance", o.wand_tol, 0), Widget::check("wand_contig", "Connected area only", o.wand_contig), Widget::check("sample_all", "Look at all layers", o.sample_all), Widget::label("Shift adds, Alt subtracts. Del removes the background.")],
            Tool::Move => vec![Widget::button("flip_h", "Flip horizontal"), Widget::button("flip_v", "Flip vertical"), Widget::button("rot90", "Rotate 90\u{b0}"), Widget::label("Drag to move, handles scale (Shift keeps the shape), top handle rotates. Enter applies.")],
            Tool::Crop => vec![Widget::label("Drag a rectangle, adjust its handles, then press Enter (or double-click inside) to crop. Esc cancels.")],
            Tool::Gradient => vec![Widget::choice("grad_radial", "", &["Linear", "Radial"], o.grad_radial as i32), Widget::choice("grad_kind", "", &["Foreground to background", "Foreground to transparent", "Fade out (erase)"], o.grad_kind), Widget::label("Drag from start to end. Shift: 45\u{b0} steps.")],
        };
        // Lay out left to right.
        let lay = self.lay();
        let h = self.s(26);
        let y = (lay.opts.top + lay.opts.bottom - h) / 2;
        let mut x = self.s(10);
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            for w in ws.iter_mut() {
                let mut ww = w.width(dc, self.font, self.dpi);
                if w.key == "font" {
                    ww = ww.min(self.s(220));
                }
                w.r = rect(x, y, x + ww, y + h);
                x += ww + self.s(if matches!(w.kind, Kind::Toggle) { 4 } else { 10 });
            }
            ReleaseDC(Some(self.hwnd), dc);
        }
        self.opts = ws;
        self.opts_tool = Some(t);
        self.inval(&lay.opts);
    }

    fn set_opt(&mut self, key: &str, v: i32) {
        if set_option(&mut self.ed, key, &v.to_string()) {
            if let Some(w) = self.opts.iter_mut().find(|w| w.key == key) {
                w.val = get_option(&self.ed, key);
            }
            self.inval(&self.lay().opts);
            self.move_cursor_ring();
        }
    }

    fn move_cursor_ring(&mut self) {
        // The brush outline depends on the size option.
        if rw(&self.cursor_r) > 0 {
            let r = std::mem::take(&mut self.cursor_r);
            self.inval(&ui::inset(&r, -self.s(300)));
        }
    }

    pub fn drag_opt(&mut self, i: usize, x: i32) {
        let Some(w) = self.opts.get(i) else { return };
        if let Kind::Slider { .. } = w.kind {
            let (key, v) = (w.key, w.slider_at(x));
            self.set_opt(key, v);
        }
    }

    pub fn nudge_opt(&mut self, i: usize, d: i32) {
        let Some(w) = self.opts.get(i) else { return };
        if let Kind::Slider { .. } = w.kind {
            let (key, v) = (w.key, w.val + d);
            self.set_opt(key, v);
        }
    }

    unsafe fn click_opt(&mut self, i: usize, x: i32) {
        let Some(w) = self.opts.get(i).cloned() else { return };
        match &w.kind {
            Kind::Slider { .. } => {
                SetCapture(self.hwnd);
                self.cap = Cap::Opt(i);
                self.drag_opt(i, x);
            }
            Kind::Check | Kind::Toggle => self.set_opt(w.key, (w.val == 0) as i32),
            Kind::Choice(opts) => {
                if let Some(k) = ui::popup_choice(self.hwnd, &w.r, opts, w.val) {
                    if w.key == "font" {
                        if let Some(name) = opts.get(k as usize) {
                            set_option(&mut self.ed, "font", name);
                        }
                        self.build_opts();
                    } else {
                        self.set_opt(w.key, k);
                    }
                }
            }
            Kind::Button => match w.key {
                "flip_h" => self.command(ID_FLIPSELH),
                "flip_v" => self.command(ID_FLIPSELV),
                "rot90" => self.command(ID_ROTSEL),
                _ => {}
            },
            Kind::Label => {}
        }
    }

    pub fn drag_layer_opacity(&mut self, x: i32, commit: bool) {
        let lay = self.lay();
        let w = self.layer_opacity_widget(&lay);
        let i = self.ed.doc.active_index();
        self.ed.set_layer_opacity(i, w.slider_at(x), commit);
        self.inval(&lay.layers);
    }

    // ----- clicks outside the canvas -----

    pub unsafe fn click(&mut self, lay: &Lay, hit: Hit, x: i32, _y: i32, right: bool, dbl: bool) {
        match hit {
            Hit::Tool(i) => {
                if let Some(t) = TOOLS.get(i) {
                    self.ed.set_tool(t.0);
                }
            }
            Hit::Fg => self.pick_color(false),
            Hit::Bg => self.pick_color(true),
            Hit::Swap => self.ed.swap_colors(),
            Hit::Reset => self.ed.reset_colors(),
            Hit::Opt(i) if !right => self.click_opt(i, x),
            Hit::Palette(i) => {
                if let Some(&c) = self.palette.get(i) {
                    self.set_color(c, right);
                }
            }
            Hit::Recent(i) => {
                if let Some(&c) = self.recent.get(i) {
                    self.set_color(c, right);
                }
            }
            Hit::EditColors => self.pick_color(right),
            Hit::LayerRow(i) if !right => {
                self.ed.select_layer(i);
                if dbl {
                    self.command(crate::app::ID_LRENAME);
                } else {
                    SetCapture(self.hwnd);
                    self.cap = Cap::LayerDrag(i, _y, false);
                }
            }
            Hit::LayerEye(i) => self.ed.toggle_visible(i),
            Hit::LayerLock(i) => self.ed.toggle_lock(i),
            Hit::LayerBtn(k) => {
                if let Some(b) = LAYER_BTNS.get(k) {
                    self.command(b.2);
                }
            }
            Hit::LayerOpacity if !right => {
                SetCapture(self.hwnd);
                self.cap = Cap::LayerOpacity;
                self.drag_layer_opacity(x, false);
            }
            Hit::LayerBlend => {
                let w = self.layer_blend_widget(lay);
                if let Kind::Choice(opts) = &w.kind {
                    if let Some(k) = ui::popup_choice(self.hwnd, &w.r, opts, w.val) {
                        let i = self.ed.doc.active_index();
                        self.ed.set_layer_blend(i, BLENDS[(k as usize).min(BLENDS.len() - 1)]);
                    }
                }
            }
            Hit::Hist(i) => {
                self.ed.jump_history(i);
                self.inval(&lay.hist);
            }
            _ => {}
        }
        self.ed.ui_dirty = true;
    }

    // ----- painting -----

    pub unsafe fn paint_opts(&self, dc: HDC, lay: &Lay) {
        gcore::fill(dc, &lay.opts, self.th.panel);
        gcore::fill(dc, &rect(lay.opts.left, lay.opts.bottom - 1, lay.opts.right, lay.opts.bottom), self.th.line);
        for (i, w) in self.opts.iter().enumerate() {
            if w.r.right > lay.opts.right {
                break;
            }
            let hot = self.hot == Hit::Opt(i) || self.cap == Cap::Opt(i);
            if w.kind == Kind::Toggle {
                // Bold / italic toggles use matching font styles.
                let mut ww = w.clone();
                ww.label = String::new();
                ww.draw(dc, self.font, &self.th, hot, self.dpi);
                let f = gcore::font(self.s(15), if w.key == "bold" { 800 } else { 400 }, if w.key == "italic" { "Times New Roman" } else { gcore::UI_FACE });
                ui::text(dc, f, &w.label, &w.r, self.th.fg, DT_CENTER);
                let _ = DeleteObject(f.into());
            } else {
                w.draw(dc, self.font, &self.th, hot, self.dpi);
            }
        }
    }

    unsafe fn blend_icon(&mut self, x: i32, y: i32, icon: &Surface, color: COLORREF) {
        let (bw, bh) = (self.back.w, self.back.h);
        let c = (color.0 & 0xFF) << 16 | (color.0 & 0xFF00) | (color.0 >> 16) & 0xFF;
        let bits = self.back.pixels();
        for iy in 0..icon.h {
            let py = y + iy;
            if py < 0 || py >= bh {
                continue;
            }
            for (ix, &p) in icon.row(iy).iter().enumerate() {
                let px = x + ix as i32;
                let a = p >> 24;
                if a == 0 || px < 0 || px >= bw {
                    continue;
                }
                if let Some(d) = bits.get_mut(py as usize * bw as usize + px as usize) {
                    *d = 0xFF00_0000 | crate::px::lerp_px(*d & 0xFF_FFFF, c, a);
                }
            }
        }
    }

    pub unsafe fn paint_tools(&mut self, dc: HDC, lay: &Lay) {
        if rw(&lay.tools) <= 0 {
            return;
        }
        let th = self.th;
        gcore::fill(dc, &lay.tools, th.panel);
        gcore::fill(dc, &rect(lay.tools.right - 1, lay.tools.top, lay.tools.right, lay.tools.bottom), th.line);
        let isz = self.s(20);
        for (i, t) in TOOLS.iter().enumerate() {
            let r = self.tool_rect(lay, i);
            let b = inset(&r, self.s(2));
            let on = self.ed.tool == t.0;
            if on {
                gcore::fill(dc, &b, th.sel);
                frame(dc, &b, th.accent);
            } else if self.hot == Hit::Tool(i) {
                gcore::fill(dc, &b, th.hover);
            }
            match tool_glyph(t.0) {
                Some(g) => ui::text(dc, self.icons, g, &r, th.fg, DT_CENTER),
                None => {
                    if !self.icon_cache.iter().any(|c| c.0 == t.0 && c.1 == isz) {
                        self.icon_cache.push((t.0, isz, tool_icon(t.0, isz)));
                    }
                    let icon = self.icon_cache.iter().find(|c| c.0 == t.0 && c.1 == isz).and_then(|c| c.2.clone());
                    if let Some(icon) = icon {
                        self.blend_icon((r.left + r.right - isz) / 2, (r.top + r.bottom - isz) / 2, &icon, th.fg);
                    }
                }
            }
        }
        let (fg, bg, swap, reset) = self.swatch_rects(lay);
        ui::swatch(dc, &bg, self.ed.bg, th.dim);
        ui::swatch(dc, &fg, self.ed.fg, th.fg);
        ui::text(dc, self.icons, "\u{E8AB}", &swap, if self.hot == Hit::Swap { th.fg } else { th.dim }, DT_CENTER);
        // Reset = tiny black-over-white pair.
        let q = self.s(8);
        let (rx, ry) = (reset.left + self.s(4), reset.top + self.s(4));
        gcore::fill(dc, &rect(rx + q / 2, ry + q / 2, rx + q / 2 + q, ry + q / 2 + q), rgb(255, 255, 255));
        frame(dc, &rect(rx + q / 2, ry + q / 2, rx + q / 2 + q, ry + q / 2 + q), th.dim);
        gcore::fill(dc, &rect(rx, ry, rx + q, ry + q), rgb(0, 0, 0));
        frame(dc, &rect(rx, ry, rx + q, ry + q), th.dim);
    }

    /// Point-sampled thumbnail of a layer over a checkerboard, written into the back buffer.
    unsafe fn thumb(&mut self, r: &RECT, l: &Layer) {
        let (bw, bh) = (self.back.w, self.back.h);
        let (tw, thh) = (rw(r).max(1), rh(r).max(1));
        // Fit the layer's aspect ratio inside the box.
        let k = (tw as f32 / l.w as f32).min(thh as f32 / l.h as f32);
        let (iw, ih) = (((l.w as f32 * k) as i32).clamp(1, tw), ((l.h as f32 * k) as i32).clamp(1, thh));
        let (ox, oy) = (r.left + (tw - iw) / 2, r.top + (thh - ih) / 2);
        let bits = self.back.pixels();
        for y in 0..ih {
            let py = oy + y;
            if py < 0 || py >= bh {
                continue;
            }
            let sy = ((y as i64 * 2 + 1) * l.h as i64 / (2 * ih as i64)) as i32;
            for x in 0..iw {
                let px = ox + x;
                if px < 0 || px >= bw {
                    continue;
                }
                let sx = ((x as i64 * 2 + 1) * l.w as i64 / (2 * iw as i64)) as i32;
                let p = l.get(sx, sy);
                let chk = if ((x >> 2) ^ (y >> 2)) & 1 == 0 { 0xFFFFFFu32 } else { 0xD0D0D0 };
                if let Some(d) = bits.get_mut(py as usize * bw as usize + px as usize) {
                    *d = crate::px::paint_s(0xFF00_0000 | chk, p & 0xFF_FFFF, p >> 24);
                }
            }
        }
    }

    pub unsafe fn paint_layers(&mut self, dc: HDC, lay: &Lay) {
        let r = lay.layers;
        if rw(&r) <= 0 {
            return;
        }
        let th = self.th;
        gcore::fill(dc, &r, th.panel);
        gcore::fill(dc, &rect(r.left, r.top, r.left + 1, r.bottom), th.line);
        ui::text(dc, self.font, "Layers", &rect(r.left + self.s(10), r.top, r.right, r.top + self.s(28)), th.dim, DT_LEFT);
        let list = self.layer_list_rect(lay);
        gcore::fill(dc, &list, th.bg);
        // Keep the scroll offset in range.
        let total = self.ed.doc.layers.len() as i32 * self.s(44);
        self.layer_scroll = self.layer_scroll.clamp(0, (total - rh(&list)).max(0));
        let saved = SaveDC(dc);
        IntersectClipRect(dc, list.left, list.top, list.right, list.bottom);
        let active = self.ed.doc.active_index();
        let layers: Vec<_> = self.ed.doc.layers.to_vec();
        for (i, l) in layers.iter().enumerate() {
            let row = self.layer_row_rect(lay, i);
            if row.bottom <= list.top || row.top >= list.bottom {
                continue;
            }
            let hot = matches!(self.hot, Hit::LayerRow(k) | Hit::LayerEye(k) | Hit::LayerLock(k) if k == i);
            gcore::fill(dc, &row, if i == active { th.sel } else if hot { th.hover } else { th.bg });
            gcore::fill(dc, &rect(row.left, row.bottom - 1, row.right, row.bottom), th.panel);
            // Eye.
            let eye = rect(row.left, row.top, row.left + self.s(30), row.bottom);
            ui::text(dc, self.icons, if l.visible { "\u{E7B3}" } else { "\u{ED1A}" }, &eye, if l.visible { th.fg } else { th.dim }, DT_CENTER);
            // Thumbnail (clipped to the list by hand: it is written as pixels).
            let t = rect(eye.right, row.top + self.s(5), eye.right + self.s(46), row.bottom - self.s(5));
            if t.top >= list.top && t.bottom <= list.bottom {
                frame(dc, &ui::inset(&t, -1), th.line);
                self.thumb(&t, l);
            }
            let name_r = rect(t.right + self.s(8), row.top, row.right - self.s(30), row.bottom);
            ui::text(dc, self.font, &l.name, &name_r, if l.visible { th.fg } else { th.dim }, DT_LEFT | DT_END_ELLIPSIS);
            let lock = rect(row.right - self.s(28), row.top, row.right, row.bottom);
            if l.lock_alpha {
                ui::text(dc, self.icons, "\u{E72E}", &lock, th.fg, DT_CENTER);
            } else if self.hot == Hit::LayerLock(i) {
                ui::text(dc, self.icons, "\u{E785}", &lock, th.dim, DT_CENTER);
            }
        }
        // Drop indicator while dragging a layer.
        if let (Some(at), Cap::LayerDrag(_, _, true)) = (self.drop_at, self.cap) {
            let n = self.ed.doc.layers.len();
            let y = list.top + (n - at.min(n)) as i32 * self.s(44) - self.layer_scroll;
            gcore::fill(dc, &rect(list.left, y - 1, list.right, y + 1), th.accent);
        }
        let _ = RestoreDC(dc, saved);
        self.layer_opacity_widget(lay).draw(dc, self.font, &th, self.hot == Hit::LayerOpacity || self.cap == Cap::LayerOpacity, self.dpi);
        self.layer_blend_widget(lay).draw(dc, self.font, &th, self.hot == Hit::LayerBlend, self.dpi);
        for (k, b) in LAYER_BTNS.iter().enumerate() {
            let br = self.layer_btn_rect(lay, k);
            if self.hot == Hit::LayerBtn(k) {
                gcore::fill(dc, &br, th.hover);
            }
            ui::text(dc, self.icons, b.0, &br, th.fg, DT_CENTER);
        }
    }

    pub unsafe fn paint_history(&mut self, dc: HDC, lay: &Lay) {
        let r = lay.hist;
        if rw(&r) <= 0 {
            return;
        }
        let th = self.th;
        gcore::fill(dc, &r, th.panel);
        gcore::fill(dc, &rect(r.left, r.top, r.left + 1, r.bottom), th.line);
        gcore::fill(dc, &rect(r.left, r.top, r.right, r.top + 1), th.line);
        ui::text(dc, self.font, "History", &rect(r.left + self.s(10), r.top, r.right, r.top + self.s(28)), th.dim, DT_LEFT);
        let mem = format!("{:.0} MB", self.ed.hist.mem() as f64 / 1048576.0);
        ui::text(dc, self.small, &mem, &rect(r.left, r.top, r.right - self.s(10), r.top + self.s(28)), th.dim, DT_RIGHT);
        let list = self.hist_list_rect(lay);
        gcore::fill(dc, &list, th.bg);
        let saved = SaveDC(dc);
        IntersectClipRect(dc, list.left, list.top, list.right, list.bottom);
        let cur = self.ed.hist.cur;
        for (i, s) in self.ed.hist.states.iter().enumerate() {
            let row = self.hist_row_rect(lay, i);
            if row.bottom <= list.top || row.top >= list.bottom {
                continue;
            }
            if i == cur {
                gcore::fill(dc, &row, th.sel);
            } else if self.hot == Hit::Hist(i) {
                gcore::fill(dc, &row, th.hover);
            }
            ui::text(dc, self.font, &s.name, &rect(row.left + self.s(12), row.top, row.right - self.s(6), row.bottom), if i <= cur { th.fg } else { th.dim }, DT_LEFT | DT_END_ELLIPSIS);
        }
        let _ = RestoreDC(dc, saved);
    }

    pub unsafe fn paint_palette(&self, dc: HDC, lay: &Lay) {
        let th = &self.th;
        gcore::fill(dc, &lay.palette, th.panel);
        gcore::fill(dc, &rect(lay.palette.left, lay.palette.top, lay.palette.right, lay.palette.top + 1), th.line);
        for (i, &c) in self.palette.iter().enumerate() {
            let r = self.palette_rect(lay, i);
            if r.right > lay.palette.right {
                continue;
            }
            ui::swatch(dc, &r, c, if self.hot == Hit::Palette(i) { th.fg } else { th.line });
        }
        for i in 0..14 {
            let r = self.recent_rect(lay, i);
            if r.right > lay.palette.right {
                continue;
            }
            match self.recent.get(i) {
                Some(&c) => ui::swatch(dc, &r, c, if self.hot == Hit::Recent(i) { th.fg } else { th.line }),
                None => frame(dc, &r, th.line),
            }
        }
        let e = self.edit_colors_rect(lay);
        if e.right <= lay.palette.right {
            gcore::fill(dc, &e, if self.hot == Hit::EditColors { th.hover } else { th.field });
            frame(dc, &e, th.line);
            ui::text(dc, self.font, "Edit colors", &e, th.fg, DT_CENTER);
        }
    }

    pub unsafe fn paint_status(&self, dc: HDC, lay: &Lay) {
        let th = &self.th;
        let r = lay.status;
        gcore::fill(dc, &r, th.panel);
        gcore::fill(dc, &rect(r.left, r.top, r.right, r.top + 1), th.line);
        let mut x = r.left + self.s(10);
        let mut cell = |text: &str, w: i32| {
            ui::text(dc, self.font, text, &rect(x, r.top, x + self.s(w), r.bottom), th.dim, DT_LEFT);
            x += self.s(w);
        };
        let over = pt_in(&lay.canvas, self.mouse.0, self.mouse.1) || self.cap == Cap::Canvas;
        let pos = if over { format!("{}, {} px", self.ed.cursor.0.floor() as i32, self.ed.cursor.1.floor() as i32) } else { String::new() };
        cell(&pos, 120);
        let sel = self.ed.selection_size().map(|(w, h)| format!("Selection {w} \u{d7} {h}")).unwrap_or_default();
        cell(&sel, 170);
        cell(&format!("Canvas {} \u{d7} {} px", self.ed.doc.w, self.ed.doc.h), 190);
        let z = self.view.zoom * 100.0;
        cell(&if z >= 10.0 { format!("{z:.0} %") } else { format!("{z:.1} %") }, 80);
        let n = self.ed.doc.layers.len();
        cell(&format!("{n} layer{}", if n == 1 { "" } else { "s" }), 90);
    }

    /// GDI overlays on top of the canvas pixels: handles, outlines, the brush ring.
    pub unsafe fn paint_overlays(&mut self, lay: &Lay) {
        let dc = self.back.dc;
        let c = lay.canvas;
        let saved = SaveDC(dc);
        IntersectClipRect(dc, c.left, c.top, c.right, c.bottom);
        SetBkMode(dc, TRANSPARENT);
        let null = GetStockObject(NULL_BRUSH);
        let old_brush = SelectObject(dc, null);
        let white = CreatePen(PS_SOLID, 1, rgb(255, 255, 255));
        let black = CreatePen(PS_DOT, 1, rgb(0, 0, 0));
        let solid = CreatePen(PS_SOLID, 1, rgb(0, 0, 0));
        let old_pen = SelectObject(dc, white.into());
        // Draw everything twice: white solid, then black dotted on top, so it shows on any picture.
        let twice = |f: &dyn Fn()| {
            SelectObject(dc, white.into());
            f();
            SelectObject(dc, black.into());
            f();
        };
        let pt = |p: (f32, f32)| self.to_client(&c, p);
        for o in self.ed.overlays() {
            match o {
                Ov::Rect(a, b) => {
                    let (p0, p1) = (pt(a), pt(b));
                    twice(&|| {
                        let _ = Rectangle(dc, p0.x, p0.y, p1.x + 1, p1.y + 1);
                    });
                }
                Ov::Ellipse(a, b) => {
                    let (p0, p1) = (pt(a), pt(b));
                    twice(&|| {
                        let _ = Ellipse(dc, p0.x, p0.y, p1.x + 1, p1.y + 1);
                    });
                }
                Ov::Poly(pts, closed) => {
                    let mut ps: Vec<POINT> = pts.iter().map(|&p| pt(p)).collect();
                    if closed {
                        if let Some(&f) = ps.first() {
                            ps.push(f);
                        }
                    }
                    if ps.len() >= 2 {
                        twice(&|| {
                            let _ = Polyline(dc, &ps);
                        });
                    }
                }
                Ov::Line(a, b) => {
                    let ps = [pt(a), pt(b)];
                    twice(&|| {
                        let _ = Polyline(dc, &ps);
                    });
                }
                Ov::Handles(pts) => {
                    let h = self.s(4);
                    for p in pts {
                        let q = pt(p);
                        let r = rect(q.x - h, q.y - h, q.x + h + 1, q.y + h + 1);
                        gcore::fill(dc, &r, rgb(255, 255, 255));
                        frame(dc, &r, rgb(0, 0, 0));
                    }
                }
                Ov::Shade(..) => {}
            }
        }
        // Brush outline at the pointer.
        let ring = match self.ed.tool {
            Tool::Brush => Some(self.ed.opts.brush_size),
            Tool::Eraser => Some(self.ed.opts.eraser_size),
            Tool::Pencil => Some(self.ed.opts.pencil_size),
            _ => None,
        };
        if let Some(d) = ring {
            let r = (d as f64 * self.view.zoom / 2.0).round() as i32;
            let (mx, my) = self.mouse;
            if r >= 3 && pt_in(&c, mx, my) && matches!(self.cap, Cap::None | Cap::Canvas) && !self.space {
                SelectObject(dc, solid.into());
                let _ = Ellipse(dc, mx - r, my - r, mx + r + 1, my + r + 1);
                SelectObject(dc, white.into());
                let _ = Ellipse(dc, mx - r + 1, my - r + 1, mx + r, my + r);
            }
        }
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        let _ = DeleteObject(white.into());
        let _ = DeleteObject(black.into());
        let _ = DeleteObject(solid.into());
        let _ = RestoreDC(dc, saved);
    }
}
