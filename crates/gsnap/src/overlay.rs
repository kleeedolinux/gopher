//! Region picker: the frozen screenshot shown dimmed in a topmost window covering the
//! virtual screen. Drag = rectangle, click = window under the cursor, Esc / right-click = cancel.

use crate::{to_image, window_bounds, Dib};
use gcore::windows::core::BOOL;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Dwm::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use std::ffi::c_void;

const CLASS: &str = "GopherSnapOverlay";
const CLICK_SLOP: i32 = 4;
const EMPTY: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };

struct State<'a> {
    shot: &'a Dib,
    dim: Dib,
    back: Dib,
    /// Candidate rectangles in image coordinates, topmost first (windows, then monitors).
    targets: Vec<RECT>,
    hover: Option<RECT>,
    anchor: Option<POINT>,
    sel: Option<RECT>,
    painted: RECT,
    font: HFONT,
    result: Option<RECT>,
}

impl State<'_> {
    fn active(&self) -> Option<RECT> {
        if self.anchor.is_some() {
            self.sel
        } else {
            self.hover
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<RECT> {
        self.targets.iter().copied().find(|r| gcore::pt_in(r, x, y))
    }

    fn label(&self, hwnd: HWND, a: &RECT) -> RECT {
        let (lw, lh, gap) = (gcore::sc(hwnd, 92), gcore::sc(hwnd, 22), 4);
        let mut top = a.top - lh - gap;
        let mut left = a.left;
        if top < 0 {
            top = a.top + gap;
            left += gap;
        }
        left = left.min(self.shot.w - lw).max(0);
        RECT { left, top, right: left + lw, bottom: top + lh }
    }

    /// Area touched by the current highlight (frame + label).
    fn extent(&self, hwnd: HWND) -> RECT {
        let Some(a) = self.active() else { return EMPTY };
        let mut r = RECT { left: a.left - 2, top: a.top - 2, right: a.right + 2, bottom: a.bottom + 2 };
        if self.anchor.is_some() {
            let l = self.label(hwnd, &a);
            r = RECT { left: r.left.min(l.left), top: r.top.min(l.top), right: r.right.max(l.right), bottom: r.bottom.max(l.bottom) };
        }
        r
    }

    unsafe fn refresh(&mut self, hwnd: HWND) {
        let now = self.extent(hwnd);
        let _ = InvalidateRect(Some(hwnd), Some(&self.painted), false);
        let _ = InvalidateRect(Some(hwnd), Some(&now), false);
        self.painted = now;
    }
}

struct Collect {
    vs: RECT,
    out: Vec<RECT>,
}

unsafe extern "system" fn enum_win(hwnd: HWND, lp: LPARAM) -> BOOL {
    let c = &mut *(lp.0 as *mut Collect);
    if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
        return BOOL(1);
    }
    let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
    if ex & WS_EX_TRANSPARENT.0 != 0 {
        return BOOL(1);
    }
    let mut cloaked = 0u32;
    let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked as *mut u32 as *mut c_void, 4);
    if cloaked != 0 {
        return BOOL(1);
    }
    if let Some(r) = window_bounds(hwnd).and_then(|r| to_image(&r, &c.vs)) {
        c.out.push(r);
    }
    BOOL(1)
}

unsafe extern "system" fn enum_mon(_: HMONITOR, _: HDC, r: *mut RECT, lp: LPARAM) -> BOOL {
    let c = &mut *(lp.0 as *mut Collect);
    if let Some(r) = r.as_ref().and_then(|r| to_image(r, &c.vs)) {
        c.out.push(r);
    }
    BOOL(1)
}

/// Lets the user pick a rectangle of `shot`. Returns it in image coordinates, None = cancelled.
pub fn pick(shot: &Dib, vs: &RECT) -> Option<RECT> {
    unsafe {
        // Window geometry is collected before our own window exists.
        let mut col = Collect { vs: *vs, out: Vec::new() };
        let lp = LPARAM(&mut col as *mut Collect as isize);
        let _ = EnumWindows(Some(enum_win), lp);
        let _ = EnumDisplayMonitors(None, None, Some(enum_mon), lp);

        let mut dim = Dib::new(shot.w, shot.h)?;
        for (d, s) in dim.pixels_mut().iter_mut().zip(shot.pixels()) {
            *d = (*s >> 1) & 0x007F_7F7F | 0xFF00_0000;
        }
        let back = Dib::new(shot.w, shot.h)?;

        let mut st = State {
            shot,
            dim,
            back,
            targets: col.out,
            hover: None,
            anchor: None,
            sel: None,
            painted: EMPTY,
            font: HFONT::default(),
            result: None,
        };
        let mut cur = POINT::default();
        if GetCursorPos(&mut cur).is_ok() {
            st.hover = st.hit(cur.x - vs.left, cur.y - vs.top);
        }

        gcore::register_class(CLASS, wndproc, WNDCLASS_STYLES(0));
        let hwnd = gcore::create_window(CLASS, "gsnap", WS_POPUP, WS_EX_TOPMOST | WS_EX_TOOLWINDOW, *vs, None);
        if hwnd.0.is_null() {
            return None;
        }
        st.font = gcore::font(gcore::sc(hwnd, 13), 400, gcore::UI_FACE);
        st.painted = st.extent(hwnd);
        gcore::set_state(hwnd, &mut st as *mut State);

        // Esc must work even if the shell does not let us take the foreground.
        let hotkey = RegisterHotKey(Some(hwnd), 1, MOD_NOREPEAT, VK_ESCAPE.0 as u32).is_ok();
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = UpdateWindow(hwnd);

        gcore::run_loop();

        if hotkey {
            let _ = UnregisterHotKey(Some(hwnd), 1);
        }
        gcore::set_state::<State>(hwnd, std::ptr::null_mut());
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        let _ = DeleteObject(st.font.into());
        st.result
    }
}

unsafe fn paint(hwnd: HWND, s: &State) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(hwnd, &mut ps);
    let r = ps.rcPaint;
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let b = s.back.dc;
    let saved = SaveDC(b);
    IntersectClipRect(b, r.left, r.top, r.right, r.bottom);
    let _ = BitBlt(b, r.left, r.top, w, h, Some(s.dim.dc), r.left, r.top, SRCCOPY);
    if let Some(a) = s.active() {
        let _ = BitBlt(b, a.left, a.top, a.right - a.left, a.bottom - a.top, Some(s.shot.dc), a.left, a.top, SRCCOPY);
        let frame = RECT { left: a.left - 1, top: a.top - 1, right: a.right + 1, bottom: a.bottom + 1 };
        FrameRect(b, &frame, HBRUSH(GetStockObject(WHITE_BRUSH).0));
        if s.anchor.is_some() {
            let l = s.label(hwnd, &a);
            gcore::fill(b, &l, gcore::rgb(24, 24, 24));
            let old = SelectObject(b, s.font.into());
            let t = format!("{} x {}", a.right - a.left, a.bottom - a.top);
            gcore::text(b, &t, &l, gcore::rgb(255, 255, 255), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(b, old);
        }
    }
    let _ = RestoreDC(b, saved);
    let _ = BitBlt(dc, r.left, r.top, w, h, Some(b), r.left, r.top, SRCCOPY);
    let _ = EndPaint(hwnd, &ps);
}

unsafe fn finish(hwnd: HWND, s: &mut State, result: Option<RECT>) {
    s.result = result;
    let _ = ReleaseCapture();
    let _ = DestroyWindow(hwnd);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_DESTROY {
        PostQuitMessage(0);
        return LRESULT(0);
    }
    let Some(s) = gcore::state::<State>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let x = gcore::lo(lp.0).clamp(0, s.shot.w - 1);
    let y = gcore::hi(lp.0).clamp(0, s.shot.h - 1);
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            paint(hwnd, s);
            LRESULT(0)
        }
        WM_SETCURSOR => {
            SetCursor(LoadCursorW(None, IDC_CROSS).ok());
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            SetCapture(hwnd);
            s.anchor = Some(POINT { x, y });
            s.sel = None;
            s.refresh(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if let Some(a) = s.anchor {
                let moved = (x - a.x).abs() > CLICK_SLOP || (y - a.y).abs() > CLICK_SLOP;
                if moved || s.sel.is_some() {
                    s.sel = Some(RECT { left: a.x.min(x), top: a.y.min(y), right: a.x.max(x) + 1, bottom: a.y.max(y) + 1 });
                    s.refresh(hwnd);
                }
            } else {
                let h = s.hit(x, y);
                if h != s.hover {
                    s.hover = h;
                    s.refresh(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if s.anchor.is_some() {
                // A drag yields the rectangle; a plain click yields the highlighted window.
                let r = s.sel.or(s.hover);
                finish(hwnd, s, r);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            // Capture taken away mid-drag: drop the drag, keep the overlay.
            if s.anchor.take().is_some() {
                s.sel = None;
                s.refresh(hwnd);
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_HOTKEY | WM_CLOSE => {
            finish(hwnd, s, None);
            LRESULT(0)
        }
        WM_KEYDOWN if wp.0 as u16 == VK_ESCAPE.0 => {
            finish(hwnd, s, None);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
