//! gflyout: on-demand taskbar flyouts (calendar / network / volume) for the Gopher shell.
//!
//! `gflyout.exe <calendar|network|volume> <x> <y> [--stay]`
//! x,y = screen coordinates of the bottom-right anchor. The process lives only while the
//! flyout is open, so it costs nothing while idle.
#![windows_subsystem = "windows"]

mod calendar;
mod network;
mod volume;

use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId};
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE, VK_RETURN};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, rgb, w};

// Win10 dark shell palette (same as gshell::ui).
pub const BG: COLORREF = rgb(31, 31, 31);
pub const BG_HOVER: COLORREF = rgb(58, 58, 58);
pub const BG_ACTIVE: COLORREF = rgb(76, 76, 76);
pub const FG: COLORREF = rgb(255, 255, 255);
pub const FG_DIM: COLORREF = rgb(170, 170, 170);
pub const BORDER: COLORREF = rgb(67, 67, 67);

/// Not exported by the enabled `windows` features (lives in Win32_UI_Controls).
pub const WM_MOUSELEAVE: u32 = 0x02A3;

const CLASS: &str = "GopherFlyout";
const LINK_H: i32 = 44;
const TIMER_CLOSE: usize = 0xC105;
/// How long the process lingers (hidden) after losing activation, so that a click on the
/// taskbar item that opened it is seen as "toggle off" instead of reopening the flyout.
const CLOSE_GRACE_MS: u32 = 350;

/// Fonts and scaling shared by the panels. Created once per process.
pub struct Ui {
    pub hwnd: HWND,
    pub dpi: i32,
    pub f_text: HFONT,
    pub f_small: HFONT,
    pub f_bold: HFONT,
    pub f_big: HFONT,
    pub f_huge: HFONT,
    pub f_icon: HFONT,
    pub f_icon_big: HFONT,
    pub accent: COLORREF,
}

impl Ui {
    /// Scale a 96-dpi value.
    pub fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }
    pub fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
    pub fn invalidate_rect(&self, r: &RECT) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), Some(r), false);
        }
    }
    /// Close the flyout now.
    pub fn close(&self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

/// Draw text with `font` (safe for empty strings, unlike a raw DrawTextW on an empty buffer).
pub unsafe fn txt(dc: HDC, font: HFONT, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    if s.is_empty() {
        return;
    }
    SelectObject(dc, font.into());
    gcore::text(dc, s, r, c, fmt);
}

/// One flyout kind. All sizes returned by `size` are 96-dpi units.
pub trait Panel {
    fn size(&self) -> (i32, i32);
    /// Label + URI of the bottom settings link.
    fn link(&self) -> (&'static str, &'static str);
    fn created(&mut self, _ui: &Ui) {}
    /// Paint the content area (everything above the link row).
    unsafe fn paint(&mut self, ui: &Ui, dc: HDC, rc: &RECT);
    /// Handle a message; `None` = not handled.
    unsafe fn msg(&mut self, ui: &Ui, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT>;
}

struct Frame {
    panel: Box<dyn Panel>,
    ui: Ui,
    link_hot: bool,
    tracking: bool,
    stay: bool,
}

fn link_rect(ui: &Ui) -> RECT {
    let rc = gcore::client(ui.hwnd);
    gcore::rect(rc.left + 1, rc.bottom - ui.s(LINK_H) - 1, rc.right - 1, rc.bottom - 1)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(f) = gcore::state::<Frame>(hwnd) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_PAINT => {
            let p = gcore::Paint::begin(hwnd);
            gcore::fill(p.dc, &p.rc, BG);
            let lr = link_rect(&f.ui);
            let content = gcore::rect(1, 1, p.rc.right - 1, lr.top);
            f.panel.paint(&f.ui, p.dc, &content);
            // bottom link
            gcore::fill(p.dc, &gcore::rect(lr.left, lr.top, lr.right, lr.top + 1), BORDER);
            if f.link_hot {
                gcore::fill(p.dc, &gcore::rect(lr.left, lr.top + 1, lr.right, lr.bottom), BG_HOVER);
            }
            let (label, _) = f.panel.link();
            let tr = gcore::rect(lr.left + f.ui.s(18), lr.top, lr.right - f.ui.s(12), lr.bottom);
            let c = gcore::blend(f.ui.accent, FG, 150);
            txt(p.dc, f.ui.f_text, label, &tr, c, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            // 1px frame
            for r in [
                gcore::rect(0, 0, p.rc.right, 1),
                gcore::rect(0, p.rc.bottom - 1, p.rc.right, p.rc.bottom),
                gcore::rect(0, 0, 1, p.rc.bottom),
                gcore::rect(p.rc.right - 1, 0, p.rc.right, p.rc.bottom),
            ] {
                gcore::fill(p.dc, &r, BORDER);
            }
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE => {
            if !f.tracking {
                let mut t = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                f.tracking = TrackMouseEvent(&mut t).is_ok();
            }
            let lr = link_rect(&f.ui);
            let hot = gcore::pt_in(&lr, gcore::lo(lp.0), gcore::hi(lp.0));
            if hot != f.link_hot {
                f.link_hot = hot;
                f.ui.invalidate_rect(&lr);
            }
        }
        WM_MOUSELEAVE => {
            f.tracking = false;
            if f.link_hot {
                f.link_hot = false;
                f.ui.invalidate_rect(&link_rect(&f.ui));
            }
        }
        WM_LBUTTONUP => {
            if gcore::pt_in(&link_rect(&f.ui), gcore::lo(lp.0), gcore::hi(lp.0)) && GetCapture() != hwnd {
                let (_, uri) = f.panel.link();
                gcore::open(uri);
                let _ = DestroyWindow(hwnd);
                return LRESULT(0);
            }
        }
        WM_KEYDOWN if wp.0 == VK_ESCAPE.0 as usize => {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xffff) as u32 == WA_INACTIVE && !f.stay {
                // Hide now, exit a moment later (see CLOSE_GRACE_MS).
                let _ = ShowWindow(hwnd, SW_HIDE);
                SetTimer(Some(hwnd), TIMER_CLOSE, CLOSE_GRACE_MS, None);
                return LRESULT(0);
            }
        }
        WM_TIMER if wp.0 == TIMER_CLOSE => {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    match f.panel.msg(&f.ui, msg, wp, lp) {
        Some(r) => r,
        None => DefWindowProcW(hwnd, msg, wp, lp),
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

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let kind = args.first().map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if !matches!(kind.as_str(), "calendar" | "network" | "volume") {
        gcore::msg_box(None, "Usage: gflyout <calendar|network|volume> <x> <y>", "gflyout", MB_OK | MB_ICONINFORMATION);
        return;
    }
    let stay = args.iter().any(|a| a == "--stay");
    let title = format!("gflyout-{kind}");

    unsafe {
        // Toggle: a second launch of the same kind closes the open one.
        let mname = w(&format!("Local\\GopherFlyout-{kind}"));
        let mutex = CreateMutexW(None, false, pcw(&mname));
        if mutex.is_err() || GetLastError() == ERROR_ALREADY_EXISTS {
            let (c, t) = (w(CLASS), w(&title));
            if let Ok(h) = FindWindowW(pcw(&c), pcw(&t)) {
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }

        let mut cur = POINT::default();
        let _ = GetCursorPos(&mut cur);
        let num = |i: usize, d: i32| args.get(i).and_then(|s| s.trim().parse::<i32>().ok()).unwrap_or(d);
        let anchor = POINT { x: num(1, cur.x), y: num(2, cur.y) };

        gcore::register_class(CLASS, wndproc, CS_DROPSHADOW);
        let hwnd = gcore::create_window(
            CLASS,
            &title,
            WS_POPUP | WS_CLIPCHILDREN,
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            gcore::rect(anchor.x - 10, anchor.y - 10, anchor.x, anchor.y),
            None,
        );
        if hwnd.is_invalid() {
            return;
        }

        // Place: bottom-right corner on the anchor, clamped to the monitor work area.
        let mon = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = if GetMonitorInfoW(mon, &mut mi).as_bool() {
            mi.rcWork
        } else {
            gcore::rect(0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN))
        };
        let dpi = gcore::dpi(hwnd);
        let px = |v: i32| v * dpi / 96;
        let ui = Ui {
            hwnd,
            dpi,
            f_text: gcore::font(px(15), 400, gcore::UI_FACE),
            f_small: gcore::font(px(13), 400, gcore::UI_FACE),
            f_bold: gcore::font(px(15), 600, gcore::UI_FACE),
            f_big: gcore::font(px(24), 400, gcore::UI_FACE),
            f_huge: gcore::font(px(46), 300, "Segoe UI Light"),
            f_icon: gcore::font(px(16), 400, gcore::ICON_FACE),
            f_icon_big: gcore::font(px(24), 400, gcore::ICON_FACE),
            accent: gcore::accent(),
        };
        let panel: Box<dyn Panel> = match kind.as_str() {
            "calendar" => Box::new(calendar::Calendar::new()),
            "network" => Box::new(network::Network::new()),
            _ => Box::new(volume::Volume::new()),
        };
        let (pw, ph) = panel.size();
        let (ww, wh) = (px(pw).min(work.right - work.left), (px(ph) + px(LINK_H)).min(work.bottom - work.top));
        let x = (anchor.x.min(work.right) - ww).max(work.left);
        let y = (anchor.y.min(work.bottom) - wh).max(work.top);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, ww, wh, SWP_NOACTIVATE);

        // Lives for the whole process; the OS reclaims it at exit.
        let frame = Box::into_raw(Box::new(Frame { panel, ui, link_hot: false, tracking: false, stay }));
        (*frame).panel.created(&(*frame).ui);
        gcore::set_state(hwnd, frame);

        let _ = ShowWindow(hwnd, SW_SHOW);
        force_foreground(hwnd);
        let _ = UpdateWindow(hwnd);

        // Message loop. Enter/Esc typed inside a child control go to the flyout itself.
        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            if m.message == WM_KEYDOWN
                && m.hwnd != hwnd
                && (m.wParam.0 == VK_ESCAPE.0 as usize || m.wParam.0 == VK_RETURN.0 as usize)
            {
                SendMessageW(hwnd, WM_KEYDOWN, Some(m.wParam), Some(m.lParam));
                continue;
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    // Do not wait for helper threads (network worker): the flyout is gone.
    std::process::exit(0);
}
