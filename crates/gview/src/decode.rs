//! WIC decoding straight to the size we need.
//!
//! JPEGs are scaled by the decoder itself (IWICBitmapScaler on the frame uses the
//! codec's IWICBitmapSourceTransform = native DCT downscaling), so a fit-to-window
//! decode of a 24 MP photo costs window-size memory and a fraction of a full decode.

use gcore::windows::core::{w, Interface, PCWSTR};
use gcore::windows::Win32::Foundation::GENERIC_READ;
use gcore::windows::Win32::Graphics::Imaging::*;
use gcore::windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use gcore::windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use gcore::windows::Win32::System::Variant::VT_UI2;

/// Window background, as 0x00RRGGBB (also what transparent pixels are composited onto).
pub const BG: u32 = 0x202020;
/// Never hold more than this many pixels for one image (512 MB of BGRA).
const MAX_PX: f64 = 128_000_000.0;

/// A decoded image, already in display orientation, opaque BGRA top-down.
pub struct Img {
    /// Buffer size in pixels.
    pub w: i32,
    pub h: i32,
    /// Full-resolution size of the image in display orientation.
    pub fw: i32,
    pub fh: i32,
    pub px: Vec<u32>,
}

/// Largest scale (<= 1) at which a `fw` x `fh` image fits a `bx` x `by` box.
pub fn fit_scale(fw: f64, fh: f64, bx: f64, by: f64) -> f64 {
    if fw <= 0.0 || fh <= 0.0 {
        return 1.0;
    }
    (bx / fw).min(by / fh).min(1.0)
}

/// EXIF-style orientation transform (op 1..=8). Returns the new buffer and its size.
/// 2 = mirror, 3 = 180, 4 = flip, 5 = transpose, 6 = 90 CW, 7 = transverse, 8 = 90 CCW.
pub fn xform(src: &[u32], w: usize, h: usize, op: u8) -> Option<(Vec<u32>, usize, usize)> {
    let (dw, dh) = if op >= 5 { (h, w) } else { (w, h) };
    if dw == 0 || dh == 0 || src.len() < w * h {
        return None;
    }
    let mut d: Vec<u32> = Vec::new();
    d.try_reserve_exact(dw * dh).ok()?;
    d.resize(dw * dh, 0);
    for (y, row) in d.chunks_exact_mut(dw).enumerate() {
        for (x, o) in row.iter_mut().enumerate() {
            let (sx, sy) = match op {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (y, h - 1 - x),
                7 => (w - 1 - y, h - 1 - x),
                8 => (w - 1 - y, x),
                _ => (x, y),
            };
            *o = src[sy * w + sx];
        }
    }
    Some((d, dw, dh))
}

impl Img {
    /// Rotate by a quarter turn (cw = true: clockwise).
    pub fn rotated(&self, cw: bool) -> Option<Img> {
        let (px, w, h) = xform(&self.px, self.w as usize, self.h as usize, if cw { 6 } else { 8 })?;
        Some(Img { w: w as i32, h: h as i32, fw: self.fh, fh: self.fw, px })
    }
}

/// Premultiplied BGRA -> opaque, composited over the window background.
fn flatten(px: &mut [u32]) {
    let (br, bg, bb) = ((BG >> 16) & 255, (BG >> 8) & 255, BG & 255);
    for p in px.iter_mut() {
        let a = *p >> 24;
        if a != 255 {
            let k = 255 - a;
            let r = (((*p >> 16) & 255) + (br * k + 127) / 255).min(255);
            let g = (((*p >> 8) & 255) + (bg * k + 127) / 255).min(255);
            let b = ((*p & 255) + (bb * k + 127) / 255).min(255);
            *p = 0xff00_0000 | r << 16 | g << 8 | b;
        }
    }
}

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

/// One WIC factory; create one per thread after CoInitializeEx.
pub struct Wic(IWICImagingFactory);

impl Wic {
    pub fn new() -> Option<Wic> {
        unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok().map(Wic) }
    }

    /// Decode `path`. `fit` = box (display orientation) to scale down into; None = full
    /// resolution. `rot` = extra quarter turns clockwise on top of EXIF orientation.
    pub fn decode(&self, path: &str, fit: Option<(i32, i32)>, rot: u8) -> Option<Img> {
        unsafe { self.decode_inner(path, fit, rot) }
    }

    unsafe fn decode_inner(&self, path: &str, fit: Option<(i32, i32)>, rot: u8) -> Option<Img> {
        let f = &self.0;
        let wpath = gcore::w(path);
        let dec = f
            .CreateDecoderFromFilename(PCWSTR(wpath.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let container = dec.GetContainerFormat().unwrap_or_default();
        let mut frame = dec.GetFrame(0).ok()?;
        let (mut sw, mut sh) = (0u32, 0u32);
        frame.GetSize(&mut sw, &mut sh).ok()?;
        if container == GUID_ContainerFormatIco {
            // Frame 0 of an .ico is often the smallest; show the largest.
            for i in 1..dec.GetFrameCount().unwrap_or(1) {
                if let Ok(fr) = dec.GetFrame(i) {
                    let (mut a, mut b) = (0u32, 0u32);
                    if fr.GetSize(&mut a, &mut b).is_ok() && a > sw {
                        (frame, sw, sh) = (fr, a, b);
                    }
                }
            }
        }
        if sw == 0 || sh == 0 {
            return None;
        }
        let ori = orientation(&frame);
        let swap = (ori >= 5) ^ (rot & 1 == 1);
        let (fw, fh) = if swap { (sh, sw) } else { (sw, sh) };

        let mut s = match fit {
            Some((bx, by)) => fit_scale(fw as f64, fh as f64, bx.max(1) as f64, by.max(1) as f64),
            None => 1.0,
        };
        let cap = (MAX_PX / (sw as f64 * sh as f64)).sqrt();
        if cap < s {
            s = cap;
        }
        let (dw, dh) = if s < 1.0 {
            (((sw as f64 * s).round() as u32).max(1), ((sh as f64 * s).round() as u32).max(1))
        } else {
            (sw, sh)
        };

        let conv = f.CreateFormatConverter().ok()?;
        let init = |src: &IWICBitmapSource| {
            conv.Initialize(src, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)
        };
        let raw: IWICBitmapSource = frame.cast().ok()?;
        let src: IWICBitmapSource = if (dw, dh) == (sw, sh) {
            init(&raw).ok()?;
            conv.cast().ok()?
        } else if container == GUID_ContainerFormatJpeg {
            // Scaler directly on the frame so the JPEG codec downscales in the DCT domain.
            let sc = f.CreateBitmapScaler().ok()?;
            sc.Initialize(&raw, dw, dh, WICBitmapInterpolationModeFant).ok()?;
            let scaled: IWICBitmapSource = sc.cast().ok()?;
            init(&scaled).ok()?;
            conv.cast().ok()?
        } else {
            // Convert first: scaling premultiplied BGRA is correct for alpha and for
            // indexed formats (which the scaler would only resample nearest-neighbour).
            init(&raw).ok()?;
            let sc = f.CreateBitmapScaler().ok()?;
            sc.Initialize(&conv, dw, dh, WICBitmapInterpolationModeFant).ok()?;
            sc.cast().ok()?
        };

        let n = dw as usize * dh as usize;
        let mut px: Vec<u32> = Vec::new();
        px.try_reserve_exact(n).ok()?;
        px.resize(n, 0);
        let bytes = std::slice::from_raw_parts_mut(px.as_mut_ptr() as *mut u8, n * 4);
        src.CopyPixels(std::ptr::null(), dw * 4, bytes).ok()?;
        if container != GUID_ContainerFormatJpeg {
            flatten(&mut px);
        }

        let (mut w, mut h) = (dw as usize, dh as usize);
        for op in [ori, [1u8, 6, 3, 8][(rot & 3) as usize]] {
            if op != 1 {
                (px, w, h) = xform(&px, w, h, op)?;
            }
        }
        Some(Img { w: w as i32, h: h as i32, fw: fw as i32, fh: fh as i32, px })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_cw_moves_corners() {
        // 3x2:  1 2 3
        //       4 5 6
        let (d, w, h) = xform(&[1, 2, 3, 4, 5, 6], 3, 2, 6).unwrap();
        assert_eq!((w, h), (2, 3));
        assert_eq!(d, vec![4, 1, 5, 2, 6, 3]);
        let (d, w, h) = xform(&[1, 2, 3, 4, 5, 6], 3, 2, 8).unwrap();
        assert_eq!((w, h), (2, 3));
        assert_eq!(d, vec![3, 6, 2, 5, 1, 4]);
    }

    #[test]
    fn inverse_pairs_are_identity() {
        let src: Vec<u32> = (0..12).collect();
        for (a, b) in [(6u8, 8u8), (2, 2), (3, 3), (4, 4), (5, 5), (7, 7)] {
            let (d, w, h) = xform(&src, 4, 3, a).unwrap();
            let (e, w2, h2) = xform(&d, w, h, b).unwrap();
            assert_eq!((w2, h2), (4, 3));
            assert_eq!(e, src, "op {a} then {b}");
        }
    }

    #[test]
    fn fit_never_upscales() {
        assert_eq!(fit_scale(100.0, 50.0, 1000.0, 1000.0), 1.0);
        assert_eq!(fit_scale(6000.0, 4000.0, 1500.0, 2000.0), 0.25);
        assert_eq!(fit_scale(4000.0, 6000.0, 1500.0, 1500.0), 0.25);
    }

    #[test]
    fn flatten_makes_opaque() {
        let mut p = [0u32, 0xffff_ffff, 0x8040_4040];
        flatten(&mut p);
        assert_eq!(p[0], 0xff00_0000 | BG);
        assert_eq!(p[1], 0xffff_ffff);
        assert_eq!(p[2] >> 24, 255);
    }
}
