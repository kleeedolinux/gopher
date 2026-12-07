//! Small shared helpers: theme, fonts, formatting, clipboard, error text.
use gcore::windows::core::{PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::{blend, rgb};

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: COLORREF,
    pub panel: COLORREF,
    pub text: COLORREF,
    pub dim: COLORREF,
    pub line: COLORREF,
    pub sel: COLORREF,
    pub hover: COLORREF,
    pub heat: COLORREF,
    pub accent: COLORREF,
    pub dark: bool,
}

impl Theme {
    pub fn new(dark: bool) -> Theme {
        let accent = gcore::accent();
        if dark {
            let bg = rgb(0x12, 0x12, 0x12);
            Theme {
                bg,
                panel: rgb(0x1E, 0x1E, 0x1E),
                text: rgb(255, 255, 255),
                dim: rgb(160, 160, 160),
                line: rgb(52, 52, 52),
                sel: blend(bg, accent, 110),
                hover: rgb(0x2C, 0x2C, 0x2C),
                heat: rgb(222, 132, 0),
                accent,
                dark,
            }
        } else {
            let bg = rgb(255, 255, 255);
            Theme {
                bg,
                panel: rgb(0xF3, 0xF3, 0xF3),
                text: rgb(0, 0, 0),
                dim: rgb(96, 96, 96),
                line: rgb(218, 218, 218),
                sel: blend(bg, accent, 70),
                hover: rgb(0xE9, 0xF2, 0xFB),
                heat: rgb(255, 176, 24),
                accent,
                dark,
            }
        }
    }
}

pub struct Fonts {
    pub ui: HFONT,
    pub bold: HFONT,
    pub small: HFONT,
    pub big: HFONT,
    pub icon: HFONT,
}

impl Fonts {
    pub fn new(hwnd: HWND) -> Fonts {
        let s = |v| gcore::sc(hwnd, v);
        Fonts {
            ui: gcore::font(s(13), 400, gcore::UI_FACE),
            bold: gcore::font(s(13), 600, gcore::UI_FACE),
            small: gcore::font(s(11), 400, gcore::UI_FACE),
            big: gcore::font(s(18), 400, gcore::UI_FACE),
            icon: gcore::font(s(9), 400, gcore::ICON_FACE),
        }
    }
    pub fn free(&mut self) {
        unsafe {
            for f in [self.ui, self.bold, self.small, self.big, self.icon] {
                let _ = DeleteObject(f.into());
            }
        }
    }
}

/// Double-buffered WM_PAINT limited to the invalid rectangle: the off-screen bitmap is only as
/// large as what must be redrawn (a status-bar refresh does not allocate a window-sized bitmap).
pub struct BufPaint {
    hwnd: HWND,
    ps: PAINTSTRUCT,
    real: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    /// The invalid rectangle being repainted (client coordinates).
    pub clip: RECT,
    pub dc: HDC,
    pub rc: RECT,
}

impl BufPaint {
    pub unsafe fn begin(hwnd: HWND) -> BufPaint {
        let mut ps = PAINTSTRUCT::default();
        let real = BeginPaint(hwnd, &mut ps);
        let clip = ps.rcPaint;
        let dc = CreateCompatibleDC(Some(real));
        let bmp = CreateCompatibleBitmap(real, (clip.right - clip.left).max(1), (clip.bottom - clip.top).max(1));
        let old = SelectObject(dc, bmp.into());
        let _ = SetViewportOrgEx(dc, -clip.left, -clip.top, None);
        BufPaint { hwnd, ps, real, bmp, old, clip, dc, rc: gcore::client(hwnd) }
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

/// gcore::text with an empty-string guard (DrawTextW faults on an empty buffer).
pub unsafe fn txt(dc: HDC, s: &str, r: &RECT, c: COLORREF, fmt: DRAW_TEXT_FORMAT) {
    if !s.is_empty() && r.right > r.left {
        gcore::text(dc, s, r, c, fmt);
    }
}

/// Line height of the font currently selected into `dc`.
pub unsafe fn line_h(dc: HDC) -> i32 {
    let mut tm = TEXTMETRICW::default();
    let _ = GetTextMetricsW(dc, &mut tm);
    tm.tmHeight
}

/// Single-line cell text, vertically centred and clipped to `r`. Uses one ExtTextOut call when
/// the text surely fits (several times cheaper than DrawText); falls back to DrawText with an
/// ellipsis when it may not. `lh` = line_h of the selected font, `cw` = a wide average glyph.
pub unsafe fn cell_text(dc: HDC, s: &str, r: &RECT, c: COLORREF, right: bool, lh: i32, cw: i32) {
    let width = r.right - r.left;
    if s.is_empty() || width <= 0 {
        return;
    }
    let mut buf = [0u16; 96];
    let mut n = 0;
    let mut fits = true;
    for u in s.encode_utf16() {
        if n == buf.len() {
            fits = false;
            break;
        }
        buf[n] = u;
        n += 1;
    }
    if !fits || n as i32 * cw > width {
        let fmt = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        gcore::text(dc, s, r, c, if right { fmt | DT_RIGHT } else { fmt });
        return;
    }
    SetBkMode(dc, TRANSPARENT);
    SetTextColor(dc, c);
    let y = r.top + (r.bottom - r.top - lh) / 2;
    if right {
        SetTextAlign(dc, TA_RIGHT);
        let _ = ExtTextOutW(dc, r.right, y, ETO_CLIPPED, Some(r), PCWSTR(buf.as_ptr()), n as u32, None);
        SetTextAlign(dc, TA_LEFT);
    } else {
        let _ = ExtTextOutW(dc, r.left, y, ETO_CLIPPED, Some(r), PCWSTR(buf.as_ptr()), n as u32, None);
    }
}

/// 1px rectangle outline.
pub unsafe fn frame(dc: HDC, r: &RECT, c: COLORREF) {
    gcore::fill(dc, &gcore::rect(r.left, r.top, r.right, r.top + 1), c);
    gcore::fill(dc, &gcore::rect(r.left, r.bottom - 1, r.right, r.bottom), c);
    gcore::fill(dc, &gcore::rect(r.left, r.top, r.left + 1, r.bottom), c);
    gcore::fill(dc, &gcore::rect(r.right - 1, r.top, r.right, r.bottom), c);
}

pub fn fmt_bytes(b: u64) -> String {
    const K: f64 = 1024.0;
    let f = b as f64;
    if f < K {
        format!("{} B", b)
    } else if f < K * K {
        format!("{:.0} KB", f / K)
    } else if f < K * K * K {
        format!("{:.1} MB", f / (K * K))
    } else {
        format!("{:.1} GB", f / (K * K * K))
    }
}

pub fn fmt_rate(bps: f64) -> String {
    let mut s = fmt_bytes(if bps > 0.0 { bps as u64 } else { 0 });
    s.push_str("/s");
    s
}

pub fn fmt_uptime(ms: u64) -> String {
    let s = ms / 1000;
    format!("{}:{:02}:{:02}:{:02}", s / 86400, s / 3600 % 24, s / 60 % 60, s % 60)
}

/// Heat blend strength (0..=255) for a CPU percentage.
pub fn heat_cpu(pct: f32) -> u32 {
    if pct < 0.05 {
        14
    } else {
        (30.0 + (pct * 6.0).min(190.0)) as u32
    }
}

/// Heat blend strength for a memory amount relative to physical RAM.
pub fn heat_mem(bytes: u64, total: u64) -> u32 {
    if total == 0 {
        return 14;
    }
    let frac = bytes as f64 / total as f64;
    (14.0 + (frac * 1200.0).min(206.0)) as u32
}

/// Heat blend strength for an I/O rate in bytes per second.
pub fn heat_io(bps: f64) -> u32 {
    if bps < 1.0 {
        14
    } else {
        (30.0 + (bps / 1048576.0 * 40.0).min(190.0)) as u32
    }
}

pub fn set_clipboard(hwnd: HWND, s: &str) {
    use gcore::windows::Win32::System::DataExchange::*;
    use gcore::windows::Win32::System::Memory::*;
    let wide = gcore::w(s);
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let _ = GlobalUnlock(h);
                let _ = SetClipboardData(13, Some(HANDLE(h.0)));
            }
        }
        let _ = CloseClipboard();
    }
}

/// System message text for a Win32 error code.
pub fn err_text(code: u32) -> String {
    use gcore::windows::Win32::System::Diagnostics::Debug::*;
    let mut buf = [0u16; 512];
    let n = unsafe {
        FormatMessageW(
            FORMAT_MESSAGE_FROM_SYSTEM | FORMAT_MESSAGE_IGNORE_INSERTS,
            None,
            code,
            0,
            PWSTR(buf.as_mut_ptr()),
            buf.len() as u32,
            None,
        )
    } as usize;
    let s = String::from_utf16_lossy(&buf[..n.min(buf.len())]);
    let s = s.trim();
    if s.is_empty() {
        format!("Error {}", code)
    } else {
        format!("{} (error {})", s, code)
    }
}

/// Win32 error code carried by a windows-rs error.
pub fn werr(e: &gcore::windows::core::Error) -> u32 {
    (e.code().0 & 0xFFFF) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes() {
        assert_eq!(fmt_bytes(0), "0 B");
        assert_eq!(fmt_bytes(1023), "1023 B");
        assert_eq!(fmt_bytes(2048), "2 KB");
        assert_eq!(fmt_bytes(5 * 1024 * 1024 + 512 * 1024), "5.5 MB");
        assert_eq!(fmt_bytes(3 * 1024 * 1024 * 1024), "3.0 GB");
        assert_eq!(fmt_rate(-5.0), "0 B/s");
        assert_eq!(fmt_rate(1536.0), "2 KB/s");
    }

    #[test]
    fn uptime() {
        assert_eq!(fmt_uptime(0), "0:00:00:00");
        assert_eq!(fmt_uptime((86400 + 3600 * 2 + 60 * 3 + 4) * 1000), "1:02:03:04");
    }

    #[test]
    fn heat_is_bounded() {
        for v in [0.0f32, 0.01, 1.0, 50.0, 100.0, 6400.0] {
            assert!(heat_cpu(v) <= 255);
        }
        assert!(heat_cpu(50.0) > heat_cpu(1.0));
        assert!(heat_mem(u64::MAX / 2, 1) <= 255);
        assert_eq!(heat_mem(1, 0), 14);
        assert!(heat_io(1e12) <= 255);
        assert!(heat_io(4e6) > heat_io(0.0));
    }
}
