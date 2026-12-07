//! Files and the clipboard: WIC decode/encode, CF_DIBV5 + "PNG" clipboard formats, the
//! `.gpaint` container on disk, and crash-recovery files.
//!
//! Everything crossing this boundary is **straight** alpha: decoded images are requested from
//! WIC as 32bppBGRA (never premultiplied), and PNG/TIFF are written from the layer bytes as
//! they are, so open -> save does not change a single channel, even under alpha 0.

use crate::doc::Document;
use crate::format;
use crate::tiles::{size_ok, try_vec, Surface};
use gcore::windows::core::{w, Interface, GUID, PCWSTR, PWSTR};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::Graphics::Imaging::*;
use gcore::windows::Win32::System::Com::StructuredStorage::*;
use gcore::windows::Win32::System::Com::*;
use gcore::windows::Win32::System::DataExchange::*;
use gcore::windows::Win32::System::Memory::*;
use gcore::windows::Win32::System::Threading::*;
use gcore::windows::Win32::System::Variant::*;
use std::path::{Path, PathBuf};

thread_local! {
    static FACTORY: std::cell::OnceCell<Option<IWICImagingFactory>> = const { std::cell::OnceCell::new() };
}

/// The thread's WIC factory (COM is initialized on first use).
fn factory() -> Option<IWICImagingFactory> {
    FACTORY.with(|f| {
        f.get_or_init(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()
        })
        .clone()
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fmt {
    Png,
    Jpeg,
    Bmp,
    Gif,
    Tiff,
    Psd,
    Gpaint,
}

impl Fmt {
    pub fn from_path(path: &str) -> Option<Fmt> {
        let ext = Path::new(path).extension()?.to_string_lossy().to_ascii_lowercase();
        Some(match ext.as_str() {
            "png" => Fmt::Png,
            "jpg" | "jpeg" | "jpe" | "jfif" => Fmt::Jpeg,
            "bmp" | "dib" => Fmt::Bmp,
            "gif" => Fmt::Gif,
            "tif" | "tiff" => Fmt::Tiff,
            "psd" => Fmt::Psd,
            "gpaint" => Fmt::Gpaint,
            _ => return None,
        })
    }

    /// Can the format store an alpha channel?
    pub fn has_alpha(self) -> bool {
        matches!(self, Fmt::Png | Fmt::Tiff | Fmt::Gif | Fmt::Psd | Fmt::Gpaint)
    }

    pub fn ext(self) -> &'static str {
        match self {
            Fmt::Png => "png",
            Fmt::Jpeg => "jpg",
            Fmt::Bmp => "bmp",
            Fmt::Gif => "gif",
            Fmt::Tiff => "tif",
            Fmt::Psd => "psd",
            Fmt::Gpaint => "gpaint",
        }
    }
}

// ---------- decode ----------

unsafe fn orientation(frame: &IWICBitmapFrameDecode) -> u8 {
    let Ok(q) = frame.GetMetadataQueryReader() else { return 1 };
    for name in [w!("/app1/ifd/{ushort=274}"), w!("/ifd/{ushort=274}")] {
        let mut pv = PROPVARIANT::default();
        if q.GetMetadataByName(name, &mut pv).is_ok() {
            let inner = &pv.Anonymous.Anonymous;
            if inner.vt == VT_UI2 {
                let v = inner.Anonymous.uiVal;
                if (1..=8).contains(&v) {
                    return v as u8;
                }
            }
        }
    }
    1
}

unsafe fn decode(f: &IWICImagingFactory, dec: &IWICBitmapDecoder) -> Result<Surface, String> {
    let err = |e: gcore::windows::core::Error| e.message();
    let container = dec.GetContainerFormat().unwrap_or_default();
    let mut frame = dec.GetFrame(0).map_err(err)?;
    let (mut sw, mut sh) = (0u32, 0u32);
    frame.GetSize(&mut sw, &mut sh).map_err(err)?;
    if container == GUID_ContainerFormatIco {
        // Frame 0 of an .ico is often the smallest; take the largest.
        for i in 1..dec.GetFrameCount().unwrap_or(1) {
            if let Ok(fr) = dec.GetFrame(i) {
                let (mut a, mut b) = (0u32, 0u32);
                if fr.GetSize(&mut a, &mut b).is_ok() && a > sw {
                    (frame, sw, sh) = (fr, a, b);
                }
            }
        }
    }
    if sw == 0 || sh == 0 || sw > i32::MAX as u32 || sh > i32::MAX as u32 || !size_ok(sw as i32, sh as i32) {
        return Err(format!("The image is {sw} x {sh} pixels, which is more than gpaint can edit."));
    }
    let ori = orientation(&frame);
    let conv = f.CreateFormatConverter().map_err(err)?;
    // Straight alpha: WIC must not premultiply, or low-alpha colours would be lost.
    conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).map_err(err)?;
    let mut s = Surface::new(sw as i32, sh as i32).ok_or("Not enough memory to open this image.")?;
    let bytes = std::slice::from_raw_parts_mut(s.px.as_mut_ptr() as *mut u8, s.px.len() * 4);
    conv.CopyPixels(std::ptr::null(), sw * 4, bytes).map_err(err)?;
    // EXIF orientation: 2 mirror, 3 180, 4 flip, 5 transpose, 6 90 CW, 7 transverse, 8 90 CCW.
    let oom = "Not enough memory to open this image.";
    let s = match ori {
        2 => crate::xform::flip(&s, true),
        3 => crate::xform::rotate_quarter(&s, 2),
        4 => crate::xform::flip(&s, false),
        5 => crate::xform::rotate_quarter(&s, 1).and_then(|r| crate::xform::flip(&r, true)),
        6 => crate::xform::rotate_quarter(&s, 1),
        7 => crate::xform::rotate_quarter(&s, 3).and_then(|r| crate::xform::flip(&r, true)),
        8 => crate::xform::rotate_quarter(&s, 3),
        _ => Some(s),
    };
    s.ok_or_else(|| oom.to_string())
}

/// Decode an image file with WIC to a straight-alpha surface.
pub fn load_image(path: &str) -> Result<Surface, String> {
    let f = factory().ok_or("The Windows Imaging Component is not available.")?;
    let wpath = gcore::w(path);
    unsafe {
        let dec = f
            .CreateDecoderFromFilename(PCWSTR(wpath.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .map_err(|e| if e.code() == WINCODEC_ERR_COMPONENTNOTFOUND { "This file is not an image format Windows can decode.".to_string() } else { e.message() })?;
        decode(&f, &dec)
    }
}

/// Decode an image held in memory (e.g. PNG bytes from the clipboard).
pub fn decode_bytes(data: &[u8]) -> Option<Surface> {
    if data.is_empty() || data.len() > u32::MAX as usize / 2 {
        return None;
    }
    let f = factory()?;
    unsafe {
        let stream = f.CreateStream().ok()?;
        stream.InitializeFromMemory(data).ok()?;
        let dec = f.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        decode(&f, &dec).ok()
    }
}

/// Open any supported file as a document: `.gpaint` natively, everything else through WIC.
/// Returns the document and, for recovery files, the stored original path.
pub fn open_document(path: &str) -> Result<(Document, String), String> {
    let magic = std::fs::File::open(path).ok().and_then(|mut f| {
        use std::io::Read;
        let mut m = [0u8; 8];
        f.read_exact(&mut m).ok().map(|_| m)
    });
    if magic.as_ref() == Some(format::MAGIC) {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        return format::decode(&data).map_err(|e| format!("This gpaint file cannot be read: {e}."));
    }
    if magic.is_some_and(|m| crate::psd::is_psd(&m)) {
        let data = std::fs::read(path).map_err(|e| e.to_string())?;
        return crate::psd::decode(&data).map(|d| (d, String::new())).map_err(|e| format!("This Photoshop file cannot be read: {e}."));
    }
    let s = load_image(path)?;
    let doc = Document::from_surface(&s).ok_or("Not enough memory to open this image.")?;
    Ok((doc, String::new()))
}

// ---------- encode ----------

/// Composite a straight-alpha image onto an opaque matte colour (0x00RRGGBB).
pub fn flatten_on(s: &Surface, matte: u32) -> Option<Surface> {
    let mut out = s.try_clone()?;
    for p in out.px.iter_mut() {
        *p = crate::px::paint_s(0xFF00_0000 | matte, *p & 0x00FF_FFFF, *p >> 24);
    }
    Some(out)
}

pub fn has_transparency(s: &Surface) -> bool {
    s.px.iter().any(|&p| p >> 24 != 255)
}

enum Sink<'a> {
    File(&'a str),
    Memory,
}

unsafe fn encode_inner(s: &Surface, fmt: Fmt, quality: u8, sink: Sink) -> gcore::windows::core::Result<Option<Vec<u8>>> {
    let fail = || gcore::windows::core::Error::from(E_FAIL);
    let f = factory().ok_or_else(fail)?;
    let (w, h) = (s.w as u32, s.h as u32);
    let stream: IStream = match sink {
        Sink::File(path) => {
            let st = f.CreateStream()?;
            let wpath = gcore::w(path);
            st.InitializeFromFilename(gcore::pcw(&wpath), GENERIC_WRITE.0)?;
            st.cast()?
        }
        Sink::Memory => CreateStreamOnHGlobal(HGLOBAL::default(), true)?,
    };
    let container = match fmt {
        Fmt::Png => GUID_ContainerFormatPng,
        Fmt::Jpeg => GUID_ContainerFormatJpeg,
        Fmt::Bmp => GUID_ContainerFormatBmp,
        Fmt::Gif => GUID_ContainerFormatGif,
        Fmt::Tiff => GUID_ContainerFormatTiff,
        Fmt::Gpaint | Fmt::Psd => return Err(fail()),
    };
    let enc = f.CreateEncoder(&container, std::ptr::null())?;
    enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
    let mut frame: Option<IWICBitmapFrameEncode> = None;
    let mut props: Option<IPropertyBag2> = None;
    enc.CreateNewFrame(&mut frame, &mut props)?;
    let frame = frame.ok_or_else(fail)?;
    if fmt == Fmt::Jpeg {
        if let Some(p) = &props {
            let mut name = gcore::w("ImageQuality");
            let bag = PROPBAG2 { pstrName: PWSTR(name.as_mut_ptr()), ..Default::default() };
            let mut v = VARIANT::default();
            (*v.Anonymous.Anonymous).vt = VT_R4;
            (*v.Anonymous.Anonymous).Anonymous.fltVal = quality.clamp(1, 100) as f32 / 100.0;
            let _ = p.Write(1, &bag, &v);
        }
    }
    frame.Initialize(props.as_ref())?;
    frame.SetSize(w, h)?;
    let bytes = std::slice::from_raw_parts(s.px.as_ptr() as *const u8, s.px.len() * 4);
    match fmt {
        Fmt::Png | Fmt::Tiff => {
            let mut pf: GUID = GUID_WICPixelFormat32bppBGRA;
            frame.SetPixelFormat(&mut pf)?;
            if pf != GUID_WICPixelFormat32bppBGRA {
                return Err(fail());
            }
            frame.WritePixels(h, w * 4, bytes)?;
        }
        Fmt::Jpeg | Fmt::Bmp => {
            let mut pf: GUID = GUID_WICPixelFormat24bppBGR;
            frame.SetPixelFormat(&mut pf)?;
            if pf != GUID_WICPixelFormat24bppBGR {
                return Err(fail());
            }
            // Written in bands so a large image needs only a small temporary buffer.
            let stride = (w as usize * 3 + 3) & !3;
            let band = 256usize.min(h as usize);
            let mut buf = try_vec(stride * band, 0u8).ok_or_else(fail)?;
            let mut y = 0usize;
            while y < h as usize {
                let n = band.min(h as usize - y);
                for r in 0..n {
                    let src = s.row((y + r) as i32);
                    let dst = &mut buf[r * stride..r * stride + w as usize * 3];
                    for (d, p) in dst.chunks_exact_mut(3).zip(src.iter()) {
                        d.copy_from_slice(&p.to_le_bytes()[..3]);
                    }
                }
                frame.WritePixels(n as u32, stride as u32, &buf[..n * stride])?;
                y += n;
            }
        }
        Fmt::Gif => {
            // 256-colour palette with one transparent entry; alpha below 50 % becomes transparent.
            let bmp = f.CreateBitmapFromMemory(w, h, &GUID_WICPixelFormat32bppBGRA, w * 4, bytes)?;
            let pal = f.CreatePalette()?;
            let transparent = has_transparency(s);
            pal.InitializeFromBitmap(&bmp, 256, transparent)?;
            let conv = f.CreateFormatConverter()?;
            conv.Initialize(&bmp, &GUID_WICPixelFormat8bppIndexed, WICBitmapDitherTypeErrorDiffusion, &pal, 50.0, WICBitmapPaletteTypeCustom)?;
            let mut pf: GUID = GUID_WICPixelFormat8bppIndexed;
            frame.SetPixelFormat(&mut pf)?;
            if transparent {
                let mut colors = [0u32; 256];
                let mut n = 0u32;
                if pal.GetColors(&mut colors, &mut n).is_ok() {
                    if let Some(idx) = colors.iter().take(n as usize).position(|c| c >> 24 == 0) {
                        if let Ok(q) = frame.GetMetadataQueryWriter() {
                            let mut flag = PROPVARIANT::default();
                            (*flag.Anonymous.Anonymous).vt = VT_BOOL;
                            (*flag.Anonymous.Anonymous).Anonymous.boolVal = VARIANT_BOOL(-1);
                            let _ = q.SetMetadataByName(w!("/grctlext/TransparencyFlag"), &flag);
                            let mut i = PROPVARIANT::default();
                            (*i.Anonymous.Anonymous).vt = VT_UI1;
                            (*i.Anonymous.Anonymous).Anonymous.bVal = idx as u8;
                            let _ = q.SetMetadataByName(w!("/grctlext/TransparentColorIndex"), &i);
                        }
                    }
                }
            }
            frame.WriteSource(&conv, std::ptr::null())?;
        }
        Fmt::Gpaint | Fmt::Psd => return Err(fail()),
    }
    frame.Commit()?;
    enc.Commit()?;
    if let Sink::Memory = sink {
        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        let size = stat.cbSize as usize;
        let hg = GetHGlobalFromStream(&stream)?;
        let p = GlobalLock(hg) as *const u8;
        if p.is_null() || GlobalSize(hg) < size {
            return Err(fail());
        }
        let mut out = Vec::new();
        if out.try_reserve_exact(size).is_err() {
            let _ = GlobalUnlock(hg);
            return Err(fail());
        }
        out.extend_from_slice(std::slice::from_raw_parts(p, size));
        let _ = GlobalUnlock(hg);
        return Ok(Some(out));
    }
    Ok(None)
}

/// Encode a straight-alpha image to memory. For formats without alpha the caller flattens first.
pub fn encode_bytes(s: &Surface, fmt: Fmt, quality: u8) -> Option<Vec<u8>> {
    unsafe { encode_inner(s, fmt, quality, Sink::Memory).ok().flatten() }
}

fn tmp_path(path: &str) -> String {
    format!("{path}.gpaint-tmp")
}

/// Encode to `path` through a temporary file, so a failed save never damages an existing file.
pub fn save_image(s: &Surface, path: &str, fmt: Fmt, quality: u8) -> Result<(), String> {
    let tmp = tmp_path(path);
    let r = unsafe { encode_inner(s, fmt, quality, Sink::File(&tmp)) };
    match r {
        Ok(_) => std::fs::rename(&tmp, path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e.message())
        }
    }
}

/// Write bytes to `path` atomically (temporary file + rename).
pub fn write_atomic(path: &str, data: &[u8]) -> Result<(), String> {
    let tmp = tmp_path(path);
    std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path)).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

pub fn save_gpaint(doc: &Document, path: &str, meta: &str) -> Result<(), String> {
    let data = format::encode(doc, meta).ok_or("Not enough memory to save.")?;
    write_atomic(path, &data)
}

/// The picture as one straight-alpha image. A document with a single fully opaque-blended
/// layer is returned byte for byte (no premultiply round trip), so opening a PNG and saving
/// it again reproduces every channel exactly; otherwise the layers are composited.
pub fn flat_surface(doc: &Document) -> Option<Surface> {
    if let [l] = doc.layers.as_slice() {
        if l.visible && l.opacity == 100 {
            return l.to_surface();
        }
    }
    let mut s = crate::comp::flatten_doc(doc)?;
    s.unpremultiply();
    Some(s)
}

/// Save in any supported format. `matte` (0x00RRGGBB) is what transparent areas are flattened
/// onto for formats without an alpha channel.
pub fn save_document(doc: &Document, path: &str, fmt: Fmt, quality: u8, matte: u32) -> Result<(), String> {
    if fmt == Fmt::Gpaint {
        return save_gpaint(doc, path, "");
    }
    if fmt == Fmt::Psd {
        let data = crate::psd::encode(doc).ok_or("This picture cannot be written as PSD (too large, or not enough memory).")?;
        return write_atomic(path, &data);
    }
    let oom = "Not enough memory to save.";
    let mut s = flat_surface(doc).ok_or(oom)?;
    if !fmt.has_alpha() && has_transparency(&s) {
        s = flatten_on(&s, matte).ok_or(oom)?;
    }
    save_image(&s, path, fmt, quality)
}

// ---------- clipboard ----------

const CF_BITMAP_ID: u32 = 2;
const CF_DIBV5_ID: u32 = 17;
const V5_SIZE: usize = 124;

fn put_u32(b: &mut [u8], off: usize, v: u32) {
    if let Some(d) = b.get_mut(off..off + 4) {
        d.copy_from_slice(&v.to_le_bytes());
    }
}

fn get_u32(b: &[u8], off: usize) -> Option<u32> {
    let d = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
}

/// A CF_DIBV5 block: BITMAPV5HEADER with BGRA bit masks + bottom-up straight-alpha pixels.
pub fn dibv5_pack(s: &Surface) -> Option<Vec<u8>> {
    let n = s.px.len().checked_mul(4)?;
    let mut b = try_vec(V5_SIZE + n, 0u8)?;
    put_u32(&mut b, 0, V5_SIZE as u32); // bV5Size
    put_u32(&mut b, 4, s.w as u32);
    put_u32(&mut b, 8, s.h as u32); // positive = bottom-up
    put_u32(&mut b, 12, 1 | 32 << 16); // planes, bit count
    put_u32(&mut b, 16, 3); // BI_BITFIELDS
    put_u32(&mut b, 20, n as u32);
    put_u32(&mut b, 40, 0x00FF_0000); // red mask
    put_u32(&mut b, 44, 0x0000_FF00);
    put_u32(&mut b, 48, 0x0000_00FF);
    put_u32(&mut b, 52, 0xFF00_0000); // alpha mask
    put_u32(&mut b, 56, 0x7352_4742); // LCS_sRGB
    put_u32(&mut b, 108, 4); // LCS_GM_IMAGES
    let w = s.w as usize;
    for y in 0..s.h as usize {
        let src = s.row((s.h as usize - 1 - y) as i32);
        let d0 = V5_SIZE + y * w * 4;
        for (d, p) in b.get_mut(d0..d0 + w * 4)?.chunks_exact_mut(4).zip(src.iter()) {
            d.copy_from_slice(&p.to_le_bytes());
        }
    }
    Some(b)
}

/// Parse a CF_DIB / CF_DIBV5 block holding 32-bit pixels. Alpha is used only when the header
/// declares an alpha mask; an all-zero alpha channel means "opaque" (many programs leave it 0).
pub fn dib_unpack(b: &[u8]) -> Option<Surface> {
    let size = get_u32(b, 0)? as usize;
    if size < 40 || size > b.len() {
        return None;
    }
    let w = get_u32(b, 4)? as i32;
    let hraw = get_u32(b, 8)? as i32;
    let bits = get_u32(b, 12)? >> 16;
    let comp = get_u32(b, 16)?;
    let (h, bottom_up) = if hraw < 0 { (hraw.checked_neg()?, false) } else { (hraw, true) };
    if bits != 32 || !(comp == 0 || comp == 3) || !size_ok(w, h) {
        return None;
    }
    // Channel masks: in the header from V2 on, after a plain 40-byte header for BI_BITFIELDS.
    let (mut rm, mut gm, mut bm, mut am) = (0x00FF_0000u32, 0x0000_FF00u32, 0x0000_00FFu32, 0u32);
    let mut off = size + get_u32(b, 32)? as usize * 4;
    if comp == 3 {
        let at = 40;
        (rm, gm, bm) = (get_u32(b, at)?, get_u32(b, at + 4)?, get_u32(b, at + 8)?);
        if size == 40 {
            off += 12;
        }
    }
    if size >= 56 {
        am = get_u32(b, 52)?;
    }
    let shift = |m: u32| if m == 0 { 0 } else { m.trailing_zeros() };
    if [rm, gm, bm].iter().any(|&m| m >> shift(m) != 255) || (am != 0 && am >> shift(am) != 255) {
        return None; // unusual bit layouts go through the CF_BITMAP path instead
    }
    let n = (w as usize).checked_mul(h as usize)?;
    let data = b.get(off..off.checked_add(n.checked_mul(4)?)?)?;
    let mut s = Surface::new(w, h)?;
    let mut any_alpha = false;
    for y in 0..h as usize {
        let sy = if bottom_up { h as usize - 1 - y } else { y };
        let src = data.get(sy * w as usize * 4..(sy + 1) * w as usize * 4)?;
        for (d, c) in s.row_mut(y as i32).iter_mut().zip(src.chunks_exact(4)) {
            let v = u32::from_le_bytes([c[0], c[1], c[2], c[3]]);
            let a = if am != 0 { (v & am) >> shift(am) } else { 0 };
            any_alpha |= a != 0;
            *d = a << 24 | ((v & rm) >> shift(rm)) << 16 | ((v & gm) >> shift(gm)) << 8 | (v & bm) >> shift(bm);
        }
    }
    if !any_alpha {
        for p in s.px.iter_mut() {
            *p |= 0xFF00_0000;
        }
    }
    Some(s)
}

unsafe fn open_clipboard(owner: HWND) -> bool {
    // Another process may hold the clipboard for a moment.
    for _ in 0..20 {
        if OpenClipboard(Some(owner)).is_ok() {
            return true;
        }
        Sleep(15);
    }
    false
}

unsafe fn to_hglobal(data: &[u8]) -> Option<HGLOBAL> {
    let mem = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1)).ok()?;
    let p = GlobalLock(mem) as *mut u8;
    if p.is_null() {
        let _ = GlobalFree(Some(mem));
        return None;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
    let _ = GlobalUnlock(mem);
    Some(mem)
}

unsafe fn from_hglobal(h: HANDLE) -> Option<Vec<u8>> {
    let hg = HGLOBAL(h.0);
    let size = GlobalSize(hg);
    let p = GlobalLock(hg) as *const u8;
    if p.is_null() || size == 0 {
        return None;
    }
    let mut v = Vec::new();
    let ok = v.try_reserve_exact(size).is_ok();
    if ok {
        v.extend_from_slice(std::slice::from_raw_parts(p, size));
    }
    let _ = GlobalUnlock(hg);
    ok.then_some(v)
}

fn png_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// Put a straight-alpha image on the clipboard as "PNG" and CF_DIBV5 (Windows derives CF_DIB
/// and CF_BITMAP from the latter for programs that know neither).
pub fn clipboard_set(owner: HWND, s: &Surface) -> bool {
    let png = encode_bytes(s, Fmt::Png, 0);
    let dib = dibv5_pack(s);
    if png.is_none() && dib.is_none() {
        return false;
    }
    unsafe {
        if !open_clipboard(owner) {
            return false;
        }
        let _ = EmptyClipboard();
        let mut ok = false;
        let mut put = |fmt: u32, data: &[u8]| {
            if let Some(mem) = to_hglobal(data) {
                if SetClipboardData(fmt, Some(HANDLE(mem.0))).is_ok() {
                    ok = true;
                } else {
                    let _ = GlobalFree(Some(mem)); // ownership only moves on success
                }
            }
        };
        if let Some(p) = &png {
            put(png_format(), p);
        }
        if let Some(d) = &dib {
            put(CF_DIBV5_ID, d);
        }
        let _ = CloseClipboard();
        ok
    }
}

pub fn clipboard_has_image() -> bool {
    unsafe { IsClipboardFormatAvailable(png_format()).is_ok() || IsClipboardFormatAvailable(CF_DIBV5_ID).is_ok() || IsClipboardFormatAvailable(CF_BITMAP_ID).is_ok() }
}

pub fn clipboard_seq() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Read an image from the clipboard as straight alpha. Order: "PNG" (exact alpha, what
/// browsers and editors provide), CF_DIBV5 with an alpha mask, then the plain bitmap (opaque).
pub fn clipboard_get(owner: HWND) -> Option<Surface> {
    unsafe {
        if !open_clipboard(owner) {
            return None;
        }
        let mut out = None;
        if IsClipboardFormatAvailable(png_format()).is_ok() {
            if let Ok(h) = GetClipboardData(png_format()) {
                out = from_hglobal(h).and_then(|b| decode_bytes(&b));
            }
        }
        if out.is_none() && IsClipboardFormatAvailable(CF_DIBV5_ID).is_ok() {
            if let Ok(h) = GetClipboardData(CF_DIBV5_ID) {
                out = from_hglobal(h).and_then(|b| dib_unpack(&b));
            }
        }
        if out.is_none() && IsClipboardFormatAvailable(CF_BITMAP_ID).is_ok() {
            if let Ok(h) = GetClipboardData(CF_BITMAP_ID) {
                out = bitmap_to_surface(HBITMAP(h.0));
            }
        }
        let _ = CloseClipboard();
        out
    }
}

/// Any GDI bitmap to an opaque surface (GetDIBits does the format conversion).
unsafe fn bitmap_to_surface(hbm: HBITMAP) -> Option<Surface> {
    let mut bm = BITMAP::default();
    if GetObjectW(hbm.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
        return None;
    }
    if !size_ok(bm.bmWidth, bm.bmHeight) {
        return None;
    }
    let mut s = Surface::new(bm.bmWidth, bm.bmHeight)?;
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: bm.bmWidth, biHeight: -bm.bmHeight, biPlanes: 1, biBitCount: 32, ..Default::default() };
    let dc = GetDC(None);
    let n = GetDIBits(dc, hbm, 0, bm.bmHeight as u32, Some(s.px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
    ReleaseDC(None, dc);
    if n == 0 {
        return None;
    }
    for p in s.px.iter_mut() {
        *p |= 0xFF00_0000;
    }
    Some(s)
}

// ---------- recovery ----------

/// `%LOCALAPPDATA%\Gopher\gpaint\recovery`
pub fn recovery_dir() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty())?;
    Some(PathBuf::from(base).join("Gopher").join("gpaint").join("recovery"))
}

/// This process's recovery file.
pub fn recovery_path() -> Option<PathBuf> {
    Some(recovery_dir()?.join(format!("{}.gpaint", std::process::id())))
}

/// Serialize `doc` and write it as this process's recovery file (called on a worker thread).
pub fn write_recovery(doc: &Document, original_path: &str) -> bool {
    let Some(path) = recovery_path() else { return false };
    let Some(dir) = path.parent() else { return false };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    match format::encode(doc, original_path) {
        Some(data) => write_atomic(&path.to_string_lossy(), &data).is_ok(),
        None => false,
    }
}

pub fn delete_recovery() {
    if let Some(p) = recovery_path() {
        let _ = std::fs::remove_file(p);
    }
}

unsafe fn is_live_gpaint(pid: u32) -> bool {
    let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
    let mut code = 0u32;
    let mut alive = GetExitCodeProcess(h, &mut code).is_ok() && code == 259;
    if alive {
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).is_ok() {
            let name = String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]).to_ascii_lowercase();
            alive = name.ends_with("gpaint.exe");
        }
    }
    let _ = CloseHandle(h);
    alive
}

/// Recovery files left behind by gpaint processes that no longer exist.
pub fn orphaned_recoveries() -> Vec<PathBuf> {
    let Some(dir) = recovery_dir() else { return Vec::new() };
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let me = std::process::id();
    let mut out = Vec::new();
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(pid) = name.split('.').next().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == me || unsafe { is_live_gpaint(pid) } {
            continue;
        }
        if name.ends_with(".gpaint-tmp") {
            // Left over from an autosave that was interrupted.
            let _ = std::fs::remove_file(&p);
        } else if name.ends_with(".gpaint") {
            out.push(p);
        }
    }
    out
}
