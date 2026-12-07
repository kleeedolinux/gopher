//! Shared UI pieces: theme colours, GDI helpers, the back buffer, and the small custom
//! widgets (scrub sliders, checks, choices, buttons) used by the options bar and the dialogs.

use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{rect, rgb};

#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    /// Window chrome background.
    pub bg: COLORREF,
    /// Panels and bars.
    pub panel: COLORREF,
    /// Input-like surfaces (sliders, fields).
    pub field: COLORREF,
    pub line: COLORREF,
    pub fg: COLORREF,
    pub dim: COLORREF,
    pub hover: COLORREF,
    pub sel: COLORREF,
    pub accent: COLORREF,
    /// Area around the canvas, 0x00RRGGBB.
    pub canvas_bg: u32,
    pub chk_a: u32,
    pub chk_b: u32,
}

pub fn theme(dark: bool) -> Theme {
    let g = |v: u8| rgb(v, v, v);
    let accent = gcore::accent();
    if dark {
        Theme {
            dark,
            bg: g(0x20),
            panel: g(0x2B),
            field: g(0x1B),
            line: g(0x40),
            fg: g(0xE4),
            dim: g(0x9A),
            hover: g(0x3A),
            sel: gcore::blend(g(0x2B), accent, 110),
            accent,
            canvas_bg: 0x181818,
            chk_a: 0xFFFFFF,
            chk_b: 0xCFCFCF,
        }
    } else {
        Theme {
            dark,
            bg: g(0xF3),
            panel: g(0xFB),
            field: g(0xFF),
            line: g(0xD0),
            fg: g(0x1A),
            dim: g(0x66),
            hover: g(0xE5),
            sel: gcore::blend(g(0xFB), accent, 70),
            accent,
            canvas_bg: 0xC8C8C8,
            chk_a: 0xFFFFFF,
            chk_b: 0xD4D4D4,
        }
    }
}

/// 0xAARRGGBB / 0x00RRGGBB -> COLORREF.
pub fn cref(c: u32) -> COLORREF {
    rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

pub fn inset(r: &RECT, d: i32) -> RECT {
    rect(r.left + d, r.top + d, r.right - d, r.bottom - d)
}

pub fn rw(r: &RECT) -> i32 {
    r.right - r.left
}

pub fn rh(r: &RECT) -> i32 {
    r.bottom - r.top
}

pub fn intersects(a: &RECT, b: &RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}

pub unsafe fn frame(dc: HDC, r: &RECT, c: COLORREF) {
    gcore::fill(dc, &rect(r.left, r.top, r.right, r.top + 1), c);
    gcore::fill(dc, &rect(r.left, r.bottom - 1, r.right, r.bottom), c);
    gcore::fill(dc, &rect(r.left, r.top, r.left + 1, r.bottom), c);
    gcore::fill(dc, &rect(r.right - 1, r.top, r.right, r.bottom), c);
}

/// Text with the given font (restores the previous one).
pub unsafe fn text(dc: HDC, font: HFONT, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    let old = SelectObject(dc, font.into());
    gcore::text(dc, s, r, c, fmt | DT_SINGLELINE | DT_VCENTER);
    SelectObject(dc, old);
}

pub unsafe fn text_width(dc: HDC, font: HFONT, s: &str) -> i32 {
    if s.is_empty() {
        return 0;
    }
    let old = SelectObject(dc, font.into());
    let w: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
    SelectObject(dc, old);
    sz.cx
}

/// A colour swatch: checkerboard under translucent colours so alpha is visible.
pub unsafe fn swatch(dc: HDC, r: &RECT, c: u32, border: COLORREF) {
    let a = c >> 24;
    if a == 255 {
        gcore::fill(dc, r, cref(c));
    } else {
        let cell = 5;
        let mut y = r.top;
        while y < r.bottom {
            let mut x = r.left;
            while x < r.right {
                let light = ((x - r.left) / cell + (y - r.top) / cell) % 2 == 0;
                let base = if light { 0xFFFFFFu32 } else { 0xC8C8C8 };
                let mixed = crate::px::paint_s(0xFF00_0000 | base, c & 0x00FF_FFFF, a);
                gcore::fill(dc, &rect(x, y, (x + cell).min(r.right), (y + cell).min(r.bottom)), cref(mixed));
                x += cell;
            }
            y += cell;
        }
    }
    frame(dc, r, border);
}

// ---------- back buffer ----------

/// A persistent top-down 32-bit DIB the whole client area is drawn into.
pub struct BackBuf {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl BackBuf {
    pub fn empty() -> BackBuf {
        BackBuf { dc: HDC::default(), bmp: HBITMAP::default(), old: HGDIOBJ::default(), bits: std::ptr::null_mut(), w: 0, h: 0 }
    }

    /// Make the buffer at least w x h. Returns false if it could not be created.
    pub unsafe fn ensure(&mut self, w: i32, h: i32) -> bool {
        let (w, h) = (w.max(1), h.max(1));
        if !self.bits.is_null() && self.w == w && self.h == h {
            return true;
        }
        self.free();
        let dc = CreateCompatibleDC(None);
        if dc.0.is_null() {
            return false;
        }
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bmp) if !bits.is_null() => {
                self.old = SelectObject(dc, bmp.into());
                (self.dc, self.bmp, self.bits, self.w, self.h) = (dc, bmp, bits as *mut u32, w, h);
                true
            }
            Ok(bmp) => {
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                false
            }
            Err(_) => {
                let _ = DeleteDC(dc);
                false
            }
        }
    }

    pub unsafe fn free(&mut self) {
        if !self.dc.0.is_null() {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
        *self = BackBuf::empty();
    }

    /// The pixels as a slice (flush GDI first when mixing with GDI drawing).
    pub unsafe fn pixels(&mut self) -> &mut [u32] {
        if self.bits.is_null() {
            return &mut [];
        }
        let _ = GdiFlush();
        std::slice::from_raw_parts_mut(self.bits, self.w as usize * self.h as usize)
    }
}

// ---------- widgets ----------

#[derive(Clone, PartialEq)]
pub enum Kind {
    /// Drag horizontally to change; shows "Label  value".
    Slider { min: i32, max: i32, unit: &'static str },
    Check,
    /// Click opens a popup menu with the options.
    Choice(Vec<String>),
    Button,
    Label,
    /// Icon-font toggle button (e.g. bold / italic).
    Toggle,
}

#[derive(Clone)]
pub struct Widget {
    /// Option name (see `script::set_option`) or a command id for buttons.
    pub key: &'static str,
    pub label: String,
    pub kind: Kind,
    pub val: i32,
    pub r: RECT,
}

impl Widget {
    pub fn slider(key: &'static str, label: &str, val: i32, min: i32, max: i32, unit: &'static str) -> Widget {
        Widget { key, label: label.to_string(), kind: Kind::Slider { min, max, unit }, val, r: RECT::default() }
    }
    pub fn check(key: &'static str, label: &str, on: bool) -> Widget {
        Widget { key, label: label.to_string(), kind: Kind::Check, val: on as i32, r: RECT::default() }
    }
    pub fn choice(key: &'static str, label: &str, opts: &[&str], val: i32) -> Widget {
        Widget { key, label: label.to_string(), kind: Kind::Choice(opts.iter().map(|s| s.to_string()).collect()), val, r: RECT::default() }
    }
    pub fn button(key: &'static str, label: &str) -> Widget {
        Widget { key, label: label.to_string(), kind: Kind::Button, val: 0, r: RECT::default() }
    }
    pub fn label(text: &str) -> Widget {
        Widget { key: "", label: text.to_string(), kind: Kind::Label, val: 0, r: RECT::default() }
    }

    /// Natural width at the given scale (96-dpi units * s / 96).
    pub unsafe fn width(&self, dc: HDC, font: HFONT, dpi: i32) -> i32 {
        let s = |v: i32| v * dpi / 96;
        match &self.kind {
            Kind::Slider { .. } => s(150),
            Kind::Check => text_width(dc, font, &self.label) + s(30),
            Kind::Choice(opts) => {
                let widest = opts.iter().map(|o| text_width(dc, font, o)).max().unwrap_or(0);
                let lab = if self.label.is_empty() { 0 } else { text_width(dc, font, &self.label) + s(8) };
                lab + widest + s(34)
            }
            Kind::Button | Kind::Toggle => text_width(dc, font, &self.label) + s(22),
            Kind::Label => text_width(dc, font, &self.label) + s(6),
        }
    }

    /// Slider value for a mouse x inside the widget.
    pub fn slider_at(&self, x: i32) -> i32 {
        let Kind::Slider { min, max, .. } = self.kind else { return self.val };
        let w = (rw(&self.r) - 2).max(1);
        let t = ((x - self.r.left - 1) as f64 / w as f64).clamp(0.0, 1.0);
        // Large ranges (brush size) get a quadratic curve so small values are easy to hit.
        let t = if max - min > 150 { t * t } else { t };
        (min as f64 + t * (max - min) as f64).round() as i32
    }

    fn slider_frac(&self) -> f64 {
        let Kind::Slider { min, max, .. } = self.kind else { return 0.0 };
        let t = ((self.val - min) as f64 / (max - min).max(1) as f64).clamp(0.0, 1.0);
        if max - min > 150 {
            t.sqrt()
        } else {
            t
        }
    }

    pub unsafe fn draw(&self, dc: HDC, font: HFONT, th: &Theme, hot: bool, dpi: i32) {
        let s = |v: i32| v * dpi / 96;
        let r = self.r;
        match &self.kind {
            Kind::Slider { unit, .. } => {
                gcore::fill(dc, &r, th.field);
                let fill_w = ((rw(&r) - 2) as f64 * self.slider_frac()).round() as i32;
                gcore::fill(dc, &rect(r.left + 1, r.top + 1, r.left + 1 + fill_w, r.bottom - 1), gcore::blend(th.field, th.accent, if th.dark { 120 } else { 90 }));
                frame(dc, &r, if hot { th.accent } else { th.line });
                text(dc, font, &self.label, &rect(r.left + s(8), r.top, r.right, r.bottom), th.fg, DT_LEFT);
                text(dc, font, &format!("{}{}", self.val, unit), &rect(r.left, r.top, r.right - s(8), r.bottom), th.fg, DT_RIGHT);
            }
            Kind::Check => {
                let b = s(16);
                let box_r = rect(r.left + s(2), (r.top + r.bottom - b) / 2, r.left + s(2) + b, (r.top + r.bottom + b) / 2);
                gcore::fill(dc, &box_r, if self.val != 0 { th.accent } else { th.field });
                frame(dc, &box_r, if self.val != 0 { th.accent } else if hot { th.fg } else { th.dim });
                if self.val != 0 {
                    // Check mark as two strokes.
                    let pen = CreatePen(PS_SOLID, s(2).max(1), rgb(255, 255, 255));
                    let old = SelectObject(dc, pen.into());
                    let (x, y) = (box_r.left, box_r.top);
                    let _ = MoveToEx(dc, x + b * 3 / 16, y + b / 2, None);
                    let _ = LineTo(dc, x + b * 7 / 16, y + b * 11 / 16);
                    let _ = LineTo(dc, x + b * 13 / 16, y + b * 5 / 16);
                    SelectObject(dc, old);
                    let _ = DeleteObject(pen.into());
                }
                text(dc, font, &self.label, &rect(box_r.right + s(6), r.top, r.right, r.bottom), th.fg, DT_LEFT);
            }
            Kind::Choice(opts) => {
                let mut x = r.left;
                if !self.label.is_empty() {
                    let lw = text_width(dc, font, &self.label) + s(8);
                    text(dc, font, &self.label, &rect(x, r.top, x + lw, r.bottom), th.dim, DT_LEFT);
                    x += lw;
                }
                let b = rect(x, r.top, r.right, r.bottom);
                gcore::fill(dc, &b, if hot { th.hover } else { th.field });
                frame(dc, &b, if hot { th.accent } else { th.line });
                let cur = opts.get(self.val.max(0) as usize).map(|s| s.as_str()).unwrap_or("");
                text(dc, font, cur, &rect(b.left + s(8), b.top, b.right - s(20), b.bottom), th.fg, DT_LEFT | DT_END_ELLIPSIS);
                // Down arrow.
                let (cx, cy) = (b.right - s(12), (b.top + b.bottom) / 2);
                let pen = CreatePen(PS_SOLID, 1, th.dim);
                let old = SelectObject(dc, pen.into());
                for i in 0..s(4) {
                    let _ = MoveToEx(dc, cx - s(4) + i, cy - s(2) + i, None);
                    let _ = LineTo(dc, cx + s(4) - i + 1, cy - s(2) + i);
                }
                SelectObject(dc, old);
                let _ = DeleteObject(pen.into());
            }
            Kind::Button | Kind::Toggle => {
                let on = self.val != 0;
                gcore::fill(dc, &r, if on { th.sel } else if hot { th.hover } else { th.field });
                frame(dc, &r, if hot || on { th.accent } else { th.line });
                text(dc, font, &self.label, &r, th.fg, DT_CENTER);
            }
            Kind::Label => text(dc, font, &self.label, &r, th.dim, DT_LEFT),
        }
    }
}

/// Show a popup menu with `opts` under the widget and return the picked index.
pub unsafe fn popup_choice(hwnd: HWND, r: &RECT, opts: &[String], cur: i32) -> Option<i32> {
    let menu = CreatePopupMenu().ok()?;
    for (i, o) in opts.iter().enumerate() {
        let t = gcore::w(o);
        let flags = if i as i32 == cur { MF_STRING | MF_CHECKED } else { MF_STRING };
        // Long lists (fonts) wrap into columns.
        let flags = if i > 0 && i % 32 == 0 { flags | MF_MENUBARBREAK } else { flags };
        let _ = AppendMenuW(menu, flags, i + 1, gcore::pcw(&t));
    }
    let mut p = POINT { x: r.left, y: r.bottom };
    let _ = ClientToScreen(hwnd, &mut p);
    let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, p.x, p.y, None, hwnd, None).0;
    let _ = DestroyMenu(menu);
    if id > 0 {
        Some(id - 1)
    } else {
        None
    }
}
