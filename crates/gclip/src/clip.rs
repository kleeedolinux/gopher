//! Clipboard I/O: read what was just copied, write an entry back.
use crate::hist::{self, Data, ImgFmt, Thumb};
use gcore::windows::core::GUID;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Imaging::*;
use gcore::windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use gcore::windows::Win32::System::DataExchange::*;
use gcore::windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use gcore::windows::Win32::System::Threading::Sleep;
use gcore::{pcw, w};

pub const CF_DIB: u32 = 8;
pub const CF_UNICODETEXT: u32 = 13;
pub const CF_DIBV5: u32 = 17;

/// Registered clipboard formats used by gclip.
pub struct Formats {
    /// Marks our own clipboard writes so the listener does not record them again.
    pub ignore: u32,
    pub png: u32,
    pub exclude: u32,
    pub can_include: u32,
}

impl Formats {
    pub fn register() -> Formats {
        let reg = |s: &str| unsafe { RegisterClipboardFormatW(pcw(&w(s))) };
        Formats {
            ignore: reg("GopherClipboardHistoryItem"),
            png: reg("PNG"),
            exclude: reg(hist::FMT_EXCLUDE),
            can_include: reg(hist::FMT_CAN_INCLUDE),
        }
    }
}

unsafe fn open(owner: HWND) -> bool {
    // Another program may still hold the clipboard for a moment right after it changed.
    for _ in 0..8 {
        if OpenClipboard(Some(owner)).is_ok() {
            return true;
        }
        Sleep(15);
    }
    false
}

/// Copy of the clipboard data in `fmt` (clipboard must be open). `None` when absent or larger
/// than `max` bytes.
unsafe fn get_bytes(fmt: u32, max: usize) -> Option<Vec<u8>> {
    let h = GetClipboardData(fmt).ok()?;
    let g = HGLOBAL(h.0);
    let size = GlobalSize(g);
    if size == 0 || size > max {
        return None;
    }
    let p = GlobalLock(g) as *const u8;
    if p.is_null() {
        return None;
    }
    let v = std::slice::from_raw_parts(p, size).to_vec();
    let _ = GlobalUnlock(g);
    Some(v)
}

/// What is on the clipboard now, if it is something the history records: text, else an image.
/// `None` for our own writes, for content flagged with the opt-out formats, and for anything
/// else (files, etc.).
pub unsafe fn read(owner: HWND, f: &Formats, thumb_max: (u32, u32)) -> Option<Data> {
    if IsClipboardFormatAvailable(f.ignore).is_ok() || !open(owner) {
        return None;
    }
    let d = read_open(f, thumb_max);
    let _ = CloseClipboard();
    d
}

unsafe fn read_open(f: &Formats, thumb_max: (u32, u32)) -> Option<Data> {
    let mut fmts: Vec<u32> = Vec::new();
    let mut x = 0;
    loop {
        x = EnumClipboardFormats(x);
        if x == 0 || fmts.len() >= 512 {
            break;
        }
        fmts.push(x);
    }
    // Privacy opt-out (password managers): check before touching any content.
    let mut flags: Vec<(&str, Option<u32>)> = Vec::new();
    if fmts.contains(&f.exclude) {
        flags.push((hist::FMT_EXCLUDE, None));
    }
    if fmts.contains(&f.can_include) {
        let v = get_bytes(f.can_include, 64).and_then(|b| Some(u32::from_le_bytes(b.get(..4)?.try_into().ok()?)));
        flags.push((hist::FMT_CAN_INCLUDE, v));
    }
    if hist::excluded(&flags) {
        return None;
    }

    if fmts.contains(&CF_UNICODETEXT) {
        // UTF-16 is at most 2 bytes per UTF-8 byte for the sizes we accept; anything bigger
        // than this cannot fit the text cap.
        let b = get_bytes(CF_UNICODETEXT, hist::MAX_TEXT * 2 + 16)?;
        let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
        return Some(Data::Text(String::from_utf16_lossy(&u)));
    }

    let mut parts: Vec<(ImgFmt, Vec<u8>)> = Vec::new();
    let mut thumb = None;
    let (mut iw, mut ih) = (0, 0);
    // The first DIB flavour in enumeration order is the one the program really put there (the
    // other one is synthesized by Windows, and will be again after we write ours back).
    if let Some(&df) = fmts.iter().find(|&&x| x == CF_DIB || x == CF_DIBV5) {
        if let Some(b) = get_bytes(df, hist::MAX_BYTES) {
            if let Some((t, w0, h0)) = hist::thumb_from_dib(&b, thumb_max.0, thumb_max.1) {
                thumb = Some(t);
                (iw, ih) = (w0, h0);
            }
            parts.push((if df == CF_DIBV5 { ImgFmt::DibV5 } else { ImgFmt::Dib }, b));
        }
    }
    if fmts.contains(&f.png) {
        if let Some(b) = get_bytes(f.png, hist::MAX_BYTES) {
            if thumb.is_none() {
                if let Some((t, w0, h0)) = png_thumb(&b, thumb_max.0, thumb_max.1) {
                    thumb = Some(t);
                    (iw, ih) = (w0, h0);
                }
            }
            parts.push((ImgFmt::Png, b));
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(Data::Image { parts, thumb, w: iw, h: ih })
    }
}

unsafe fn put(fmt: u32, bytes: &[u8]) -> bool {
    let Ok(g) = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) else { return false };
    let p = GlobalLock(g) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(g));
        return false;
    }
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
    let _ = GlobalUnlock(g);
    if SetClipboardData(fmt, Some(HANDLE(g.0))).is_err() {
        let _ = GlobalFree(Some(g));
        return false;
    }
    true // the clipboard owns the block now
}

/// Put an entry back on the clipboard in the formats it was captured with, tagged as ours.
pub unsafe fn write(owner: HWND, f: &Formats, data: &Data) -> bool {
    if !open(owner) {
        return false;
    }
    let mut ok = EmptyClipboard().is_ok();
    if ok {
        match data {
            Data::Text(s) => {
                let mut b: Vec<u8> = Vec::with_capacity(s.len() * 2 + 2);
                for u in s.encode_utf16().chain(std::iter::once(0)) {
                    b.extend_from_slice(&u.to_le_bytes());
                }
                ok = put(CF_UNICODETEXT, &b);
            }
            Data::Image { parts, .. } => {
                ok = false;
                for (kind, b) in parts {
                    let fmt = match kind {
                        ImgFmt::Dib => CF_DIB,
                        ImgFmt::DibV5 => CF_DIBV5,
                        ImgFmt::Png => f.png,
                    };
                    ok |= put(fmt, b);
                }
            }
        }
        put(f.ignore, &1u32.to_le_bytes());
    }
    let _ = CloseClipboard();
    ok
}

/// Thumbnail of a PNG through WIC (only used when a program offers PNG without a DIB).
pub fn png_thumb(png: &[u8], max_w: u32, max_h: u32) -> Option<(Thumb, u32, u32)> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let fac: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = fac.CreateStream().ok()?;
        stream.InitializeFromMemory(png).ok()?;
        let dec = fac.CreateDecoderFromStream(&stream, std::ptr::null::<GUID>(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let (mut w0, mut h0) = (0u32, 0u32);
        frame.GetSize(&mut w0, &mut h0).ok()?;
        if w0 == 0 || h0 == 0 || w0 > 32768 || h0 > 32768 {
            return None;
        }
        let (tw, th) = hist::fit(w0, h0, max_w.clamp(1, 2048), max_h.clamp(1, 2048));
        let scaler = fac.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, tw, th, WICBitmapInterpolationModeFant).ok()?;
        let conv = fac.CreateFormatConverter().ok()?;
        conv.Initialize(&scaler, &GUID_WICPixelFormat32bppBGR, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
            .ok()?;
        let mut buf = vec![0u8; tw as usize * th as usize * 4];
        conv.CopyPixels(std::ptr::null(), tw * 4, &mut buf).ok()?;
        Some((Thumb { w: tw, h: th, bgra: buf }, w0, h0))
    }
}
