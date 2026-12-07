//! Colour adjustments and filters on flat straight-alpha (S) surfaces.
//! Colour-only adjustments never touch alpha; blur and sharpen run on premultiplied pixels.

use crate::px::{premul, unpremul};
use crate::tiles::{try_vec, Surface};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Adjust {
    /// brightness, contrast: -100..=100
    BrightnessContrast(i32, i32),
    /// hue shift -180..=180, saturation -100..=100, lightness -100..=100
    HueSat(i32, i32, i32),
    Invert,
    Grayscale,
    AutoContrast,
    /// black point 0..=254, white point 1..=255, gamma x100 (10..=500)
    Levels(i32, i32, i32),
    /// radius in pixels 1..=100
    Blur(i32),
    /// amount 1..=300 (%)
    Sharpen(i32),
    /// target colour 0x00RRGGBB, tolerance 0..=100
    ColorToAlpha(u32, i32),
}

impl Adjust {
    pub fn name(&self) -> &'static str {
        match self {
            Adjust::BrightnessContrast(..) => "Brightness / Contrast",
            Adjust::HueSat(..) => "Hue / Saturation",
            Adjust::Invert => "Invert",
            Adjust::Grayscale => "Grayscale",
            Adjust::AutoContrast => "Auto contrast",
            Adjust::Levels(..) => "Levels",
            Adjust::Blur(_) => "Blur",
            Adjust::Sharpen(_) => "Sharpen",
            Adjust::ColorToAlpha(..) => "Color to transparent",
        }
    }

    /// Needs neighbouring pixels (so the processed region must not be clipped to content).
    pub fn spatial(&self) -> bool {
        matches!(self, Adjust::Blur(_) | Adjust::Sharpen(_))
    }
}

fn apply_lut(s: &mut Surface, lut: &[u8; 256]) {
    for p in s.px.iter_mut() {
        if *p >> 24 == 0 {
            continue;
        }
        let r = lut[((*p >> 16) & 255) as usize] as u32;
        let g = lut[((*p >> 8) & 255) as usize] as u32;
        let b = lut[(*p & 255) as usize] as u32;
        *p = (*p & 0xFF00_0000) | r << 16 | g << 8 | b;
    }
}

fn lut_from(f: impl Fn(f32) -> f32) -> [u8; 256] {
    let mut lut = [0u8; 256];
    for (i, v) in lut.iter_mut().enumerate() {
        *v = (f(i as f32 / 255.0) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
    }
    lut
}

fn levels_lut(black: i32, white: i32, gamma100: i32) -> [u8; 256] {
    let b = black.clamp(0, 254) as f32 / 255.0;
    let w = (white.clamp(1, 255) as f32 / 255.0).max(b + 1.0 / 255.0);
    let g = (gamma100.clamp(10, 500) as f32 / 100.0).max(0.1);
    lut_from(|v| ((v - b) / (w - b)).clamp(0.0, 1.0).powf(1.0 / g))
}

/// Apply `adj` in place. Returns false on allocation failure (surface left unchanged).
pub fn apply(adj: &Adjust, s: &mut Surface) -> bool {
    match *adj {
        Adjust::BrightnessContrast(b, c) => {
            let b = b.clamp(-100, 100) as f32 / 100.0;
            let c = c.clamp(-100, 100) as f32 / 100.0;
            // Contrast pivots around mid grey; +100 is a steep but finite slope.
            let k = if c >= 0.0 { 1.0 / (1.0 - c * 0.99).max(0.01) } else { 1.0 + c };
            apply_lut(s, &lut_from(|v| (v - 0.5) * k + 0.5 + b * 0.5));
        }
        Adjust::HueSat(h, sat, light) => {
            let dh = h.clamp(-180, 180) as f32;
            let ks = 1.0 + sat.clamp(-100, 100) as f32 / 100.0;
            let l = light.clamp(-100, 100) as f32 / 100.0;
            for p in s.px.iter_mut() {
                if *p >> 24 == 0 {
                    continue;
                }
                let (hh, ss, vv) = crate::px::rgb_to_hsv(*p);
                let mut c = crate::px::hsv_to_rgb(hh + dh, (ss * ks).clamp(0.0, 1.0), vv);
                if l != 0.0 {
                    let f = |sh: u32| {
                        let v = ((c >> sh) & 255) as f32;
                        let o = if l > 0.0 { v + (255.0 - v) * l } else { v * (1.0 + l) };
                        (o + 0.5).clamp(0.0, 255.0) as u32
                    };
                    c = f(16) << 16 | f(8) << 8 | f(0);
                }
                *p = (*p & 0xFF00_0000) | c;
            }
        }
        Adjust::Invert => {
            for p in s.px.iter_mut() {
                if *p >> 24 != 0 {
                    *p ^= 0x00FF_FFFF;
                }
            }
        }
        Adjust::Grayscale => {
            for p in s.px.iter_mut() {
                if *p >> 24 == 0 {
                    continue;
                }
                let y = (((*p >> 16) & 255) * 77 + ((*p >> 8) & 255) * 150 + (*p & 255) * 29 + 128) >> 8;
                *p = (*p & 0xFF00_0000) | y << 16 | y << 8 | y;
            }
        }
        Adjust::AutoContrast => {
            // Stretch the luminance range, ignoring the darkest and brightest 0.5 %.
            let mut hist = [0u64; 256];
            let mut n = 0u64;
            for &p in s.px.iter() {
                if p >> 24 == 0 {
                    continue;
                }
                let y = (((p >> 16) & 255) * 77 + ((p >> 8) & 255) * 150 + (p & 255) * 29 + 128) >> 8;
                hist[y.min(255) as usize] += 1;
                n += 1;
            }
            if n == 0 {
                return true;
            }
            let clip = n / 200;
            let (mut lo, mut hi) = (0usize, 255usize);
            let mut acc = 0;
            while lo < 255 && acc + hist[lo] <= clip {
                acc += hist[lo];
                lo += 1;
            }
            acc = 0;
            while hi > lo && acc + hist[hi] <= clip {
                acc += hist[hi];
                hi -= 1;
            }
            if hi > lo {
                apply_lut(s, &levels_lut(lo as i32, hi as i32, 100));
            }
        }
        Adjust::Levels(b, w, g) => apply_lut(s, &levels_lut(b, w, g)),
        Adjust::Blur(r) => return blur(s, r.clamp(1, 100)),
        Adjust::Sharpen(amount) => return sharpen(s, amount.clamp(1, 300)),
        Adjust::ColorToAlpha(rgb, tol) => return color_to_alpha(s, rgb, tol.clamp(0, 100)),
    }
    true
}

/// One box-blur pass over rows of 4 interleaved u8 channels stored as u32 pixels.
fn box_rows(src: &[u32], dst: &mut [u32], w: usize, h: usize, r: usize) {
    let win = (2 * r + 1) as u32;
    for y in 0..h {
        let (Some(s), Some(d)) = (src.get(y * w..(y + 1) * w), dst.get_mut(y * w..(y + 1) * w)) else { return };
        let at = |i: isize| s[i.clamp(0, w as isize - 1) as usize];
        let mut acc = [0u32; 4];
        for i in -(r as isize)..=(r as isize) {
            let p = at(i);
            acc[0] += p >> 24;
            acc[1] += (p >> 16) & 255;
            acc[2] += (p >> 8) & 255;
            acc[3] += p & 255;
        }
        for (x, o) in d.iter_mut().enumerate() {
            *o = ((acc[0] + win / 2) / win) << 24 | ((acc[1] + win / 2) / win) << 16 | ((acc[2] + win / 2) / win) << 8 | (acc[3] + win / 2) / win;
            let add = at(x as isize + r as isize + 1);
            let sub = at(x as isize - r as isize);
            acc[0] = acc[0] + (add >> 24) - (sub >> 24);
            acc[1] = acc[1] + ((add >> 16) & 255) - ((sub >> 16) & 255);
            acc[2] = acc[2] + ((add >> 8) & 255) - ((sub >> 8) & 255);
            acc[3] = acc[3] + (add & 255) - (sub & 255);
        }
    }
}

fn transpose(src: &[u32], dst: &mut [u32], w: usize, h: usize) {
    // Blocked to stay cache-friendly on large images.
    const B: usize = 32;
    for by in (0..h).step_by(B) {
        for bx in (0..w).step_by(B) {
            for y in by..(by + B).min(h) {
                for x in bx..(bx + B).min(w) {
                    if let (Some(s), Some(d)) = (src.get(y * w + x), dst.get_mut(x * h + y)) {
                        *d = *s;
                    }
                }
            }
        }
    }
}

/// Gaussian-like blur: three box passes per axis on premultiplied pixels (in place, P in/out).
fn blur_p(px: &mut Vec<u32>, w: usize, h: usize, radius: i32) -> bool {
    let Some(mut tmp) = try_vec(px.len(), 0u32) else { return false };
    // Three boxes of radius ~r/2 approximate a gaussian of sigma ~ r/2.
    let r = ((radius as f32) * 0.6).round().max(1.0) as usize;
    for _ in 0..3 {
        box_rows(px, &mut tmp, w, h, r);
        std::mem::swap(px, &mut tmp);
    }
    transpose(px, &mut tmp, w, h);
    for _ in 0..3 {
        box_rows(&tmp, px, h, w, r);
        std::mem::swap(px, &mut tmp);
    }
    // After an odd number of swaps the result sits in `tmp` (transposed).
    transpose(&tmp, px, h, w);
    true
}

fn blur(s: &mut Surface, radius: i32) -> bool {
    let (w, h) = (s.w as usize, s.h as usize);
    let Some(mut p) = crate::tiles::try_copy(&s.px) else { return false };
    for v in p.iter_mut() {
        *v = premul(*v);
    }
    if !blur_p(&mut p, w, h, radius) {
        return false;
    }
    for (d, &v) in s.px.iter_mut().zip(p.iter()) {
        *d = unpremul(clamp_p(v));
    }
    true
}

#[inline]
fn clamp_p(p: u32) -> u32 {
    let a = p >> 24;
    a << 24 | ((p >> 16) & 255).min(a) << 16 | ((p >> 8) & 255).min(a) << 8 | (p & 255).min(a)
}

/// Unsharp mask with a small radius; `amount` in percent.
fn sharpen(s: &mut Surface, amount: i32) -> bool {
    let (w, h) = (s.w as usize, s.h as usize);
    let Some(mut orig) = crate::tiles::try_copy(&s.px) else { return false };
    for v in orig.iter_mut() {
        *v = premul(*v);
    }
    let Some(mut soft) = crate::tiles::try_copy(&orig) else { return false };
    if !blur_p(&mut soft, w, h, 2) {
        return false;
    }
    let k = amount as i32;
    for ((d, &o), &b) in s.px.iter_mut().zip(orig.iter()).zip(soft.iter()) {
        let a = o >> 24;
        if a == 0 {
            *d = 0;
            continue;
        }
        let f = |sh: u32| {
            let (ov, bv) = (((o >> sh) & 255) as i32, ((b >> sh) & 255) as i32);
            (ov + (ov - bv) * k / 100).clamp(0, a as i32) as u32
        };
        // Alpha is kept: sharpening never changes the shape of transparent edges.
        *d = unpremul(a << 24 | f(16) << 16 | f(8) << 8 | f(0));
    }
    true
}

/// Make `rgb` transparent. Pixels within the tolerance of it vanish. Pixels next to the removed
/// area (the anti-aliased rim, where the picture was blended with that background) are
/// "un-mixed": the nearest solid colour within two pixels is taken as the true foreground,
/// the pixel's alpha becomes its share of that foreground and its colour is restored to it.
/// The result has clean edges on any new background instead of a halo of the old one.
fn color_to_alpha(s: &mut Surface, rgb: u32, tol: i32) -> bool {
    let (w, h) = (s.w as usize, s.h as usize);
    let t = (tol as f32 * 2.55).round() as u32;
    let tc = [(rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255];
    let dist_of = |p: u32| ((p >> 16) & 255).abs_diff(tc[0]).max(((p >> 8) & 255).abs_diff(tc[1])).max((p & 255).abs_diff(tc[2]));
    // Distance of every pixel from the target colour; 0 also for already transparent pixels.
    let Some(mut dist) = try_vec(w * h, 0u8) else { return false };
    let Some(mut gone) = try_vec(w * h, 0u8) else { return false };
    for ((d, g), &p) in dist.iter_mut().zip(gone.iter_mut()).zip(s.px.iter()) {
        let dd = dist_of(p);
        *d = dd as u8;
        *g = (p >> 24 != 0 && dd <= t) as u8;
    }
    if !gone.iter().any(|&g| g != 0) {
        return true;
    }
    let near = |v: &[u8], x: usize, y: usize, f: &mut dyn FnMut(usize)| {
        let _ = v;
        for yy in y.saturating_sub(2)..(y + 3).min(h) {
            for xx in x.saturating_sub(2)..(x + 3).min(w) {
                f(yy * w + xx);
            }
        }
    };
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let p = s.px[i];
            if gone[i] != 0 {
                s.px[i] = 0;
                continue;
            }
            let a = p >> 24;
            if a == 0 {
                continue;
            }
            // Rim pixel? Look for removed neighbours and the strongest foreground nearby.
            let (mut touches, mut fg) = (false, dist[i]);
            near(&gone, x, y, &mut |j| {
                if gone[j] != 0 {
                    touches = true;
                } else if s.px[j] >> 24 != 0 {
                    fg = fg.max(dist[j]);
                }
            });
            let d = dist[i] as u32;
            if !touches || fg as u32 <= d || d == 0 {
                continue;
            }
            // p = target * (1 - k) + foreground * k  with  k = d / fg.
            let k = d as f32 / fg as f32;
            let q = |sh: u32, tv: u32| (tv as f32 + (((p >> sh) & 255) as f32 - tv as f32) / k + 0.5).clamp(0.0, 255.0) as u32;
            let na = (a as f32 * k + 0.5) as u32;
            s.px[i] = if na == 0 { 0 } else { na << 24 | q(16, tc[0]) << 16 | q(8, tc[1]) << 8 | q(0, tc[2]) };
        }
    }
    true
}
