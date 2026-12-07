//! Colors of the light / dark themes, dark-mode plumbing and small GDI helpers.
use std::ffi::c_void;

use gcore::windows::core::{PCSTR, PCWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use gcore::windows::Win32::UI::Controls::SetWindowTheme;
use gcore::{pcw, rect, rgb, w};

/// Colors of the current theme.
#[derive(Clone, Copy)]
pub struct Pal {
    /// Content background (file list, tree, home view).
    pub bg: COLORREF,
    /// Command bar, navigation row, status bar.
    pub chrome: COLORREF,
    /// Tab strip behind the tabs.
    pub strip: COLORREF,
    /// Background of the address / search / file-name boxes.
    pub field: COLORREF,
    /// Border of those boxes.
    pub border: COLORREF,
    /// Thin separators.
    pub line: COLORREF,
    pub text: COLORREF,
    /// Date / type / size columns of the list.
    pub sub: COLORREF,
    /// Secondary text.
    pub dim: COLORREF,
    /// Disabled glyphs and text.
    pub off: COLORREF,
    /// Hover background on chrome.
    pub hot: COLORREF,
    pub press: COLORREF,
    /// Hover / selection of tiles on the content background.
    pub tile_hot: COLORREF,
    pub tile_sel: COLORREF,
    pub tile_edge: COLORREF,
    /// Focus borders, default button, busy bar.
    pub accent: COLORREF,
    pub accent_text: COLORREF,
    /// Capacity bars.
    pub bar_bg: COLORREF,
    pub bar_fill: COLORREF,
    pub bar_full: COLORREF,
}

impl Default for Pal {
    fn default() -> Pal {
        pal(false)
    }
}

pub fn pal(dark: bool) -> Pal {
    if dark {
        Pal {
            bg: rgb(25, 25, 25),
            chrome: rgb(32, 32, 32),
            strip: rgb(16, 16, 16),
            field: rgb(25, 25, 25),
            border: rgb(68, 68, 68),
            line: rgb(48, 48, 48),
            text: rgb(255, 255, 255),
            sub: rgb(200, 200, 200),
            dim: rgb(160, 160, 160),
            off: rgb(96, 96, 96),
            hot: rgb(56, 56, 56),
            press: rgb(72, 72, 72),
            tile_hot: rgb(51, 51, 51),
            tile_sel: rgb(70, 70, 70),
            tile_edge: rgb(98, 98, 98),
            accent: rgb(76, 160, 228),
            accent_text: rgb(0, 0, 0),
            bar_bg: rgb(60, 60, 60),
            bar_fill: rgb(38, 160, 218),
            bar_full: rgb(218, 59, 59),
        }
    } else {
        Pal {
            bg: rgb(255, 255, 255),
            chrome: rgb(245, 246, 247),
            strip: rgb(225, 227, 230),
            field: rgb(255, 255, 255),
            border: rgb(205, 205, 205),
            line: rgb(226, 227, 229),
            text: rgb(0, 0, 0),
            sub: rgb(100, 100, 100),
            dim: rgb(96, 96, 96),
            off: rgb(170, 170, 170),
            hot: rgb(226, 229, 233),
            press: rgb(205, 210, 216),
            tile_hot: rgb(229, 243, 255),
            tile_sel: rgb(204, 232, 255),
            tile_edge: rgb(153, 209, 255),
            accent: rgb(0, 120, 215),
            accent_text: rgb(255, 255, 255),
            bar_bg: rgb(230, 230, 230),
            bar_fill: rgb(38, 160, 218),
            bar_full: rgb(218, 38, 38),
        }
    }
}

unsafe fn ux(ordinal: usize) -> Option<unsafe extern "system" fn() -> isize> {
    let dll = w("uxtheme.dll");
    let h = LoadLibraryW(pcw(&dll)).ok()?;
    GetProcAddress(h, PCSTR(ordinal as *const u8))
}

/// uxtheme #135 SetPreferredAppMode: 1 = follow the system, 2 = force dark, 3 = force light.
/// Then #136 FlushMenuThemes so popup menus pick it up.
pub unsafe fn app_mode(mode: i32) {
    if let Some(f) = ux(135) {
        let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
        set(mode);
    }
    if let Some(f) = ux(136) {
        let flush: unsafe extern "system" fn() = std::mem::transmute(f);
        flush();
    }
}

/// uxtheme #133 AllowDarkModeForWindow + the matching visual style ("DarkMode_Explorer" / "Explorer"...).
pub unsafe fn style(h: HWND, dark: bool, dark_name: &str, light_name: &str) {
    if h.is_invalid() {
        return;
    }
    if let Some(f) = ux(133) {
        let allow: unsafe extern "system" fn(*mut c_void, i32) -> i32 = std::mem::transmute(f);
        allow(h.0, dark as i32);
    }
    let name = if dark { dark_name } else { light_name };
    let n = w(name);
    let _ = SetWindowTheme(h, if name.is_empty() { PCWSTR::null() } else { pcw(&n) }, PCWSTR::null());
}

/// Double-buffered WM_PAINT limited to the invalid rectangle (the window can be 4K; the dirty part rarely is).
pub struct BufPaint {
    hwnd: HWND,
    ps: PAINTSTRUCT,
    real: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    pub dc: HDC,
    /// The invalid rectangle, in client coordinates (drawing uses client coordinates too).
    pub clip: RECT,
}

impl BufPaint {
    pub unsafe fn begin(hwnd: HWND) -> BufPaint {
        let mut ps = PAINTSTRUCT::default();
        let real = BeginPaint(hwnd, &mut ps);
        let clip = ps.rcPaint;
        let (cw, ch) = ((clip.right - clip.left).max(1), (clip.bottom - clip.top).max(1));
        let dc = CreateCompatibleDC(Some(real));
        let bmp = CreateCompatibleBitmap(real, cw, ch);
        let old = SelectObject(dc, bmp.into());
        let _ = SetViewportOrgEx(dc, -clip.left, -clip.top, None);
        BufPaint { hwnd, ps, real, bmp, old, dc, clip }
    }
}

impl Drop for BufPaint {
    fn drop(&mut self) {
        unsafe {
            let c = self.clip;
            let _ = SetViewportOrgEx(self.dc, 0, 0, None);
            let _ = BitBlt(self.real, c.left, c.top, c.right - c.left, c.bottom - c.top, Some(self.dc), 0, 0, SRCCOPY);
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
            let _ = EndPaint(self.hwnd, &self.ps);
        }
    }
}

/// Icon font (Segoe MDL2 Assets) of `px` pixels. Grey-scale smoothing: ClearType gives thin glyph
/// strokes coloured fringes.
pub fn icon_font(px: i32) -> HFONT {
    let mut lf = LOGFONTW { lfHeight: -px, lfWeight: 400, lfQuality: ANTIALIASED_QUALITY, ..Default::default() };
    for (i, c) in gcore::ICON_FACE.encode_utf16().take(31).enumerate() {
        lf.lfFaceName[i] = c;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

/// 1px rectangle outline.
pub unsafe fn frame(dc: HDC, r: &RECT, c: COLORREF) {
    gcore::fill(dc, &rect(r.left, r.top, r.right, r.top + 1), c);
    gcore::fill(dc, &rect(r.left, r.bottom - 1, r.right, r.bottom), c);
    gcore::fill(dc, &rect(r.left, r.top, r.left + 1, r.bottom), c);
    gcore::fill(dc, &rect(r.right - 1, r.top, r.right, r.bottom), c);
}

/// Width in pixels of `s` in the font currently selected into `dc`.
pub unsafe fn text_w(dc: HDC, s: &str) -> i32 {
    if s.is_empty() {
        return 0;
    }
    let buf: Vec<u16> = s.encode_utf16().collect();
    let mut sz = SIZE::default();
    let _ = GetTextExtentPoint32W(dc, &buf, &mut sz);
    sz.cx
}

/// Draw `s` with `font` (restores the previous font).
pub unsafe fn text_in(dc: HDC, font: HFONT, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    let old = SelectObject(dc, font.into());
    gcore::text(dc, s, r, c, fmt);
    SelectObject(dc, old);
}

/// Centered icon-font glyph.
pub unsafe fn glyph(dc: HDC, font: HFONT, s: &str, r: &RECT, c: COLORREF) {
    text_in(dc, font, s, r, c, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
}
