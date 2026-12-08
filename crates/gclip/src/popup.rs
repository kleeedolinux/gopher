//! The Win+V popup: list of history cards, newest first.
use crate::hist::Data;
use crate::i18n::tr;
use crate::{app, clip};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, pt_in, rect, rgb, w};
use std::sync::atomic::{AtomicBool, Ordering};

const WM_MOUSELEAVE: u32 = 0x02A3;
const TITLE: &str = "Clipboard";

// 96-dpi layout units
const W: i32 = 360;
const HEADER: i32 = 48;
const MAX_H: i32 = 520;
const EMPTY_H: i32 = 220;
const SIDE: i32 = 10;
const GAP: i32 = 6;
const BTN: i32 = 28;
/// Largest thumbnail: card width minus padding and the pin / delete buttons.
pub const THUMB_W: i32 = W - 2 * SIDE - 16 - 2 * BTN - 4;
pub const THUMB_H: i32 = 120;

struct Pal {
    bg: COLORREF,
    card: COLORREF,
    hot: COLORREF,
    press: COLORREF,
    fg: COLORREF,
    dim: COLORREF,
    border: COLORREF,
}

fn pal(dark: bool) -> Pal {
    if dark {
        // Win10 dark shell palette (same family as gflyout).
        Pal { bg: rgb(31, 31, 31), card: rgb(43, 43, 43), hot: rgb(58, 58, 58), press: rgb(76, 76, 76), fg: rgb(255, 255, 255), dim: rgb(170, 170, 170), border: rgb(67, 67, 67) }
    } else {
        Pal { bg: rgb(242, 242, 242), card: rgb(255, 255, 255), hot: rgb(229, 229, 229), press: rgb(204, 204, 204), fg: rgb(0, 0, 0), dim: rgb(96, 96, 96), border: rgb(204, 204, 204) }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hit {
    None,
    Card(usize),
    Pin(usize),
    Del(usize),
    Clear,
    More,
    TurnOn,
}

impl Hit {
    fn card(self) -> Option<usize> {
        match self {
            Hit::Card(i) | Hit::Pin(i) | Hit::Del(i) => Some(i),
            _ => None,
        }
    }
}

struct Pop {
    hwnd: HWND,
    dpi: i32,
    pal: Pal,
    accent: COLORREF,
    f_title: HFONT,
    f_text: HFONT,
    f_icon: HFONT,
    line_h: i32,
    clear_w: i32,
    /// (top, height) of each card in content coordinates.
    rows: Vec<(i32, i32)>,
    content_h: i32,
    scroll: i32,
    sel: Option<usize>,
    hot: Hit,
    down: Hit,
    tracking: bool,
    menu: bool,
    closing: bool,
}

impl Pop {
    fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }
    fn list_rect(&self) -> RECT {
        let rc = gcore::client(self.hwnd);
        rect(1, self.s(HEADER), rc.right - 1, rc.bottom - 1)
    }
    fn more_rect(&self) -> RECT {
        let rc = gcore::client(self.hwnd);
        rect(rc.right - self.s(44), self.s(8), rc.right - self.s(8), self.s(40))
    }
    fn clear_rect(&self) -> RECT {
        let m = self.more_rect();
        rect(m.left - self.s(8) - self.clear_w - self.s(12), m.top, m.left - self.s(8), m.bottom)
    }
    fn turn_on_rect(&self) -> RECT {
        let l = self.list_rect();
        let (cx, top) = ((l.left + l.right) / 2, l.top + self.s(104));
        rect(cx - self.s(60), top, cx + self.s(60), top + self.s(32))
    }
    fn card_rect(&self, i: usize) -> RECT {
        let l = self.list_rect();
        let (top, h) = self.rows.get(i).copied().unwrap_or((0, 0));
        let y = l.top + top - self.scroll;
        rect(self.s(SIDE), y, l.right - self.s(SIDE) + 1, y + h)
    }
    fn del_rect(&self, c: &RECT) -> RECT {
        rect(c.right - self.s(BTN + 2), c.top + self.s(2), c.right - self.s(2), c.top + self.s(BTN + 2))
    }
    fn pin_rect(&self, c: &RECT) -> RECT {
        let d = self.del_rect(c);
        rect(d.left - self.s(BTN), d.top, d.left, d.bottom)
    }
    fn max_scroll(&self) -> i32 {
        let l = self.list_rect();
        (self.content_h - (l.bottom - l.top)).max(0)
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        let a = app();
        if pt_in(&self.more_rect(), x, y) {
            return Hit::More;
        }
        if !a.enabled {
            return if pt_in(&self.turn_on_rect(), x, y) { Hit::TurnOn } else { Hit::None };
        }
        if a.hist.len() > 0 && pt_in(&self.clear_rect(), x, y) {
            return Hit::Clear;
        }
        if !pt_in(&self.list_rect(), x, y) {
            return Hit::None;
        }
        for i in 0..self.rows.len() {
            let c = self.card_rect(i);
            if pt_in(&c, x, y) {
                return if pt_in(&self.del_rect(&c), x, y) {
                    Hit::Del(i)
                } else if pt_in(&self.pin_rect(&c), x, y) {
                    Hit::Pin(i)
                } else {
                    Hit::Card(i)
                };
            }
        }
        Hit::None
    }

    /// Measure the cards. Text cards are 1 to 3 lines tall, image cards fit their thumbnail.
    unsafe fn layout(&mut self) {
        let a = app();
        let rc = gcore::client(self.hwnd);
        let text_w = rc.right - 2 * self.s(SIDE) - self.s(12) - self.s(2 * BTN + 8);
        let dc = GetDC(Some(self.hwnd));
        let old = SelectObject(dc, self.f_text.into());
        self.rows.clear();
        let mut y = self.s(2);
        for e in a.hist.entries() {
            let h = match &e.data {
                Data::Text(_) => {
                    let mut buf: Vec<u16> = e.preview.encode_utf16().collect();
                    let mut r = rect(0, 0, text_w, 0);
                    let th = if buf.is_empty() {
                        self.line_h
                    } else {
                        DrawTextW(dc, &mut buf, &mut r, DT_CALCRECT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX)
                    };
                    th.clamp(self.line_h, 3 * self.line_h) + 2 * self.s(12)
                }
                Data::Image { thumb: Some(t), .. } => (t.h as i32).max(self.s(BTN)) + 2 * self.s(8),
                Data::Image { .. } => self.line_h + 2 * self.s(12),
            };
            self.rows.push((y, h));
            y += h + self.s(GAP);
        }
        SelectObject(dc, old);
        ReleaseDC(Some(self.hwnd), dc);
        self.content_h = if self.rows.is_empty() { 0 } else { y - self.s(GAP) + self.s(SIDE) };
        self.sel = match (self.sel, self.rows.len()) {
            (_, 0) => None,
            (Some(i), n) => Some(i.min(n - 1)),
            (None, _) => None,
        };
        self.scroll = self.scroll.clamp(0, self.max_scroll());
    }

    fn ensure_visible(&mut self, i: usize) {
        let Some(&(top, h)) = self.rows.get(i) else { return };
        let l = self.list_rect();
        let view = l.bottom - l.top;
        if top - self.s(GAP) < self.scroll {
            self.scroll = top - self.s(GAP);
        } else if top + h + self.s(SIDE) > self.scroll + view {
            self.scroll = top + h + self.s(SIDE) - view;
        }
        self.scroll = self.scroll.clamp(0, self.max_scroll());
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

unsafe fn txt(dc: HDC, font: HFONT, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    SelectObject(dc, font.into());
    gcore::text(dc, s, r, c, fmt);
}

unsafe fn frame(dc: HDC, r: &RECT, t: i32, c: COLORREF) {
    gcore::fill(dc, &rect(r.left, r.top, r.right, r.top + t), c);
    gcore::fill(dc, &rect(r.left, r.bottom - t, r.right, r.bottom), c);
    gcore::fill(dc, &rect(r.left, r.top, r.left + t, r.bottom), c);
    gcore::fill(dc, &rect(r.right - t, r.top, r.right, r.bottom), c);
}

unsafe fn paint(p: &Pop, dc: HDC, rc: &RECT) {
    let a = app();
    let pl = &p.pal;
    gcore::fill(dc, rc, pl.bg);

    // header
    let tr_ = rect(p.s(16), 0, rc.right - p.s(52), p.s(HEADER));
    txt(dc, p.f_title, tr(TITLE), &tr_, pl.fg, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
    let more = p.more_rect();
    if p.hot == Hit::More {
        gcore::fill(dc, &more, if p.down == Hit::More { pl.press } else { pl.hot });
    }
    txt(dc, p.f_icon, "\u{E712}", &more, pl.fg, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
    if a.enabled && a.hist.len() > 0 {
        let link = gcore::blend(p.accent, pl.fg, if p.hot == Hit::Clear { 60 } else { 140 });
        txt(dc, p.f_text, tr("Clear all"), &p.clear_rect(), link, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
    }

    let list = p.list_rect();
    let mid = |top: i32, h: i32| rect(list.left + p.s(24), list.top + p.s(top), list.right - p.s(24), list.top + p.s(top + h));
    if !a.enabled {
        txt(dc, p.f_title, tr("Clipboard history is off"), &mid(36, 24), pl.fg, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS);
        txt(dc, p.f_text, tr("Nothing you copy is being kept."), &mid(62, 22), pl.dim, DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_END_ELLIPSIS);
        let b = p.turn_on_rect();
        let hot = p.hot == Hit::TurnOn;
        gcore::fill(dc, &b, if hot { gcore::blend(p.accent, rgb(255, 255, 255), 40) } else { p.accent });
        txt(dc, p.f_text, tr("Turn on"), &b, rgb(255, 255, 255), DT_SINGLELINE | DT_CENTER | DT_VCENTER);
    } else if a.hist.len() == 0 {
        txt(dc, p.f_title, tr("Nothing here yet"), &mid(48, 24), pl.fg, DT_SINGLELINE | DT_CENTER | DT_VCENTER);
        txt(dc, p.f_text, tr("Copy something and it will show up here."), &mid(74, 44), pl.dim, DT_CENTER | DT_WORDBREAK);
    } else {
        let saved = SaveDC(dc);
        IntersectClipRect(dc, list.left, list.top, list.right, list.bottom);
        for (i, e) in a.hist.entries().iter().enumerate() {
            let c = p.card_rect(i);
            if c.bottom <= list.top || c.top >= list.bottom {
                continue;
            }
            let hot = p.hot.card() == Some(i);
            let active = hot || p.sel == Some(i);
            let bg = if hot { pl.hot } else { pl.card };
            gcore::fill(dc, &c, bg);
            match &e.data {
                Data::Text(_) => {
                    let r = rect(c.left + p.s(12), c.top + p.s(12), c.right - p.s(2 * BTN + 8), c.bottom - p.s(12));
                    txt(dc, p.f_text, &e.preview, &r, pl.fg, DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS);
                }
                Data::Image { thumb: Some(t), .. } => {
                    let bi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: t.w as i32,
                            biHeight: -(t.h as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    if t.bgra.len() >= (t.w * t.h * 4) as usize {
                        StretchDIBits(dc, c.left + p.s(8), c.top + p.s(8), t.w as i32, t.h as i32, 0, 0, t.w as i32, t.h as i32, Some(t.bgra.as_ptr() as *const _), &bi, DIB_RGB_COLORS, SRCCOPY);
                    }
                }
                Data::Image { w: iw, h: ih, .. } => {
                    let label = if *iw > 0 { format!("{} {} x {}", tr("Image"), iw, ih) } else { tr("Image").to_string() };
                    let r = rect(c.left + p.s(12), c.top, c.right - p.s(2 * BTN + 8), c.bottom);
                    txt(dc, p.f_text, &label, &r, pl.dim, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                }
            }
            let (dr, pr) = (p.del_rect(&c), p.pin_rect(&c));
            if active {
                gcore::fill(dc, &dr, if p.hot == Hit::Del(i) { pl.press } else { bg });
                gcore::fill(dc, &pr, if p.hot == Hit::Pin(i) { pl.press } else { bg });
                txt(dc, p.f_icon, "\u{E711}", &dr, pl.fg, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                txt(dc, p.f_icon, if e.pinned { "\u{E840}" } else { "\u{E718}" }, &pr, if e.pinned { p.accent_fg() } else { pl.fg }, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            } else if e.pinned {
                gcore::fill(dc, &dr, bg);
                txt(dc, p.f_icon, "\u{E840}", &dr, p.accent_fg(), DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            }
            if p.sel == Some(i) {
                frame(dc, &c, p.s(2).max(1), p.accent);
            }
        }
        let _ = RestoreDC(dc, saved);
        // scroll indicator
        let view = list.bottom - list.top;
        if p.content_h > view {
            let th = (view * view / p.content_h).max(p.s(24));
            let ty = list.top + (view - th) * p.scroll / p.max_scroll().max(1);
            gcore::fill(dc, &rect(list.right - p.s(5), ty, list.right - p.s(2), ty + th), pl.dim);
        }
    }
    frame(dc, rc, 1, pl.border);
}

impl Pop {
    /// Accent colour readable on the card background.
    fn accent_fg(&self) -> COLORREF {
        gcore::blend(self.accent, self.pal.fg, 90)
    }
}

unsafe fn force_foreground(hwnd: HWND) {
    if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
        return;
    }
    let fg = GetForegroundWindow();
    let me = GetCurrentThreadId();
    let other = GetWindowThreadProcessId(fg, None);
    if other != 0 && other != me {
        let _ = AttachThreadInput(me, other, true);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = AttachThreadInput(me, other, false);
    }
}

/// Screen point to anchor the popup on: the text caret of the focused window, else the mouse.
/// Returns (x, y, gap below the anchor).
unsafe fn anchor(fg: HWND) -> (i32, i32, i32) {
    let tid = GetWindowThreadProcessId(fg, None);
    let mut gi = GUITHREADINFO { cbSize: std::mem::size_of::<GUITHREADINFO>() as u32, ..Default::default() };
    if tid != 0 && GetGUIThreadInfo(tid, &mut gi).is_ok() && !gi.hwndCaret.is_invalid() {
        let r = gi.rcCaret;
        if r.bottom > r.top {
            let mut pt = POINT { x: r.left, y: r.top };
            if ClientToScreen(gi.hwndCaret, &mut pt).as_bool() {
                return (pt.x, pt.y, r.bottom - r.top + 6);
            }
        }
    }
    let mut cur = POINT::default();
    let _ = GetCursorPos(&mut cur);
    (cur.x, cur.y, 12)
}

fn class() -> &'static str {
    if app().test {
        "GopherClipPopupTest"
    } else {
        "GopherClipPopup"
    }
}

/// Win+V / `--open`: show the popup, or close it when it is already open.
pub unsafe fn toggle() {
    let a = app();
    if !a.popup.is_invalid() {
        close(true);
        return;
    }
    static REGISTERED: AtomicBool = AtomicBool::new(false);
    if !REGISTERED.swap(true, Ordering::Relaxed) {
        gcore::register_class(class(), wndproc, CS_DROPSHADOW);
    }
    a.prev_fg = GetForegroundWindow();
    // The test instance stays off-screen unless told where to go, and never takes the focus.
    let (ax, ay, gap) = match (a.at, a.test) {
        (Some((x, y)), _) => (x, y, 12),
        (None, true) => (-30000, -30000, 0),
        (None, false) => anchor(a.prev_fg),
    };
    let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | if a.test { WS_EX_NOACTIVATE } else { WINDOW_EX_STYLE(0) };
    let hwnd = gcore::create_window(class(), tr(TITLE), WS_POPUP, ex, rect(ax, ay, ax + 10, ay + 10), None);
    if hwnd.is_invalid() {
        return;
    }
    let dpi = gcore::dpi(hwnd);
    let px = |v: i32| v * dpi / 96;
    let dark = a.theme.unwrap_or_else(gcore::is_dark);
    let mut p = Box::new(Pop {
        hwnd,
        dpi,
        pal: pal(dark),
        accent: gcore::accent(),
        f_title: gcore::font(px(16), 600, gcore::UI_FACE),
        f_text: gcore::font(px(14), 400, gcore::UI_FACE),
        f_icon: gcore::font(px(13), 400, gcore::ICON_FACE),
        line_h: px(19),
        clear_w: px(80),
        rows: Vec::new(),
        content_h: 0,
        scroll: 0,
        sel: None,
        hot: Hit::None,
        down: Hit::None,
        tracking: false,
        menu: false,
        closing: false,
    });
    // real text metrics
    let dc = GetDC(Some(hwnd));
    let old = SelectObject(dc, p.f_text.into());
    let mut tm = TEXTMETRICW::default();
    if GetTextMetricsW(dc, &mut tm).as_bool() {
        p.line_h = tm.tmHeight;
    }
    let label: Vec<u16> = tr("Clear all").encode_utf16().collect();
    let mut sz = SIZE::default();
    if GetTextExtentPoint32W(dc, &label, &mut sz).as_bool() {
        p.clear_w = sz.cx;
    }
    SelectObject(dc, old);
    ReleaseDC(Some(hwnd), dc);

    // size: full width first so the layout can measure, then the height the content needs
    let mon = MonitorFromPoint(POINT { x: ax, y: ay }, MONITOR_DEFAULTTONEAREST);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let work = if GetMonitorInfoW(mon, &mut mi).as_bool() {
        mi.rcWork
    } else {
        rect(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
    };
    let ww = px(W).min(work.right - work.left);
    let _ = SetWindowPos(hwnd, None, 0, 0, ww, px(MAX_H), SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    p.layout();
    if !p.rows.is_empty() {
        p.sel = Some(0);
    }
    let wanted = if p.rows.is_empty() { px(EMPTY_H) } else { px(HEADER) + p.content_h + 1 };
    let wh = wanted.clamp(px(140), px(MAX_H)).min(work.bottom - work.top);
    let (x, y) = if a.test && a.at.is_none() {
        (ax, ay)
    } else {
        crate::hist::place(ax, ay, gap, ww, wh, (work.left, work.top, work.right, work.bottom))
    };
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, ww, wh, SWP_NOACTIVATE);

    gcore::modern_menus(dark);
    gcore::set_state(hwnd, Box::into_raw(p));
    a.popup = hwnd;
    if a.test {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    } else {
        let _ = ShowWindow(hwnd, SW_SHOW);
        force_foreground(hwnd);
    }
    let _ = UpdateWindow(hwnd);
}

/// Close the popup. `restore` gives the foreground back to the window that had it.
pub unsafe fn close(restore: bool) {
    let a = app();
    let hwnd = a.popup;
    if hwnd.is_invalid() {
        return;
    }
    if let Some(p) = gcore::state::<Pop>(hwnd) {
        if p.closing {
            return;
        }
        p.closing = true;
    }
    let _ = DestroyWindow(hwnd);
    if restore && !a.test && !a.prev_fg.is_invalid() && IsWindow(Some(a.prev_fg)).as_bool() {
        let _ = SetForegroundWindow(a.prev_fg);
    }
}

/// The history or the setting changed: re-measure and repaint an open popup.
pub unsafe fn refresh() {
    let hwnd = app().popup;
    if hwnd.is_invalid() {
        return;
    }
    if let Some(p) = gcore::state::<Pop>(hwnd) {
        p.hot = Hit::None;
        p.layout();
        p.invalidate();
    }
}

/// `--test --hover N`: show card N as if the mouse were over it (for screenshots).
pub unsafe fn test_hover(i: usize) {
    if let Some(p) = gcore::state::<Pop>(app().popup) {
        p.hot = if i < p.rows.len() { Hit::Card(i) } else { Hit::None };
        p.invalidate();
    }
}

/// Put entry `i` on the clipboard, close, and paste it into the window that had the focus.
unsafe fn choose(i: usize) {
    let a = app();
    let Some(e) = a.hist.entries().get(i) else { return };
    let id = e.id;
    // The test instance never touches the real clipboard.
    let ok = a.test || clip::write(a.hwnd, &a.fmts, &e.data);
    if ok {
        a.hist.move_to_top(id);
        a.chosen += 1;
    }
    let target = a.prev_fg;
    close(false);
    if ok {
        crate::paste_into(target);
    }
}

unsafe fn menu(p: &mut Pop) {
    let a = app();
    let Ok(m) = CreatePopupMenu() else { return };
    let label = w(tr(if a.enabled { "Turn off clipboard history" } else { "Turn on clipboard history" }));
    let _ = AppendMenuW(m, MF_STRING, 1, pcw(&label));
    let r = p.more_rect();
    let mut pt = POINT { x: r.right, y: r.bottom };
    let _ = ClientToScreen(p.hwnd, &mut pt);
    p.menu = true;
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_TOPALIGN, pt.x, pt.y, None, p.hwnd, None);
    p.menu = false;
    let _ = DestroyMenu(m);
    if cmd.0 == 1 {
        crate::set_enabled(!a.enabled);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(p) = gcore::state::<Pop>(hwnd) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let a = app();
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            let g = gcore::Paint::begin(hwnd);
            paint(p, g.dc, &g.rc);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            if !p.tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                p.tracking = TrackMouseEvent(&mut t).is_ok();
            }
            let h = p.hit(x, y);
            if h != p.hot {
                p.hot = h;
                p.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            p.tracking = false;
            if p.hot != Hit::None {
                p.hot = Hit::None;
                p.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            p.down = p.hit(x, y);
            p.invalidate();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let h = p.hit(x, y);
            let down = std::mem::replace(&mut p.down, Hit::None);
            if h != down {
                p.invalidate();
                return LRESULT(0);
            }
            let id = |i: usize| a.hist.entries().get(i).map(|e| e.id);
            match h {
                Hit::Card(i) => choose(i), // closes the popup: `p` is gone after this
                Hit::Pin(i) => {
                    if let Some(id) = id(i) {
                        a.hist.toggle_pin(id);
                        p.invalidate();
                    }
                }
                Hit::Del(i) => {
                    if let Some(id) = id(i) {
                        a.hist.remove(id);
                        refresh();
                    }
                }
                Hit::Clear => {
                    a.hist.clear();
                    refresh();
                }
                Hit::More => menu(p),
                Hit::TurnOn => crate::set_enabled(true),
                Hit::None => {}
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xffff) as i16 as i32;
            let s = (p.scroll - delta * p.s(60) / 120).clamp(0, p.max_scroll());
            if s != p.scroll {
                p.scroll = s;
                // the card under the stationary mouse changed
                let mut pt = POINT { x, y };
                let _ = ScreenToClient(hwnd, &mut pt);
                p.hot = p.hit(pt.x, pt.y);
                p.invalidate();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let k = wp.0 as u16;
            let n = p.rows.len();
            let go = |p: &mut Pop, i: usize| {
                p.sel = Some(i);
                p.ensure_visible(i);
                p.invalidate();
            };
            if k == VK_ESCAPE.0 {
                close(true);
            } else if n == 0 {
            } else if k == VK_DOWN.0 {
                go(p, p.sel.map_or(0, |i| (i + 1).min(n - 1)));
            } else if k == VK_UP.0 {
                go(p, p.sel.map_or(0, |i| i.saturating_sub(1)));
            } else if k == VK_HOME.0 {
                go(p, 0);
            } else if k == VK_END.0 {
                go(p, n - 1);
            } else if k == VK_RETURN.0 {
                if let Some(i) = p.sel {
                    choose(i);
                }
            } else if k == VK_DELETE.0 {
                if let Some(id) = p.sel.and_then(|i| a.hist.entries().get(i)).map(|e| e.id) {
                    a.hist.remove(id);
                    refresh();
                    if let Some(p) = gcore::state::<Pop>(hwnd) {
                        if let Some(i) = p.sel {
                            p.ensure_visible(i);
                        }
                    }
                }
            } else if k == b'P' as u16 {
                if let Some(id) = p.sel.and_then(|i| a.hist.entries().get(i)).map(|e| e.id) {
                    a.hist.toggle_pin(id);
                    p.invalidate();
                }
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xffff) as u32 == WA_INACTIVE && !p.menu && !p.closing && !a.test {
                close(false);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE if a.test => LRESULT(MA_NOACTIVATE as isize),
        WM_DESTROY => {
            a.popup = HWND::default();
            gcore::set_state::<Pop>(hwnd, std::ptr::null_mut());
            let p = Box::from_raw(p as *mut Pop);
            for f in [p.f_title, p.f_text, p.f_icon] {
                let _ = DeleteObject(f.into());
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
