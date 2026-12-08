use crate::edit;
use crate::eval::{eval, eval_prog, fmt_int, wrap, Angle, Opts};
use crate::num::{format, to_input, CalcErr, Dec, Locale, DISP};

const EN: Locale = Locale { dec: '.', grp: ',' };
const PT: Locale = Locale { dec: ',', grp: '.' };

/// Evaluate and format like the display, en-US, no grouping.
fn calc(src: &str) -> String {
    match eval(src, &Opts::default()) {
        Ok(d) => format(&d, DISP, false, &EN, false),
        Err(e) => format!("{e:?}"),
    }
}

fn calc_with(src: &str, angle: Angle) -> String {
    match eval(src, &Opts { angle, subst: &[] }) {
        Ok(d) => format(&d, DISP, false, &EN, false),
        Err(e) => format!("{e:?}"),
    }
}

fn prog(src: &str, base: u32, bits: u32) -> String {
    match eval_prog(src, base, bits) {
        Ok(v) => fmt_int(v, base, bits),
        Err(e) => format!("{e:?}"),
    }
}

#[test]
fn precedence() {
    assert_eq!(calc("2+3*4"), "14");
    assert_eq!(calc("(2+3)*4"), "20");
    assert_eq!(calc("(1+2)^3"), "27");
    assert_eq!(calc("2*3^2"), "18");
    assert_eq!(calc("10-4/2"), "8");
    assert_eq!(calc("1+2*3-4/2"), "5");
    assert_eq!(calc("2+3*4^2/8"), "8");
    assert_eq!(calc("0xFF & 0b1010"), "10");
    assert_eq!(calc("1 | 2 + 4"), "7");
    assert_eq!(calc("1 << 4 + 1"), "32");
    assert_eq!(calc("6 & 3 | 8"), "10");
    assert_eq!(calc("5 xor 1"), "4");
}

#[test]
fn associativity() {
    assert_eq!(calc("10-3-2"), "5");
    assert_eq!(calc("100/10/5"), "2");
    assert_eq!(calc("2^3^2"), "512");
    assert_eq!(calc("2-3+4"), "3");
    assert_eq!(calc("17 mod 5 mod 2"), "0");
}

#[test]
fn unary_minus() {
    assert_eq!(calc("-3"), "-3");
    assert_eq!(calc("-2^2"), "-4");
    assert_eq!(calc("(-2)^2"), "4");
    assert_eq!(calc("2^-2"), "0.25");
    assert_eq!(calc("2*-3"), "-6");
    assert_eq!(calc("5--3"), "8");
    assert_eq!(calc("--5"), "5");
    assert_eq!(calc("-(2+3)"), "-5");
    assert_eq!(calc("+5"), "5");
    assert_eq!(calc("~5"), "-6");
}

#[test]
fn percent_like_windows_standard() {
    assert_eq!(calc("200+10%"), "220");
    assert_eq!(calc("200-10%"), "180");
    assert_eq!(calc("200*10%"), "20");
    assert_eq!(calc("200/10%"), "2000");
    assert_eq!(calc("100+50+10%"), "165");
    assert_eq!(calc("15% of 80"), "12");
    assert_eq!(calc("15% de 80"), "12");
    assert_eq!(calc("50%"), "0.5");
    assert_eq!(calc("10%+5"), "5.1");
    assert_eq!(calc("80+12.5%"), "90");
}

#[test]
fn decimal_exactness() {
    assert_eq!(calc("0.1+0.2"), "0.3");
    assert_eq!(calc("0.1+0.2-0.3"), "0");
    assert_eq!(calc("1/3*3"), "1");
    assert_eq!(calc("1/3"), "0.333333333333333333333333333333333");
    assert_eq!(calc("2/3"), "0.666666666666666666666666666666667");
    assert_eq!(calc("1.1*1.1"), "1.21");
    assert_eq!(calc("0.7+0.1"), "0.8");
    assert_eq!(calc("4.35*100"), "435");
    assert_eq!(calc("1-0.9"), "0.1");
    assert_eq!(calc("3*0.1"), "0.3");
    assert_eq!(calc("1/7*7"), "1");
    assert_eq!(calc("sqrt(2)^2"), "2");
    assert_eq!(calc("sqrt(2)*sqrt(2)"), "2");
    assert_eq!(calc("10/4"), "2.5");
    assert_eq!(calc("1/8"), "0.125");
    assert_eq!(calc("1E-7*3"), "0.0000003");
    assert_eq!(calc("0.000001*0.000001"), "1e-12");
    assert_eq!(calc("1.50"), "1.5");
}

#[test]
fn big_integers() {
    assert_eq!(calc("2^100"), "1267650600228229401496703205376");
    assert_eq!(calc("25!"), "15511210043330985984000000");
    assert_eq!(calc("30!"), "265252859812191058636308480000000");
    assert_eq!(calc("99999999999999999*99999999999999999"), "9999999999999999800000000000000001");
    assert_eq!(calc("12345678901234567890123456789012+1"), "12345678901234567890123456789013");
    assert_eq!(calc("9999999999999999999999999999999999+1"), "1e+34");
    assert_eq!(calc("2^64-1"), "18446744073709551615");
    assert_eq!(calc("10^33"), "1000000000000000000000000000000000");
    assert_eq!(calc("2^150 mod 1000"), "624");
    assert_eq!(calc("100!/98!"), "9900");
    assert_eq!(calc("0xFFFFFFFFFFFFFFFF+1"), "18446744073709551616");
}

#[test]
fn functions() {
    assert_eq!(calc("sqrt(2)"), "1.414213562373095048801688724209698");
    assert_eq!(calc("sqrt(16)"), "4");
    assert_eq!(calc("sqrt 9"), "3");
    assert_eq!(calc("\u{221a}(81)"), "9");
    assert_eq!(calc("sqrt(0.25)"), "0.5");
    assert_eq!(calc("sin(30)"), "0.5");
    assert_eq!(calc("cos(60)"), "0.5");
    assert_eq!(calc("sin(180)"), "0");
    assert_eq!(calc("cos(90)"), "0");
    assert_eq!(calc("tan(45)"), "1");
    assert_eq!(calc("tan(90)"), "Invalid");
    assert_eq!(calc("sin(360000000030)"), "0.5");
    assert_eq!(calc("asin(0.5)"), "30");
    assert_eq!(calc("acos(2)"), "Invalid");
    assert_eq!(calc("atan(1)"), "45");
    assert_eq!(calc_with("sin(pi)", Angle::Rad), "0");
    assert_eq!(calc_with("cos(pi)", Angle::Rad), "-1");
    assert_eq!(calc_with("sin(pi/6)", Angle::Rad), "0.5");
    assert_eq!(calc_with("sin(100)", Angle::Grad), "1");
    assert_eq!(calc_with("atan(1)*4", Angle::Rad), "3.141592653589792");
    assert_eq!(calc_with("sin(0.000000001)", Angle::Rad), "0.000000001");
    assert_eq!(calc("ln(e)"), "1");
    assert_eq!(calc("log(1000)"), "3");
    assert_eq!(calc("ln(0)"), "Invalid");
    assert_eq!(calc("log(-1)"), "Invalid");
    assert_eq!(calc("exp(0)"), "1");
    assert_eq!(calc("exp(1)"), "2.71828182845905");
    assert_eq!(calc("sinh(0)"), "0");
    assert_eq!(calc("cosh(0)"), "1");
    assert_eq!(calc("abs(-5)"), "5");
    assert_eq!(calc("5!"), "120");
    assert_eq!(calc("0!"), "1");
    assert_eq!(calc("3!!"), "720");
    assert!(calc("0.5!").starts_with("0.8862269254527")); // gamma via f64: ~14 good digits
    assert_eq!(calc("(-1)!"), "Invalid");
    assert_eq!(calc("27 yroot 3"), "3");
    assert_eq!(calc("cbrt(-27)"), "-3");
    assert_eq!(calc("cbrt(1000)"), "10");
    assert_eq!(calc("16 yroot 4"), "2");
    assert_eq!(calc("8^(1/3)"), "2");
    assert_eq!(calc("2^0.5"), "1.4142135623731");
    assert_eq!(calc("10^-3"), "0.001");
    assert_eq!(calc("1.5^2"), "2.25");
    assert_eq!(calc("0^0"), "1");
    assert_eq!(calc("10 mod 3"), "1");
    assert_eq!(calc("-10 mod 3"), "-1");
    assert_eq!(calc("5.5 mod 2"), "1.5");
    assert_eq!(calc("floor(-1.5)"), "-2");
    assert_eq!(calc("ceil(1.2)"), "2");
    assert_eq!(calc("round(2.5)"), "3");
    assert_eq!(calc("round(-2.5)"), "-3");
    assert_eq!(calc("sen(30)"), "0.5");
    assert_eq!(calc("pi"), "3.141592653589793238462643383279503");
    assert_eq!(calc("\u{3c0}"), "3.141592653589793238462643383279503");
}

#[test]
fn syntax_niceties() {
    assert_eq!(calc("2(3+4)"), "14");
    assert_eq!(calc("(1+2)(3+4)"), "21");
    assert_eq!(calc("2pi"), "6.283185307179586476925286766559006");
    assert_eq!(calc("2sqrt(4)"), "4");
    assert_eq!(calc("sqrt(2"), "1.414213562373095048801688724209698");
    assert_eq!(calc("((1+2"), "3");
    assert_eq!(calc("2+2="), "4");
    assert_eq!(calc("3 \u{d7} 4 \u{f7} 2 \u{2212} 1"), "5");
    assert_eq!(calc("5\u{b2}"), "25");
    assert_eq!(calc("2**10"), "1024");
    assert_eq!(calc("1E3"), "1000");
    assert_eq!(calc("1.5E-3"), "0.0015");
    assert_eq!(calc("2E+2+1"), "201");
    assert_eq!(calc("2e"), "5.436563656918090470720574942705325");
    assert_eq!(calc("sin(30)^2"), "0.25");
    assert_eq!(calc("SQRT(4)"), "2");
    assert_eq!(calc("0x10+0o10+0b10"), "26");
}

#[test]
fn separators() {
    assert_eq!(calc("1,5+1.5"), "3");
    assert_eq!(calc("1.234,5"), "1234.5");
    assert_eq!(calc("1,234.5"), "1234.5");
    assert_eq!(calc("1.234.567"), "1234567");
    assert_eq!(calc("1,234,567+1"), "1234568");
    assert_eq!(calc(",5"), "0.5");
    assert_eq!(calc("1,"), "1");
    assert_eq!(calc("1,5,3"), "Syntax");
    assert_eq!(calc("1.2.3"), "Syntax");
    assert_eq!(calc("1.234,5,6"), "Syntax");
}

#[test]
fn errors_never_panic() {
    assert_eq!(calc("1/0"), "DivZero");
    assert_eq!(calc("0/0"), "Undefined");
    assert_eq!(calc("5 mod 0"), "Undefined");
    assert_eq!(calc("0^-1"), "DivZero");
    assert_eq!(calc("sqrt(-1)"), "Invalid");
    assert_eq!(calc("(-8)^0.5"), "Invalid");
    assert_eq!(calc("10^10000"), "Overflow");
    assert_eq!(calc("9E9999*10"), "Overflow");
    assert_eq!(calc("1E99999999999"), "Overflow");
    assert_eq!(calc("3249!"), "Overflow");
    assert_eq!(calc("99999!"), "Overflow");
    assert_eq!(calc("exp(100000)"), "Overflow");
    assert_eq!(calc("1.5 & 1"), "Invalid");
    assert_eq!(calc("1 << -1"), "Invalid");
    assert_eq!(calc("10^-10000"), "0");
    for bad in ["", " ", "+", "2+", "*2", "()", "2 3", "abc", "sin", "1E", "2..3", ")", "(", "1)", "@", "2 < 3", "10%3", "0x", "0b2", "!", "%", "2^", "mod", "5 mod", "\u{1F600}", "1/", "=", "= 2"] {
        assert_eq!(calc(bad), "Syntax", "{bad:?}");
    }
    // deep nesting and long chains must fail or succeed, never overflow the stack
    assert_eq!(calc(&"(".repeat(400)), "Syntax");
    assert_eq!(calc(&"-".repeat(400)), "Syntax");
    assert_eq!(calc(&format!("{}1", "(".repeat(40))), "1");
    assert_eq!(calc(&format!("1{}", "+1".repeat(199))), "200");
    assert_eq!(calc(&"9".repeat(400)), format!("1e+400"));
    assert_eq!(calc(&format!("0.{}1", "0".repeat(300))), "1e-301");
    assert!(calc("3248!").ends_with("e+9997")); // d.ddd...e+9997
}

#[test]
fn display_formatting() {
    let d = |s: &str| eval(s, &Opts::default()).unwrap();
    assert_eq!(format(&d("1234567.891"), DISP, false, &PT, true), "1.234.567,891");
    assert_eq!(format(&d("1234567.891"), DISP, false, &EN, true), "1,234,567.891");
    assert_eq!(format(&d("-1234.5"), DISP, false, &PT, true), "-1.234,5");
    assert_eq!(format(&d("0.1+0.2"), DISP, false, &PT, true), "0,3");
    assert_eq!(format(&d("123"), DISP, false, &PT, true), "123");
    assert_eq!(format(&d("1000"), DISP, false, &PT, true), "1.000");
    assert_eq!(format(&d("12345.678"), DISP, true, &PT, true), "1,2345678e+4");
    assert_eq!(format(&d("0.00012"), DISP, true, &EN, true), "1.2e-4");
    assert_eq!(format(&d("5"), DISP, true, &EN, true), "5e+0");
    assert_eq!(format(&d("10^40"), DISP, false, &PT, true), "1e+40");
    assert_eq!(format(&d("1.5*10^40"), DISP, false, &PT, true), "1,5e+40");
    assert_eq!(format(&d("1/3/10^12"), DISP, false, &EN, true), "3.333333333333333333333333333333333e-13");
    assert_eq!(format(&d("1/3/1000"), DISP, false, &EN, true), "0.000333333333333333333333333333333");
    assert_eq!(format(&d("0"), DISP, false, &PT, true), "0");
    assert_eq!(format(&d("0.999999999999999999999999999999999999999"), DISP, false, &EN, true), "1");
    // a result typed back in parses to the same value
    for s in ["1/3", "2^100", "1.5*10^40", "1/3/10^12", "0.1+0.2"] {
        let v = d(s);
        for loc in [&EN, &PT] {
            let again = eval(&to_input(&v, loc), &Opts::default()).unwrap();
            assert_eq!(format(&again, DISP, false, loc, true), format(&v, DISP, false, loc, true), "{s}");
        }
    }
}

#[test]
fn answer_keeps_guard_digits() {
    // "1/3 =" then "* 3 =" must give 1, although the typed-back text has only 34 digits
    let third = eval("1/3", &Opts::default()).unwrap();
    let text = to_input(&third, &PT);
    assert_eq!(text, "0,333333333333333333333333333333333");
    let subst = vec![(text.clone(), third)];
    let r = eval(&format!("{text}*3"), &Opts { angle: Angle::Deg, subst: &subst }).unwrap();
    assert_eq!(format(&r, DISP, false, &PT, true), "1");
}

#[test]
fn programmer_conversions() {
    assert_eq!(prog("FF", 16, 64), "FF");
    assert_eq!(prog("ff+1", 16, 64), "100");
    assert_eq!(prog("255", 10, 64), "255");
    assert_eq!(fmt_int(255, 16, 64), "FF");
    assert_eq!(fmt_int(255, 8, 64), "377");
    assert_eq!(fmt_int(255, 2, 64), "11111111");
    assert_eq!(fmt_int(-1, 16, 64), "FFFFFFFFFFFFFFFF");
    assert_eq!(fmt_int(-1, 16, 32), "FFFFFFFF");
    assert_eq!(fmt_int(-1, 8, 16), "177777");
    assert_eq!(fmt_int(-1, 2, 8), "11111111");
    assert_eq!(fmt_int(-5, 10, 8), "-5");
    assert_eq!(prog("1010", 2, 64), "1010");
    assert_eq!(prog("1010+1", 2, 64), "1011");
    assert_eq!(prog("777", 8, 64), "777");
    assert_eq!(prog("0xFF & 0b1010", 10, 64), "10");
    assert_eq!(prog("0x1F", 2, 64), "11111");
    assert_eq!(prog("0b11", 16, 64), "B11"); // hex digits, not a binary literal
    assert_eq!(prog("A AND 3", 16, 64), "2");
    assert_eq!(prog("A or 5", 16, 64), "F");
    assert_eq!(prog("F0 xor FF", 16, 64), "F");
    assert_eq!(prog("F0 ^ FF", 16, 64), "F");
    assert_eq!(prog("not 0", 10, 64), "-1");
    assert_eq!(prog("~0", 16, 16), "FFFF");
    assert_eq!(prog("1<<4", 10, 64), "16");
    assert_eq!(prog("256>>4", 10, 64), "16");
    assert_eq!(prog("-16>>2", 10, 64), "-4");
    assert_eq!(prog("1 lsh 3", 10, 64), "8");
    assert_eq!(prog("7/2", 10, 64), "3");
    assert_eq!(prog("-7/2", 10, 64), "-3");
    assert_eq!(prog("7%3", 10, 64), "1");
    assert_eq!(prog("7 mod 3", 10, 64), "1");
    assert_eq!(prog("2+3*4", 10, 64), "14");
    assert_eq!(prog("1|2&3", 10, 64), "3");
    assert_eq!(prog("1+2<<1", 10, 64), "6");
    assert_eq!(prog("(1+2)*3", 10, 64), "9");
}

#[test]
fn programmer_wraparound() {
    assert_eq!(prog("255+1", 10, 8), "0");
    assert_eq!(prog("127+1", 10, 8), "-128");
    assert_eq!(prog("FF", 16, 8), "FF");
    assert_eq!(prog("FF", 10 + 6, 8), "FF");
    assert_eq!(eval_prog("FF", 16, 8), Ok(-1));
    assert_eq!(eval_prog("FFFF", 16, 16), Ok(-1));
    assert_eq!(eval_prog("FFFFFFFF", 16, 32), Ok(-1));
    assert_eq!(eval_prog("FFFFFFFF", 16, 64), Ok(0xFFFF_FFFF));
    assert_eq!(eval_prog("FFFFFFFFFFFFFFFF", 16, 64), Ok(-1));
    assert_eq!(prog("32767+1", 10, 16), "-32768");
    assert_eq!(prog("2147483647+1", 10, 32), "-2147483648");
    assert_eq!(prog("9223372036854775807+1", 10, 64), "-9223372036854775808");
    assert_eq!(prog("-9223372036854775807-1-1", 10, 64), "9223372036854775807");
    assert_eq!(prog("65536*65536", 10, 32), "0");
    assert_eq!(prog("1<<7", 10, 8), "-128");
    assert_eq!(prog("1<<8", 10, 8), "0");
    assert_eq!(prog("1<<64", 10, 64), "0");
    assert_eq!(prog("-1>>100", 10, 64), "-1");
    assert_eq!(prog("-128/-1", 10, 8), "-128");
    assert_eq!(prog("0-9223372036854775807-1", 10, 64), "-9223372036854775808");
    assert_eq!(prog("(0-9223372036854775807-1)/-1", 10, 64), "-9223372036854775808");
    assert_eq!(prog("(0-9223372036854775807-1)%-1", 10, 64), "0");
    assert_eq!(prog("300", 10, 8), "44");
    assert_eq!(wrap(0x1FF, 8), -1);
    assert_eq!(wrap(0x80, 8), -128);
    assert_eq!(wrap(i64::MIN, 64), i64::MIN);
    assert_eq!(prog("1/0", 10, 64), "DivZero");
    assert_eq!(prog("0/0", 10, 64), "Undefined");
    assert_eq!(prog("5%0", 10, 64), "Undefined");
    assert_eq!(prog("18446744073709551616", 10, 64), "Overflow");
    assert_eq!(prog("10000000000000000", 16, 64), "Overflow");
    for bad in ["", "G", "1.5", "2", "sin(1)", "5!", "1+", "0x", "(", "pi"] {
        let base = if bad == "2" { 2 } else { 16 };
        assert_eq!(prog(bad, base, 64), "Syntax", "{bad:?}");
    }
}

// ---- randomized: decimal evaluator against f64, programmer evaluator against native ints

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Random expression: (text, f64 value, largest intermediate magnitude).
fn gen(r: &mut Rng, depth: u32) -> (String, f64, f64) {
    if depth == 0 || r.below(4) == 0 {
        let int = r.below(1000);
        let frac = r.below(1000);
        let (text, v) = match r.below(3) {
            0 => (format!("{int}"), int as f64),
            1 => (format!("{int}.{frac:03}"), int as f64 + frac as f64 / 1000.0),
            _ => (format!("0.{frac:03}"), frac as f64 / 1000.0),
        };
        return (text, v, v.abs());
    }
    let (a, x, ma) = gen(r, depth - 1);
    match r.below(6) {
        0 => {
            let (b, y, mb) = gen(r, depth - 1);
            (format!("{a}+{b}"), x + y, ma.max(mb).max((x + y).abs()))
        }
        1 => {
            let (b, y, mb) = gen(r, depth - 1);
            (format!("{a}-({b})"), x - y, ma.max(mb).max((x - y).abs()))
        }
        2 => {
            let (b, y, mb) = gen(r, depth - 1);
            (format!("({a})*({b})"), x * y, ma.max(mb).max((x * y).abs()))
        }
        3 => {
            // divisor is a non-zero literal so that both sides agree on what is defined
            let d = r.below(999) + 1;
            (format!("({a})/{d}"), x / d as f64, ma)
        }
        4 => (format!("-({a})"), -x, ma),
        _ => (format!("({a})^2"), x * x, ma.max(x * x)),
    }
}

#[test]
fn random_expressions_match_f64() {
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut checked = 0;
    for _ in 0..3000 {
        let (text, want, mag) = gen(&mut r, 5);
        if !want.is_finite() || mag > 1e200 {
            continue;
        }
        let got = eval(&text, &Opts::default()).unwrap_or_else(|e| panic!("{text}: {e:?}")).to_f64();
        let tol = 1e-9 * mag.max(1.0);
        assert!((got - want).abs() <= tol, "{text}: got {got}, f64 {want}");
        checked += 1;
    }
    assert!(checked > 2500);
}

#[test]
fn random_integer_arithmetic_is_exact() {
    // i128 is exact for these ranges, so the decimal result must match digit for digit
    let mut r = Rng(42);
    for _ in 0..2000 {
        let a = r.below(1_000_000_000_000) as i128 - 500_000_000_000;
        let b = r.below(1_000_000_000_000) as i128 - 500_000_000_000;
        let c = r.below(1_000_000) as i128 + 1;
        assert_eq!(calc(&format!("{a}+{b}")), (a + b).to_string());
        assert_eq!(calc(&format!("{a}-({b})")), (a - b).to_string());
        assert_eq!(calc(&format!("{a}*({b})")), (a * b).to_string());
        assert_eq!(calc(&format!("({a}*{c}+{b})*{c}-{b}")), ((a * c + b) * c - b).to_string());
        assert_eq!(calc(&format!("{a}*{c}/{c}")), a.to_string());
        assert_eq!(calc(&format!("({a}) mod {c}")), (a % c).to_string());
    }
}

#[test]
fn random_programmer_matches_native() {
    let mut r = Rng(7);
    for _ in 0..3000 {
        let (a, b) = (r.next() as i32, r.next() as i32);
        let sh = r.below(31);
        let d = |v: i32| if v < 0 { format!("(0-{})", (v as i64).unsigned_abs()) } else { v.to_string() };
        let (sa, sb) = (d(a), d(b));
        assert_eq!(eval_prog(&format!("{sa}+{sb}"), 10, 32), Ok(a.wrapping_add(b) as i64));
        assert_eq!(eval_prog(&format!("{sa}-{sb}"), 10, 32), Ok(a.wrapping_sub(b) as i64));
        assert_eq!(eval_prog(&format!("{sa}*{sb}"), 10, 32), Ok(a.wrapping_mul(b) as i64));
        assert_eq!(eval_prog(&format!("{sa}&{sb}"), 10, 32), Ok((a & b) as i64));
        assert_eq!(eval_prog(&format!("{sa}|{sb}"), 10, 32), Ok((a | b) as i64));
        assert_eq!(eval_prog(&format!("{sa}^{sb}"), 10, 32), Ok((a ^ b) as i64));
        assert_eq!(eval_prog(&format!("~{sa}"), 10, 32), Ok(!a as i64));
        assert_eq!(eval_prog(&format!("{sa}<<{sh}"), 10, 32), Ok((a << sh) as i64));
        assert_eq!(eval_prog(&format!("{sa}>>{sh}"), 10, 32), Ok((a >> sh) as i64));
        if b != 0 {
            assert_eq!(eval_prog(&format!("{sa}/{sb}"), 10, 32), Ok(a.wrapping_div(b) as i64));
            assert_eq!(eval_prog(&format!("{sa}%{sb}"), 10, 32), Ok(a.wrapping_rem(b) as i64));
        }
        // hex round trip at every width
        for bits in [8, 16, 32, 64] {
            let v = wrap(r.next() as i64, bits);
            for base in [2, 8, 10, 16] {
                let text = fmt_int(v, base, bits);
                let back = if v < 0 && base == 10 { format!("0{text}") } else { text };
                assert_eq!(eval_prog(&back, base, bits), Ok(v), "{v} base {base} bits {bits}");
            }
        }
        let (x, y) = (r.next() as i8, r.next() as i8);
        assert_eq!(eval_prog(&format!("{}+{}", d(x as i32), d(y as i32)), 10, 8), Ok(x.wrapping_add(y) as i64));
        assert_eq!(eval_prog(&format!("{}*{}", d(x as i32), d(y as i32)), 10, 8), Ok(x.wrapping_mul(y) as i64));
    }
}

#[test]
fn random_garbage_never_panics() {
    let alphabet: Vec<char> = "0123456789.,+-*/^()%!&|~<> EeXxsincotaqrpmdlgfy\u{221a}\u{3c0}\u{d7}=".chars().collect();
    let mut r = Rng(1234567);
    for _ in 0..20000 {
        let n = r.below(24) as usize;
        let s: String = (0..n).map(|_| alphabet[r.below(alphabet.len() as u64) as usize]).collect();
        if let Ok(d) = eval(&s, &Opts::default()) {
            let _ = format(&d, DISP, false, &PT, true);
        }
        let _ = eval_prog(&s, 16, 64);
        let _ = eval_prog(&s, 2, 8);
        let _ = edit::pretty(&s, &PT, false);
        let _ = edit::pretty(&s, &PT, true);
        let _ = edit::norm_paste(&s, &PT);
        let mut t = s.clone();
        edit::apply_func(&mut t, "sqrt");
        edit::toggle_sign(&mut t);
        edit::backspace(&mut t);
        edit::clear_entry(&mut t);
    }
}

// ---- keypad editing helpers

#[test]
fn keypad_editing() {
    let f = |s: &str, p: &str| {
        let mut t = s.to_string();
        edit::apply_func(&mut t, p);
        t
    };
    assert_eq!(f("9", "sqrt"), "sqrt(9)");
    assert_eq!(f("2+9", "sqrt"), "2+sqrt(9)");
    assert_eq!(f("2+(3+4)", "sqrt"), "2+sqrt(3+4)");
    assert_eq!(f("2+sin(30)", "sqrt"), "2+sqrt(sin(30))");
    assert_eq!(f("", "sqrt"), "sqrt(");
    assert_eq!(f("2+", "sin"), "2+sin(");
    assert_eq!(f("4", "1/"), "1/(4)");
    assert_eq!(f("1E-5", "sqrt"), "sqrt(1E-5)");
    assert_eq!(f("5!", "ln"), "ln(5!)");
    assert_eq!(f("1,5", "abs"), "abs(1,5)");

    let g = |s: &str| {
        let mut t = s.to_string();
        edit::toggle_sign(&mut t);
        t
    };
    assert_eq!(g("5"), "-5");
    assert_eq!(g("-5"), "5");
    assert_eq!(g("2+5"), "2+-5");
    assert_eq!(g("2+-5"), "2+5");
    assert_eq!(g("2-5"), "2--5");
    assert_eq!(g("2*(3+4)"), "2*-(3+4)");
    assert_eq!(g(""), "-");
    assert_eq!(g("-"), "");

    let b = |s: &str| {
        let mut t = s.to_string();
        edit::backspace(&mut t);
        t
    };
    assert_eq!(b("123"), "12");
    assert_eq!(b("2+sin("), "2+");
    assert_eq!(b("5 mod "), "5");
    assert_eq!(b("2pi"), "2");
    assert_eq!(b("1E"), "1");
    assert_eq!(b("FF"), "F");
    assert_eq!(b(""), "");

    let c = |s: &str| {
        let mut t = s.to_string();
        edit::clear_entry(&mut t);
        t
    };
    assert_eq!(c("12+34"), "12+");
    assert_eq!(c("12+"), "12+");
    assert_eq!(c("2*sqrt(9)"), "2*");

    assert!(edit::starts_operand("5"));
    assert!(edit::starts_operand("("));
    assert!(edit::starts_operand("pi"));
    assert!(!edit::starts_operand("+"));
    assert!(!edit::starts_operand("^2"));
    assert!(!edit::starts_operand(" mod "));
    assert!(!edit::starts_operand("E"));
}

#[test]
fn pretty_expression() {
    assert_eq!(edit::pretty("2+3*4", &PT, false), "2 + 3 \u{d7} 4");
    assert_eq!(edit::pretty("1234567,5/2", &PT, false), "1.234.567,5 \u{f7} 2");
    assert_eq!(edit::pretty("1234.5-1", &PT, false), "1.234,5 \u{2212} 1");
    assert_eq!(edit::pretty("1234.5-1", &EN, false), "1,234.5 \u{2212} 1");
    assert_eq!(edit::pretty("-5*-3", &PT, false), "\u{2212}5 \u{d7} \u{2212}3");
    assert_eq!(edit::pretty("sqrt(2)+pi", &PT, false), "\u{221a}(2) + \u{3c0}");
    assert_eq!(edit::pretty("1,", &PT, false), "1,");
    assert_eq!(edit::pretty("1.", &PT, false), "1,");
    assert_eq!(edit::pretty("1,50", &PT, false), "1,50");
    assert_eq!(edit::pretty("1E-5+2", &PT, false), "1E-5 + 2");
    assert_eq!(edit::pretty("15% of 80", &PT, false), "15% of 80");
    assert_eq!(edit::pretty("0xFF & 0b1010", &PT, false), "0xFF AND 0b1010");
    assert_eq!(edit::pretty("0x1000+1000", &PT, false), "0x1000 + 1.000");
    assert_eq!(edit::pretty("1E5+1000", &PT, false), "1E5 + 1.000");
    assert_eq!(edit::pretty("10 mod 3", &PT, false), "10 mod 3");
    assert_eq!(edit::pretty("FF&F0|1", &PT, true), "FF AND F0 OR 1");
    assert_eq!(edit::pretty("1<<4", &PT, true), "1 << 4");
    assert_eq!(edit::pretty("~(ff)^1", &PT, true), "NOT (FF) XOR 1");
    assert_eq!(edit::pretty("1000+1", &PT, true), "1000 + 1");
}

#[test]
fn paste_normalisation() {
    assert_eq!(edit::norm_paste(" 1.234,56 \r\n", &PT), "1234,56");
    assert_eq!(edit::norm_paste("1,234.56", &EN), "1234.56");
    assert_eq!(edit::norm_paste("1.234", &PT), "1234");
    assert_eq!(edit::norm_paste("1,234", &EN), "1234");
    assert_eq!(edit::norm_paste("1.5", &PT), "1,5");
    assert_eq!(edit::norm_paste("0.234", &PT), "0,234");
    assert_eq!(edit::norm_paste("1.2345", &PT), "1,2345");
    assert_eq!(edit::norm_paste("3,14", &EN), "3.14");
    assert_eq!(edit::norm_paste("1.5e-7", &PT), "1,5E-7");
    assert_eq!(edit::norm_paste("2+2=", &PT), "2+2");
    assert_eq!(edit::norm_paste("0xFF & 0b1010", &PT), "0xFF & 0b1010");
    assert_eq!(edit::norm_paste("2e", &PT), "2e");
    assert_eq!(calc(&edit::norm_paste("R$ 1.234,56", &PT)), "Syntax");
    assert_eq!(calc(&edit::norm_paste("1.234,56 * 2", &PT)), "2469.12");
}

#[test]
fn error_type_is_small() {
    assert_eq!(std::mem::size_of::<CalcErr>(), 1);
    assert!(Dec::zero().is_zero());
}
