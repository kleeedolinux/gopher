//! Arbitrary-precision decimal arithmetic for the calculator. Pure Rust, no Win32 types.
//!
//! `Dec` = sign * mantissa * 10^exp with an unbounded integer mantissa (`Big`, base 2^32 limbs).
//! + - * are exact up to `WORK` significant digits, / and sqrt are rounded to `WORK` digits, and the
//! display rounds to `DISP` digits, so guard digits hide the usual artifacts (0.1+0.2 = 0.3,
//! 1/3*3 = 1). Transcendental functions go through f64 and are rounded to 15 digits.
use std::cmp::Ordering;

/// Significant digits kept by every operation.
pub const WORK: usize = 50;
/// Significant digits shown.
pub const DISP: usize = 34;
/// Largest decimal exponent before "Overflow" (same limit as Windows Calculator).
pub const MAX_EXP: i64 = 9999;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalcErr {
    DivZero,
    Undefined,
    Overflow,
    Invalid,
    Syntax,
}

pub type Res<T> = Result<T, CalcErr>;

// ---------------------------------------------------------------- Big

/// Unsigned big integer, little-endian u32 limbs, no trailing zero limbs (empty = 0).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Big(Vec<u32>);

impl Big {
    pub fn from_u128(mut v: u128) -> Big {
        let mut l = Vec::new();
        while v != 0 {
            l.push(v as u32);
            v >>= 32;
        }
        Big(l)
    }

    pub fn is_zero(&self) -> bool {
        self.0.is_empty()
    }

    fn trim(&mut self) {
        while self.0.last() == Some(&0) {
            self.0.pop();
        }
    }

    pub fn cmp(&self, o: &Big) -> Ordering {
        if self.0.len() != o.0.len() {
            return self.0.len().cmp(&o.0.len());
        }
        for i in (0..self.0.len()).rev() {
            if self.0[i] != o.0[i] {
                return self.0[i].cmp(&o.0[i]);
            }
        }
        Ordering::Equal
    }

    pub fn add(&self, o: &Big) -> Big {
        let n = self.0.len().max(o.0.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut c = 0u64;
        for i in 0..n {
            let s = c + *self.0.get(i).unwrap_or(&0) as u64 + *o.0.get(i).unwrap_or(&0) as u64;
            out.push(s as u32);
            c = s >> 32;
        }
        if c != 0 {
            out.push(c as u32);
        }
        Big(out)
    }

    /// self -= o. Requires self >= o.
    fn sub_assign(&mut self, o: &Big) {
        let mut borrow = 0i64;
        for i in 0..self.0.len() {
            let mut d = self.0[i] as i64 - borrow - *o.0.get(i).unwrap_or(&0) as i64;
            if d < 0 {
                d += 1 << 32;
                borrow = 1;
            } else {
                borrow = 0;
            }
            self.0[i] = d as u32;
        }
        self.trim();
    }

    pub fn mul(&self, o: &Big) -> Big {
        if self.is_zero() || o.is_zero() {
            return Big::default();
        }
        let (a, b) = (self.0.len(), o.0.len());
        let mut out = vec![0u32; a + b];
        for i in 0..a {
            let mut c = 0u64;
            let x = self.0[i] as u64;
            for j in 0..b {
                let t = out[i + j] as u64 + x * o.0[j] as u64 + c;
                out[i + j] = t as u32;
                c = t >> 32;
            }
            out[i + b] = c as u32;
        }
        let mut r = Big(out);
        r.trim();
        r
    }

    fn mul_small(&mut self, m: u32) {
        let mut c = 0u64;
        for l in self.0.iter_mut() {
            let t = *l as u64 * m as u64 + c;
            *l = t as u32;
            c = t >> 32;
        }
        if c != 0 {
            self.0.push(c as u32);
        }
        self.trim();
    }

    fn add_small(&mut self, a: u32) {
        let mut c = a as u64;
        for l in self.0.iter_mut() {
            if c == 0 {
                return;
            }
            let t = *l as u64 + c;
            *l = t as u32;
            c = t >> 32;
        }
        if c != 0 {
            self.0.push(c as u32);
        }
    }

    /// self /= d, returns the remainder. d != 0.
    fn divrem_small(&mut self, d: u32) -> u32 {
        let mut r = 0u64;
        for l in self.0.iter_mut().rev() {
            let t = (r << 32) | *l as u64;
            *l = (t / d as u64) as u32;
            r = t % d as u64;
        }
        self.trim();
        r as u32
    }

    fn bits(&self) -> usize {
        match self.0.last() {
            None => 0,
            Some(&t) => self.0.len() * 32 - t.leading_zeros() as usize,
        }
    }

    fn shl1(&mut self, inb: bool) {
        let mut carry = inb as u32;
        for l in self.0.iter_mut() {
            let n = *l >> 31;
            *l = (*l << 1) | carry;
            carry = n;
        }
        if carry != 0 {
            self.0.push(carry);
        }
    }

    /// (self / d, self % d). d != 0 (returns zeros otherwise). Plain binary long division:
    /// operands are a few hundred bits, so this is plenty fast.
    pub fn divrem(&self, d: &Big) -> (Big, Big) {
        if d.is_zero() {
            return (Big::default(), Big::default());
        }
        if d.0.len() == 1 {
            let mut q = self.clone();
            let r = q.divrem_small(d.0[0]);
            return (q, Big::from_u128(r as u128));
        }
        if self.cmp(d) == Ordering::Less {
            return (Big::default(), self.clone());
        }
        let mut q = vec![0u32; self.0.len()];
        let mut r = Big::default();
        for i in (0..self.bits()).rev() {
            r.shl1((self.0[i / 32] >> (i % 32)) & 1 == 1);
            if r.cmp(d) != Ordering::Less {
                r.sub_assign(d);
                q[i / 32] |= 1 << (i % 32);
            }
        }
        let mut q = Big(q);
        q.trim();
        (q, r)
    }

    pub fn pow10(mut n: usize) -> Big {
        let mut r = Big::from_u128(1);
        while n >= 9 {
            r.mul_small(1_000_000_000);
            n -= 9;
        }
        if n > 0 {
            r.mul_small(10u32.pow(n as u32));
        }
        r
    }

    pub fn to_dec(&self) -> String {
        if self.is_zero() {
            return "0".into();
        }
        let mut t = self.clone();
        let mut parts = Vec::new();
        while !t.is_zero() {
            parts.push(t.divrem_small(1_000_000_000));
        }
        let mut s = String::with_capacity(parts.len() * 9);
        for (i, p) in parts.iter().rev().enumerate() {
            if i == 0 {
                s.push_str(&p.to_string());
            } else {
                s.push_str(&format!("{p:09}"));
            }
        }
        s
    }

    /// Parse ASCII decimal digits (caller guarantees digits only).
    pub fn from_dec(s: &str) -> Big {
        let mut r = Big::default();
        for chunk in s.as_bytes().chunks(9) {
            let mut v = 0u32;
            for &b in chunk {
                v = v * 10 + (b.wrapping_sub(b'0') as u32).min(9);
            }
            r.mul_small(10u32.pow(chunk.len() as u32));
            r.add_small(v);
        }
        r.trim();
        r
    }

    /// Integer square root (floor).
    fn isqrt(&self) -> Big {
        if self.is_zero() {
            return Big::default();
        }
        // x0 = 2^ceil(bits/2) >= sqrt(self); Newton decreases monotonically to the floor.
        let sh = self.bits().div_ceil(2);
        let mut x = Big(vec![0u32; sh / 32 + 1]);
        x.0[sh / 32] = 1 << (sh % 32);
        loop {
            let (q, _) = self.divrem(&x);
            let mut y = x.add(&q);
            y.divrem_small(2);
            if y.cmp(&x) != Ordering::Less {
                return x;
            }
            x = y;
        }
    }
}

// ---------------------------------------------------------------- Dec

/// Decimal number: (-1)^neg * m * 10^e. Always normalised (no trailing zeros in m, zero = +0e0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dec {
    neg: bool,
    m: Big,
    e: i32,
}

/// Round the digit string of a mantissa to `n` significant digits (half away from zero) and strip
/// trailing zeros. Returns (digits, exponent adjustment).
fn round_digits(s: String, n: usize) -> (String, i64) {
    let mut s = s;
    let mut de = 0i64;
    if s.len() > n {
        let up = s.as_bytes()[n] >= b'5';
        de += (s.len() - n) as i64;
        s.truncate(n);
        if up {
            let mut m = Big::from_dec(&s);
            m.add_small(1);
            s = m.to_dec();
        }
    }
    let z = s.bytes().rev().take_while(|&b| b == b'0').count();
    if z > 0 && z < s.len() {
        s.truncate(s.len() - z);
        de += z as i64;
    }
    (s, de)
}

impl Dec {
    pub fn zero() -> Dec {
        Dec { neg: false, m: Big::default(), e: 0 }
    }

    pub fn one() -> Dec {
        Dec::from_i128(1)
    }

    /// Normalise, round to WORK digits and range-check.
    fn make(neg: bool, m: Big, e: i64) -> Res<Dec> {
        if m.is_zero() {
            return Ok(Dec::zero());
        }
        let (s, de) = round_digits(m.to_dec(), WORK);
        let e = e + de;
        let adj = e + s.len() as i64 - 1;
        if adj > MAX_EXP {
            return Err(CalcErr::Overflow);
        }
        if adj < -MAX_EXP {
            return Ok(Dec::zero());
        }
        Ok(Dec { neg, m: Big::from_dec(&s), e: e as i32 })
    }

    pub fn from_i128(v: i128) -> Dec {
        Dec::make(v < 0, Big::from_u128(v.unsigned_abs()), 0).unwrap_or_else(|_| Dec::zero())
    }

    pub fn from_u64(v: u64) -> Dec {
        Dec::from_i128(v as i128)
    }

    /// Parse canonical text: digits [. digits] [e|E [+|-] digits].
    pub fn parse(s: &str) -> Res<Dec> {
        let (mant, exp) = match s.find(['e', 'E']) {
            Some(i) => (&s[..i], &s[i + 1..]),
            None => (s, ""),
        };
        let mut digits = String::with_capacity(mant.len());
        let mut frac = 0i64;
        let mut seen_dot = false;
        for c in mant.chars() {
            match c {
                '0'..='9' => {
                    digits.push(c);
                    if seen_dot {
                        frac += 1;
                    }
                }
                '.' if !seen_dot => seen_dot = true,
                _ => return Err(CalcErr::Syntax),
            }
        }
        if digits.is_empty() {
            return Err(CalcErr::Syntax);
        }
        let mut ex = 0i64;
        if !exp.is_empty() {
            let (neg, d) = match exp.as_bytes()[0] {
                b'-' => (true, &exp[1..]),
                b'+' => (false, &exp[1..]),
                _ => (false, exp),
            };
            if d.is_empty() || !d.bytes().all(|b| b.is_ascii_digit()) {
                return Err(CalcErr::Syntax);
            }
            ex = if d.len() > 7 { 10_000_000 } else { d.parse::<i64>().unwrap_or(10_000_000) };
            if neg {
                ex = -ex;
            }
        }
        Dec::make(false, Big::from_dec(&digits), ex - frac)
    }

    pub fn is_zero(&self) -> bool {
        self.m.is_zero()
    }

    pub fn is_neg(&self) -> bool {
        self.neg
    }

    pub fn is_int(&self) -> bool {
        self.e >= 0
    }

    pub fn neg(&self) -> Dec {
        let mut r = self.clone();
        if !r.is_zero() {
            r.neg = !r.neg;
        }
        r
    }

    pub fn abs(&self) -> Dec {
        let mut r = self.clone();
        r.neg = false;
        r
    }

    fn ndigits(&self) -> i64 {
        self.m.to_dec().len() as i64
    }

    /// Adjusted exponent: the power of ten of the leading digit.
    fn adj(&self) -> i64 {
        self.e as i64 + self.ndigits() - 1
    }

    pub fn add(&self, o: &Dec) -> Res<Dec> {
        if self.is_zero() {
            return Ok(o.clone());
        }
        if o.is_zero() {
            return Ok(self.clone());
        }
        // One operand entirely below the other's precision: nothing to add.
        let (aa, ab) = (self.adj(), o.adj());
        if aa - ab > WORK as i64 + 3 {
            return Ok(self.clone());
        }
        if ab - aa > WORK as i64 + 3 {
            return Ok(o.clone());
        }
        let e = self.e.min(o.e);
        let am = self.m.mul(&Big::pow10((self.e - e) as usize));
        let bm = o.m.mul(&Big::pow10((o.e - e) as usize));
        if self.neg == o.neg {
            return Dec::make(self.neg, am.add(&bm), e as i64);
        }
        match am.cmp(&bm) {
            Ordering::Equal => Ok(Dec::zero()),
            Ordering::Greater => {
                let mut m = am;
                m.sub_assign(&bm);
                Dec::make(self.neg, m, e as i64)
            }
            Ordering::Less => {
                let mut m = bm;
                m.sub_assign(&am);
                Dec::make(o.neg, m, e as i64)
            }
        }
    }

    pub fn sub(&self, o: &Dec) -> Res<Dec> {
        self.add(&o.neg())
    }

    pub fn mul(&self, o: &Dec) -> Res<Dec> {
        Dec::make(self.neg != o.neg, self.m.mul(&o.m), self.e as i64 + o.e as i64)
    }

    pub fn div(&self, o: &Dec) -> Res<Dec> {
        if o.is_zero() {
            return Err(if self.is_zero() { CalcErr::Undefined } else { CalcErr::DivZero });
        }
        if self.is_zero() {
            return Ok(Dec::zero());
        }
        let shift = (WORK as i64 + 3 + o.ndigits() - self.ndigits()).max(0);
        let num = self.m.mul(&Big::pow10(shift as usize));
        let (q, _) = num.divrem(&o.m);
        Dec::make(self.neg != o.neg, q, self.e as i64 - o.e as i64 - shift)
    }

    /// Round toward zero to an integer.
    pub fn trunc(&self) -> Dec {
        if self.e >= 0 {
            return self.clone();
        }
        let s = self.m.to_dec();
        let cut = (-self.e) as usize;
        if s.len() <= cut {
            return Dec::zero();
        }
        Dec::make(self.neg, Big::from_dec(&s[..s.len() - cut]), 0).unwrap_or_else(|_| Dec::zero())
    }

    pub fn floor(&self) -> Dec {
        let t = self.trunc();
        if self.neg && !self.is_int() {
            t.sub(&Dec::one()).unwrap_or(t)
        } else {
            t
        }
    }

    pub fn ceil(&self) -> Dec {
        let t = self.trunc();
        if !self.neg && !self.is_int() {
            t.add(&Dec::one()).unwrap_or(t)
        } else {
            t
        }
    }

    /// Round half away from zero to an integer.
    pub fn round(&self) -> Dec {
        let half = Dec { neg: self.neg, m: Big::from_u128(5), e: -1 };
        self.add(&half).map(|v| v.trunc()).unwrap_or_else(|_| self.clone())
    }

    /// Exact integer value when it fits an i128.
    pub fn to_i128(&self) -> Option<i128> {
        if !self.is_int() || self.adj() > 37 {
            return None;
        }
        let mut s = self.m.to_dec();
        s.extend(std::iter::repeat_n('0', self.e as usize));
        let v: i128 = s.parse().ok()?;
        Some(if self.neg { -v } else { v })
    }

    /// Truncated remainder (sign of the dividend), exact.
    pub fn rem(&self, o: &Dec) -> Res<Dec> {
        if o.is_zero() {
            return Err(CalcErr::Undefined);
        }
        if (self.e as i64 - o.e as i64).abs() > 3000 {
            return Err(CalcErr::Invalid);
        }
        let e = self.e.min(o.e);
        let am = self.m.mul(&Big::pow10((self.e - e) as usize));
        let bm = o.m.mul(&Big::pow10((o.e - e) as usize));
        let (_, r) = am.divrem(&bm);
        Dec::make(self.neg, r, e as i64)
    }

    pub fn sqrt(&self) -> Res<Dec> {
        if self.neg {
            return Err(CalcErr::Invalid);
        }
        if self.is_zero() {
            return Ok(Dec::zero());
        }
        let want = 2 * (WORK as i64 + 3);
        let mut k = (want - self.ndigits()).max(0);
        if (self.e as i64 - k) % 2 != 0 {
            k += 1;
        }
        let n = self.m.mul(&Big::pow10(k as usize));
        Dec::make(false, n.isqrt(), (self.e as i64 - k) / 2)
    }

    /// Integer power by squaring. Exact while the result fits WORK digits.
    pub fn powi(&self, n: i64) -> Res<Dec> {
        if n == 0 {
            return Ok(Dec::one());
        }
        if self.is_zero() {
            return if n < 0 { Err(CalcErr::DivZero) } else { Ok(Dec::zero()) };
        }
        let mut k = n.unsigned_abs();
        let mut base = self.clone();
        let mut acc = Dec::one();
        let mut underflow = false;
        while k > 0 {
            // overflow of x^|n| means x^n underflows to 0 for negative n
            let over = |r: Res<Dec>| match r {
                Err(CalcErr::Overflow) if n < 0 => Ok(None),
                r => r.map(Some),
            };
            if k & 1 == 1 {
                let Some(v) = over(acc.mul(&base))? else { return Ok(Dec::zero()) };
                acc = v;
            }
            k >>= 1;
            if k > 0 {
                let Some(v) = over(base.mul(&base))? else { return Ok(Dec::zero()) };
                base = v;
                if base.is_zero() {
                    underflow = true;
                    break;
                }
            }
        }
        if underflow || acc.is_zero() {
            return if n < 0 { Err(CalcErr::Overflow) } else { Ok(Dec::zero()) };
        }
        if n < 0 {
            Dec::one().div(&acc)
        } else {
            Ok(acc)
        }
    }

    /// n! for integers (exact while it fits), gamma(n+1) through f64 otherwise.
    pub fn fact(&self) -> Res<Dec> {
        if self.is_int() {
            if self.neg {
                return Err(CalcErr::Invalid);
            }
            let n = self.to_i128().filter(|&n| n <= 3300).ok_or(CalcErr::Overflow)?;
            let mut acc = Dec::one();
            for i in 2..=n {
                acc = acc.mul(&Dec::from_i128(i))?;
            }
            return Ok(acc);
        }
        Dec::from_f64(gamma(self.to_f64() + 1.0))
    }

    pub fn to_f64(&self) -> f64 {
        let s = format!("{}{}e{}", if self.neg { "-" } else { "" }, self.m.to_dec(), self.e);
        s.parse().unwrap_or(f64::NAN)
    }

    /// f64 result of a transcendental function, rounded to 15 significant digits.
    pub fn from_f64(x: f64) -> Res<Dec> {
        if x.is_nan() {
            return Err(CalcErr::Invalid);
        }
        if x.is_infinite() {
            return Err(CalcErr::Overflow);
        }
        if x == 0.0 {
            return Ok(Dec::zero());
        }
        let d = Dec::parse(&format!("{:e}", x.abs()))?;
        let (s, de) = round_digits(d.m.to_dec(), 15);
        Dec::make(x < 0.0, Big::from_dec(&s), d.e as i64 + de)
    }
}

fn gamma(x: f64) -> f64 {
    const C: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.520_368_121_885_1,
        -1_259.139_216_722_402_8,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507_343_278_686_905,
        -0.138_571_095_265_720_12,
        9.984_369_578_019_572e-6,
        1.505_632_735_149_311_6e-7,
    ];
    use std::f64::consts::PI;
    if x < 0.5 {
        PI / ((PI * x).sin() * gamma(1.0 - x))
    } else {
        let x = x - 1.0;
        let t = x + 7.5;
        let mut a = C[0];
        for (i, c) in C.iter().enumerate().skip(1) {
            a += c / (x + i as f64);
        }
        (2.0 * PI).sqrt() * t.powf(x + 0.5) * (-t).exp() * a
    }
}

// ---------------------------------------------------------------- formatting

/// Number formatting characters of the user's locale.
#[derive(Clone, Copy, Debug)]
pub struct Locale {
    pub dec: char,
    pub grp: char,
}

/// Insert `sep` every `n` digits counting from the right.
pub fn group(digits: &str, n: usize, sep: char) -> String {
    let len = digits.chars().count();
    let mut out = String::with_capacity(len + len / n + 1);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i) % n == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// Display text for a number: at most `max` significant digits, locale decimal separator, optional
/// digit grouping, scientific notation ("1,5e+40") when forced or when the plain form is too long.
pub fn format(d: &Dec, max: usize, sci: bool, loc: &Locale, grouped: bool) -> String {
    if d.is_zero() {
        return "0".into();
    }
    let (mut s, mut de) = round_digits(d.m.to_dec(), max);
    let mut e = d.e as i64 + de;
    let mut adj = e + s.len() as i64 - 1;
    let plain = !sci && adj < max as i64 && adj >= -9;
    if plain && adj < 0 {
        // leading zeros count against the digit budget
        let keep = (max as i64 + adj).max(1) as usize;
        (s, de) = round_digits(d.m.to_dec(), keep);
        e = d.e as i64 + de;
        adj = e + s.len() as i64 - 1;
    }
    let mut out = String::new();
    if d.neg {
        out.push('-');
    }
    if plain {
        let (int, frac) = if e >= 0 {
            let mut i = s.clone();
            i.extend(std::iter::repeat_n('0', e as usize));
            (i, String::new())
        } else if s.len() as i64 > -e {
            let cut = (s.len() as i64 + e) as usize;
            (s[..cut].to_string(), s[cut..].to_string())
        } else {
            let mut f = "0".repeat((-e) as usize - s.len());
            f.push_str(&s);
            ("0".to_string(), f)
        };
        out.push_str(&if grouped { group(&int, 3, loc.grp) } else { int });
        if !frac.is_empty() {
            out.push(loc.dec);
            out.push_str(&frac);
        }
    } else {
        out.push_str(&s[..1]);
        if s.len() > 1 {
            out.push(loc.dec);
            out.push_str(&s[1..]);
        }
        out.push('e');
        out.push(if adj < 0 { '-' } else { '+' });
        out.push_str(&adj.abs().to_string());
    }
    out
}

/// Text that can be typed back into an expression (no grouping, `E` exponent marker).
pub fn to_input(d: &Dec, loc: &Locale) -> String {
    format(d, DISP, false, loc, false).replace('e', "E")
}
