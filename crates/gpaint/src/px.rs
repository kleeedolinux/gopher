//! Pixel math. A pixel is a `u32` 0xAARRGGBB (BGRA bytes in memory).
//!
//! Two representations are used and every function says which one it takes:
//! * **S** = straight (non-premultiplied) alpha. This is what layers store and what files hold,
//!   so opening and saving never changes a pixel (not even the RGB of invisible ones).
//! * **P** = premultiplied alpha. Compositing, the display, resampling, blurs and transforms all
//!   run on P so transparent edges never pick up dark or white fringes.

#[inline]
pub fn div255(x: u32) -> u32 {
    let t = x + 128;
    (t + (t >> 8)) >> 8
}

/// All four channels times k/255 (k in 0..=255), exactly rounded. Keeps a P pixel valid.
#[inline]
pub fn mul_px(p: u32, k: u32) -> u32 {
    if k >= 255 {
        return p;
    }
    if k == 0 {
        return 0;
    }
    let rb = (p & 0x00FF_00FF) * k + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let ag = ((p >> 8) & 0x00FF_00FF) * k + 0x0080_0080;
    let ag = (ag + ((ag >> 8) & 0x00FF_00FF)) & 0xFF00_FF00;
    rb | ag
}

/// S -> P.
#[inline]
pub fn premul(s: u32) -> u32 {
    let a = s >> 24;
    if a == 255 {
        return s;
    }
    if a == 0 {
        return 0;
    }
    let rb = (s & 0x00FF_00FF) * a + 0x0080_0080;
    let rb = ((rb + ((rb >> 8) & 0x00FF_00FF)) >> 8) & 0x00FF_00FF;
    let g = div255(((s >> 8) & 255) * a);
    a << 24 | rb | g << 8
}

/// P -> S. `premul(unpremul(p)) == p` for every valid P pixel.
#[inline]
pub fn unpremul(p: u32) -> u32 {
    let a = p >> 24;
    if a == 255 {
        return p;
    }
    if a == 0 {
        return 0;
    }
    let f = |sh: u32| (((p >> sh) & 255) * 255 + a / 2) / a;
    a << 24 | f(16).min(255) << 16 | f(8).min(255) << 8 | f(0).min(255)
}

#[cfg(test)]
/// True when the P pixel is valid (no channel above alpha).
#[inline]
pub fn valid_p(p: u32) -> bool {
    let a = p >> 24;
    (p >> 16) & 255 <= a && (p >> 8) & 255 <= a && p & 255 <= a
}

/// Source-over, both P.
#[inline]
pub fn over_pp(d: u32, s: u32) -> u32 {
    let sa = s >> 24;
    if sa == 255 {
        return s;
    }
    if sa == 0 {
        return d;
    }
    s.wrapping_add(mul_px(d, 255 - sa))
}

/// Paint straight colour `rgb` (0x00RRGGBB) with effective alpha `a` (0..=255) over the S pixel `d`.
/// Exact rational source-over; untouched (a == 0) and fully covered (a == 255) pixels are exact.
#[inline]
pub fn paint_s(d: u32, rgb: u32, a: u32) -> u32 {
    if a == 0 {
        return d;
    }
    let da = d >> 24;
    if a >= 255 {
        return 0xFF00_0000 | (rgb & 0x00FF_FFFF);
    }
    if da == 0 {
        return a << 24 | (rgb & 0x00FF_FFFF);
    }
    let n = a * 255 + da * (255 - a);
    let k = da * (255 - a);
    let f = |sh: u32| ((((rgb >> sh) & 255) * a * 255 + ((d >> sh) & 255) * k + n / 2) / n).min(255);
    ((n + 127) / 255) << 24 | f(16) << 16 | f(8) << 8 | f(0)
}

/// Source-over of a P source onto an S destination, result S.
#[inline]
pub fn over_sp(d: u32, s: u32) -> u32 {
    let sa = s >> 24;
    if sa == 0 {
        return d;
    }
    if sa == 255 {
        return s;
    }
    let da = d >> 24;
    if da == 0 {
        return unpremul(s);
    }
    let n = sa * 255 + da * (255 - sa);
    let k = da * (255 - sa);
    // out_straight = (S * 255^2 + D * da * (255 - sa)) / n   (S is premultiplied)
    let f = |sh: u32| ((((s >> sh) & 255) * 65025 + ((d >> sh) & 255) * k + n / 2) / n).min(255);
    ((n + 127) / 255) << 24 | f(16) << 16 | f(8) << 8 | f(0)
}

/// Erase: alpha of the S pixel times (255 - a)/255. A fully erased pixel becomes 0 (real transparency).
#[inline]
pub fn erase_s(d: u32, a: u32) -> u32 {
    if a == 0 {
        return d;
    }
    let na = div255((d >> 24) * (255 - a.min(255)));
    if na == 0 {
        0
    } else {
        na << 24 | (d & 0x00FF_FFFF)
    }
}

/// Recolour an S pixel towards `rgb` by t/255 without touching its alpha (lock transparency).
#[inline]
pub fn tint_s(d: u32, rgb: u32, t: u32) -> u32 {
    if d >> 24 == 0 || t == 0 {
        return d;
    }
    let t = t.min(255);
    let f = |sh: u32| div255(((d >> sh) & 255) * (255 - t) + ((rgb >> sh) & 255) * t);
    (d & 0xFF00_0000) | f(16) << 16 | f(8) << 8 | f(0)
}

/// Per-channel linear mix of two pixels, t in 0..=255 (0 = a). Valid for P pixels and for S
/// pixels that share the same alpha.
#[inline]
pub fn lerp_px(a: u32, b: u32, t: u32) -> u32 {
    if t == 0 {
        return a;
    }
    if t >= 255 {
        return b;
    }
    let f = |sh: u32| div255(((a >> sh) & 255) * (255 - t) + ((b >> sh) & 255) * t);
    f(24) << 24 | f(16) << 16 | f(8) << 8 | f(0)
}

/// Mix two S pixels correctly (through P) - used where alpha may differ.
#[inline]
pub fn mix_s(a: u32, b: u32, t: u32) -> u32 {
    if t == 0 {
        return a;
    }
    if t >= 255 {
        return b;
    }
    if a >> 24 == b >> 24 {
        return lerp_px(a, b, t);
    }
    unpremul(lerp_px(premul(a), premul(b), t))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Blend {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    Difference,
    Add,
}

pub const BLENDS: [Blend; 8] =
    [Blend::Normal, Blend::Multiply, Blend::Screen, Blend::Overlay, Blend::Darken, Blend::Lighten, Blend::Difference, Blend::Add];
pub const BLEND_NAMES: [&str; 8] = ["Normal", "Multiply", "Screen", "Overlay", "Darken", "Lighten", "Difference", "Add"];

impl Blend {
    pub fn index(self) -> usize {
        BLENDS.iter().position(|b| *b == self).unwrap_or(0)
    }
    pub fn from_index(i: usize) -> Blend {
        BLENDS.get(i).copied().unwrap_or(Blend::Normal)
    }
}

/// Blend a P source onto a P backdrop with the W3C separable blend formulas.
#[inline]
pub fn blend_pp(mode: Blend, d: u32, s: u32) -> u32 {
    let sa = s >> 24;
    if sa == 0 {
        return d;
    }
    if mode == Blend::Normal {
        return over_pp(d, s);
    }
    let da = d >> 24;
    if da == 0 {
        return s;
    }
    let ao = sa + da - div255(sa * da);
    let f = |sh: u32| -> u32 {
        let (sc, dc) = (((s >> sh) & 255).min(sa), ((d >> sh) & 255).min(da));
        let base = sc * (255 - da) + dc * (255 - sa);
        let b = match mode {
            Blend::Normal => sc * da,
            Blend::Multiply => sc * dc,
            Blend::Screen => sc * da + dc * sa - sc * dc,
            Blend::Overlay => {
                if 2 * dc <= da {
                    2 * sc * dc
                } else {
                    sa * da - 2 * (da - dc) * (sa - sc)
                }
            }
            Blend::Darken => (sc * da).min(dc * sa),
            Blend::Lighten => (sc * da).max(dc * sa),
            Blend::Difference => (sc * da).abs_diff(dc * sa),
            Blend::Add => (sc * da + dc * sa).min(sa * da),
        };
        div255(base + b).min(ao)
    };
    ao << 24 | f(16) << 16 | f(8) << 8 | f(0)
}

/// 0xAARRGGBB straight colour from "#RRGGBB" / "#RRGGBBAA" / "RRGGBB" / "RGB".
pub fn parse_hex(s: &str) -> Option<u32> {
    let t = s.trim().trim_start_matches('#');
    if !t.is_ascii() {
        return None;
    }
    let v = u32::from_str_radix(t, 16).ok()?;
    match t.len() {
        3 => {
            let (r, g, b) = ((v >> 8) & 15, (v >> 4) & 15, v & 15);
            Some(0xFF00_0000 | (r * 17) << 16 | (g * 17) << 8 | b * 17)
        }
        6 => Some(0xFF00_0000 | v),
        8 => Some((v & 255) << 24 | v >> 8),
        _ => None,
    }
}

pub fn to_hex(c: u32) -> String {
    if c >> 24 == 255 {
        format!("{:06X}", c & 0x00FF_FFFF)
    } else {
        format!("{:06X}{:02X}", c & 0x00FF_FFFF, c >> 24)
    }
}

/// HSV (h 0..360, s 0..1, v 0..1) -> 0x00RRGGBB.
pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> u32 {
    let h = if h.is_finite() { h.rem_euclid(360.0) } else { 0.0 };
    let (s, v) = (s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let q = |f: f32| ((f + m) * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
    q(r) << 16 | q(g) << 8 | q(b)
}

/// 0x00RRGGBB -> (h 0..360, s, v).
pub fn rgb_to_hsv(c: u32) -> (f32, f32, f32) {
    let (r, g, b) = (((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0);
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let d = mx - mn;
    let h = if d <= 0.0 {
        0.0
    } else if mx == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if mx == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (h, if mx <= 0.0 { 0.0 } else { d / mx }, mx)
}
