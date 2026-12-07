//! gsnap: on-demand screenshot tool (full / window / region). Captures, copies to the
//! clipboard, saves a PNG, shows a short toast and exits.
#![windows_subsystem = "windows"]

mod overlay;
mod output;
mod toast;

use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Dwm::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use std::ffi::c_void;

/// Top-down 32bpp DIB section selected into its own memory DC.
pub struct Dib {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Dib {
    pub fn new(w: i32, h: i32) -> Option<Dib> {
        if w <= 0 || h <= 0 {
            return None;
        }
        unsafe {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            };
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits: *mut c_void = std::ptr::null_mut();
            match CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bmp) if !bits.is_null() => {
                    let old = SelectObject(dc, bmp.into());
                    Some(Dib { dc, bmp, old, bits: bits as *mut u32, w, h })
                }
                _ => {
                    let _ = DeleteDC(dc);
                    None
                }
            }
        }
    }

    pub fn pixels(&self) -> &[u32] {
        unsafe { std::slice::from_raw_parts(self.bits, self.w as usize * self.h as usize) }
    }

    pub fn pixels_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.w as usize * self.h as usize) }
    }

    /// Copy of the sub-rectangle `r` (clipped to the image).
    pub fn crop(&self, r: &RECT) -> Option<Dib> {
        let (l, t) = (r.left.max(0), r.top.max(0));
        let (rt, b) = (r.right.min(self.w), r.bottom.min(self.h));
        let d = Dib::new(rt - l, b - t)?;
        unsafe {
            let _ = BitBlt(d.dc, 0, 0, d.w, d.h, Some(self.dc), l, t, SRCCOPY);
        }
        Some(d)
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

/// Virtual screen rectangle in physical pixels (origin may be negative).
fn virtual_screen() -> RECT {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT { left: x, top: y, right: x + GetSystemMetrics(SM_CXVIRTUALSCREEN), bottom: y + GetSystemMetrics(SM_CYVIRTUALSCREEN) }
    }
}

fn grab(vs: &RECT) -> Option<Dib> {
    let d = Dib::new(vs.right - vs.left, vs.bottom - vs.top)?;
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let ok = BitBlt(d.dc, 0, 0, d.w, d.h, Some(screen), vs.left, vs.top, SRCCOPY | CAPTUREBLT).is_ok();
        ReleaseDC(None, screen);
        if !ok {
            return None;
        }
    }
    Some(d)
}

/// Visible bounds of a window in screen coordinates (without the invisible resize borders).
pub fn window_bounds(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        let got = DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok();
        if (!got || r.right <= r.left || r.bottom <= r.top) && GetWindowRect(hwnd, &mut r).is_err() {
            return None;
        }
    }
    (r.right > r.left && r.bottom > r.top).then_some(r)
}

/// Screen rect -> image rect, clipped to the image. None if nothing is left.
pub fn to_image(r: &RECT, vs: &RECT) -> Option<RECT> {
    let c = RECT {
        left: r.left.max(vs.left) - vs.left,
        top: r.top.max(vs.top) - vs.top,
        right: r.right.min(vs.right) - vs.left,
        bottom: r.bottom.min(vs.bottom) - vs.top,
    };
    (c.right > c.left && c.bottom > c.top).then_some(c)
}

#[derive(PartialEq)]
enum Mode {
    Full,
    Window,
    Region,
}

fn main() {
    let mut mode = Mode::Region;
    let mut save = true;
    let mut file: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "full" => mode = Mode::Full,
            "window" => mode = Mode::Window,
            "region" => mode = Mode::Region,
            "--no-save" => save = false,
            "--file" => file = args.next(),
            _ => {}
        }
    }

    // Everything that depends on the live screen is read before any window of ours exists.
    let vs = virtual_screen();
    let fg = unsafe { GetForegroundWindow() };
    let Some(mut shot) = grab(&vs) else { std::process::exit(1) };
    // Screen blits leave the alpha byte undefined; make the image opaque.
    for p in shot.pixels_mut() {
        *p |= 0xFF00_0000;
    }

    let img = match mode {
        Mode::Full => shot,
        Mode::Window => {
            let r = if fg.0.is_null() { None } else { window_bounds(fg).and_then(|r| to_image(&r, &vs)) };
            match r.and_then(|r| shot.crop(&r)) {
                Some(c) => c,
                None => shot,
            }
        }
        Mode::Region => {
            let Some(r) = overlay::pick(&shot, &vs) else { return };
            let Some(c) = shot.crop(&r) else { return };
            c
        }
    };

    let copied = output::to_clipboard(&img);
    let mut saved: Option<String> = None;
    let mut failed = false;
    if save {
        match file.or_else(output::default_path) {
            Some(p) if output::save_png(&img, &p) => saved = Some(p),
            _ => failed = true,
        }
    }
    let msg = match (copied, saved.is_some(), failed) {
        (true, true, _) => "Screenshot copied and saved",
        (true, false, false) => "Screenshot copied",
        (true, false, true) => "Screenshot copied (save failed)",
        (false, true, _) => "Screenshot saved (clipboard busy)",
        (false, false, _) => "Screenshot failed",
    };
    toast::show(&img, msg, saved);
    if !copied && failed {
        std::process::exit(1);
    }
}
