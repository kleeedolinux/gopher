//! The "show hidden icons" panel: tray icons that are not shown on the bar itself.
//! Mouse events are forwarded to the icon owners exactly like on the bar.
use crate::anim::{Fade, T_FADE};
use crate::taskbar;
use crate::tray;
use crate::ui::*;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, rect, sc, w, Paint};

struct Ov {
    hwnd: HWND,
    tip: HWND,
    tipbuf: Vec<u16>,
    /// Hovered icon (index into the taskbar's tray list).
    hover: Option<usize>,
    tracking: bool,
    /// Icon under a pressed left button (tray index, screen point): may become a drag.
    drag: Option<(usize, POINT)>,
    dragging: bool,
    fade: Fade,
}

static mut OV: Option<Ov> = None;
fn st() -> Option<&'static mut Ov> {
    unsafe { (*std::ptr::addr_of_mut!(OV)).as_mut() }
}

const COLS: i32 = 3;
const CELL: i32 = 24;
const PAD: i32 = 8;

/// Tray indices of the icons that live in the panel.
fn icons() -> Vec<usize> {
    taskbar::try_st().map(|t| t.tray_list(true)).unwrap_or_default()
}

fn cell_rect(s: &Ov, n: usize) -> RECT {
    let x = |v| sc(s.hwnd, v);
    let (c, r) = (n as i32 % COLS, n as i32 / COLS);
    rect(x(PAD) + c * x(CELL), x(PAD) + r * x(CELL), x(PAD) + (c + 1) * x(CELL), x(PAD) + (r + 1) * x(CELL))
}

fn hit(s: &Ov, x: i32, y: i32) -> Option<usize> {
    let list = icons();
    (0..list.len()).find(|&n| gcore::pt_in(&cell_rect(s, n), x, y)).and_then(|n| list.get(n).copied())
}

pub fn is_open() -> bool {
    st().is_some_and(|s| unsafe { IsWindowVisible(s.hwnd).as_bool() } && !s.fade.closing())
}

/// Is the screen point over the open panel?
pub unsafe fn contains(p: POINT) -> bool {
    let Some(s) = st() else { return false };
    let mut r = RECT::default();
    IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() && GetWindowRect(s.hwnd, &mut r).is_ok() && gcore::pt_in(&r, p.x, p.y)
}

pub fn hide() {
    if let Some(s) = st() {
        unsafe {
            if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
                s.fade.hide(); // fades out (or hides at once when animations are off)
                s.hover = None;
                taskbar::refresh_bar();
            }
        }
    }
}

/// Size the panel for its icons and put it above the arrow. False if there is nothing to show.
unsafe fn place(s: &mut Ov, show: bool) -> bool {
    let n = icons().len() as i32;
    if n == 0 {
        return false;
    }
    let x = |v| sc(s.hwnd, v);
    let rows = (n + COLS - 1) / COLS;
    let (wd, ht) = (x(PAD) * 2 + COLS * x(CELL), x(PAD) * 2 + rows * x(CELL));
    let a = taskbar::chevron_rect();
    let left = ((a.left + a.right) / 2 - wd / 2).min(GetSystemMetrics(SM_CXSCREEN) - wd).max(0);
    if show {
        s.fade.show(left, a.top - ht, wd, ht); // slides up and fades in
    } else {
        let _ = SetWindowPos(s.hwnd, Some(HWND_TOPMOST), left, a.top - ht, wd, ht, SWP_NOACTIVATE);
    }
    let _ = InvalidateRect(Some(s.hwnd), None, false);
    true
}

/// The set of overflow icons changed: follow it (and close when none are left).
pub unsafe fn sync() {
    let Some(s) = st() else { return };
    if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() && !place(s, false) {
        hide();
    }
}

pub unsafe fn toggle() {
    let Some(s) = st() else { return };
    if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
        return hide();
    }
    if place(s, true) {
        // The click on the arrow gives us the right to take the foreground; the panel then
        // closes by itself when it is deactivated (click elsewhere, an icon's menu...).
        force_foreground(s.hwnd);
        let _ = SetFocus(Some(s.hwnd));
        taskbar::refresh_bar();
    }
}

unsafe fn paint(s: &mut Ov) {
    let p = Paint::begin(s.hwnd);
    let dc = p.dc;
    let hw = s.hwnd;
    let x = |v| sc(hw, v);
    fill(dc, &p.rc, gcore::rgb(70, 70, 70));
    fill(dc, &rect(1, 1, p.rc.right - 1, p.rc.bottom - 1), gcore::rgb(43, 43, 43));
    let Some(t) = taskbar::try_st() else { return };
    let isz = x(16);
    for (n, k) in icons().into_iter().enumerate() {
        let r = cell_rect(s, n);
        if s.hover == Some(k) {
            fill(dc, &r, BG_HOVER);
        }
        if let Some(ic) = t.tray.get_mut(k) {
            tray::draw(ic, dc, r.left + (r.right - r.left - isz) / 2, r.top + (r.bottom - r.top - isz) / 2, isz);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            paint(s);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wp.0 == T_FADE => {
            s.fade.tick();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wp.0 & 0xffff == 0 {
                hide();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                hide();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !s.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                s.tracking = true;
            }
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            if let Some((_, from)) = s.drag {
                if !s.dragging && ((p.x - from.x).abs() > sc(hwnd, 6) || (p.y - from.y).abs() > sc(hwnd, 6)) {
                    s.dragging = true; // dragging an icon out, towards the bar
                    SetCursor(LoadCursorW(None, IDC_SIZEALL).ok());
                }
            }
            let h = hit(s, x, y);
            if h != s.hover {
                s.hover = h;
                SendMessageW(s.tip, TTM_POP, Some(WPARAM(0)), Some(LPARAM(0)));
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            if let (Some(k), false) = (h, s.dragging) {
                if let Some(ic) = taskbar::try_st().and_then(|t| t.tray.get(k)) {
                    tray::forward(ic, WM_MOUSEMOVE, p.x, p.y);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            if s.hover.take().is_some() {
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            s.drag = None;
            s.dragging = false;
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let mut p = POINT::default();
            let _ = GetCursorPos(&mut p);
            if msg == WM_LBUTTONUP {
                if let Some((k, _)) = s.drag.take() {
                    let was_drag = s.dragging;
                    s.dragging = false;
                    let _ = ReleaseCapture();
                    if was_drag {
                        taskbar::drop_from_panel(k, p); // dropped on the bar = pinned there
                        return LRESULT(0);
                    }
                }
            }
            if let Some(k) = hit(s, x, y) {
                let Some(t) = taskbar::try_st() else { return LRESULT(0) };
                if msg == WM_LBUTTONDOWN && t.shell_mode {
                    s.drag = Some((k, p));
                    SetCapture(hwnd);
                }
                if let Some(ic) = t.tray.get(k) {
                    tray::forward(ic, msg, p.x, p.y);
                }
            }
            LRESULT(0)
        }
        WM_NOTIFY => {
            if let Some(hdr) = (lp.0 as *const NMHDR).as_ref() {
                if hdr.code == TTN_GETDISPINFOW {
                    let di = &mut *(lp.0 as *mut NMTTDISPINFOW);
                    let tip = s.hover.and_then(|k| taskbar::try_st().and_then(|t| t.tray.get(k))).map(|ic| unsafe { tray::tip_of(ic) }).unwrap_or_default();
                    s.tipbuf = w(&tip);
                    di.lpszText = gcore::windows::core::PWSTR(s.tipbuf.as_mut_ptr());
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub unsafe fn create() {
    gcore::register_class("GopherTrayOverflow", wndproc, CS_DBLCLKS | CS_DROPSHADOW);
    let hwnd = gcore::create_window("GopherTrayOverflow", "", WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, rect(0, 0, 10, 10), None);
    *std::ptr::addr_of_mut!(OV) = Some(Ov { hwnd, tip: make_tooltip(hwnd), tipbuf: Vec::new(), hover: None, tracking: false, drag: None, dragging: false, fade: Fade::new(hwnd) });
}
