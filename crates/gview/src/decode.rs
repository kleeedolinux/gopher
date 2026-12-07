//! Decoding straight to the size we need: WIC first, `fallback` for what WIC lacks.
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
use std::sync::atomic::{AtomicU32, Ordering};

/// Window background, as 0x00RRGGBB (also what transparent pixels are composited onto).
pub const BG: u32 = 0x202020;
/// Never hold more than this many pixels for one image (512 MB of BGRA).
pub(crate) const MAX_PX: f64 = 128_000_000.0;

/// A decoded image, already in display orientation, opaque BGRA top-down.
pub struct Img {
    /// Buffer size in pixels.
    pub w: i32,
    pub h: i32,
    /// Full-resolution size of the image in display orientation.
    pub fw: i32,
    pub fh: i32,
    /// Vector source: can be re-rasterized at any size (`fw` x `fh` is its nominal size).
    pub vec: bool,
    pub px: Vec<u32>,
}

/// Largest scale (<= 1) at which a `fw` x `fh` image fits a `bx` x `by` box.
pub fn fit_scale(fw: f64, fh: f64, bx: f64, by: f64) -> f64 {
    if fw <= 0.0 || fh <= 0.0 {
        return 1.0;
    }
    (bx / fw).min(by / fh).min(1.0)
}

/// Buffer size for a `sw` x `sh` source: scaled into `fit` (a box in display
/// orientation; `swap` = the source is a quarter turn away from it), never above
/// MAX_PX, never upscaled.
pub(crate) fn scaled_size(sw: u32, sh: u32, fit: Option<(i32, i32)>, swap: bool) -> (u32, u32) {
    let (fw, fh) = if swap { (sh, sw) } else { (sw, sh) };
    let mut s = match fit {
        Some((bx, by)) => fit_scale(fw as f64, fh as f64, bx.max(1) as f64, by.max(1) as f64),
        None => 1.0,
    };
    let cap = (MAX_PX / (sw as f64 * sh as f64)).sqrt();
    if cap < s {
        s = cap;
    }
    if s < 1.0 {
        (((sw as f64 * s).round() as u32).max(1), ((sh as f64 * s).round() as u32).max(1))
    } else {
        (sw, sh)
    }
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
        Some(Img { w: w as i32, h: h as i32, fw: self.fh, fh: self.fw, vec: self.vec, px })
    }
}

/// Premultiplied BGRA -> opaque, composited over the window background.
pub(crate) fn flatten(px: &mut [u32]) {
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

        let (dw, dh) = scaled_size(sw, sh, fit, swap);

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
        Some(Img { w: w as i32, h: h as i32, fw: fw as i32, fh: fh as i32, vec: false, px })
    }
}

/// Extensions no WIC codec exists for: straight to the fallback decoders.
const NO_WIC: &[&str] = &[
    "tga", "targa", "icb", "vda", "vst", "qoi", "ppm", "pgm", "pbm", "pnm", "pam", "hdr", "exr", "ff", "svg", "svgz",
    "jp2", "j2k", "j2c", "jpf", "jpx", "psd", "psb", "pcx",
];
/// Extensions WIC handles only with an optional codec installed. WIC is tried first;
/// once it has failed where the fallback succeeded, it is skipped for that extension.
const MAYBE_WIC: &[&str] = &["webp", "heic", "heif", "hif", "jxl"];
static WIC_LACKS: AtomicU32 = AtomicU32::new(0);

/// Decode `path`: WIC first, then the fallback decoders. `fit` = box (display
/// orientation) to scale down into, None = full resolution; `rot` = extra quarter turns
/// clockwise; `up` = a vector image may be rasterized above its nominal size.
pub fn open(wic: Option<&Wic>, path: &str, fit: Option<(i32, i32)>, rot: u8, up: bool) -> Option<Img> {
    let ext = crate::fallback::ext_of(path);
    let maybe = MAYBE_WIC.iter().position(|e| *e == ext);
    let skip = NO_WIC.contains(&ext.as_str()) || maybe.is_some_and(|i| WIC_LACKS.load(Ordering::Relaxed) >> i & 1 == 1);
    let by_wic = || wic.and_then(|x| x.decode(path, fit, rot));
    if !skip {
        if let Some(img) = by_wic() {
            return Some(img);
        }
    }
    let img = crate::fallback::decode(path, fit, rot, up);
    match (&img, skip, maybe) {
        (Some(_), false, Some(i)) => {
            WIC_LACKS.fetch_or(1 << i, Ordering::Relaxed);
        }
        (None, true, _) => return by_wic(), // e.g. a JPEG that was renamed to .tga
        _ => {}
    }
    img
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

    // ---------- fallback decoders ----------

    use crate::fallback::decode_bytes;
    use image::{DynamicImage, ImageFormat, Rgb, Rgb32FImage, RgbImage};

    const W: u32 = 13;
    const H: u32 = 7;

    /// Opaque test pattern; every pixel differs.
    fn pattern() -> RgbImage {
        RgbImage::from_fn(W, H, |x, y| Rgb([(x * 19) as u8, (y * 36) as u8, (x * 7 + y * 11) as u8]))
    }

    fn encode(img: &DynamicImage, f: ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, f).unwrap();
        out.into_inner()
    }

    fn bgr(p: &Rgb<u8>) -> u32 {
        0xff00_0000 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
    }

    /// Prefixes and single-byte corruptions of `data` must decode or fail, never panic
    /// (a panic aborts the whole test binary: both profiles use panic = "abort").
    fn mangle(data: &[u8], ext: &str) {
        let step = (data.len() / 24).max(1);
        for n in (0..data.len()).step_by(step) {
            let _ = decode_bytes(&data[..n], ext, Some((8, 8)), 0, false);
            let mut bad = data.to_vec();
            bad[n] ^= 0xff;
            let _ = decode_bytes(&bad, ext, None, 1, false);
        }
    }

    #[test]
    fn lossless_formats_round_trip() {
        let src = pattern();
        let rgb = DynamicImage::ImageRgb8(src.clone());
        let rgba16 = DynamicImage::ImageRgba16(rgb.to_rgba16());
        for (f, ext, img) in [
            (ImageFormat::Tga, "tga", &rgb),
            (ImageFormat::Qoi, "qoi", &rgb),
            (ImageFormat::Pnm, "ppm", &rgb),
            (ImageFormat::WebP, "webp", &rgb),
            (ImageFormat::Farbfeld, "ff", &rgba16),
        ] {
            let data = encode(img, f);
            let i = decode_bytes(&data, ext, None, 0, false).unwrap_or_else(|| panic!("{ext} failed"));
            assert_eq!((i.w, i.h, i.fw, i.fh, i.vec), (W as i32, H as i32, W as i32, H as i32, false), "{ext}");
            let want: Vec<u32> = src.pixels().map(bgr).collect();
            assert_eq!(i.px, want, "{ext}");
            // Quarter turn: sizes swap, the top-left pixel moves to the top-right.
            let r = decode_bytes(&data, ext, None, 1, false).unwrap();
            assert_eq!((r.w, r.h, r.fw, r.fh), (H as i32, W as i32, H as i32, W as i32), "{ext}");
            assert_eq!(r.px[H as usize - 1], want[0], "{ext}");
            mangle(&data, ext);
        }
    }

    #[test]
    fn format_is_sniffed_not_trusted_from_the_extension() {
        let data = encode(&DynamicImage::ImageRgb8(pattern()), ImageFormat::Qoi);
        assert!(decode_bytes(&data, "webp", None, 0, false).is_some());
        assert!(decode_bytes(&data, "", None, 0, false).is_some());
        // Formats WIC owns are not decoded here, whatever the extension says.
        assert!(decode_bytes(b"\x89PNG\r\n\x1a\n0000000000000000", "tga", None, 0, false).is_none());
        assert!(decode_bytes(b"", "svg", None, 0, false).is_none());
        // AVIF is recognised and refused (no decoder).
        assert!(decode_bytes(b"\0\0\0\x1cftypavif\0\0\0\0avifmif1miaf", "avif", None, 0, false).is_none());
    }

    #[test]
    fn fit_decode_downscales_with_area_average() {
        // 8x4 checkerboard of black and white -> 4x2 of mid grey.
        let img = RgbImage::from_fn(8, 4, |x, y| if (x + y) % 2 == 0 { Rgb([255; 3]) } else { Rgb([0; 3]) });
        let data = encode(&DynamicImage::ImageRgb8(img), ImageFormat::Qoi);
        let i = decode_bytes(&data, "qoi", Some((4, 2)), 0, false).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh), (4, 2, 8, 4));
        assert!(i.px.iter().all(|p| *p == 0xff80_8080), "{:x?}", i.px);
        // A flat colour stays flat at a ratio that is not an integer.
        let flat = RgbImage::from_pixel(37, 23, Rgb([200, 100, 50]));
        let data = encode(&DynamicImage::ImageRgb8(flat), ImageFormat::Qoi);
        let i = decode_bytes(&data, "qoi", Some((10, 10)), 0, false).unwrap();
        assert_eq!((i.w, i.h), (10, 6));
        assert!(i.px.iter().all(|p| *p == 0xffc8_6432), "{:x?}", i.px);
        // The box is in display orientation: rotated, 23x37 fits 10x10 as 6x10.
        let r = decode_bytes(&data, "qoi", Some((10, 10)), 1, false).unwrap();
        assert_eq!((r.w, r.h, r.fw, r.fh), (6, 10, 23, 37));
    }

    #[test]
    fn transparency_is_composited_on_the_background() {
        let img = image::RgbaImage::from_fn(2, 1, |x, _| image::Rgba([255, 0, 0, if x == 0 { 0 } else { 255 }]));
        let data = encode(&DynamicImage::ImageRgba8(img), ImageFormat::Qoi);
        let i = decode_bytes(&data, "qoi", None, 0, false).unwrap();
        assert_eq!(i.px, vec![0xff00_0000 | BG, 0xffff_0000]);
    }

    /// 4 pixels of linear light: black, mid grey, white, 4x over white.
    fn hdr_pattern() -> DynamicImage {
        let v = [0.0f32, 0.18, 1.0, 4.0];
        DynamicImage::ImageRgb32F(Rgb32FImage::from_fn(4, 1, |x, _| Rgb([v[x as usize]; 3])))
    }

    fn check_tone_mapped(i: &Img) {
        let g: Vec<u32> = i.px.iter().map(|p| p & 255).collect();
        assert_eq!(i.px.len(), 4);
        assert_eq!(g[0], 0);
        assert!((110..=125).contains(&g[1]), "mid grey {g:?}"); // sRGB(0.18) = 118
        assert!((240..=252).contains(&g[2]), "white rolls off {g:?}");
        assert!(g[3] > g[2], "highlights keep their order {g:?}");
        assert!(i.px.iter().all(|p| p >> 24 == 255 && (p >> 16 & 255) == (p & 255)));
    }

    #[test]
    fn radiance_hdr_is_tone_mapped() {
        let data = encode(&hdr_pattern(), ImageFormat::Hdr);
        check_tone_mapped(&decode_bytes(&data, "hdr", None, 0, false).unwrap());
        mangle(&data, "hdr");
    }

    #[cfg(feature = "exr")]
    #[test]
    fn openexr_is_tone_mapped() {
        let data = encode(&hdr_pattern(), ImageFormat::OpenExr);
        check_tone_mapped(&decode_bytes(&data, "exr", None, 0, false).unwrap());
        mangle(&data, "exr");
    }

    #[cfg(feature = "svg")]
    #[test]
    fn svg_is_rasterized_at_the_requested_size() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="10" height="10" fill="#ff0000"/></svg>"##;
        let i = decode_bytes(svg, "svg", None, 0, false).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh, i.vec), (20, 10, 20, 10, true));
        assert_eq!((i.px[0], i.px[19]), (0xffff_0000, 0xff00_0000 | BG));
        // Fit box smaller than the image: scaled down.
        let i = decode_bytes(svg, "svg", Some((10, 10)), 0, false).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh), (10, 5, 20, 10));
        // Fit box larger: nominal size, unless asked to go above it (zoom).
        let i = decode_bytes(svg, "svg", Some((200, 200)), 0, false).unwrap();
        assert_eq!((i.w, i.h), (20, 10));
        let i = decode_bytes(svg, "svg", Some((200, 200)), 0, true).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh, i.vec), (200, 100, 20, 10, true));
        assert_eq!((i.px[0], i.px[199]), (0xffff_0000, 0xff00_0000 | BG));
        // Rotated: the box is in display orientation.
        let i = decode_bytes(svg, "svg", Some((100, 200)), 1, true).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh), (100, 200, 10, 20));
        // No extension needed, and text does not break it.
        assert!(decode_bytes(svg, "", None, 0, false).is_some());
        let text = br##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="20"><text x="2" y="15">Hi</text></svg>"##;
        assert!(decode_bytes(text, "svg", None, 0, false).is_some());
        mangle(svg, "svg");
        assert!(decode_bytes(&svg[..40], "svg", None, 0, false).is_none());
    }

    #[cfg(feature = "jxl")]
    #[test]
    fn jpeg_xl_decodes() {
        let data = include_bytes!("../testdata/tiny.jxl");
        let i = decode_bytes(data, "jxl", Some((64, 64)), 0, false).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh), (64, 64, 1024, 1024));
        assert!(i.px.iter().all(|p| p >> 24 == 255));
        for n in [0, 1, 2, 7, 20, 40, 60] {
            let _ = decode_bytes(&data[..n], "jxl", Some((8, 8)), 0, false);
        }
        assert!(decode_bytes(&data[..12], "jxl", None, 0, false).is_none());
    }

    #[cfg(feature = "jp2")]
    #[test]
    fn jpeg_2000_decodes() {
        let data = include_bytes!("../testdata/tiny.jp2");
        let i = decode_bytes(data, "jp2", None, 0, false).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh), (16, 16, 16, 16));
        // A red / green split (the encoder's colour conversion costs a few levels).
        let (l, r) = (i.px[0], i.px[15]);
        assert!((l >> 16 & 255) > 240 && (l >> 8 & 255) < 15 && (l & 255) < 15, "{l:x}");
        assert!((r >> 16 & 255) < 15 && (r >> 8 & 255) > 240 && (r & 255) < 15, "{r:x}");
        mangle(data, "jp2");
        assert!(decode_bytes(&data[..data.len() / 3], "jp2", None, 0, false).is_none());
    }

    #[cfg(feature = "heic")]
    #[test]
    fn heic_decodes() {
        let data = include_bytes!("../testdata/tiny.heic");
        let i = decode_bytes(data, "heic", None, 0, false).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh), (64, 64, 64, 64));
        // Lossy file of a red / green split: left edge red-ish, right edge green-ish.
        let (l, r) = (i.px[32 * 64 + 2], i.px[32 * 64 + 61]);
        assert!((l >> 16 & 255) > 200 && (l >> 8 & 255) < 60, "{l:x}");
        assert!((r >> 16 & 255) < 60 && (r >> 8 & 255) > 200, "{r:x}");
        mangle(data, "heic");
        assert!(decode_bytes(&data[..data.len() - 20], "heic", None, 0, false).is_none());
    }

    fn psd_header(channels: u16, mode: u16, compression: u16) -> Vec<u8> {
        let mut d = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
        d.extend(channels.to_be_bytes());
        d.extend([0, 0, 0, 2, 0, 0, 0, 2, 0, 8]); // 2 rows, 2 columns, 8 bits
        d.extend(mode.to_be_bytes());
        d.extend([0; 12]); // empty colour data, resources, layers
        d.extend(compression.to_be_bytes());
        d
    }

    #[test]
    fn psd_composite_raw_and_rle() {
        let want = vec![0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xff0a_141e];
        let mut raw = psd_header(3, 3, 0);
        raw.extend([255, 0, 0, 10, 0, 255, 0, 20, 0, 0, 255, 30]);
        let i = decode_bytes(&raw, "psd", None, 0, false).unwrap();
        assert_eq!((i.w, i.h, i.px), (2, 2, want.clone()));

        // Same planes, PackBits: 6 row sizes, then literal rows (count byte 1 = 2 bytes).
        let mut rle = psd_header(3, 3, 1);
        rle.extend([0, 3].repeat(6));
        for row in [[255, 0], [0, 10], [0, 255], [0, 20], [0, 0], [255, 30]] {
            rle.extend([1, row[0], row[1]]);
        }
        assert_eq!(decode_bytes(&rle, "psd", None, 0, false).unwrap().px, want);

        // A fourth channel is alpha; a run of two transparent pixels shows the background.
        let mut a = psd_header(4, 3, 0);
        a.extend([255, 0, 0, 10, 0, 255, 0, 20, 0, 0, 255, 30, 0, 0, 255, 255]);
        let i = decode_bytes(&a, "psd", None, 0, false).unwrap();
        assert_eq!(i.px, vec![0xff00_0000 | BG, 0xff00_0000 | BG, want[2], want[3]]);

        mangle(&raw, "psd");
        mangle(&rle, "psd");
        assert!(decode_bytes(&raw[..raw.len() - 1], "psd", None, 0, false).is_none());
        assert!(decode_bytes(&rle[..rle.len() - 1], "psd", None, 0, false).is_none());
    }

    #[test]
    fn pcx_24_bit() {
        let mut d = vec![0u8; 128];
        (d[0], d[1], d[2], d[3]) = (0x0a, 5, 1, 8);
        (d[8], d[10]) = (1, 1); // xmax, ymax: 2x2
        (d[65], d[66]) = (3, 2); // planes, bytes per line
        // Row 0: red, green. Row 1: two pixels of (0x50, 0x50, 0x50) as runs.
        d.extend([0xc1, 255, 0, 0, 0xc1, 255, 0, 0]);
        d.extend([0xc2, 0x50, 0xc2, 0x50, 0xc2, 0x50]);
        let i = decode_bytes(&d, "pcx", None, 0, false).unwrap();
        assert_eq!((i.w, i.h), (2, 2));
        assert_eq!(i.px, vec![0xffff_0000, 0xff00_ff00, 0xff50_5050, 0xff50_5050]);
        mangle(&d, "pcx");
        assert!(decode_bytes(&d[..d.len() - 1], "pcx", None, 0, false).is_none());
    }

    #[test]
    fn open_reaches_the_fallback_from_a_file() {
        let dir = std::env::temp_dir().join(format!("gview-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("Pattern.TGA");
        std::fs::write(&p, encode(&DynamicImage::ImageRgb8(pattern()), ImageFormat::Tga)).unwrap();
        let path = p.to_string_lossy().into_owned();
        let i = open(None, &path, Some((6, 6)), 0, false).unwrap();
        assert_eq!((i.w, i.h, i.fw, i.fh), (6, 3, W as i32, H as i32));
        // Truncated on disk: the error screen, not a crash.
        std::fs::write(&p, &std::fs::read(&p).unwrap()[..40]).unwrap();
        assert!(open(None, &path, None, 0, false).is_none());
        assert!(open(None, &dir.join("missing.qoi").to_string_lossy(), None, 0, false).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
