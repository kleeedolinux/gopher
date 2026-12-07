//! Non-activating result toast in the bottom-right corner of the work area.

use crate::Dib;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use std::ffi::c_void;

const CLASS: &str = "GopherSnapToast";
const LIFETIME_MS: u32 = 3000;
const MA_NOACTIVATE: isize = 3;

struct State<'a> {
    img: &'a Dib,
    msg: &'a str,
    file: Option<String>,
    font: HFONT,
    small: HFONT,
}

/// Shows the toast and blocks until it has closed (timer or click).
pub fn show(img: &Dib, msg: &str, file: Option<String>) {
    unsafe {
        let mut wa = RECT::default();
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut wa as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_err()
            || wa.right <= wa.left
        {
            wa = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
        }
        gcore::register_class(CLASS, wndproc, WNDCLASS_STYLES(0));
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        // Created inside the work area so it gets that monitor's DPI, then sized.
        let seed = RECT { left: wa.right - 2, top: wa.bottom - 2, right: wa.right - 1, bottom: wa.bottom - 1 };
        let hwnd = gcore::create_window(CLASS, "gsnap", WS_POPUP, ex, seed, None);
        if hwnd.0.is_null() {
            return;
        }
        let (w, h, m) = (gcore::sc(hwnd, 320), gcore::sc(hwnd, 76), gcore::sc(hwnd, 12));
        let mut st = State {
            img,
            msg,
            file,
            font: gcore::font(gcore::sc(hwnd, 14), 600, gcore::UI_FACE),
            small: gcore::font(gcore::sc(hwnd, 12), 400, gcore::UI_FACE),
        };
        gcore::set_state(hwnd, &mut st as *mut State);
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), wa.right - w - m, wa.bottom - h - m, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        if SetTimer(Some(hwnd), 1, LIFETIME_MS, None) == 0 {
            // Without a timer the toast could never close: skip it.
            gcore::set_state::<State>(hwnd, std::ptr::null_mut());
            let _ = DestroyWindow(hwnd);
        }
        gcore::run_loop();
        gcore::set_state::<State>(hwnd, std::ptr::null_mut());
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        let _ = DeleteObject(st.font.into());
        let _ = DeleteObject(st.small.into());
    }
}

unsafe fn paint(hwnd: HWND, s: &State) {
    let p = gcore::Paint::begin(hwnd);
    let rc = p.rc;
    gcore::fill(p.dc, &rc, gcore::rgb(70, 70, 70));
    let inner = RECT { left: 1, top: 1, right: rc.right - 1, bottom: rc.bottom - 1 };
    gcore::fill(p.dc, &inner, gcore::rgb(32, 32, 32));

    // Thumbnail, aspect-fitted into a box on the left.
    let pad = gcore::sc(hwnd, 10);
    let (bw, bh) = (gcore::sc(hwnd, 84), rc.bottom - 2 * pad);
    let (iw, ih) = (s.img.w.max(1) as i64, s.img.h.max(1) as i64);
    let (mut tw, mut th) = (bw as i64, bw as i64 * ih / iw);
    if th > bh as i64 {
        th = bh as i64;
        tw = bh as i64 * iw / ih;
    }
    let (tw, th) = ((tw as i32).max(1), (th as i32).max(1));
    let (tx, ty) = (pad + (bw - tw) / 2, pad + (bh - th) / 2);
    SetStretchBltMode(p.dc, HALFTONE);
    let _ = SetBrushOrgEx(p.dc, 0, 0, None);
    let _ = StretchBlt(p.dc, tx, ty, tw, th, Some(s.img.dc), 0, 0, s.img.w, s.img.h, SRCCOPY);

    let left = pad + bw + pad;
    let mid = rc.bottom / 2;
    let name = s.file.as_deref().map(|f| f.rsplit(['\\', '/']).next().unwrap_or(f).to_string()).unwrap_or_default();
    let old = SelectObject(p.dc, s.font.into());
    if name.is_empty() {
        let r = RECT { left, top: pad, right: rc.right - pad, bottom: rc.bottom - pad };
        gcore::text(p.dc, s.msg, &r, gcore::rgb(255, 255, 255), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    } else {
        let r = RECT { left, top: pad, right: rc.right - pad, bottom: mid };
        gcore::text(p.dc, s.msg, &r, gcore::rgb(255, 255, 255), DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
        SelectObject(p.dc, s.small.into());
        let r = RECT { left, top: mid + gcore::sc(hwnd, 2), right: rc.right - pad, bottom: rc.bottom - pad };
        gcore::text(p.dc, &name, &r, gcore::rgb(170, 170, 170), DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
    }
    SelectObject(p.dc, old);
}

fn open_file(file: &str) {
    let viewer = gcore::sibling("gview.exe");
    if !(std::path::Path::new(&viewer).is_file() && gcore::shell_exec("open", &viewer, &format!("\"{file}\""), "")) {
        gcore::open(file);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
        WM_PAINT => {
            match gcore::state::<State>(hwnd) {
                Some(s) => paint(hwnd, s),
                None => return DefWindowProcW(hwnd, msg, wp, lp),
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let clickable = gcore::state::<State>(hwnd).is_some_and(|s| s.file.is_some());
            SetCursor(LoadCursorW(None, if clickable { IDC_HAND } else { IDC_ARROW }).ok());
            LRESULT(1)
        }
        WM_LBUTTONUP => {
            if let Some(f) = gcore::state::<State>(hwnd).and_then(|s| s.file.clone()) {
                open_file(&f);
            }
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_TIMER | WM_RBUTTONUP | WM_CLOSE => {
            let _ = KillTimer(Some(hwnd), 1);
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
