//! Modal dialogs, custom drawn so they follow the theme: a generic form (number fields,
//! sliders, choices, checks, an anchor grid) with a change callback for live previews, and
//! the colour dialog (saturation/value square, hue strip, alpha strip, hex field, RGBA sliders).

use crate::px::{hsv_to_rgb, parse_hex, rgb_to_hsv, to_hex};
use crate::ui::{self, frame, inset, rh, rw, Kind, Theme, Widget};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pt_in, rect};

const FORM_CLASS: &str = "GopherPaintForm";
const COLOR_CLASS: &str = "GopherPaintColor";

pub enum Field {
    /// Typed whole number.
    Int { label: String, val: i32, min: i32, max: i32 },
    Slider { label: String, val: i32, min: i32, max: i32, unit: &'static str },
    Choice { label: String, opts: Vec<String>, val: usize },
    Check { label: String, val: bool },
    /// 3x3 anchor grid, 0..9 = row * 3 + column.
    Anchor { val: u8 },
    Text { label: String, val: String },
    Note(String),
}

impl Field {
    pub fn int(&self) -> i32 {
        match self {
            Field::Int { val, .. } | Field::Slider { val, .. } => *val,
            Field::Choice { val, .. } => *val as i32,
            Field::Check { val, .. } => *val as i32,
            Field::Anchor { val } => *val as i32,
            _ => 0,
        }
    }
    pub fn set_int(&mut self, v: i32) {
        match self {
            Field::Int { val, min, max, .. } | Field::Slider { val, min, max, .. } => *val = v.clamp(*min, *max),
            Field::Check { val, .. } => *val = v != 0,
            _ => {}
        }
    }
    pub fn text(&self) -> &str {
        match self {
            Field::Text { val, .. } => val,
            _ => "",
        }
    }
    fn editable(&self) -> bool {
        matches!(self, Field::Int { .. } | Field::Text { .. })
    }
}

type OnChange<'a> = &'a mut dyn FnMut(&mut Vec<Field>, usize);

struct Form<'a> {
    fields: &'a mut Vec<Field>,
    on_change: OnChange<'a>,
    rects: Vec<RECT>,
    ok_r: RECT,
    cancel_r: RECT,
    focus: Option<usize>,
    /// Text being typed into the focused field; `fresh` = next key replaces it.
    edit: String,
    fresh: bool,
    hot: i32,
    drag: Option<usize>,
    done: Option<bool>,
    th: Theme,
    font: HFONT,
    dpi: i32,
    ok_label: String,
}

static REGISTER: std::sync::Once = std::sync::Once::new();

fn register() {
    REGISTER.call_once(|| {
        gcore::register_class(FORM_CLASS, form_proc, CS_DBLCLKS);
        gcore::register_class(COLOR_CLASS, color_proc, CS_DBLCLKS);
    });
}

/// Create a caption-only popup centred on `owner` with the given client size.
unsafe fn make_dialog(class: &str, owner: HWND, title: &str, cw: i32, ch: i32, dark: bool) -> HWND {
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
    let mut wr = rect(0, 0, cw, ch);
    let _ = AdjustWindowRectEx(&mut wr, style, false, WS_EX_DLGMODALFRAME);
    let (w, h) = (wr.right - wr.left, wr.bottom - wr.top);
    let mut or = RECT::default();
    let _ = GetWindowRect(owner, &mut or);
    let x = or.left + (or.right - or.left - w) / 2;
    let y = or.top + (or.bottom - or.top - h) / 2;
    let hwnd = gcore::create_window(class, title, style, WS_EX_DLGMODALFRAME, rect(x.max(0), y.max(0), x.max(0) + w, y.max(0) + h), Some(owner));
    gcore::dark_titlebar(hwnd, dark);
    hwnd
}

/// Run a modal loop until `done()` is true or the application quits.
unsafe fn modal(owner: HWND, dlg: HWND, noactivate: bool, done: &mut dyn FnMut() -> bool) {
    let _ = EnableWindow(owner, false);
    let _ = ShowWindow(dlg, if noactivate { SW_SHOWNOACTIVATE } else { SW_SHOW });
    let mut m = MSG::default();
    while !done() {
        let r = GetMessageW(&mut m, None, 0, 0);
        if r.0 <= 0 {
            // WM_QUIT: hand it on to the main loop.
            PostQuitMessage(m.wParam.0 as i32);
            break;
        }
        let _ = TranslateMessage(&m);
        DispatchMessageW(&m);
    }
    let _ = EnableWindow(owner, true);
    if !noactivate {
        let _ = SetForegroundWindow(owner);
    }
    let _ = DestroyWindow(dlg);
}

/// Global switch for screenshots: dialogs appear without taking focus.
pub static NOACTIVATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn noactivate() -> bool {
    NOACTIVATE.load(std::sync::atomic::Ordering::Relaxed)
}

const ROW: i32 = 30;
const GAP: i32 = 8;
const PAD: i32 = 16;
const FORM_W: i32 = 380;
const LABEL_W: i32 = 130;

/// Show a form. `on_change(fields, index)` runs after every edit (it may adjust other fields,
/// e.g. to keep an aspect ratio, and drive a live preview). Returns true for OK.
pub fn form(owner: HWND, title: &str, ok_label: &str, th: &Theme, fields: &mut Vec<Field>, on_change: OnChange) -> bool {
    register();
    unsafe {
        let dpi = gcore::dpi(owner);
        let s = |v: i32| v * dpi / 96;
        let font = gcore::font(s(14), 400, gcore::UI_FACE);
        // Layout.
        let mut rects = Vec::new();
        let mut y = s(PAD);
        for f in fields.iter() {
            let h = match f {
                Field::Anchor { .. } => s(84),
                Field::Note(t) => s(20) * t.lines().count().max(1) as i32,
                _ => s(ROW),
            };
            rects.push(rect(s(PAD), y, s(FORM_W - PAD), y + h));
            y += h + s(GAP);
        }
        y += s(6);
        let bw = s(92);
        let cancel_r = rect(s(FORM_W - PAD) - bw, y, s(FORM_W - PAD), y + s(ROW));
        let ok_r = rect(cancel_r.left - s(GAP) - bw, y, cancel_r.left - s(GAP), y + s(ROW));
        let focus = fields.iter().position(|f| f.editable());
        let mut st = Form { fields, on_change, rects, ok_r, cancel_r, focus, edit: String::new(), fresh: true, hot: -1, drag: None, done: None, th: *th, font, dpi, ok_label: ok_label.to_string() };
        st.load_edit();
        let hwnd = make_dialog(FORM_CLASS, owner, title, s(FORM_W), y + s(ROW) + s(PAD), th.dark);
        if hwnd.0.is_null() {
            let _ = DeleteObject(font.into());
            return false;
        }
        let p: *mut Form = &mut st;
        gcore::set_state(hwnd, p as *mut Form<'static>);
        modal(owner, hwnd, noactivate(), &mut || (*p).done.is_some());
        let _ = DeleteObject(font.into());
        st.done == Some(true)
    }
}

impl Form<'_> {
    fn load_edit(&mut self) {
        self.edit = match self.focus.and_then(|i| self.fields.get(i)) {
            Some(Field::Int { val, .. }) => val.to_string(),
            Some(Field::Text { val, .. }) => val.clone(),
            _ => String::new(),
        };
        self.fresh = true;
    }

    /// Push the typed text into the focused field. `final_` clamps and normalizes.
    fn store_edit(&mut self, final_: bool) {
        let Some(i) = self.focus else { return };
        let mut changed = false;
        match self.fields.get_mut(i) {
            Some(Field::Int { val, min, max, .. }) => {
                if let Ok(v) = self.edit.parse::<i32>() {
                    let c = v.clamp(*min, *max);
                    if (final_ || c == v) && *val != c {
                        *val = c;
                        changed = true;
                    }
                }
                if final_ {
                    self.edit = val.to_string();
                }
            }
            Some(Field::Text { val, .. }) => {
                if *val != self.edit {
                    *val = self.edit.clone();
                    changed = true;
                }
            }
            _ => {}
        }
        if changed {
            self.changed(i);
        }
    }

    fn changed(&mut self, i: usize) {
        (self.on_change)(self.fields, i);
        // The callback may have changed the focused field's value.
        if !matches!(self.focus, Some(f) if f == i) {
            if let Some(Field::Int { val, .. }) = self.focus.and_then(|f| self.fields.get(f)) {
                self.edit = val.to_string();
                self.fresh = true;
            }
        }
    }

    fn set_focus(&mut self, i: Option<usize>) {
        self.store_edit(true);
        self.focus = i;
        self.load_edit();
    }

    fn control_rect(&self, i: usize) -> RECT {
        let r = self.rects[i];
        let s = |v: i32| v * self.dpi / 96;
        match &self.fields[i] {
            Field::Check { .. } | Field::Note(_) => r,
            Field::Anchor { .. } => rect(r.left + s(LABEL_W), r.top, r.left + s(LABEL_W) + rh(&r), r.bottom),
            _ => rect(r.left + s(LABEL_W), r.top, r.right, r.bottom),
        }
    }

    fn as_widget(&self, i: usize) -> Option<Widget> {
        let r = self.control_rect(i);
        let mut w = match &self.fields[i] {
            Field::Slider { val, min, max, unit, .. } => Widget::slider("", "", *val, *min, *max, unit),
            Field::Check { label, val } => Widget::check("", label, *val),
            Field::Choice { opts, val, .. } => Widget { key: "", label: String::new(), kind: Kind::Choice(opts.clone()), val: *val as i32, r },
            _ => return None,
        };
        w.r = r;
        Some(w)
    }

    unsafe fn paint(&self, dc: HDC, rc: &RECT) {
        let th = &self.th;
        let s = |v: i32| v * self.dpi / 96;
        gcore::fill(dc, rc, th.panel);
        for (i, f) in self.fields.iter().enumerate() {
            let r = self.rects[i];
            let hot = self.hot == i as i32;
            let label = match f {
                Field::Int { label, .. } | Field::Slider { label, .. } | Field::Choice { label, .. } | Field::Text { label, .. } => label.as_str(),
                Field::Anchor { .. } => "Anchor",
                _ => "",
            };
            if !label.is_empty() {
                ui::text(dc, self.font, label, &rect(r.left, r.top, r.left + s(LABEL_W), r.top + s(ROW)), th.fg, DT_LEFT);
            }
            if let Some(w) = self.as_widget(i) {
                w.draw(dc, self.font, th, hot, self.dpi);
                continue;
            }
            let c = self.control_rect(i);
            match f {
                Field::Int { .. } | Field::Text { .. } => {
                    let focused = self.focus == Some(i);
                    gcore::fill(dc, &c, th.field);
                    frame(dc, &c, if focused { th.accent } else if hot { th.dim } else { th.line });
                    let shown = if focused {
                        self.edit.clone()
                    } else if let Field::Int { val, .. } = f {
                        val.to_string()
                    } else {
                        f.text().to_string()
                    };
                    let tr = rect(c.left + s(8), c.top, c.right - s(8), c.bottom);
                    if focused && self.fresh && !shown.is_empty() {
                        // "Select all" look: typing replaces the value.
                        let w = ui::text_width(dc, self.font, &shown);
                        gcore::fill(dc, &rect(tr.left - 2, c.top + s(5), (tr.left + w + 2).min(tr.right), c.bottom - s(5)), th.sel);
                    }
                    ui::text(dc, self.font, &shown, &tr, th.fg, DT_LEFT);
                    if focused && !self.fresh {
                        let w = ui::text_width(dc, self.font, &shown);
                        gcore::fill(dc, &rect(tr.left + w + 1, c.top + s(6), tr.left + w + 2, c.bottom - s(6)), th.fg);
                    }
                }
                Field::Anchor { val } => {
                    let cell = rh(&c) / 3;
                    for k in 0..9 {
                        let b = rect(c.left + (k % 3) * cell, c.top + (k / 3) * cell, c.left + (k % 3 + 1) * cell - 2, c.top + (k / 3 + 1) * cell - 2);
                        let on = *val as i32 == k;
                        gcore::fill(dc, &b, if on { th.accent } else { th.field });
                        frame(dc, &b, if on { th.accent } else { th.line });
                    }
                }
                Field::Note(t) => {
                    for (k, line) in t.lines().enumerate() {
                        ui::text(dc, self.font, line, &rect(r.left, r.top + k as i32 * s(20), r.right, r.top + (k as i32 + 1) * s(20)), th.dim, DT_LEFT);
                    }
                }
                _ => {}
            }
        }
        let btn = |r: &RECT, label: &str, hot: bool, primary: bool| {
            gcore::fill(dc, r, if primary { gcore::blend(th.accent, th.fg, if hot { 40 } else { 0 }) } else if hot { th.hover } else { th.field });
            frame(dc, r, if primary { th.accent } else { th.line });
            ui::text(dc, self.font, label, r, if primary { gcore::rgb(255, 255, 255) } else { th.fg }, DT_CENTER);
        };
        btn(&self.ok_r, &self.ok_label, self.hot == 1000, true);
        btn(&self.cancel_r, "Cancel", self.hot == 1001, false);
    }

    fn hit(&self, x: i32, y: i32) -> i32 {
        if pt_in(&self.ok_r, x, y) {
            return 1000;
        }
        if pt_in(&self.cancel_r, x, y) {
            return 1001;
        }
        for i in 0..self.fields.len() {
            if !matches!(self.fields[i], Field::Note(_)) && pt_in(&self.control_rect(i), x, y) {
                return i as i32;
            }
        }
        -1
    }
}



unsafe extern "system" fn form_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(st) = gcore::state::<Form>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    let redraw = || {
        let _ = InvalidateRect(Some(hwnd), None, false);
    };
    match msg {
        WM_PAINT => {
            let p = gcore::Paint::begin(hwnd);
            st.paint(p.dc, &p.rc);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE => {
            if let Some(i) = st.drag {
                if let Some(w) = st.as_widget(i) {
                    let v = w.slider_at(x);
                    if st.fields[i].int() != v {
                        st.fields[i].set_int(v);
                        st.changed(i);
                        redraw();
                    }
                }
            } else {
                let h = st.hit(x, y);
                if h != st.hot {
                    st.hot = h;
                    redraw();
                }
            }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let h = st.hit(x, y);
            match h {
                1000 => {
                    st.store_edit(true);
                    st.done = Some(true);
                }
                1001 => st.done = Some(false),
                i if i >= 0 => {
                    let i = i as usize;
                    let c = st.control_rect(i);
                    let mut fire = false;
                    let mut focus = None;
                    match &mut st.fields[i] {
                        Field::Int { .. } | Field::Text { .. } => focus = Some(i),
                        Field::Slider { .. } => {
                            st.drag = Some(i);
                            SetCapture(hwnd);
                        }
                        Field::Check { val, .. } => {
                            *val = !*val;
                            fire = true;
                        }
                        Field::Choice { opts, val, .. } => {
                            let opts = opts.clone();
                            let cur = *val as i32;
                            if let Some(k) = ui::popup_choice(hwnd, &c, &opts, cur) {
                                if let Some(Field::Choice { val, .. }) = st.fields.get_mut(i) {
                                    *val = k as usize;
                                    fire = true;
                                }
                            }
                        }
                        Field::Anchor { val } => {
                            let cell = (rh(&c) / 3).max(1);
                            let (cx, cy) = (((x - c.left) / cell).clamp(0, 2), ((y - c.top) / cell).clamp(0, 2));
                            *val = (cy * 3 + cx) as u8;
                            fire = true;
                        }
                        Field::Note(_) => {}
                    }
                    if focus.is_some() {
                        st.set_focus(focus);
                    }
                    if let Some(w) = st.drag.and_then(|d| st.as_widget(d)) {
                        let v = w.slider_at(x);
                        if st.fields[i].int() != v {
                            st.fields[i].set_int(v);
                            fire = true;
                        }
                    }
                    if fire {
                        st.changed(i);
                    }
                }
                _ => {}
            }
            redraw();
        }
        WM_LBUTTONUP => {
            if st.drag.take().is_some() {
                let _ = ReleaseCapture();
            }
        }
        WM_MOUSEWHEEL => {
            // Wheel over a slider or number nudges it.
            let mut p = POINT { x, y };
            let _ = ScreenToClient(hwnd, &mut p);
            let h = st.hit(p.x, p.y);
            if h >= 0 && h < 1000 {
                let i = h as usize;
                let d = if ((wp.0 >> 16) as i16) > 0 { 1 } else { -1 };
                if matches!(st.fields[i], Field::Slider { .. } | Field::Int { .. }) {
                    if st.focus == Some(i) {
                        st.store_edit(true);
                    }
                    let v = st.fields[i].int() + d;
                    st.fields[i].set_int(v);
                    if st.focus == Some(i) {
                        st.load_edit();
                    }
                    st.changed(i);
                    redraw();
                }
            }
        }
        WM_CHAR => {
            let c = char::from_u32(wp.0 as u32).unwrap_or('\0');
            if let Some(i) = st.focus {
                let is_int = matches!(st.fields[i], Field::Int { .. });
                let ok = if is_int { c.is_ascii_digit() } else { !c.is_control() };
                if c == '\u{8}' {
                    if st.fresh {
                        st.edit.clear();
                    } else {
                        st.edit.pop();
                    }
                    st.fresh = false;
                    st.store_edit(false);
                } else if ok && st.edit.chars().count() < if is_int { 6 } else { 64 } || ok && st.fresh {
                    if st.fresh {
                        st.edit.clear();
                    }
                    st.fresh = false;
                    st.edit.push(c);
                    st.store_edit(false);
                }
                redraw();
            }
        }
        WM_KEYDOWN => {
            let vk = VIRTUAL_KEY(wp.0 as u16);
            match vk {
                VK_RETURN => {
                    st.store_edit(true);
                    st.done = Some(true);
                }
                VK_ESCAPE => st.done = Some(false),
                VK_TAB => {
                    let n = st.fields.len();
                    if n > 0 {
                        let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                        let start = st.focus.unwrap_or(0);
                        let mut i = start;
                        for _ in 0..n {
                            i = if back { (i + n - 1) % n } else { (i + 1) % n };
                            if st.fields[i].editable() {
                                break;
                            }
                        }
                        if st.fields[i].editable() {
                            st.set_focus(Some(i));
                        }
                    }
                }
                VK_UP | VK_DOWN => {
                    if let Some(i) = st.focus {
                        if matches!(st.fields[i], Field::Int { .. }) {
                            st.store_edit(true);
                            let v = st.fields[i].int() + if vk == VK_UP { 1 } else { -1 };
                            st.fields[i].set_int(v);
                            st.load_edit();
                            st.changed(i);
                        }
                    }
                }
                _ => {}
            }
            redraw();
        }
        WM_CLOSE => {
            st.done = Some(false);
            return LRESULT(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

// ---------- colour dialog ----------

struct ColorDlg {
    h: f32,
    s: f32,
    v: f32,
    a: u32,
    old: u32,
    hex: String,
    hex_focus: bool,
    hex_fresh: bool,
    drag: i32,
    hot: i32,
    done: Option<bool>,
    th: Theme,
    font: HFONT,
    dpi: i32,
    sv_cache: Vec<u32>,
    sv_hue: f32,
}

const SV: i32 = 264;

impl ColorDlg {
    fn sc(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }
    fn color(&self) -> u32 {
        self.a << 24 | hsv_to_rgb(self.h, self.s, self.v)
    }
    fn set_color(&mut self, c: u32) {
        let (h, s, v) = rgb_to_hsv(c);
        // Keep the hue when the colour is grey (hue would otherwise jump to 0).
        if s > 0.0 && v > 0.0 {
            self.h = h;
        }
        if v > 0.0 {
            self.s = s;
        }
        self.v = v;
        self.a = c >> 24;
    }
    fn sv_r(&self) -> RECT {
        rect(self.sc(16), self.sc(16), self.sc(16 + SV), self.sc(16 + SV))
    }
    fn hue_r(&self) -> RECT {
        rect(self.sc(SV + 28), self.sc(16), self.sc(SV + 52), self.sc(16 + SV))
    }
    fn alpha_r(&self) -> RECT {
        rect(self.sc(SV + 64), self.sc(16), self.sc(SV + 88), self.sc(16 + SV))
    }
    fn right(&self) -> i32 {
        self.sc(SV + 104)
    }
    fn prev_r(&self) -> RECT {
        rect(self.right(), self.sc(16), self.right() + self.sc(170), self.sc(56))
    }
    fn hex_r(&self) -> RECT {
        rect(self.right() + self.sc(40), self.sc(66), self.right() + self.sc(170), self.sc(94))
    }
    fn slider(&self, k: i32) -> Widget {
        let c = self.color();
        let (label, val) = match k {
            0 => ("Red", (c >> 16) & 255),
            1 => ("Green", (c >> 8) & 255),
            2 => ("Blue", c & 255),
            _ => ("Alpha", c >> 24),
        };
        let mut w = Widget::slider("", label, val as i32, 0, 255, "");
        let y = self.sc(104 + k * 34);
        w.r = rect(self.right(), y, self.right() + self.sc(170), y + self.sc(28));
        w
    }
    fn ok_r(&self) -> RECT {
        rect(self.right(), self.sc(16 + SV - 30), self.right() + self.sc(81), self.sc(16 + SV))
    }
    fn cancel_r(&self) -> RECT {
        rect(self.right() + self.sc(89), self.sc(16 + SV - 30), self.right() + self.sc(170), self.sc(16 + SV))
    }

    fn sync_hex(&mut self) {
        self.hex = to_hex(self.color());
        self.hex_fresh = true;
    }

    fn drag_to(&mut self, x: i32, y: i32) {
        let f = |v: i32, lo: i32, hi: i32| ((v - lo) as f32 / (hi - lo - 1).max(1) as f32).clamp(0.0, 1.0);
        match self.drag {
            1 => {
                let r = self.sv_r();
                self.s = f(x, r.left, r.right);
                self.v = 1.0 - f(y, r.top, r.bottom);
            }
            2 => {
                let r = self.hue_r();
                self.h = f(y, r.top, r.bottom) * 359.99;
            }
            3 => {
                let r = self.alpha_r();
                self.a = ((1.0 - f(y, r.top, r.bottom)) * 255.0).round() as u32;
            }
            k @ 10..=13 => {
                let v = self.slider(k - 10).slider_at(x) as u32;
                let c = self.color();
                let c = match k {
                    10 => (c & 0xFF00_FFFF) | v << 16,
                    11 => (c & 0xFFFF_00FF) | v << 8,
                    12 => (c & 0xFFFF_FF00) | v,
                    _ => (c & 0x00FF_FFFF) | v << 24,
                };
                self.set_color(c);
            }
            _ => {}
        }
        self.sync_hex();
    }

    fn hit(&self, x: i32, y: i32) -> i32 {
        if pt_in(&self.sv_r(), x, y) {
            1
        } else if pt_in(&self.hue_r(), x, y) {
            2
        } else if pt_in(&self.alpha_r(), x, y) {
            3
        } else if pt_in(&self.hex_r(), x, y) {
            4
        } else if pt_in(&self.ok_r(), x, y) {
            5
        } else if pt_in(&self.cancel_r(), x, y) {
            6
        } else {
            (0..4).find(|&k| pt_in(&self.slider(k).r, x, y)).map(|k| 10 + k).unwrap_or(0)
        }
    }

    unsafe fn blit(dc: HDC, r: &RECT, px: &[u32], w: i32, h: i32) {
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        SetStretchBltMode(dc, COLORONCOLOR);
        StretchDIBits(dc, r.left, r.top, rw(r), rh(r), 0, 0, w, h, Some(px.as_ptr() as *const _), &bi, DIB_RGB_COLORS, SRCCOPY);
    }

    unsafe fn paint(&mut self, dc: HDC, rc: &RECT) {
        let th = self.th;
        gcore::fill(dc, rc, th.panel);
        // Saturation / value square for the current hue.
        const N: i32 = 128;
        if self.sv_cache.is_empty() || self.sv_hue != self.h {
            self.sv_cache.clear();
            for y in 0..N {
                for x in 0..N {
                    self.sv_cache.push(hsv_to_rgb(self.h, x as f32 / (N - 1) as f32, 1.0 - y as f32 / (N - 1) as f32));
                }
            }
            self.sv_hue = self.h;
        }
        let sv = self.sv_r();
        Self::blit(dc, &sv, &self.sv_cache, N, N);
        frame(dc, &sv, th.line);
        let (mx, my) = (sv.left + (self.s * (rw(&sv) - 1) as f32) as i32, sv.top + ((1.0 - self.v) * (rh(&sv) - 1) as f32) as i32);
        let m = self.sc(5);
        frame(dc, &rect(mx - m, my - m, mx + m + 1, my + m + 1), gcore::rgb(0, 0, 0));
        frame(dc, &rect(mx - m + 1, my - m + 1, mx + m, my + m), gcore::rgb(255, 255, 255));
        // Hue strip.
        let hue: Vec<u32> = (0..256).map(|i| hsv_to_rgb(i as f32 * 360.0 / 256.0, 1.0, 1.0)).collect();
        let hr = self.hue_r();
        Self::blit(dc, &hr, &hue, 1, 256);
        frame(dc, &hr, th.line);
        let hy = hr.top + (self.h / 360.0 * (rh(&hr) - 1) as f32) as i32;
        frame(dc, &rect(hr.left - 2, hy - 2, hr.right + 2, hy + 3), th.fg);
        // Alpha strip: the colour fading out over a checkerboard.
        let rgbc = hsv_to_rgb(self.h, self.s, self.v);
        let mut al = Vec::with_capacity(8 * 64);
        for y in 0..64u32 {
            for x in 0..8u32 {
                let base = if ((x / 4) + (y / 4)) % 2 == 0 { 0xFFFFFF } else { 0xC0C0C0 };
                al.push(crate::px::paint_s(0xFF00_0000 | base, rgbc, 255 - y * 255 / 63) & 0x00FF_FFFF);
            }
        }
        let ar = self.alpha_r();
        Self::blit(dc, &ar, &al, 8, 64);
        frame(dc, &ar, th.line);
        let ay = ar.top + ((255 - self.a) as f32 / 255.0 * (rh(&ar) - 1) as f32) as i32;
        frame(dc, &rect(ar.left - 2, ay - 2, ar.right + 2, ay + 3), th.fg);
        // New / old preview.
        let pr = self.prev_r();
        let mid = (pr.left + pr.right) / 2;
        ui::swatch(dc, &rect(pr.left, pr.top, mid, pr.bottom), self.color(), th.line);
        ui::swatch(dc, &rect(mid - 1, pr.top, pr.right, pr.bottom), self.old, th.line);
        // Hex field.
        let hx = self.hex_r();
        ui::text(dc, self.font, "Hex", &rect(self.right(), hx.top, hx.left, hx.bottom), th.dim, DT_LEFT);
        gcore::fill(dc, &hx, th.field);
        frame(dc, &hx, if self.hex_focus { th.accent } else { th.line });
        let tr = inset(&hx, self.sc(6));
        let shown = format!("#{}", self.hex);
        if self.hex_focus && self.hex_fresh {
            let w = ui::text_width(dc, self.font, &shown);
            gcore::fill(dc, &rect(tr.left - 2, hx.top + self.sc(4), tr.left + w + 2, hx.bottom - self.sc(4)), th.sel);
        }
        ui::text(dc, self.font, &shown, &rect(tr.left, hx.top, tr.right, hx.bottom), th.fg, DT_LEFT);
        for k in 0..4 {
            self.slider(k).draw(dc, self.font, &th, self.hot == 10 + k, self.dpi);
        }
        let (ok, ca) = (self.ok_r(), self.cancel_r());
        gcore::fill(dc, &ok, gcore::blend(th.accent, th.fg, if self.hot == 5 { 40 } else { 0 }));
        ui::text(dc, self.font, "OK", &ok, gcore::rgb(255, 255, 255), DT_CENTER);
        gcore::fill(dc, &ca, if self.hot == 6 { th.hover } else { th.field });
        frame(dc, &ca, th.line);
        ui::text(dc, self.font, "Cancel", &ca, th.fg, DT_CENTER);
    }
}

/// Pick a colour (straight 0xAARRGGBB). `None` = cancelled.
pub fn color_dialog(owner: HWND, title: &str, th: &Theme, initial: u32) -> Option<u32> {
    register();
    unsafe {
        let dpi = gcore::dpi(owner);
        let font = gcore::font(14 * dpi / 96, 400, gcore::UI_FACE);
        let mut st = ColorDlg { h: 0.0, s: 0.0, v: 0.0, a: 255, old: initial, hex: String::new(), hex_focus: false, hex_fresh: true, drag: 0, hot: 0, done: None, th: *th, font, dpi, sv_cache: Vec::new(), sv_hue: -1.0 };
        st.set_color(initial);
        st.sync_hex();
        let hwnd = make_dialog(COLOR_CLASS, owner, title, st.sc(SV + 104 + 170 + 16), st.sc(16 + SV + 16), th.dark);
        if hwnd.0.is_null() {
            let _ = DeleteObject(font.into());
            return None;
        }
        let p: *mut ColorDlg = &mut st;
        gcore::set_state(hwnd, p);
        modal(owner, hwnd, noactivate(), &mut || (*p).done.is_some());
        let _ = DeleteObject(font.into());
        if st.done == Some(true) {
            Some(st.color())
        } else {
            None
        }
    }
}

unsafe extern "system" fn color_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(st) = gcore::state::<ColorDlg>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    let redraw = || {
        let _ = InvalidateRect(Some(hwnd), None, false);
    };
    match msg {
        WM_PAINT => {
            let p = gcore::Paint::begin(hwnd);
            st.paint(p.dc, &p.rc);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let h = st.hit(x, y);
            st.hex_focus = h == 4;
            st.hex_fresh = true;
            match h {
                1..=3 | 10..=13 => {
                    st.drag = h;
                    SetCapture(hwnd);
                    st.drag_to(x, y);
                }
                5 => st.done = Some(true),
                6 => st.done = Some(false),
                _ => {}
            }
            redraw();
        }
        WM_MOUSEMOVE => {
            if st.drag != 0 {
                st.drag_to(x, y);
                redraw();
            } else {
                let h = st.hit(x, y);
                if h != st.hot {
                    st.hot = h;
                    redraw();
                }
            }
        }
        WM_LBUTTONUP => {
            if st.drag != 0 {
                st.drag = 0;
                let _ = ReleaseCapture();
            }
        }
        WM_CHAR => {
            let c = char::from_u32(wp.0 as u32).unwrap_or('\0');
            if st.hex_focus {
                if c == '\u{8}' {
                    if st.hex_fresh {
                        st.hex.clear();
                    } else {
                        st.hex.pop();
                    }
                    st.hex_fresh = false;
                } else if c.is_ascii_hexdigit() {
                    if st.hex_fresh {
                        st.hex.clear();
                    }
                    st.hex_fresh = false;
                    if st.hex.len() < 8 {
                        st.hex.push(c.to_ascii_uppercase());
                    }
                }
                // Apply as soon as it is a complete colour.
                if matches!(st.hex.len(), 6 | 8) {
                    if let Some(col) = parse_hex(&st.hex) {
                        st.set_color(col);
                    }
                }
                redraw();
            }
        }
        WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
            VK_RETURN => st.done = Some(true),
            VK_ESCAPE => st.done = Some(false),
            _ => {}
        },
        WM_CLOSE => {
            st.done = Some(false);
            return LRESULT(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}
