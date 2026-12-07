//! Decoders for formats without a WIC codec. Only reached after WIC failed (or for
//! extensions WIC never handles), so nothing here costs the JPEG/PNG path anything.
//!
//! Every decoder yields a `Raster` (full size, or target size for vectors); `finish`
//! then box-filters it down to the fit size and hands back the same `Img` WIC produces.

use crate::decode::{flatten, scaled_size, xform, Img, MAX_PX};
use image::{DynamicImage, ImageDecoder, ImageFormat};
use std::io::{Cursor, Read};

/// Largest file read into memory for a fallback decode.
const MAX_FILE: u64 = 1 << 30;
/// Most pixels a vector image is rasterized to (64 MB of BGRA).
pub const VEC_MAX_PX: f64 = 16_000_000.0;

enum Pix {
    /// Interleaved 8-bit: 1 = grey, 2 = grey + alpha, 3 = RGB, 4 = RGBA.
    U8 { data: Vec<u8>, ch: usize, premul: bool },
    /// Interleaved linear float RGB (3) or premultiplied RGBA (4); tone-mapped on output.
    F32 { data: Vec<f32>, ch: usize },
    /// Premultiplied BGRA, ready to show.
    #[cfg_attr(not(feature = "svg"), allow(dead_code))]
    Bgra(Vec<u32>),
}

struct Raster {
    w: usize,
    h: usize,
    pix: Pix,
    /// EXIF-style orientation still to apply (1 = none).
    ori: u8,
    /// Vector image: nominal size (the buffer is already at its target size).
    nominal: Option<(usize, usize)>,
}

impl Raster {
    fn u8(w: usize, h: usize, data: Vec<u8>, ch: usize) -> Option<Raster> {
        if !(1..=4).contains(&ch) || data.len() < w.checked_mul(h)?.checked_mul(ch)? {
            return None;
        }
        Some(Raster { w, h, pix: Pix::U8 { data, ch, premul: false }, ori: 1, nominal: None })
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fmt {
    Image(ImageFormat),
    Svg,
    Jxl,
    Jp2,
    Heic,
    Psd,
    Pcx,
}

/// Sizes are validated before any pixel buffer is allocated.
fn check(w: usize, h: usize) -> Option<()> {
    (w > 0 && h > 0 && w as f64 * h as f64 <= MAX_PX).then_some(())
}

/// Zero-filled buffer, or None when the memory is not there.
fn zeroed<T: Clone + Default>(n: usize) -> Option<Vec<T>> {
    let mut v: Vec<T> = Vec::new();
    v.try_reserve_exact(n).ok()?;
    v.resize(n, T::default());
    Some(v)
}

fn sniff(d: &[u8], ext: &str) -> Option<Fmt> {
    if d.len() >= 12 && &d[4..8] == b"ftyp" {
        // Major brand, then the compatible brands (a `mif1` file can be either codec).
        let end = (u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as usize).clamp(12, d.len().min(256));
        let brands = || d[8..end].chunks_exact(4).enumerate().filter(|(i, _)| *i != 1).map(|(_, b)| b);
        if brands().any(|b| b == b"avif" || b == b"avis") {
            return None; // AV1: no decoder that builds here (see Cargo.toml)
        }
        if brands().any(|b| [&b"heic"[..], b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"msf1"].contains(&b)) {
            return Some(Fmt::Heic);
        }
        return None;
    }
    if d.starts_with(&[0xff, 0x0a]) || d.starts_with(b"\0\0\0\x0cJXL \r\n\x87\n") {
        return Some(Fmt::Jxl);
    }
    if d.starts_with(b"\0\0\0\x0cjP  ") || d.starts_with(&[0xff, 0x4f, 0xff, 0x51]) {
        return Some(Fmt::Jp2);
    }
    if d.starts_with(b"8BPS") {
        return Some(Fmt::Psd);
    }
    if let Ok(f) = image::guess_format(d) {
        use ImageFormat::*;
        return matches!(f, WebP | Pnm | Hdr | OpenExr | Farbfeld | Qoi).then_some(Fmt::Image(f));
    }
    let head = &d[..d.len().min(2048)];
    let has = |pat: &[u8]| head.windows(pat.len()).any(|w| w == pat);
    if matches!(ext, "svg" | "svgz") || has(b"<svg") {
        return Some(Fmt::Svg);
    }
    match ext {
        "tga" | "targa" | "icb" | "vda" | "vst" => Some(Fmt::Image(ImageFormat::Tga)),
        "pcx" if d.len() > 128 && d[0] == 0x0a => Some(Fmt::Pcx),
        _ => None,
    }
}

/// Lower-case extension of `path` (no dot).
pub fn ext_of(path: &str) -> String {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    match name.rfind('.') {
        Some(i) => name[i + 1..].to_ascii_lowercase(),
        None => String::new(),
    }
}

/// Decode `path` without WIC. Same contract as `Wic::decode`; `up` lets a vector image
/// be rasterized larger than its nominal size (sharp zoom).
pub fn decode(path: &str, fit: Option<(i32, i32)>, rot: u8, up: bool) -> Option<Img> {
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len == 0 || len > MAX_FILE {
        return None;
    }
    let mut data: Vec<u8> = Vec::new();
    data.try_reserve_exact(len as usize + 1).ok()?;
    f.read_to_end(&mut data).ok()?;
    decode_bytes(&data, &ext_of(path), fit, rot, up)
}

pub fn decode_bytes(data: &[u8], ext: &str, fit: Option<(i32, i32)>, rot: u8, up: bool) -> Option<Img> {
    let r = match sniff(data, ext)? {
        Fmt::Image(f) => raster_image(data, f),
        Fmt::Svg => svg(data, fit, rot, up),
        Fmt::Jxl => jxl(data),
        Fmt::Jp2 => jp2(data),
        Fmt::Heic => heic(data),
        Fmt::Psd => psd(data),
        Fmt::Pcx => pcx(data),
    }?;
    finish(r, fit, rot)
}

// ---------- common back end ----------

/// Linear light -> 8-bit sRGB with a soft shoulder, so highlights above 1.0 roll off
/// instead of clipping. Index = value in 0..=1 scaled to 0..=4095.
fn tone_lut() -> Vec<u8> {
    (0..4096)
        .map(|i| {
            let x = i as f32 / 4095.0;
            let s = if x <= 0.003_130_8 { 12.92 * x } else { 1.055 * x.powf(1.0 / 2.4) - 0.055 };
            (s * 255.0 + 0.5) as u8
        })
        .collect()
}

fn tone(lut: &[u8], x: f32) -> u32 {
    // NaN and negatives land on 0.
    let x = if x > 0.8 { 0.8 + 0.2 * (1.0 - (-(x - 0.8) / 0.2).exp()) } else { x.max(0.0) };
    lut[((x * 4095.0 + 0.5) as usize).min(4095)] as u32
}

fn pack(r: u32, g: u32, b: u32, a: u32) -> u32 {
    if a == 255 {
        return 0xff00_0000 | r << 16 | g << 8 | b;
    }
    let m = |c: u32| (c * a + 127) / 255;
    a << 24 | m(r) << 16 | m(g) << 8 | m(b)
}

/// Convert source row `y` to premultiplied BGRA.
fn row_into(pix: &Pix, w: usize, y: usize, lut: &[u8], out: &mut [u32]) {
    match pix {
        Pix::Bgra(d) => out.copy_from_slice(&d[y * w..(y + 1) * w]),
        Pix::U8 { data, ch, premul } => {
            let src = &data[y * w * ch..(y + 1) * w * ch];
            for (o, p) in out.iter_mut().zip(src.chunks_exact(*ch)) {
                *o = match *ch {
                    1 => 0xff00_0000 | p[0] as u32 * 0x01_0101,
                    2 => pack(p[0] as u32, p[0] as u32, p[0] as u32, p[1] as u32),
                    3 => 0xff00_0000 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32,
                    _ if *premul => {
                        let a = p[3] as u32;
                        a << 24 | (p[0] as u32).min(a) << 16 | (p[1] as u32).min(a) << 8 | (p[2] as u32).min(a)
                    }
                    _ => pack(p[0] as u32, p[1] as u32, p[2] as u32, p[3] as u32),
                };
            }
        }
        Pix::F32 { data, ch } => {
            let src = &data[y * w * ch..(y + 1) * w * ch];
            for (o, p) in out.iter_mut().zip(src.chunks_exact(*ch)) {
                *o = if *ch == 4 {
                    let a = if p[3] > 0.0 { p[3].min(1.0) } else { 0.0 };
                    let k = if a > 0.0 { 1.0 / a } else { 0.0 };
                    pack(tone(lut, p[0] * k), tone(lut, p[1] * k), tone(lut, p[2] * k), (a * 255.0 + 0.5) as u32)
                } else {
                    0xff00_0000 | tone(lut, p[0]) << 16 | tone(lut, p[1]) << 8 | tone(lut, p[2])
                };
            }
        }
    }
}

/// Area-average (box) downscale of `sw` x `sh` rows produced by `row` to `dw` x `dh`.
/// Requires dw <= sw and dh <= sh; each source pixel then touches at most two outputs
/// per axis and the weights of every output pixel sum to 1.
fn resample(sw: usize, sh: usize, dw: usize, dh: usize, mut row: impl FnMut(usize, &mut [u32])) -> Option<Vec<u32>> {
    let mut out: Vec<u32> = zeroed(dw.checked_mul(dh)?)?;
    if (dw, dh) == (sw, sh) {
        for (y, r) in out.chunks_exact_mut(dw).enumerate() {
            row(y, r);
        }
        return Some(out);
    }
    let split = |i: usize, r: f64, n: usize| {
        let a = i as f64 * r;
        let d0 = (a as usize).min(n - 1);
        let w0 = ((d0 + 1) as f64).min(a + r) - a;
        (d0, w0 as f32, (r - w0).max(0.0) as f32)
    };
    let (rx, ry) = (dw as f64 / sw as f64, dh as f64 / sh as f64);
    let hmap: Vec<(usize, f32, f32)> = (0..sw).map(|x| split(x, rx, dw)).collect();
    let mut line: Vec<u32> = zeroed(sw)?;
    let mut hrow: Vec<f32> = zeroed(dw * 4)?;
    let mut acc0: Vec<f32> = zeroed(dw * 4)?;
    let mut acc1: Vec<f32> = zeroed(dw * 4)?;
    let emit = |acc: &[f32], dst: &mut [u32]| {
        for (o, c) in dst.iter_mut().zip(acc.chunks_exact(4)) {
            let q = |v: f32| ((v + 0.5) as u32).min(255);
            *o = q(c[3]) << 24 | q(c[2]) << 16 | q(c[1]) << 8 | q(c[0]);
        }
    };
    let mut cur = 0usize;
    for y in 0..sh {
        row(y, &mut line);
        hrow.fill(0.0);
        for (p, &(d0, w0, w1)) in line.iter().zip(&hmap) {
            let c = [(p & 255) as f32, (p >> 8 & 255) as f32, (p >> 16 & 255) as f32, (p >> 24) as f32];
            for k in 0..4 {
                hrow[d0 * 4 + k] += c[k] * w0;
            }
            if w1 > 0.0 && d0 + 1 < dw {
                for k in 0..4 {
                    hrow[d0 * 4 + 4 + k] += c[k] * w1;
                }
            }
        }
        let (e0, v0, v1) = split(y, ry, dh);
        if e0 > cur {
            emit(&acc0, &mut out[cur * dw..(cur + 1) * dw]);
            std::mem::swap(&mut acc0, &mut acc1);
            acc1.fill(0.0);
            cur = e0;
        }
        for ((a0, a1), h) in acc0.iter_mut().zip(acc1.iter_mut()).zip(&hrow) {
            *a0 += h * v0;
            *a1 += h * v1;
        }
    }
    emit(&acc0, &mut out[cur * dw..(cur + 1) * dw]);
    Some(out)
}

fn finish(r: Raster, fit: Option<(i32, i32)>, rot: u8) -> Option<Img> {
    let (sw, sh) = (r.w, r.h);
    check(sw, sh)?;
    let swap = (r.ori >= 5) ^ (rot & 1 == 1);
    let (nw, nh) = r.nominal.unwrap_or((sw, sh));
    let (fw, fh) = if swap { (nh, nw) } else { (nw, nh) };
    let (dw, dh) = match r.nominal {
        Some(_) => (sw, sh),
        None => {
            let (a, b) = scaled_size(sw as u32, sh as u32, fit, swap);
            (a as usize, b as usize)
        }
    };
    let mut px = match r.pix {
        Pix::Bgra(v) if (dw, dh) == (sw, sh) => v,
        pix => {
            let lut = if matches!(pix, Pix::F32 { .. }) { tone_lut() } else { Vec::new() };
            resample(sw, sh, dw, dh, |y, out| row_into(&pix, sw, y, &lut, out))?
        }
    };
    if px.len() != dw * dh {
        return None;
    }
    flatten(&mut px);
    let (mut w, mut h) = (dw, dh);
    for op in [r.ori, [1u8, 6, 3, 8][(rot & 3) as usize]] {
        if op != 1 {
            (px, w, h) = xform(&px, w, h, op)?;
        }
    }
    Some(Img { w: w as i32, h: h as i32, fw: fw as i32, fh: fh as i32, vec: r.nominal.is_some(), px })
}

// ---------- `image` crate formats ----------

fn raster_image(data: &[u8], fmt: ImageFormat) -> Option<Raster> {
    let mut rd = image::ImageReader::with_format(Cursor::new(data), fmt);
    let mut lim = image::Limits::default();
    lim.max_alloc = Some(2 << 30);
    rd.limits(lim);
    let mut dec = rd.into_decoder().ok()?;
    let (w, h) = dec.dimensions();
    check(w as usize, h as usize)?;
    let ori = dec.orientation().map(|o| o.to_exif()).unwrap_or(1);
    let img = DynamicImage::from_decoder(dec).ok()?;
    let (w, h) = (img.width() as usize, img.height() as usize);
    let pix = match img {
        DynamicImage::ImageLuma8(b) => Pix::U8 { data: b.into_raw(), ch: 1, premul: false },
        DynamicImage::ImageLumaA8(b) => Pix::U8 { data: b.into_raw(), ch: 2, premul: false },
        DynamicImage::ImageRgb8(b) => Pix::U8 { data: b.into_raw(), ch: 3, premul: false },
        DynamicImage::ImageRgba8(b) => Pix::U8 { data: b.into_raw(), ch: 4, premul: false },
        DynamicImage::ImageRgb32F(b) => Pix::F32 { data: b.into_raw(), ch: 3 },
        DynamicImage::ImageRgba32F(b) => Pix::F32 { data: b.into_raw(), ch: 4 },
        o if o.color().has_alpha() => Pix::U8 { data: o.into_rgba8().into_raw(), ch: 4, premul: false },
        o => Pix::U8 { data: o.into_rgb8().into_raw(), ch: 3, premul: false },
    };
    Some(Raster { w, h, pix, ori: if (1..=8).contains(&ori) { ori } else { 1 }, nominal: None })
}

// ---------- SVG ----------

/// Scale at which a vector image of nominal size `fw` x `fh` is rasterized for `zoom`.
pub fn vec_scale(fw: f64, fh: f64, zoom: f64) -> f64 {
    zoom.min((VEC_MAX_PX / (fw * fh).max(1.0)).sqrt())
}

#[cfg(feature = "svg")]
fn svg(data: &[u8], fit: Option<(i32, i32)>, rot: u8, up: bool) -> Option<Raster> {
    use resvg::{tiny_skia, usvg};
    #[allow(unused_mut)]
    let mut opt = usvg::Options::default();
    #[cfg(feature = "svg-text")]
    {
        use std::sync::{Arc, OnceLock};
        // System fonts are scanned once, and only when a file actually has text
        // (a gzipped file cannot be searched, so it counts as having some).
        static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
        if data.starts_with(&[0x1f, 0x8b]) || data.windows(5).any(|w| w == b"<text") {
            opt.fontdb = FONTS
                .get_or_init(|| {
                    let mut db = usvg::fontdb::Database::new();
                    db.load_system_fonts();
                    Arc::new(db)
                })
                .clone();
        }
    }
    let tree = usvg::Tree::from_data(data, &opt).ok()?;
    let (nw, nh) = (tree.size().width() as f64, tree.size().height() as f64);
    if !(nw > 0.0 && nh > 0.0) {
        return None;
    }
    let (fw, fh) = ((nw.ceil() as usize).max(1), (nh.ceil() as usize).max(1));
    check(fw, fh)?;
    let s = match fit {
        Some((bx, by)) => {
            let (bx, by) = if rot & 1 == 1 { (by, bx) } else { (bx, by) };
            let s = (bx.max(1) as f64 / nw).min(by.max(1) as f64 / nh);
            if up {
                s
            } else {
                s.min(1.0)
            }
        }
        None => 1.0,
    };
    let s = vec_scale(nw, nh, s);
    let (w, h) = (((nw * s).round() as u32).max(1), ((nh * s).round() as u32).max(1));
    let mut pm = tiny_skia::Pixmap::new(w, h)?;
    let tf = tiny_skia::Transform::from_scale((w as f64 / nw) as f32, (h as f64 / nh) as f32);
    resvg::render(&tree, tf, &mut pm.as_mut());
    let mut px: Vec<u32> = Vec::new();
    px.try_reserve_exact(w as usize * h as usize).ok()?;
    // tiny-skia: premultiplied RGBA bytes.
    px.extend(pm.data().chunks_exact(4).map(|p| (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32));
    Some(Raster { w: w as usize, h: h as usize, pix: Pix::Bgra(px), ori: 1, nominal: Some((fw, fh)) })
}

#[cfg(not(feature = "svg"))]
fn svg(_: &[u8], _: Option<(i32, i32)>, _: u8, _: bool) -> Option<Raster> {
    None
}

// ---------- JPEG XL ----------

#[cfg(feature = "jxl")]
fn jxl(data: &[u8]) -> Option<Raster> {
    use jxl_oxide::{AllocTracker, EnumColourEncoding, JxlImage, RenderingIntent};
    let mut img = JxlImage::builder().alloc_tracker(AllocTracker::with_limit(3 << 30)).read(Cursor::new(data)).ok()?;
    check(img.width() as usize, img.height() as usize)?;
    if img.pixel_format().has_black() {
        return None; // CMYK needs a colour management system
    }
    img.request_color_encoding(EnumColourEncoding::srgb(RenderingIntent::Relative));
    let render = img.render_frame(0).ok()?;
    let mut st = render.stream(); // orientation already applied
    let (w, h, ch) = (st.width() as usize, st.height() as usize, st.channels() as usize);
    check(w, h)?;
    let mut buf: Vec<u8> = zeroed(w.checked_mul(h)?.checked_mul(ch)?)?;
    if st.write_to_buffer(&mut buf) != buf.len() {
        return None;
    }
    Raster::u8(w, h, buf, ch)
}

#[cfg(not(feature = "jxl"))]
fn jxl(_: &[u8]) -> Option<Raster> {
    None
}

// ---------- JPEG 2000 ----------

#[cfg(feature = "jp2")]
fn jp2(data: &[u8]) -> Option<Raster> {
    use hayro_jpeg2000::{ColorSpace, DecodeSettings, DecoderContext, Image};
    let img = Image::new(data, &DecodeSettings::default()).ok()?;
    let (w, h) = (img.width() as usize, img.height() as usize);
    check(w, h)?;
    let colors = match img.color_space() {
        ColorSpace::CMYK => 4,
        c => c.num_channels() as usize,
    };
    let (cmyk, alpha) = (matches!(img.color_space(), ColorSpace::CMYK), img.has_alpha());
    let mut ctx = DecoderContext::default();
    let dec = img.decode(&mut ctx).ok()?;
    let n = dec.components().len();
    if n != colors + alpha as usize || !(1..=5).contains(&n) {
        return None;
    }
    let mut buf: Vec<u8> = zeroed(w.checked_mul(h)?.checked_mul(n)?)?;
    dec.store_u8_into(&mut buf);
    match (colors, cmyk) {
        (1, _) | (3, false) => Raster::u8(w, h, buf, n),
        (4, true) => {
            // Naive CMYK -> RGB, in place over the first three channels of each pixel.
            let mut rgb: Vec<u8> = zeroed(w * h * 3)?;
            for (o, p) in rgb.chunks_exact_mut(3).zip(buf.chunks_exact(n)) {
                let k = 255 - p[3] as u32;
                for i in 0..3 {
                    o[i] = ((255 - p[i] as u32) * k / 255) as u8;
                }
            }
            Raster::u8(w, h, rgb, 3)
        }
        _ => None,
    }
}

#[cfg(not(feature = "jp2"))]
fn jp2(_: &[u8]) -> Option<Raster> {
    None
}

// ---------- HEIC ----------

#[cfg(feature = "heic")]
fn heic(data: &[u8]) -> Option<Raster> {
    use zune_heic::zune_core::bytestream::ZCursor;
    use zune_heic::HeifDecoder;
    let mut d = HeifDecoder::new(ZCursor::new(data));
    d.decode_headers().ok()?;
    let (w, h) = (d.width()?, d.height()?); // crop, rotation and mirroring already applied
    check(w, h)?;
    let ch = d.colorspace()?.num_components();
    let mut buf: Vec<u8> = zeroed(d.output_buffer_size()?)?;
    d.decode_into(&mut buf).ok()?;
    let mut r = Raster::u8(w, h, buf, ch)?;
    if let Pix::U8 { premul, .. } = &mut r.pix {
        *premul = d.is_alpha_premultiplied();
    }
    Some(r)
}

#[cfg(not(feature = "heic"))]
fn heic(_: &[u8]) -> Option<Raster> {
    None
}

// ---------- PSD / PSB (the flattened composite every Photoshop file carries) ----------

struct Rd<'a>(&'a [u8], usize);

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.0.get(self.1..self.1.checked_add(n)?)?;
        self.1 += n;
        Some(s)
    }
    fn u16(&mut self) -> Option<usize> {
        self.take(2).map(|b| u16::from_be_bytes([b[0], b[1]]) as usize)
    }
    fn u32(&mut self) -> Option<usize> {
        self.take(4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
    }
    fn u64(&mut self) -> Option<usize> {
        let hi = self.u32()?;
        let lo = self.u32()?;
        hi.checked_mul(1 << 32)?.checked_add(lo)
    }
}

/// PackBits: fill `out` from `src`; None when `src` runs out or overruns the row.
fn unpackbits(src: &[u8], out: &mut [u8]) -> Option<()> {
    let (mut i, mut o) = (0usize, 0usize);
    while o < out.len() {
        let n = *src.get(i)? as i8;
        i += 1;
        if n >= 0 {
            let len = n as usize + 1;
            out.get_mut(o..o + len)?.copy_from_slice(src.get(i..i + len)?);
            i += len;
            o += len;
        } else if n != -128 {
            let len = 1 - n as isize;
            out.get_mut(o..o + len as usize)?.fill(*src.get(i)?);
            i += 1;
            o += len as usize;
        }
    }
    Some(())
}

fn psd(data: &[u8]) -> Option<Raster> {
    let mut r = Rd(data, 4);
    let big = match r.u16()? {
        1 => false,
        2 => true,
        _ => return None,
    };
    r.take(6)?;
    let (nch, h, w, depth, mode) = (r.u16()?, r.u32()?, r.u32()?, r.u16()?, r.u16()?);
    check(w, h)?;
    let bps = match depth {
        8 => 1,
        16 => 2,
        _ => return None, // 1-bit and 32-bit float composites
    };
    let n = r.u32()?;
    let palette = r.take(n)?;
    let n = r.u32()?;
    r.take(n)?; // image resources
    let n = if big { r.u64()? } else { r.u32()? };
    r.take(n)?; // layers and masks
    let rle = match r.u16()? {
        0 => false,
        1 => true,
        _ => return None, // zip: never used for the composite
    };
    // Colour channels of the mode, plus one alpha channel when there is a spare.
    let colors = match mode {
        1 | 2 | 8 => 1, // grey, indexed, duotone
        3 | 9 => 3,     // RGB (Lab is shown as if RGB: rare, and still recognisable)
        4 => 4,         // CMYK
        _ => return None,
    };
    if nch < colors {
        return None;
    }
    let used = if nch > colors && mode != 2 { colors + 1 } else { colors };
    let row_len = w.checked_mul(bps)?;
    let mut sizes = Vec::new();
    if rle {
        let rows = nch.checked_mul(h)?;
        sizes.try_reserve_exact(rows).ok()?;
        for _ in 0..rows {
            sizes.push(if big { r.u32()? } else { r.u16()? });
        }
    }
    let mut planes: Vec<u8> = zeroed(w.checked_mul(h)?.checked_mul(used)?)?;
    let mut line: Vec<u8> = zeroed(row_len)?;
    for c in 0..used {
        for y in 0..h {
            let src = if rle {
                unpackbits(r.take(sizes[c * h + y])?, &mut line)?;
                &line[..]
            } else {
                r.take(row_len)?
            };
            let dst = &mut planes[y * w * used..(y + 1) * w * used];
            for (d, s) in dst.chunks_exact_mut(used).zip(src.chunks_exact(bps)) {
                d[c] = s[0]; // big-endian: the high byte
            }
        }
    }
    match mode {
        2 => {
            if palette.len() < 768 {
                return None;
            }
            let mut rgb: Vec<u8> = zeroed(w * h * 3)?;
            for (o, p) in rgb.chunks_exact_mut(3).zip(&planes) {
                let i = *p as usize;
                (o[0], o[1], o[2]) = (palette[i], palette[256 + i], palette[512 + i]);
            }
            Raster::u8(w, h, rgb, 3)
        }
        4 => {
            // Stored inverted (255 = no ink).
            let ch = used - 1;
            let mut out: Vec<u8> = zeroed(w * h * ch)?;
            for (o, p) in out.chunks_exact_mut(ch).zip(planes.chunks_exact(used)) {
                for i in 0..3 {
                    o[i] = (p[i] as u32 * p[3] as u32 / 255) as u8;
                }
                if ch == 4 {
                    o[3] = p[4];
                }
            }
            Raster::u8(w, h, out, ch)
        }
        _ => Raster::u8(w, h, planes, used),
    }
}

// ---------- PCX ----------

fn pcx(d: &[u8]) -> Option<Raster> {
    let le = |i: usize| u16::from_le_bytes([d[i], d[i + 1]]) as usize;
    if d.len() < 128 || d[0] != 0x0a || d[2] != 1 {
        return None;
    }
    let (bpp, planes, bpl) = (d[3] as usize, d[65] as usize, le(66));
    let w = (le(8) + 1).checked_sub(le(4))?;
    let h = (le(10) + 1).checked_sub(le(6))?;
    check(w, h)?;
    let need = match (bpp, planes) {
        (8, 1 | 3) => w,
        (1, 1..=4) => w.div_ceil(8),
        _ => return None,
    };
    if bpl < need {
        return None;
    }
    // The whole image is one RLE stream of h * planes * bpl bytes.
    let total = h.checked_mul(planes)?.checked_mul(bpl)?;
    let mut raw: Vec<u8> = zeroed(total)?;
    let (mut i, mut o) = (128usize, 0usize);
    while o < total {
        let b = *d.get(i)?;
        i += 1;
        let (n, v) = if b >= 0xc0 {
            i += 1;
            ((b & 0x3f) as usize, *d.get(i - 1)?)
        } else {
            (1, b)
        };
        let end = (o + n).min(total);
        raw[o..end].fill(v);
        o = end;
    }
    let mut rgb: Vec<u8> = zeroed(w * h * 3)?;
    // 256-colour palette: the last 769 bytes, introduced by 0x0c.
    let pal256 = (d.len() >= i + 769 && d[d.len() - 769] == 0x0c).then(|| &d[d.len() - 768..]);
    for y in 0..h {
        let line = &raw[y * planes * bpl..(y + 1) * planes * bpl];
        for (x, o) in rgb[y * w * 3..(y + 1) * w * 3].chunks_exact_mut(3).enumerate() {
            match (bpp, planes) {
                (8, 3) => (o[0], o[1], o[2]) = (line[x], line[bpl + x], line[2 * bpl + x]),
                (8, _) => match pal256 {
                    Some(p) => o.copy_from_slice(&p[line[x] as usize * 3..][..3]),
                    None => o.fill(line[x]),
                },
                _ => {
                    // 1 bit per plane: the planes form an index into the 16-colour header palette.
                    let idx = (0..planes).fold(0usize, |a, p| a | ((line[p * bpl + x / 8] >> (7 - x % 8) & 1) as usize) << p);
                    if planes == 1 {
                        o.fill(if idx == 1 { 255 } else { 0 });
                    } else {
                        o.copy_from_slice(&d[16 + idx * 3..][..3]);
                    }
                }
            }
        }
    }
    Raster::u8(w, h, rgb, 3)
}
