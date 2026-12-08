//! Expression tokenizer, parser and evaluators. Pure Rust, no Win32 types.
//!
//! One grammar, two evaluators: decimal (`eval`, arbitrary-precision `Dec`) for the Standard and
//! Scientific modes, and integer (`eval_prog`, i64 wrapped to the word size) for Programmer mode.
//!
//! Precedence, lowest to highest:  |  xor  &  << >>  + -  * / mod of  unary - ~  ^ yroot  ! %
//! In Programmer mode `^` is XOR and `%` is modulo; elsewhere `^` is power and `%` is percent.
use crate::num::{CalcErr, Dec, Res};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Angle {
    Deg,
    Rad,
    Grad,
}

/// Options for the decimal evaluator.
pub struct Opts<'a> {
    pub angle: Angle,
    /// Number texts that stand for a more precise value (the previous answer, memory recall):
    /// "0,3333333333333333333333333333333333" typed back in keeps all guard digits of 1/3.
    pub subst: &'a [(String, Dec)],
}

impl Default for Opts<'_> {
    fn default() -> Self {
        Opts { angle: Angle::Deg, subst: &[] }
    }
}

const PI: &str = "3.14159265358979323846264338327950288419716939937510";
const E: &str = "2.71828182845904523536028747135266249775724709369995";
const MAX_DEPTH: u32 = 96;

// ---------------------------------------------------------------- tokens

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(Dec),
    Int(u64),
    Id(String),
    /// + - * / ^ ( ) % ! & | ~ and '<' = shift left, '>' = shift right
    Sym(char),
}

/// Turn a run of digits and separators into canonical "123.45", accepting both '.' and ',':
/// a single separator is the decimal point; when both kinds appear the last one is the decimal
/// point and the other is digit grouping; one kind repeated is digit grouping ("1.234.567").
pub fn canon_number(run: &str) -> Option<String> {
    let dots = run.matches('.').count();
    let commas = run.matches(',').count();
    let dec: Option<char> = match (dots, commas) {
        (0, 0) => None,
        (1, 0) => Some('.'),
        (0, 1) => Some(','),
        (_, 0) | (0, _) => {
            // grouping only: every group after the first must have exactly 3 digits
            let mut parts = run.split(['.', ',']);
            let first = parts.next().unwrap_or("");
            if first.is_empty() || first.len() > 3 || parts.any(|p| p.len() != 3) {
                return None;
            }
            None
        }
        _ => {
            let last = run.rfind(['.', ','])?;
            let c = run[last..].chars().next()?;
            if run.matches(c).count() != 1 {
                return None;
            }
            Some(c)
        }
    };
    let mut out = String::with_capacity(run.len());
    for c in run.chars() {
        if c.is_ascii_digit() {
            out.push(c);
        } else if Some(c) == dec {
            out.push('.');
        }
    }
    if out.is_empty() || out == "." {
        return None;
    }
    Some(out)
}

fn is_word_op(s: &str) -> bool {
    matches!(s, "mod" | "of" | "de" | "and" | "or" | "xor" | "yroot" | "lsh" | "rsh")
}

fn radix_lit(digits: &str, base: u32) -> Res<u64> {
    if digits.is_empty() {
        return Err(CalcErr::Syntax);
    }
    let mut v = 0u64;
    for c in digits.chars() {
        let d = c.to_digit(base).ok_or(CalcErr::Syntax)? as u64;
        v = v.checked_mul(base as u64).and_then(|v| v.checked_add(d)).ok_or(CalcErr::Overflow)?;
    }
    Ok(v)
}

/// `base` = 0 for the decimal modes, else the Programmer-mode radix (2, 8, 10, 16).
fn tokenize(src: &str, base: u32, subst: &[(String, Dec)]) -> Res<Vec<Tok>> {
    let cs: Vec<char> = src.chars().collect();
    let prog = base != 0;
    let mut out = Vec::new();
    let mut i = 0;
    let digit_at = |i: usize| cs.get(i).is_some_and(|c| c.is_ascii_digit());
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() || c == '\u{a0}' {
            i += 1;
            continue;
        }
        // 0x / 0b / 0o literals (0b is a plain hex number when the radix is 16)
        if c == '0' && i + 1 < cs.len() {
            let r = match cs[i + 1].to_ascii_lowercase() {
                'x' => 16,
                'o' => 8,
                'b' if base != 16 => 2,
                _ => 0,
            };
            if r != 0 {
                let mut j = i + 2;
                while j < cs.len() && cs[j].is_ascii_alphanumeric() {
                    j += 1;
                }
                let v = radix_lit(&cs[i + 2..j].iter().collect::<String>(), r)?;
                out.push(Tok::Int(v));
                i = j;
                continue;
            }
        }
        if prog && c.is_ascii_alphanumeric() {
            let mut j = i;
            while j < cs.len() && cs[j].is_ascii_alphanumeric() {
                j += 1;
            }
            let run: String = cs[i..j].iter().collect::<String>().to_ascii_lowercase();
            i = j;
            if matches!(run.as_str(), "mod" | "and" | "or" | "xor" | "not" | "lsh" | "rsh") {
                out.push(Tok::Id(run));
            } else {
                out.push(Tok::Int(radix_lit(&run, base)?));
            }
            continue;
        }
        if c.is_ascii_digit() || ((c == '.' || c == ',') && digit_at(i + 1)) {
            let mut j = i;
            loop {
                if digit_at(j) {
                    j += 1;
                } else if j < cs.len() && (cs[j] == '.' || cs[j] == ',') {
                    j += 1;
                    if !digit_at(j) {
                        break; // trailing separator: "1," is 1
                    }
                } else {
                    break;
                }
            }
            let run: String = cs[i..j].iter().collect();
            let mut text = canon_number(run.trim_end_matches(['.', ','])).ok_or(CalcErr::Syntax)?;
            let mut raw_end = j;
            if j < cs.len() && cs[j] == 'E' {
                let mut k = j + 1;
                let mut sign = "";
                if k < cs.len() && matches!(cs[k], '+' | '-' | '\u{2212}') {
                    sign = if cs[k] == '+' { "" } else { "-" };
                    k += 1;
                }
                let start = k;
                while digit_at(k) {
                    k += 1;
                }
                if k == start {
                    return Err(CalcErr::Syntax);
                }
                text.push('e');
                text.push_str(sign);
                text.extend(&cs[start..k]);
                raw_end = k;
            }
            let raw: String = cs[i..raw_end].iter().collect();
            i = raw_end;
            let d = match subst.iter().find(|(t, _)| *t == raw) {
                Some((_, v)) => v.clone(),
                None => Dec::parse(&text)?,
            };
            out.push(Tok::Num(d));
            continue;
        }
        if c.is_alphabetic() && c != '\u{3c0}' {
            let mut j = i;
            while j < cs.len() && cs[j].is_alphabetic() && cs[j] != '\u{3c0}' {
                j += 1;
            }
            out.push(Tok::Id(cs[i..j].iter().collect::<String>().to_lowercase()));
            i = j;
            continue;
        }
        i += 1;
        let sym = match c {
            '+' | '/' | '(' | ')' | '%' | '!' | '&' | '|' | '~' | '^' => c,
            '-' | '\u{2212}' | '\u{2013}' => '-',
            '\u{d7}' | '\u{b7}' => '*',
            '\u{f7}' | ':' => '/',
            '*' => {
                if cs.get(i) == Some(&'*') {
                    i += 1;
                    '^'
                } else {
                    '*'
                }
            }
            '<' | '>' => {
                if cs.get(i) != Some(&c) {
                    return Err(CalcErr::Syntax);
                }
                i += 1;
                c
            }
            '\u{b2}' | '\u{b3}' => {
                out.push(Tok::Sym('^'));
                out.push(Tok::Num(Dec::from_i128(if c == '\u{b2}' { 2 } else { 3 })));
                continue;
            }
            '\u{221a}' => {
                out.push(Tok::Id("sqrt".into()));
                continue;
            }
            '\u{3c0}' => {
                out.push(Tok::Id("pi".into()));
                continue;
            }
            '=' if cs[i..].iter().all(|c| c.is_whitespace()) => continue,
            _ => return Err(CalcErr::Syntax),
        };
        out.push(Tok::Sym(sym));
    }
    Ok(out)
}

// ---------------------------------------------------------------- AST + parser

#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Root,
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

#[derive(Clone, Debug)]
enum Ex {
    Num(Dec),
    Int(u64),
    Neg(Box<Ex>),
    Not(Box<Ex>),
    Pct(Box<Ex>),
    Fact(Box<Ex>),
    Bin(Op, Box<Ex>, Box<Ex>),
    Call(String, Box<Ex>),
}

struct Parser {
    t: Vec<Tok>,
    pos: usize,
    prog: bool,
    depth: u32,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.pos)
    }
    fn sym(&mut self, c: char) -> bool {
        if self.peek() == Some(&Tok::Sym(c)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn word(&mut self, names: &[&str]) -> bool {
        if let Some(Tok::Id(s)) = self.peek() {
            if names.contains(&s.as_str()) {
                self.pos += 1;
                return true;
            }
        }
        false
    }
    fn bin(op: Op, a: Ex, b: Ex) -> Ex {
        Ex::Bin(op, Box::new(a), Box::new(b))
    }

    fn or(&mut self) -> Res<Ex> {
        let mut a = self.xor()?;
        while self.sym('|') || self.word(&["or"]) {
            a = Self::bin(Op::Or, a, self.xor()?);
        }
        Ok(a)
    }
    fn xor(&mut self) -> Res<Ex> {
        let mut a = self.and()?;
        while self.word(&["xor"]) || (self.prog && self.sym('^')) {
            a = Self::bin(Op::Xor, a, self.and()?);
        }
        Ok(a)
    }
    fn and(&mut self) -> Res<Ex> {
        let mut a = self.shift()?;
        while self.sym('&') || self.word(&["and"]) {
            a = Self::bin(Op::And, a, self.shift()?);
        }
        Ok(a)
    }
    fn shift(&mut self) -> Res<Ex> {
        let mut a = self.add()?;
        loop {
            let op = if self.sym('<') || self.word(&["lsh"]) {
                Op::Shl
            } else if self.sym('>') || self.word(&["rsh"]) {
                Op::Shr
            } else {
                return Ok(a);
            };
            a = Self::bin(op, a, self.add()?);
        }
    }
    fn add(&mut self) -> Res<Ex> {
        let mut a = self.mul()?;
        loop {
            let op = if self.sym('+') {
                Op::Add
            } else if self.sym('-') {
                Op::Sub
            } else {
                return Ok(a);
            };
            a = Self::bin(op, a, self.mul()?);
        }
    }
    fn mul(&mut self) -> Res<Ex> {
        let mut a = self.unary()?;
        loop {
            let op = if self.sym('*') || (!self.prog && self.word(&["of", "de"])) {
                Op::Mul
            } else if self.sym('/') {
                Op::Div
            } else if self.word(&["mod"]) || (self.prog && self.sym('%')) {
                Op::Mod
            } else {
                // implicit multiplication: 2(3+4), 2pi, (1+2)(3+4), 3sqrt(2)
                let implicit = !self.prog
                    && match self.peek() {
                        Some(Tok::Sym('(')) => true,
                        Some(Tok::Id(s)) => !is_word_op(s),
                        _ => false,
                    };
                if !implicit {
                    return Ok(a);
                }
                Op::Mul
            };
            a = Self::bin(op, a, self.unary()?);
        }
    }
    fn unary(&mut self) -> Res<Ex> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(CalcErr::Syntax);
        }
        let r = if self.sym('-') {
            self.unary().map(|e| Ex::Neg(Box::new(e)))
        } else if self.sym('+') {
            self.unary()
        } else if self.sym('~') || self.word(&["not"]) {
            self.unary().map(|e| Ex::Not(Box::new(e)))
        } else {
            self.pow()
        };
        self.depth -= 1;
        r
    }
    fn pow(&mut self) -> Res<Ex> {
        let base = self.postfix()?;
        if !self.prog && self.sym('^') {
            return Ok(Self::bin(Op::Pow, base, self.unary()?)); // right associative
        }
        if !self.prog && self.word(&["yroot"]) {
            return Ok(Self::bin(Op::Root, base, self.unary()?));
        }
        Ok(base)
    }
    fn postfix(&mut self) -> Res<Ex> {
        let mut a = self.primary()?;
        if self.prog {
            return Ok(a);
        }
        loop {
            if self.sym('!') {
                a = Ex::Fact(Box::new(a));
            } else if self.sym('%') {
                a = Ex::Pct(Box::new(a));
            } else {
                return Ok(a);
            }
        }
    }
    fn group(&mut self) -> Res<Ex> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(CalcErr::Syntax);
        }
        let e = self.or()?;
        self.depth -= 1;
        // a missing ")" at the very end is fine: "sqrt(2" evaluates while typing
        if !self.sym(')') && self.peek().is_some() {
            return Err(CalcErr::Syntax);
        }
        Ok(e)
    }
    fn primary(&mut self) -> Res<Ex> {
        let t = self.peek().cloned().ok_or(CalcErr::Syntax)?;
        self.pos += 1;
        match t {
            Tok::Num(d) if !self.prog => Ok(Ex::Num(d)),
            Tok::Int(v) => Ok(Ex::Int(v)),
            Tok::Sym('(') => self.group(),
            Tok::Id(name) if !self.prog && !is_word_op(&name) => match name.as_str() {
                "pi" => Ok(Ex::Num(Dec::parse(PI)?)),
                "e" => Ok(Ex::Num(Dec::parse(E)?)),
                _ => {
                    let f = func_name(&name).ok_or(CalcErr::Syntax)?;
                    let arg = if self.sym('(') { self.group()? } else { self.unary()? };
                    Ok(Ex::Call(f.to_string(), Box::new(arg)))
                }
            },
            _ => Err(CalcErr::Syntax),
        }
    }
}

fn func_name(s: &str) -> Option<&'static str> {
    const F: &[&str] = &[
        "sqrt", "cbrt", "abs", "sin", "cos", "tan", "asin", "acos", "atan", "sinh", "cosh", "tanh", "asinh", "acosh",
        "atanh", "ln", "log", "exp", "floor", "ceil", "round", "trunc", "fact",
    ];
    let s = match s {
        "sen" => "sin",
        "asen" => "asin",
        "senh" => "sinh",
        "asenh" => "asinh",
        "tg" => "tan",
        "raiz" => "sqrt",
        "int" => "trunc",
        o => o,
    };
    F.iter().copied().find(|f| *f == s)
}

fn parse(src: &str, base: u32, subst: &[(String, Dec)]) -> Res<Ex> {
    let t = tokenize(src, base, subst)?;
    if t.is_empty() {
        return Err(CalcErr::Syntax);
    }
    let mut p = Parser { t, pos: 0, prog: base != 0, depth: 0 };
    let e = p.or()?;
    if p.pos != p.t.len() {
        return Err(CalcErr::Syntax);
    }
    Ok(e)
}

// ---------------------------------------------------------------- decimal evaluator

/// Evaluate an expression in the decimal (Standard / Scientific) modes.
pub fn eval(src: &str, o: &Opts) -> Res<Dec> {
    let e = parse(src, 0, o.subst)?;
    ev(&e, o.angle)
}

fn hundred() -> Dec {
    Dec::from_i128(100)
}

fn ev(e: &Ex, ang: Angle) -> Res<Dec> {
    match e {
        Ex::Num(d) => Ok(d.clone()),
        Ex::Int(v) => Ok(Dec::from_u64(*v)),
        Ex::Neg(a) => Ok(ev(a, ang)?.neg()),
        Ex::Not(a) => {
            // two's complement: ~x = -x - 1
            let x = int_operand(&ev(a, ang)?)?;
            x.neg().sub(&Dec::one())
        }
        Ex::Pct(a) => ev(a, ang)?.div(&hundred()),
        Ex::Fact(a) => ev(a, ang)?.fact(),
        Ex::Bin(op, a, b) => {
            let x = ev(a, ang)?;
            // Windows Calculator percent: "200 + 10%" adds 10% of 200.
            if let (Op::Add | Op::Sub, Ex::Pct(p)) = (op, &**b) {
                let y = x.mul(&ev(p, ang)?)?.div(&hundred())?;
                return if *op == Op::Add { x.add(&y) } else { x.sub(&y) };
            }
            let y = ev(b, ang)?;
            match op {
                Op::Add => x.add(&y),
                Op::Sub => x.sub(&y),
                Op::Mul => x.mul(&y),
                Op::Div => x.div(&y),
                Op::Mod => x.rem(&y),
                Op::Pow => pow(&x, &y),
                Op::Root => root(&x, &y),
                Op::And | Op::Or | Op::Xor => {
                    let (p, q) = (int_operand(&x)?.to_i128().ok_or(CalcErr::Invalid)?, int_operand(&y)?.to_i128().ok_or(CalcErr::Invalid)?);
                    Ok(Dec::from_i128(match op {
                        Op::And => p & q,
                        Op::Or => p | q,
                        _ => p ^ q,
                    }))
                }
                Op::Shl | Op::Shr => {
                    let x = int_operand(&x)?;
                    let n = int_operand(&y)?.to_i128().filter(|n| (0..=4096).contains(n)).ok_or(CalcErr::Invalid)?;
                    let p = Dec::from_i128(2).powi(n as i64)?;
                    if *op == Op::Shl {
                        x.mul(&p)
                    } else {
                        Ok(x.div(&p)?.floor())
                    }
                }
            }
        }
        Ex::Call(f, a) => call(f, &ev(a, ang)?, ang),
    }
}

fn int_operand(d: &Dec) -> Res<Dec> {
    if d.is_int() {
        Ok(d.clone())
    } else {
        Err(CalcErr::Invalid)
    }
}

fn small_int(d: &Dec) -> Option<i64> {
    d.to_i128().and_then(|v| i64::try_from(v).ok())
}

fn pow(x: &Dec, y: &Dec) -> Res<Dec> {
    if let Some(n) = small_int(y) {
        return x.powi(n);
    }
    if x.is_zero() {
        return if y.is_neg() { Err(CalcErr::DivZero) } else { Ok(Dec::zero()) };
    }
    if x.is_neg() {
        return Err(CalcErr::Invalid);
    }
    Dec::from_f64(x.to_f64().powf(y.to_f64()))
}

/// x yroot y = x^(1/y)
fn root(x: &Dec, y: &Dec) -> Res<Dec> {
    if y.is_zero() {
        return Err(CalcErr::Invalid);
    }
    let n = small_int(y);
    if n == Some(2) {
        return x.sqrt();
    }
    let odd = n.is_some_and(|n| n % 2 != 0);
    if x.is_neg() && !odd {
        return Err(CalcErr::Invalid);
    }
    if x.is_zero() {
        return if y.is_neg() { Err(CalcErr::DivZero) } else { Ok(Dec::zero()) };
    }
    let r = Dec::from_f64(x.abs().to_f64().powf(1.0 / y.to_f64()))?;
    let r = if x.is_neg() { r.neg() } else { r };
    // exact integer roots: 27 yroot 3 = 3 even where f64 is one ulp off
    if let Some(n) = n {
        let k = r.round();
        if n > 0 && k.powi(n).is_ok_and(|p| p == *x) {
            return Ok(k);
        }
    }
    Ok(r)
}

fn call(f: &str, x: &Dec, ang: Angle) -> Res<Dec> {
    use std::f64::consts::PI as FPI;
    let full = match ang {
        Angle::Deg => 360.0,
        Angle::Grad => 400.0,
        Angle::Rad => 2.0 * FPI,
    };
    // angle -> radians, reducing whole turns exactly first for degrees and gradians
    let to_rad = |x: &Dec| -> Res<f64> {
        Ok(match ang {
            Angle::Rad => x.to_f64(),
            _ => x.rem(&Dec::from_i128(full as i128))?.to_f64() * 2.0 * FPI / full,
        })
    };
    let from_rad = |r: f64| Dec::from_f64(r * full / (2.0 * FPI));
    let snap = |v: f64| if v.abs() < 1e-15 { 0.0 } else { v };
    let v = x.to_f64();
    match f {
        "sqrt" => x.sqrt(),
        "cbrt" => root(x, &Dec::from_i128(3)),
        "abs" => Ok(x.abs()),
        "floor" => Ok(x.floor()),
        "ceil" => Ok(x.ceil()),
        "round" => Ok(x.round()),
        "trunc" => Ok(x.trunc()),
        "fact" => x.fact(),
        "sin" | "cos" | "tan" => {
            let r = to_rad(x)?;
            if !r.is_finite() {
                return Err(CalcErr::Invalid);
            }
            // sin x ~ x for tiny x is a real result; elsewhere 1e-16 is rounding noise (sin 180)
            let s = if r.abs() > 1e-3 { snap(r.sin()) } else { r.sin() };
            let c = snap(r.cos());
            match f {
                "sin" => Dec::from_f64(s),
                "cos" => Dec::from_f64(c),
                _ if c == 0.0 => Err(CalcErr::Invalid),
                _ => Dec::from_f64(s / c),
            }
        }
        "asin" | "acos" if !(-1.0..=1.0).contains(&v) => Err(CalcErr::Invalid),
        "asin" => from_rad(v.asin()),
        "acos" => from_rad(v.acos()),
        "atan" => from_rad(v.atan()),
        "sinh" => Dec::from_f64(v.sinh()),
        "cosh" => Dec::from_f64(v.cosh()),
        "tanh" => Dec::from_f64(v.tanh()),
        "asinh" => Dec::from_f64(v.asinh()),
        "acosh" if v < 1.0 => Err(CalcErr::Invalid),
        "acosh" => Dec::from_f64(v.acosh()),
        "atanh" if v.abs() >= 1.0 => Err(CalcErr::Invalid),
        "atanh" => Dec::from_f64(v.atanh()),
        "ln" | "log" if x.is_zero() || x.is_neg() => Err(CalcErr::Invalid),
        "ln" => Dec::from_f64(v.ln()),
        "log" => Dec::from_f64(v.log10()),
        "exp" => Dec::from_f64(v.exp()),
        _ => Err(CalcErr::Syntax),
    }
}

// ---------------------------------------------------------------- programmer evaluator

/// Sign-extend the low `bits` bits (8, 16, 32 or 64).
pub fn wrap(v: i64, bits: u32) -> i64 {
    if bits >= 64 {
        v
    } else {
        let s = 64 - bits;
        (v << s) >> s
    }
}

/// Evaluate an integer expression: literals in `base`, two's complement of `bits` width.
pub fn eval_prog(src: &str, base: u32, bits: u32) -> Res<i64> {
    let e = parse(src, base, &[])?;
    evp(&e, bits)
}

fn evp(e: &Ex, bits: u32) -> Res<i64> {
    let w = |v: i64| wrap(v, bits);
    Ok(match e {
        Ex::Int(v) => w(*v as i64),
        Ex::Neg(a) => w(evp(a, bits)?.wrapping_neg()),
        Ex::Not(a) => w(!evp(a, bits)?),
        Ex::Bin(op, a, b) => {
            let (x, y) = (evp(a, bits)?, evp(b, bits)?);
            match op {
                Op::Add => w(x.wrapping_add(y)),
                Op::Sub => w(x.wrapping_sub(y)),
                Op::Mul => w(x.wrapping_mul(y)),
                Op::Div | Op::Mod if y == 0 => {
                    return Err(if x == 0 || *op == Op::Mod { CalcErr::Undefined } else { CalcErr::DivZero })
                }
                Op::Div => w(x.wrapping_div(y)),
                Op::Mod => w(x.wrapping_rem(y)),
                Op::And => x & y,
                Op::Or => x | y,
                Op::Xor => x ^ y,
                Op::Shl => {
                    if (0..bits as i64).contains(&y) {
                        w(x << y)
                    } else {
                        0
                    }
                }
                // arithmetic shift, like Windows Calculator's default
                Op::Shr => {
                    if (0..bits as i64).contains(&y) {
                        x >> y
                    } else if x < 0 {
                        -1
                    } else {
                        0
                    }
                }
                Op::Pow | Op::Root => return Err(CalcErr::Syntax),
            }
        }
        _ => return Err(CalcErr::Syntax),
    })
}

/// Digits of `v` in `base`: signed for decimal, the `bits`-wide two's complement pattern otherwise.
pub fn fmt_int(v: i64, base: u32, bits: u32) -> String {
    let v = wrap(v, bits);
    if base == 10 {
        return v.to_string();
    }
    let u = if bits >= 64 { v as u64 } else { v as u64 & ((1u64 << bits) - 1) };
    match base {
        16 => format!("{u:X}"),
        8 => format!("{u:o}"),
        _ => format!("{u:b}"),
    }
}
