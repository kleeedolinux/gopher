//! Icons rendered once at the exact pixel size they are shown at.
//!
//! GDI stretches icons with nearest-neighbour sampling, so a 32 px HICON drawn at 24 px looks
//! jagged. Every icon the shell shows is therefore turned into a premultiplied 32-bit bitmap of
//! exactly the needed size (extracted at that size where the source allows it, else resampled
//! with an area filter) and painted 1:1 with AlphaBlend.
use crate::ui::*;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, w};

/// A square premultiplied ARGB bitmap. Freed on drop.
pub struct Img {
    bmp: HBITMAP,
    pub size: i32,
}

impl Drop for Img {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.bmp.into());
        }
    }
}

type Pixels = (Vec<u32>, usize, usize);

fn bmi(w: usize, h: usize) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Top-down 32-bit pixels of a bitmap, as stored (no alpha interpretation).
unsafe fn bitmap_pixels(hbm: HBITMAP) -> Option<Pixels> {
    if hbm.is_invalid() {
        return None;
    }
    let mut bm = BITMAP::default();
    if GetObjectW(hbm.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
        return None;
    }
    let (w, h) = (bm.bmWidth as usize, bm.bmHeight.unsigned_abs() as usize);
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    let mut px = vec![0u32; w * h];
    let mut bi = bmi(w, h);
    let dc = GetDC(None);
    let n = GetDIBits(dc, hbm, 0, h as u32, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    (n != 0).then_some((px, w, h))
}

fn premultiply(p: u32, a: u32) -> u32 {
    let ch = |s: u32| ((p >> s) & 255) * a / 255;
    (a << 24) | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Premultiplied pixels of an icon at its native size.
unsafe fn icon_pixels(icon: HICON) -> Option<Pixels> {
    if icon.is_invalid() {
        return None;
    }
    let mut ii = ICONINFO::default();
    GetIconInfo(icon, &mut ii).ok()?;
    let color = bitmap_pixels(ii.hbmColor);
    let mask = bitmap_pixels(ii.hbmMask);
    let _ = DeleteObject(ii.hbmColor.into());
    let _ = DeleteObject(ii.hbmMask.into());
    let (mut px, w, h) = color?; // monochrome icons have no colour bitmap: caller falls back
    // Icons with an alpha channel carry it in the colour bitmap; older ones use the mask.
    let has_alpha = px.iter().any(|p| p >> 24 != 0);
    let mask = mask.filter(|(m, mw, mh)| *mw == w && *mh == h && m.len() == px.len()).map(|(m, _, _)| m);
    for (i, p) in px.iter_mut().enumerate() {
        let a = if has_alpha {
            *p >> 24
        } else if mask.as_ref().and_then(|m| m.get(i)).is_some_and(|m| m & 0xff_ffff != 0) {
            0
        } else {
            255
        };
        *p = premultiply(*p, a);
    }
    Some((px, w, h))
}

/// Area-filtered resize of premultiplied pixels to `size` x `size`: every destination pixel
/// averages a grid of bilinear samples spread over its footprint in the source.
fn resample(src: &[u32], w: usize, h: usize, size: usize) -> Vec<u32> {
    if w == size && h == size {
        return src.to_vec();
    }
    let n = w.max(h).div_ceil(size.max(1)).clamp(2, 8);
    let at = |x: usize, y: usize| src.get(y.min(h - 1) * w + x.min(w - 1)).copied().unwrap_or(0);
    let mut out = vec![0u32; size * size];
    for dy in 0..size {
        for dx in 0..size {
            let mut acc = [0f32; 4];
            for sy in 0..n {
                for sx in 0..n {
                    let fx = (((dx * n + sx) as f32 + 0.5) * w as f32 / (size * n) as f32 - 0.5).clamp(0.0, (w - 1) as f32);
                    let fy = (((dy * n + sy) as f32 + 0.5) * h as f32 / (size * n) as f32 - 0.5).clamp(0.0, (h - 1) as f32);
                    let (x0, y0) = (fx as usize, fy as usize);
                    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
                    let quad = [(at(x0, y0), (1.0 - tx) * (1.0 - ty)), (at(x0 + 1, y0), tx * (1.0 - ty)), (at(x0, y0 + 1), (1.0 - tx) * ty), (at(x0 + 1, y0 + 1), tx * ty)];
                    for (p, wt) in quad {
                        for (c, a) in acc.iter_mut().enumerate() {
                            *a += ((p >> (c * 8)) & 255) as f32 * wt;
                        }
                    }
                }
            }
            let k = (n * n) as f32;
            let ch = |c: usize| ((acc[c] / k + 0.5) as u32).min(255) << (c * 8);
            if let Some(o) = out.get_mut(dy * size + dx) {
                *o = ch(0) | ch(1) | ch(2) | ch(3);
            }
        }
    }
    out
}

impl Img {
    unsafe fn from_pixels((px, w, h): Pixels, size: i32) -> Option<Img> {
        if size <= 0 || size > 512 {
            return None;
        }
        let n = size as usize;
        let data = resample(&px, w, h, n);
        let bi = bmi(n, n);
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        if bits.is_null() {
            let _ = DeleteObject(bmp.into());
            return None;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), bits as *mut u32, n * n);
        Some(Img { bmp, size })
    }

    /// From an icon handle, resampled with a good filter if its native size differs.
    pub unsafe fn from_icon(icon: HICON, size: i32) -> Option<Img> {
        Img::from_pixels(icon_pixels(icon)?, size)
    }

    /// The icon resource of an executable / dll / ico, extracted at exactly `size` pixels
    /// (the system picks the best frame of the resource for that size).
    pub unsafe fn from_resource(path: &str, index: i32, size: i32) -> Option<Img> {
        let icon = extract(path, index, size)?;
        let img = Img::from_icon(icon, size);
        let _ = DestroyIcon(icon);
        img
    }

    /// The logo of a packaged (UWP) application at exactly `size` pixels.
    pub unsafe fn from_aumid(aumid: &str, size: i32) -> Option<Img> {
        use gcore::windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY};
        let name = w(&format!("shell:AppsFolder\\{aumid}"));
        let f: IShellItemImageFactory = SHCreateItemFromParsingName(pcw(&name), None).ok()?;
        let hbm = f.GetImage(SIZE { cx: size, cy: size }, SIIGBF_ICONONLY).ok()?;
        let px = bitmap_pixels(hbm);
        let _ = DeleteObject(hbm.into());
        let (mut px, pw, ph) = px?;
        if px.iter().all(|p| p >> 24 == 0) {
            px.iter_mut().for_each(|p| *p |= 0xff00_0000); // no alpha channel: opaque
        }
        Img::from_pixels((px, pw, ph), size)
    }

    /// Icon for a file as the shell shows it: shortcuts resolve to their icon location or
    /// target, executables use their own resource at the exact size, everything else the
    /// shell's icon for that file, resampled. Never fails for lack of an icon.
    pub unsafe fn from_file(path: &str, size: i32) -> Option<Img> {
        let mut src = path.to_string();
        let mut index = 0;
        if path.to_ascii_lowercase().ends_with(".lnk") {
            if let Some((target, icon, i)) = lnk_info(path) {
                if !icon.is_empty() && std::path::Path::new(&icon).is_file() {
                    src = icon;
                    index = i;
                } else if !target.is_empty() && std::path::Path::new(&target).exists() {
                    src = target;
                }
            }
        }
        let low = src.to_ascii_lowercase();
        if [".exe", ".dll", ".ico", ".cpl", ".icl"].iter().any(|e| low.ends_with(e)) {
            if let Some(img) = Img::from_resource(&src, index, size) {
                return Some(img);
            }
        }
        // Folders, documents, .url, packaged-app shortcuts: the shell's icon (generic if none).
        let mut icon = gcore::icon_for(&src, false);
        if icon.is_invalid() {
            icon = icon_or_default(path);
        }
        let img = Img::from_icon(icon, size);
        let _ = DestroyIcon(icon);
        img
    }

    /// Icon for a task button. `exe` = the owning executable's path. Also returns the window's
    /// own icon handle (null if it has none) so callers can tell when it changes.
    ///
    /// Quality order: the executable's icon resource at the exact size (the package logo for
    /// UWP frames); the window's own icon, properly resampled, only when it is a custom one
    /// that differs from the executable's or the executable is not accessible; the stock
    /// application icon. Never empty.
    pub unsafe fn for_window(h: HWND, exe: &str, size: i32) -> (Option<Img>, HICON) {
        let stock = || unsafe { Img::from_icon(LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), size) };
        let has_exe = exe.contains('\\');
        if class_of(h) == "ApplicationFrameWindow" {
            // A UWP frame: the window and its process (ApplicationFrameHost) say nothing
            // about the hosted app; its AppUserModelID does.
            let img = aumid_of(h).and_then(|id| unsafe { Img::from_aumid(&id, size) });
            let img = img.or_else(|| if has_exe { unsafe { Img::from_file(exe, size) } } else { None });
            return (img.or_else(stock), HICON::default());
        }
        let raw = window_hicon(h);
        if !has_exe {
            return (Img::from_icon(raw, size).or_else(stock), raw);
        }
        let own = icon_pixels(raw);
        let custom = match &own {
            // Same picture as the executable's icon at that size? Then it is not a custom one.
            Some((px, pw, ph)) => match extract(exe, 0, *pw as i32) {
                Some(e) => {
                    let theirs = icon_pixels(e);
                    let _ = DestroyIcon(e);
                    !theirs.is_some_and(|(t, tw, th)| tw == *pw && th == *ph && same_picture(px, &t))
                }
                None => true, // the executable has no icon of its own
            },
            None => false,
        };
        let img = if custom { own.and_then(|p| unsafe { Img::from_pixels(p, size) }) } else { Img::from_resource(exe, 0, size) };
        (img.or_else(|| unsafe { Img::from_file(exe, size) }).or_else(stock), raw)
    }

    /// Paint 1:1 at (x, y).
    pub unsafe fn draw(&self, dc: HDC, x: i32, y: i32) {
        self.draw_fit(dc, x, y, self.size);
    }

    /// Paint into a `size` square (1:1 when `size` is the image's own size).
    pub unsafe fn draw_fit(&self, dc: HDC, x: i32, y: i32, size: i32) {
        self.draw_alpha(dc, x, y, size, 255);
    }

    /// Like `draw_fit`, with an overall opacity (fade-in of new buttons).
    pub unsafe fn draw_alpha(&self, dc: HDC, x: i32, y: i32, size: i32, alpha: u8) {
        let mem = CreateCompatibleDC(Some(dc));
        let old = SelectObject(mem, self.bmp.into());
        if size != self.size {
            SetStretchBltMode(dc, HALFTONE);
            let _ = SetBrushOrgEx(dc, 0, 0, None);
        }
        let f = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: alpha, AlphaFormat: AC_SRC_ALPHA as u8 };
        let _ = AlphaBlend(dc, x, y, size, size, mem, 0, 0, self.size, self.size, f);
        SelectObject(mem, old);
        let _ = DeleteDC(mem);
    }
}

/// Draw `img` centred in a `size` square at (x, y); when there is no image (an icon format we
/// could not read) fall back to the plain icon so the slot is never empty.
pub unsafe fn draw_or_icon(dc: HDC, img: Option<&Img>, icon: HICON, x: i32, y: i32, size: i32) {
    match img {
        Some(i) => i.draw_fit(dc, x, y, size),
        None if !icon.is_invalid() => {
            let _ = DrawIconEx(dc, x, y, icon, size, size, 0, None, DI_NORMAL);
        }
        None => {}
    }
}

/// Mean absolute channel difference small enough to be the same picture.
fn same_picture(a: &[u32], b: &[u32]) -> bool {
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    let mut diff = 0u64;
    for (x, y) in a.iter().zip(b) {
        for s in [0, 8, 16, 24] {
            diff += (((x >> s) & 255) as i64 - ((y >> s) & 255) as i64).unsigned_abs();
        }
    }
    diff / (a.len() as u64 * 4) < 6
}

/// One icon out of a file's resources at `size` pixels. Caller must DestroyIcon.
unsafe fn extract(path: &str, index: i32, size: i32) -> Option<HICON> {
    let mut name = [0u16; 260];
    let wide: Vec<u16> = path.encode_utf16().collect();
    if wide.len() >= name.len() {
        return None;
    }
    name.get_mut(..wide.len())?.copy_from_slice(&wide);
    let mut out = [HICON::default()];
    let n = PrivateExtractIconsW(&name, index, size, size, Some(&mut out), None, 0);
    let icon = out[0];
    (n != 0 && n != u32::MAX && !icon.is_invalid()).then_some(icon)
}

/// The icon a window provides for itself (big first: it resamples better), or null.
pub unsafe fn window_hicon(h: HWND) -> HICON {
    let ask = |which: u32| {
        let mut r = 0usize;
        unsafe { SendMessageTimeoutW(h, WM_GETICON, WPARAM(which as usize), LPARAM(0), SMTO_ABORTIFHUNG, 60, Some(&mut r)) };
        r
    };
    let mut r = ask(ICON_BIG);
    if r == 0 {
        r = GetClassLongPtrW(h, GCLP_HICON);
    }
    if r == 0 {
        r = ask(ICON_SMALL2);
    }
    if r == 0 {
        r = ask(ICON_SMALL);
    }
    if r == 0 {
        r = GetClassLongPtrW(h, GCLP_HICONSM);
    }
    HICON(r as *mut _)
}
