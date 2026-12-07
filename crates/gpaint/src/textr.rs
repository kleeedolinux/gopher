//! Text rendering through GDI: the string is drawn white-on-black with grayscale
//! anti-aliasing into a DIB and the result is used as a coverage mask, so the editor can
//! paint it in any colour (and alpha) with its own compositor.

use crate::editor::{Opts, TextLayout, TextRaster};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;

pub struct GdiText;

unsafe fn make_font(o: &Opts) -> HFONT {
    let mut lf = LOGFONTW {
        lfHeight: -o.font_size.clamp(4, 2000),
        lfWeight: if o.bold { 700 } else { 400 },
        lfItalic: o.italic as u8,
        lfQuality: ANTIALIASED_QUALITY,
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    for (i, c) in o.font.encode_utf16().take(31).enumerate() {
        lf.lfFaceName[i] = c;
    }
    CreateFontIndirectW(&lf)
}

impl TextRaster for GdiText {
    fn layout(&mut self, text: &str, caret: usize, o: &Opts) -> Option<TextLayout> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.0.is_null() {
                return None;
            }
            let font = make_font(o);
            let old_font = SelectObject(dc, font.into());
            let mut tm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(dc, &mut tm);
            let line_h = tm.tmHeight.max(1);
            // Measure line by line (DrawText ignores a trailing empty line).
            let lines: Vec<&str> = text.split('\n').collect();
            let width_of = |s: &str| -> i32 {
                if s.is_empty() {
                    return 0;
                }
                let w: Vec<u16> = s.encode_utf16().collect();
                let mut sz = SIZE::default();
                let _ = GetTextExtentPoint32W(dc, &w, &mut sz);
                sz.cx
            };
            let pad = tm.tmOverhang + if o.italic { line_h / 3 } else { 0 } + 2;
            let w = (lines.iter().map(|l| width_of(l)).max().unwrap_or(0) + pad).clamp(1, 16000);
            let h = (lines.len() as i32 * line_h).clamp(1, 16000);
            // Caret: line = number of newlines before it, x = width of that line's prefix.
            let before: String = text.chars().take(caret).collect();
            let caret_line = before.matches('\n').count() as i32;
            let prefix = before.rsplit('\n').next().unwrap_or("");
            let (caret_x, caret_y) = (width_of(prefix), caret_line * line_h);

            let mut cov = crate::tiles::try_vec(w as usize * h as usize, 0u8);
            if cov.is_some() && !text.is_empty() {
                let mut bi = BITMAPINFO::default();
                bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
                let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
                match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                    Ok(bmp) if !bits.is_null() => {
                        let old_bmp = SelectObject(dc, bmp.into());
                        SetBkMode(dc, TRANSPARENT);
                        SetTextColor(dc, COLORREF(0x00FF_FFFF));
                        for (i, l) in lines.iter().enumerate() {
                            if l.is_empty() {
                                continue;
                            }
                            let wl: Vec<u16> = l.encode_utf16().collect();
                            let _ = TextOutW(dc, 0, i as i32 * line_h, &wl);
                        }
                        let _ = GdiFlush();
                        let px = std::slice::from_raw_parts(bits as *const u32, w as usize * h as usize);
                        if let Some(c) = cov.as_mut() {
                            for (d, p) in c.iter_mut().zip(px.iter()) {
                                // Grey level of white text on black = coverage.
                                *d = ((p >> 8) & 255) as u8;
                            }
                        }
                        SelectObject(dc, old_bmp);
                        let _ = DeleteObject(bmp.into());
                    }
                    Ok(bmp) => {
                        let _ = DeleteObject(bmp.into());
                        cov = None;
                    }
                    Err(_) => cov = None,
                }
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(font.into());
            let _ = DeleteDC(dc);
            Some(TextLayout { w, h, cov: cov?, caret_x, caret_y, line_h })
        }
    }
}

/// Installed font families, sorted, without vertical ("@") variants.
pub fn font_families() -> Vec<String> {
    unsafe extern "system" fn cb(lf: *const LOGFONTW, _tm: *const TEXTMETRICW, _ty: u32, lp: LPARAM) -> i32 {
        let out = &mut *(lp.0 as *mut Vec<String>);
        if let Some(lf) = lf.as_ref() {
            let name = gcore::from_w(&lf.lfFaceName);
            if !name.is_empty() && !name.starts_with('@') {
                out.push(name);
            }
        }
        1
    }
    let mut out: Vec<String> = Vec::new();
    unsafe {
        let dc = GetDC(None);
        let lf = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
        EnumFontFamiliesExW(dc, &lf, Some(cb), LPARAM(&mut out as *mut _ as isize), 0);
        ReleaseDC(None, dc);
    }
    out.sort_by_key(|s| s.to_lowercase());
    out.dedup();
    out
}
