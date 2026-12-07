//! Clipboard (CF_DIB) and PNG (WIC) output.

use crate::Dib;
use gcore::windows::core::GUID;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::Graphics::Imaging::*;
use gcore::windows::Win32::System::Com::*;
use gcore::windows::Win32::System::DataExchange::*;
use gcore::windows::Win32::System::Memory::*;
use gcore::windows::Win32::System::SystemInformation::GetLocalTime;
use gcore::windows::Win32::System::Threading::Sleep;
use std::path::Path;

const CF_DIB: u32 = 8;

fn stride24(w: i32) -> usize {
    (w as usize * 3 + 3) & !3
}

/// Writes the image as padded 24bpp BGR rows into `out` (top-down or bottom-up).
fn write_bgr24(img: &Dib, out: &mut [u8], bottom_up: bool) {
    let (w, h, stride) = (img.w as usize, img.h as usize, stride24(img.w));
    let px = img.pixels();
    for y in 0..h {
        let src = &px[y * w..(y + 1) * w];
        let row = if bottom_up { h - 1 - y } else { y };
        let dst = &mut out[row * stride..row * stride + w * 3];
        for (d, s) in dst.chunks_exact_mut(3).zip(src) {
            d.copy_from_slice(&s.to_le_bytes()[..3]);
        }
    }
}

/// Puts the image on the clipboard as a 24bpp CF_DIB (CF_BITMAP is synthesized by the system).
pub fn to_clipboard(img: &Dib) -> bool {
    let hdr = std::mem::size_of::<BITMAPINFOHEADER>();
    let data = stride24(img.w) * img.h as usize;
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, hdr + data) else { return false };
        let p = GlobalLock(mem) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        let bih = BITMAPINFOHEADER {
            biSize: hdr as u32,
            biWidth: img.w,
            biHeight: img.h,
            biPlanes: 1,
            biBitCount: 24,
            biSizeImage: data as u32,
            ..Default::default()
        };
        std::ptr::write_unaligned(p as *mut BITMAPINFOHEADER, bih);
        let body = std::slice::from_raw_parts_mut(p.add(hdr), data);
        body.fill(0);
        write_bgr24(img, body, true);
        let _ = GlobalUnlock(mem);

        // Another process may hold the clipboard for a moment.
        let mut open = false;
        for _ in 0..20 {
            if OpenClipboard(None).is_ok() {
                open = true;
                break;
            }
            Sleep(25);
        }
        if !open {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        let _ = EmptyClipboard();
        let ok = SetClipboardData(CF_DIB, Some(HANDLE(mem.0))).is_ok();
        let _ = CloseClipboard();
        if !ok {
            // Ownership only moves to the system on success.
            let _ = GlobalFree(Some(mem));
        }
        ok
    }
}

/// `%USERPROFILE%\Pictures\Screenshots\Screenshot YYYY-MM-DD HHMMSS.png`, never an existing file.
pub fn default_path() -> Option<String> {
    let home = std::env::var("USERPROFILE").ok().filter(|s| !s.is_empty())?;
    let dir = Path::new(&home).join("Pictures").join("Screenshots");
    let t = unsafe { GetLocalTime() };
    let base = format!("Screenshot {:04}-{:02}-{:02} {:02}{:02}{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond);
    let mut p = dir.join(format!("{base}.png"));
    let mut n = 2;
    while p.exists() && n < 1000 {
        p = dir.join(format!("{base} ({n}).png"));
        n += 1;
    }
    Some(p.to_string_lossy().into_owned())
}

/// Saves the image as PNG, creating the parent folder. Returns false on any failure.
pub fn save_png(img: &Dib, path: &str) -> bool {
    if let Some(dir) = Path::new(path).parent() {
        if !dir.as_os_str().is_empty() && std::fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    let ok = unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let r = encode(img, path).is_ok();
        if init {
            CoUninitialize();
        }
        r
    };
    if !ok {
        // Do not leave a truncated file behind.
        let _ = std::fs::remove_file(path);
    }
    ok
}

unsafe fn encode(img: &Dib, path: &str) -> gcore::windows::core::Result<()> {
    let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
    let stream = factory.CreateStream()?;
    let wpath = gcore::w(path);
    stream.InitializeFromFilename(gcore::pcw(&wpath), GENERIC_WRITE.0)?;
    let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null())?;
    encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let mut frame: Option<IWICBitmapFrameEncode> = None;
    let mut props = None;
    encoder.CreateNewFrame(&mut frame, &mut props)?;
    let frame = frame.ok_or_else(|| gcore::windows::core::Error::from(E_FAIL))?;
    frame.Initialize(props.as_ref())?;
    frame.SetSize(img.w as u32, img.h as u32)?;
    let mut fmt: GUID = GUID_WICPixelFormat24bppBGR;
    frame.SetPixelFormat(&mut fmt)?;
    if fmt != GUID_WICPixelFormat24bppBGR {
        return Err(E_FAIL.into());
    }
    let stride = stride24(img.w);
    let mut buf = vec![0u8; stride * img.h as usize];
    write_bgr24(img, &mut buf, false);
    frame.WritePixels(img.h as u32, stride as u32, &buf)?;
    frame.Commit()?;
    encoder.Commit()?;
    Ok(())
}
