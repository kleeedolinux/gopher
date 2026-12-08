//! gcalc: the Gopher calculator. One custom-drawn Win32 window, GDI only, no timers.
//!
//! The line above the big display is an editable expression ("2+3*4", "sqrt(2)", "15% of 80")
//! and the big display shows its value live; the keypad just edits that expression.
//!
//! Hidden switches (testing): --mode std|sci|prog, --expr "<text>" (repeatable; every one but
//! the last is entered with "="), --enter, --theme light|dark, --lang en|pt, --history,
//! --base hex|dec|oct|bin, --bits 8|16|32|64, --second, --hyp, --angle deg|rad|grad,
//! --size WxH, --pos X,Y, --noactivate, --keys "<script>" (see `App::run_keys`).
#![windows_subsystem = "windows"]

mod edit;
mod eval;
mod i18n;
mod num;
#[cfg(test)]
mod tests;

use eval::Angle;
use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Globalization::GetLocaleInfoEx;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{blend, rect, rgb, sc};
use i18n::tr;
use num::{CalcErr, Dec, Locale};

const CLASS: &str = "GopherCalc";
const WM_MOUSELEAVE: u32 = 0x02A3;
const MAX_EXPR: usize = 400;
const MAX_HIST: usize = 200;
const ICON_BACK: &str = "\u{E750}";
const ICON_HISTORY: &str = "\u{E81C}";
const ICON_TRASH: &str = "\u{E74D}";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    Std,
    Sci,
    Prog,
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    Ins(&'static str),
    Func(&'static str),
    Dec,
    Eq,
    Clear,
    ClearEntry,
    Back,
    Sign,
    SetMode(Mode),
    History,
    HistItem(usize),
    HistClear,
    Angle,
    Fe,
    Second,
    Hyp,
    Word,
    Base(u32),
    Mc,
    Mr,
    Mp,
    Mm,
    Ms,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Num,
    Op,
    Eq,
    Flat,
    Tab,
    Row,
    Item,
}

#[derive(Clone)]
struct Btn {
    rc: RECT,
    act: Act,
    label: String,
    kind: Kind,
    enabled: bool,
    on: bool,
    icon: bool,
}

struct Hist {
    raw: String,
    shown: String,
    result: String,
    prog: bool,
    base: u32,
}

struct Theme {
    bg: COLORREF,
    num: COLORREF,
    op: COLORREF,
    fg: COLORREF,
    dim: COLORREF,
    faint: COLORREF,
    mix: COLORREF,
    hover: u32,
    eq: COLORREF,
    eq_fg: COLORREF,
    accent: COLORREF,
}

struct App {
    hwnd: HWND,
    dark: bool,
    forced_theme: bool,
    mode: Mode,
    loc: Locale,
    expr: String,
    just_eval: bool,
    last_line: String,
    val: Dec,
    ival: i64,
    err: Option<CalcErr>,
    stale: bool,
    angle: Angle,
    fe: bool,
    second: bool,
    hyp: bool,
    base: u32,
    bits: u32,
    mem: Option<Dec>,
    subst: Vec<(String, Dec)>,
    hist: Vec<Hist>,
    show_hist: bool,
    scroll: i32,
    btns: Vec<Btn>,
    hot: Option<usize>,
    down: Option<usize>,
    tracking: bool,
    fonts: Vec<(i32, i32, bool, HFONT)>,
    exprc: RECT,
    disp: RECT,
    panel: RECT,
}

/// (minimum, default) outer window size in 96-dpi pixels.
fn sizes(m: Mode) -> ((i32, i32), (i32, i32)) {
    match m {
        Mode::Std => ((320, 500), (336, 560)),
        Mode::Sci => ((360, 600), (400, 640)),
        Mode::Prog => ((360, 640), (400, 690)),
    }
}

fn err_text(e: CalcErr) -> &'static str {
    match e {
        CalcErr::DivZero => tr("Cannot divide by zero"),
        CalcErr::Undefined => tr("Result is undefined"),
        CalcErr::Overflow => tr("Overflow"),
        CalcErr::Invalid | CalcErr::Syntax => tr("Invalid input"),
    }
}

fn luminance(c: COLORREF) -> u32 {
    ((c.0 & 255) * 299 + ((c.0 >> 8) & 255) * 587 + ((c.0 >> 16) & 255) * 114) / 1000
}

impl App {
    fn prog(&self) -> bool {
        self.mode == Mode::Prog
    }

    fn theme(&self) -> Theme {
        let accent = gcore::accent();
        let eq_fg = if luminance(accent) > 150 { rgb(0, 0, 0) } else { rgb(255, 255, 255) };
        if self.dark {
            Theme {
                bg: rgb(31, 31, 31),
                num: rgb(6, 6, 6),
                op: rgb(19, 19, 19),
                fg: rgb(255, 255, 255),
                dim: rgb(170, 170, 170),
                faint: rgb(92, 92, 92),
                mix: rgb(255, 255, 255),
                hover: 36,
                eq: accent,
                eq_fg,
                accent: blend(accent, rgb(255, 255, 255), 90),
            }
        } else {
            Theme {
                bg: rgb(230, 230, 230),
                num: rgb(250, 250, 250),
                op: rgb(240, 240, 240),
                fg: rgb(0, 0, 0),
                dim: rgb(96, 96, 96),
                faint: rgb(165, 165, 165),
                mix: rgb(0, 0, 0),
                hover: 26,
                eq: accent,
                eq_fg,
                accent: blend(accent, rgb(0, 0, 0), 40),
            }
        }
    }

    fn font(&mut self, px: i32, weight: i32, icon: bool) -> HFONT {
        if let Some(f) = self.fonts.iter().find(|f| f.0 == px && f.1 == weight && f.2 == icon) {
            return f.3;
        }
        if self.fonts.len() > 64 {
            self.drop_fonts();
        }
        let f = gcore::font(px, weight, if icon { gcore::ICON_FACE } else { gcore::UI_FACE });
        self.fonts.push((px, weight, icon, f));
        f
    }

    fn drop_fonts(&mut self) {
        for f in self.fonts.drain(..) {
            unsafe {
                let _ = DeleteObject(f.3.into());
            }
        }
    }

    // ------------------------------------------------------------ evaluation

    fn opts(&self) -> eval::Opts<'_> {
        eval::Opts { angle: self.angle, subst: &self.subst }
    }

    /// Value of `src` in the current mode: (decimal value, integer value).
    fn compute(&self, src: &str) -> Result<(Dec, i64), CalcErr> {
        if self.prog() {
            let v = eval::eval_prog(src, self.base, self.bits)?;
            Ok((Dec::from_i128(v as i128), v))
        } else {
            Ok((eval::eval(src, &self.opts())?, 0))
        }
    }

    /// Re-evaluate the expression being typed. An unfinished expression ("2+", "sin(") shows the
    /// value of its longest finished prefix, dimmed.
    fn recalc(&mut self) {
        self.err = None;
        self.stale = false;
        if self.expr.trim().is_empty() {
            self.val = Dec::zero();
            self.ival = 0;
            return;
        }
        match self.compute(&self.expr) {
            Ok((d, i)) => {
                self.val = d;
                self.ival = i;
            }
            Err(CalcErr::Syntax) => {
                self.stale = true;
                let mut s = self.expr.clone();
                for _ in 0..12 {
                    if s.pop().is_none() {
                        break;
                    }
                    if let Ok((d, i)) = self.compute(&s) {
                        self.val = d;
                        self.ival = i;
                        break;
                    }
                }
            }
            Err(e) => self.err = Some(e),
        }
    }

    fn changed(&mut self) {
        self.recalc();
        self.relayout();
    }

    fn relayout(&mut self) {
        self.layout();
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    /// Current value grouped for display in `base` (Programmer mode).
    fn prog_text(&self, base: u32) -> String {
        let s = eval::fmt_int(self.ival, base, self.bits);
        match base {
            10 => match s.strip_prefix('-') {
                Some(d) => format!("-{}", num::group(d, 3, self.loc.grp)),
                None => num::group(&s, 3, self.loc.grp),
            },
            8 => num::group(&s, 3, ' '),
            _ => num::group(&s, 4, ' '),
        }
    }

    /// Text of the big display.
    fn result_text(&self) -> String {
        if self.prog() {
            self.prog_text(self.base)
        } else {
            num::format(&self.val, num::DISP, self.fe, &self.loc, true)
        }
    }

    /// The current value as text that can be typed back into an expression.
    fn value_input(&mut self, v: &Dec) -> String {
        if self.prog() {
            let i = v.trunc().to_i128().map(|i| i as i64).unwrap_or(0);
            return eval::fmt_int(i, self.base, self.bits);
        }
        let abs = v.abs();
        let text = num::to_input(&abs, &self.loc);
        if self.subst.len() >= 4 {
            self.subst.remove(0);
        }
        self.subst.push((text.clone(), abs));
        if v.is_neg() {
            format!("-{text}")
        } else {
            text
        }
    }

    fn commit(&mut self) {
        if self.just_eval || self.expr.trim().is_empty() {
            return;
        }
        match self.compute(&self.expr) {
            Ok((d, i)) => {
                self.val = d.clone();
                self.ival = i;
                self.err = None;
                self.stale = false;
                let shown = edit::pretty(&self.expr, &self.loc, self.prog());
                self.last_line = format!("{shown} =");
                self.hist.push(Hist {
                    raw: std::mem::take(&mut self.expr),
                    shown,
                    result: self.result_text().replace('-', "\u{2212}"),
                    prog: self.prog(),
                    base: self.base,
                });
                if self.hist.len() > MAX_HIST {
                    self.hist.remove(0);
                }
                self.expr = self.value_input(&d);
                self.just_eval = true;
            }
            Err(e) => self.err = Some(e),
        }
        self.relayout();
    }

    // ------------------------------------------------------------ editing

    fn insert(&mut self, text: &str) {
        if self.just_eval {
            if edit::starts_operand(text) {
                self.expr.clear();
            }
            self.just_eval = false;
        }
        if self.expr.len() + text.len() <= MAX_EXPR {
            self.expr.push_str(text);
        }
        self.changed();
    }

    fn type_char(&mut self, c: char) {
        let ok = c.is_alphanumeric() || "+-*/^().,%!&|~<> :\u{d7}\u{f7}\u{2212}\u{b2}\u{b3}\u{221a}\u{3c0}".contains(c);
        if !ok {
            return;
        }
        // lower-case letters are words (sin, pi, mod); upper-case ones are hex digits and the
        // exponent marker E
        let c = if self.prog() {
            if c.is_ascii_hexdigit() {
                c.to_ascii_uppercase()
            } else {
                c.to_ascii_lowercase()
            }
        } else if c == 'E' {
            c
        } else {
            c.to_lowercase().next().unwrap_or(c)
        };
        let mut buf = [0u8; 4];
        let s: &str = c.encode_utf8(&mut buf);
        self.insert(s);
    }

    /// WM_CHAR.
    fn on_char(&mut self, c: char) {
        if c == '=' {
            self.act(Act::Eq);
        } else if c >= ' ' {
            self.type_char(c);
        }
    }

    /// Test hook (--keys): characters are typed; {ENTER} {BACK} {ESC} {DEL} {F9} {ALT1..3} are
    /// keys; any other {label} presses the on-screen button with that label.
    fn run_keys(&mut self, script: &str) {
        let mut rest = script;
        while let Some(c) = rest.chars().next() {
            if c == '{' {
                if let Some(end) = rest.find('}') {
                    let name = &rest[1..end];
                    rest = &rest[end + 1..];
                    match name {
                        "ENTER" => self.act(Act::Eq),
                        "BACK" => self.act(Act::Back),
                        "ESC" => self.act(Act::Clear),
                        "DEL" => self.act(Act::ClearEntry),
                        "F9" => self.act(Act::Sign),
                        "ALT1" => self.set_mode(Mode::Std),
                        "ALT2" => self.set_mode(Mode::Sci),
                        "ALT3" => self.set_mode(Mode::Prog),
                        _ => {
                            self.layout();
                            let hit = self.btns.iter().find(|b| b.label == name && b.enabled).map(|b| b.act);
                            if let Some(a) = hit {
                                self.act(a);
                            }
                        }
                    }
                    continue;
                }
            }
            self.on_char(c);
            rest = &rest[c.len_utf8()..];
        }
    }

    fn set_mode(&mut self, m: Mode) {
        if m == self.mode {
            return;
        }
        if (m == Mode::Prog) != self.prog() {
            self.expr.clear();
            self.just_eval = false;
        }
        self.mode = m;
        self.second = false;
        self.hyp = false;
        self.show_hist = false;
        // grow the window to the new mode's default size if it is smaller; never shrink
        unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            let (_, (dw, dh)) = sizes(m);
            let (w, h) = ((r.right - r.left).max(sc(self.hwnd, dw)), (r.bottom - r.top).max(sc(self.hwnd, dh)));
            if !IsZoomed(self.hwnd).as_bool() && (w, h) != (r.right - r.left, r.bottom - r.top) {
                place(self.hwnd, None, w, h);
            }
        }
        self.changed();
    }

    /// Re-express what is on screen after a radix or word-size change.
    fn reexpress(&mut self, f: impl FnOnce(&mut App)) {
        let ok = !self.expr.trim().is_empty() && self.err.is_none() && !self.stale;
        let v = self.ival;
        f(self);
        if ok {
            self.expr = eval::fmt_int(v, self.base, self.bits);
        } else {
            self.expr.clear();
        }
        self.just_eval = false;
        self.changed();
    }

    fn act(&mut self, a: Act) {
        match a {
            Act::Ins(s) => self.insert(s),
            Act::Dec => {
                let s = self.loc.dec.to_string();
                self.insert(&s)
            }
            Act::Func(p) => {
                if self.just_eval && self.expr.starts_with('-') {
                    self.expr = format!("{p}({})", self.expr);
                } else {
                    edit::apply_func(&mut self.expr, p);
                }
                self.just_eval = false;
                self.changed();
            }
            Act::Eq => self.commit(),
            Act::Clear => {
                self.expr.clear();
                self.last_line.clear();
                self.just_eval = false;
                self.changed();
            }
            Act::ClearEntry => {
                if self.just_eval {
                    self.expr.clear();
                } else {
                    edit::clear_entry(&mut self.expr);
                }
                self.just_eval = false;
                self.changed();
            }
            Act::Back => {
                self.just_eval = false;
                edit::backspace(&mut self.expr);
                self.changed();
            }
            Act::Sign => {
                self.just_eval = false;
                edit::toggle_sign(&mut self.expr);
                self.changed();
            }
            Act::SetMode(m) => self.set_mode(m),
            Act::History => {
                self.show_hist = !self.show_hist;
                self.scroll = 0;
                self.relayout();
            }
            Act::HistItem(i) => {
                if let Some(h) = self.hist.get(i) {
                    let (raw, prog, base) = (h.raw.clone(), h.prog, h.base);
                    if prog != self.prog() {
                        self.set_mode(if prog { Mode::Prog } else { Mode::Std });
                    }
                    if prog {
                        self.base = base;
                    }
                    self.expr = raw;
                    self.just_eval = false;
                    self.show_hist = false;
                    self.changed();
                }
            }
            Act::HistClear => {
                self.hist.clear();
                self.scroll = 0;
                self.relayout();
            }
            Act::Angle => {
                self.angle = match self.angle {
                    Angle::Deg => Angle::Rad,
                    Angle::Rad => Angle::Grad,
                    Angle::Grad => Angle::Deg,
                };
                if !self.just_eval {
                    self.recalc();
                }
                self.relayout();
            }
            Act::Fe => {
                self.fe = !self.fe;
                self.relayout();
            }
            Act::Second => {
                self.second = !self.second;
                self.relayout();
            }
            Act::Hyp => {
                self.hyp = !self.hyp;
                self.relayout();
            }
            Act::Word => self.reexpress(|a| {
                a.bits = match a.bits {
                    64 => 32,
                    32 => 16,
                    16 => 8,
                    _ => 64,
                }
            }),
            Act::Base(b) => {
                if b != self.base {
                    self.reexpress(|a| a.base = b)
                }
            }
            Act::Mc => {
                self.mem = None;
                self.relayout();
            }
            Act::Ms | Act::Mp | Act::Mm => {
                if self.err.is_none() {
                    let cur = self.mem.clone().unwrap_or_else(Dec::zero);
                    let v = match a {
                        Act::Ms => Ok(self.val.clone()),
                        Act::Mp => cur.add(&self.val),
                        _ => cur.sub(&self.val),
                    };
                    if let Ok(v) = v {
                        self.mem = Some(v);
                    }
                    self.relayout();
                }
            }
            Act::Mr => {
                if let Some(m) = self.mem.clone() {
                    let text = self.value_input(&m);
                    if self.just_eval {
                        self.expr.clear();
                        self.just_eval = false;
                    }
                    self.insert(&text);
                }
            }
        }
    }

    fn copy(&self) {
        if self.err.is_some() {
            return;
        }
        let s = if self.prog() {
            eval::fmt_int(self.ival, self.base, self.bits)
        } else {
            num::format(&self.val, num::DISP, self.fe, &self.loc, false)
        };
        set_clipboard(self.hwnd, &s);
    }

    fn paste(&mut self) {
        if let Some(t) = get_clipboard(self.hwnd) {
            let t = edit::norm_paste(&t, &self.loc);
            if !t.is_empty() {
                let t = if self.prog() { t.to_uppercase().replace("0X", "0x") } else { t };
                self.insert(&t);
            }
        }
    }

    // ------------------------------------------------------------ layout

    fn grid(&self) -> (i32, Vec<(&'static str, Act, Kind)>) {
        use Act::*;
        use Kind::{Eq as KEq, Num, Op};
        let d = |s: &'static str| (s, Ins(s), Num);
        let ops = [("\u{f7}", Ins("/"), Op), ("\u{d7}", Ins("*"), Op), ("\u{2212}", Ins("-"), Op), ("+", Ins("+"), Op)];
        let last = [("\u{b1}", Sign, Num), d("0"), (",", Dec, Num), ("=", Act::Eq, KEq)];
        match self.mode {
            Mode::Std => (
                4,
                vec![
                    ("%", Ins("%"), Op), ("CE", ClearEntry, Op), ("C", Clear, Op), (ICON_BACK, Back, Op),
                    ("1/x", Func("1/"), Op), ("x\u{b2}", Ins("^2"), Op), ("\u{221a}x", Func("sqrt"), Op), ops[0],
                    d("7"), d("8"), d("9"), ops[1],
                    d("4"), d("5"), d("6"), ops[2],
                    d("1"), d("2"), d("3"), ops[3],
                    last[0], last[1], last[2], last[3],
                ],
            ),
            Mode::Sci => {
                const NAMES: [[&str; 3]; 4] =
                    [["sin", "cos", "tan"], ["asin", "acos", "atan"], ["sinh", "cosh", "tanh"], ["asinh", "acosh", "atanh"]];
                const LABELS: [[&str; 3]; 4] = [
                    ["sin", "cos", "tan"],
                    ["sin\u{207b}\u{b9}", "cos\u{207b}\u{b9}", "tan\u{207b}\u{b9}"],
                    ["sinh", "cosh", "tanh"],
                    ["sinh\u{207b}\u{b9}", "cosh\u{207b}\u{b9}", "tanh\u{207b}\u{b9}"],
                ];
                let t = self.second as usize + 2 * self.hyp as usize;
                let trig = |i: usize| (LABELS[t][i], Func(NAMES[t][i]), Op);
                let alt = |a: (&'static str, Act), b: (&'static str, Act)| {
                    let (l, act) = if self.second { b } else { a };
                    (l, act, Op)
                };
                (
                    5,
                    vec![
                        ("2\u{207f}\u{1d48}", Second, Op), ("\u{3c0}", Ins("pi"), Op), ("e", Ins("e"), Op), ("C", Clear, Op), (ICON_BACK, Back, Op),
                        trig(0), trig(1), trig(2), ("CE", ClearEntry, Op), ("mod", Ins(" mod "), Op),
                        alt(("x\u{b2}", Ins("^2")), ("x\u{b3}", Ins("^3"))), ("1/x", Func("1/"), Op), ("|x|", Func("abs"), Op), ("exp", Ins("E"), Op), ("n!", Ins("!"), Op),
                        alt(("\u{221a}x", Func("sqrt")), ("\u{221b}x", Func("cbrt"))), ("(", Ins("("), Op), (")", Ins(")"), Op), ("%", Ins("%"), Op), ops[0],
                        alt(("x\u{2b8}", Ins("^")), ("\u{2b8}\u{221a}x", Ins(" yroot "))), d("7"), d("8"), d("9"), ops[1],
                        alt(("10\u{2e3}", Func("10^")), ("2\u{2e3}", Func("2^"))), d("4"), d("5"), d("6"), ops[2],
                        alt(("log", Func("log")), ("e\u{2e3}", Func("exp"))), d("1"), d("2"), d("3"), ops[3],
                        ("ln", Func("ln"), Op), last[0], last[1], last[2], last[3],
                    ],
                )
            }
            Mode::Prog => (
                5,
                vec![
                    ("AND", Ins("&"), Op), ("OR", Ins("|"), Op), ("XOR", Ins("^"), Op), ("NOT", Func("~"), Op), (ICON_BACK, Back, Op),
                    d("A"), ("<<", Ins("<<"), Op), (">>", Ins(">>"), Op), ("CE", ClearEntry, Op), ("C", Clear, Op),
                    d("B"), ("(", Ins("("), Op), (")", Ins(")"), Op), ("%", Ins("%"), Op), ops[0],
                    d("C"), d("7"), d("8"), d("9"), ops[1],
                    d("D"), d("4"), d("5"), d("6"), ops[2],
                    d("E"), d("1"), d("2"), d("3"), ops[3],
                    d("F"), last[0], last[1], last[2], last[3],
                ],
            ),
        }
    }

    fn layout(&mut self) {
        let h = self.hwnd;
        let s = |v: i32| sc(h, v);
        let c = gcore::client(h);
        let mut b: Vec<Btn> = Vec::with_capacity(64);
        let btn = |rc: RECT, act: Act, label: &str, kind: Kind| Btn { rc, act, label: label.to_string(), kind, enabled: true, on: false, icon: false };

        // header: mode tabs + history button
        let head = s(40);
        let tab_font = self.font(s(15), 400, false);
        let mut x = s(4);
        unsafe {
            let dc = GetDC(Some(h));
            let old = SelectObject(dc, tab_font.into());
            for (m, name) in [(Mode::Std, tr("Standard")), (Mode::Sci, tr("Scientific")), (Mode::Prog, tr("Programmer"))] {
                let wide: Vec<u16> = name.encode_utf16().collect();
                let mut sz = SIZE::default();
                let _ = GetTextExtentPoint32W(dc, &wide, &mut sz);
                let wd = sz.cx + s(16);
                let mut t = btn(rect(x, 0, x + wd, head), Act::SetMode(m), name, Kind::Tab);
                t.on = m == self.mode;
                b.push(t);
                x += wd;
            }
            SelectObject(dc, old);
            ReleaseDC(Some(h), dc);
        }
        let mut hb = btn(rect(c.right - s(40), 0, c.right, head), Act::History, ICON_HISTORY, Kind::Flat);
        hb.icon = true;
        hb.on = self.show_hist;
        b.push(hb);

        // display
        let mut y = head;
        self.exprc = rect(s(12), y, c.right - s(12), y + s(26));
        y += s(26);
        let dh = (c.bottom * 15 / 100).clamp(s(54), s(130));
        self.disp = rect(s(10), y, c.right - s(10), y + dh);
        y += dh;
        if self.prog() {
            for (name, base) in [("HEX", 16), ("DEC", 10), ("OCT", 8), ("BIN", 2)] {
                let rh = if base == 2 { s(36) } else { s(22) };
                let value = if self.err.is_some() { String::new() } else { self.prog_text(base) };
                let mut r = btn(rect(0, y, c.right, y + rh), Act::Base(base), &format!("{name}\t{value}"), Kind::Row);
                r.on = base == self.base;
                b.push(r);
                y += rh;
            }
            y += s(4);
        }
        self.panel = rect(0, y, c.right, c.bottom);

        if self.show_hist {
            let ih = s(58);
            let bottom = c.bottom - s(40);
            let total = self.hist.len() as i32 * ih;
            self.scroll = self.scroll.clamp(0, (total - (bottom - y)).max(0));
            let mut iy = y - self.scroll;
            for (i, hst) in self.hist.iter().enumerate().rev() {
                if iy + ih > y && iy < bottom {
                    b.push(btn(rect(0, iy, c.right, iy + ih), Act::HistItem(i), &format!("{}\t{}", hst.shown, hst.result), Kind::Item));
                }
                iy += ih;
            }
            let mut tb = btn(rect(c.right - s(40), bottom, c.right, c.bottom), Act::HistClear, ICON_TRASH, Kind::Flat);
            tb.icon = true;
            tb.enabled = !self.hist.is_empty();
            b.push(tb);
        } else {
            // strip: toggles + memory
            let has = self.mem.is_some();
            let mut strip: Vec<(&str, Act, bool, bool)> = Vec::new();
            match self.mode {
                Mode::Sci => {
                    let a = match self.angle {
                        Angle::Deg => "DEG",
                        Angle::Rad => "RAD",
                        Angle::Grad => "GRAD",
                    };
                    strip.push((a, Act::Angle, true, false));
                    strip.push(("HYP", Act::Hyp, true, self.hyp));
                    strip.push(("F-E", Act::Fe, true, self.fe));
                }
                Mode::Prog => strip.push((
                    match self.bits {
                        64 => "QWORD",
                        32 => "DWORD",
                        16 => "WORD",
                        _ => "BYTE",
                    },
                    Act::Word,
                    true,
                    false,
                )),
                Mode::Std => {}
            }
            strip.extend([("MC", Act::Mc, has, false), ("MR", Act::Mr, has, false), ("M+", Act::Mp, true, false), ("M\u{2212}", Act::Mm, true, false), ("MS", Act::Ms, true, false)]);
            let m = s(3);
            let wd = c.right - 2 * m;
            let n = strip.len() as i32;
            let sh = s(30);
            for (i, (label, act, enabled, on)) in strip.into_iter().enumerate() {
                let i = i as i32;
                let mut t = btn(rect(m + wd * i / n, y, m + wd * (i + 1) / n, y + sh), act, label, Kind::Flat);
                t.enabled = enabled;
                t.on = on;
                b.push(t);
            }
            y += sh;

            // keypad
            let (cols, cells) = self.grid();
            let rows = cells.len() as i32 / cols;
            let g = s(2);
            let (gw, gh) = (c.right - 2 * m + g, c.bottom - m - y + g);
            for (i, (label, act, kind)) in cells.into_iter().enumerate() {
                let (cx, cy) = (i as i32 % cols, i as i32 / cols);
                let rc = rect(m + gw * cx / cols, y + gh * cy / rows, m + gw * (cx + 1) / cols - g, y + gh * (cy + 1) / rows - g);
                let mut t = btn(rc, act, label, kind);
                match act {
                    Act::Back => t.icon = true,
                    Act::Dec => {
                        t.label = self.loc.dec.to_string();
                        t.enabled = !self.prog();
                    }
                    Act::Second => t.on = self.second,
                    Act::Ins(d) if self.prog() && kind == Kind::Num => {
                        t.enabled = d.chars().next().and_then(|c| c.to_digit(16)).is_some_and(|v| v < self.base);
                    }
                    _ => {}
                }
                b.push(t);
            }
        }
        self.btns = b;
        self.hot = None;
        self.down = None;
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.btns.iter().position(|b| gcore::pt_in(&b.rc, x, y))
    }

    fn invalidate_btn(&self, i: Option<usize>) {
        if let Some(b) = i.and_then(|i| self.btns.get(i)) {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), Some(&b.rc), false);
            }
        }
    }

    // ------------------------------------------------------------ painting

    unsafe fn paint(&mut self) {
        let p = gcore::Paint::begin(self.hwnd);
        let dc = p.dc;
        let h = self.hwnd;
        let s = |v: i32| sc(h, v);
        let t = self.theme();
        gcore::fill(dc, &p.rc, t.bg);

        // expression line
        let top = if self.just_eval { self.last_line.clone() } else { edit::pretty(&self.expr, &self.loc, self.prog()) };
        let f = self.font(s(15), 400, false);
        SelectObject(dc, f.into());
        let mut er = self.exprc;
        if self.mem.is_some() {
            gcore::text(dc, "M", &er, t.dim, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
            er.left += s(18);
        }
        gcore::text(dc, &top, &er, t.dim, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);

        // big display, shrunk to fit
        let (text, color, mut px) = match self.err {
            Some(e) => (err_text(e).to_string(), t.fg, s(24)),
            None => (
                self.result_text().replace('-', "\u{2212}"),
                if self.stale { t.dim } else { t.fg },
                ((self.disp.bottom - self.disp.top) * 78 / 100).min(s(64)),
            ),
        };
        px = px.max(s(11));
        self.fit_font(dc, &text, self.disp.right - self.disp.left, px);
        gcore::text(dc, &text, &self.disp, color, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);

        if self.show_hist && self.hist.is_empty() {
            let f = self.font(s(14), 400, false);
            SelectObject(dc, f.into());
            let r = rect(s(12), self.panel.top + s(12), p.rc.right - s(12), self.panel.top + s(40));
            gcore::text(dc, tr("There's no history yet"), &r, t.fg, DT_LEFT | DT_SINGLELINE);
        }
        for i in 0..self.btns.len() {
            if RectVisible(dc, &self.btns[i].rc).as_bool() {
                self.draw_btn(dc, i, &t);
            }
        }
    }

    /// Select the largest semibold font <= `px` in which `text` fits `width` (floor: 11 px).
    unsafe fn fit_font(&mut self, dc: HDC, text: &str, width: i32, mut px: i32) {
        let floor = sc(self.hwnd, 11);
        let wide: Vec<u16> = text.encode_utf16().collect();
        loop {
            let f = self.font(px, 600, false);
            SelectObject(dc, f.into());
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut sz);
            if sz.cx <= width || px <= floor {
                break;
            }
            px = (px * 9 / 10).max(floor);
        }
    }

    unsafe fn draw_btn(&mut self, dc: HDC, i: usize, t: &Theme) {
        let h = self.hwnd;
        let s = |v: i32| sc(h, v);
        let b = self.btns[i].clone();
        let hot = self.hot == Some(i) && b.enabled;
        let down = hot && self.down == Some(i);
        let lift = |c: COLORREF| {
            if down {
                blend(c, t.mix, t.hover * 2)
            } else if hot {
                blend(c, t.mix, t.hover)
            } else {
                c
            }
        };
        let center = DT_CENTER | DT_SINGLELINE | DT_VCENTER;
        match b.kind {
            Kind::Num | Kind::Op | Kind::Eq => {
                let (base, fg) = match b.kind {
                    Kind::Num => (t.num, t.fg),
                    Kind::Op => (t.op, t.fg),
                    _ => (t.eq, t.eq_fg),
                };
                let base = if b.on { blend(t.eq, t.bg, 110) } else { base };
                gcore::fill(dc, &b.rc, lift(base));
                let (bw, bh) = (b.rc.right - b.rc.left, b.rc.bottom - b.rc.top);
                let n = b.label.chars().count() as i32;
                let mut px = (bh * 40 / 100).min(bw * 36 / 100).clamp(s(12), s(30));
                if b.icon {
                    px = px * 3 / 4;
                } else if b.kind == Kind::Op && n > 1 {
                    px = (px * if n == 2 { 9 } else { 3 } / if n == 2 { 10 } else { 4 }).min(bw * 2 / (n + 1)).max(s(10));
                } else if b.kind != Kind::Num {
                    px = px * 6 / 5; // lone operator glyphs read small
                }
                let weight = if b.kind == Kind::Num { 600 } else { 400 };
                let f = self.font(px, weight, b.icon);
                SelectObject(dc, f.into());
                gcore::text(dc, &b.label, &b.rc, if b.enabled { fg } else { t.faint }, center);
            }
            Kind::Flat => {
                if hot {
                    gcore::fill(dc, &b.rc, lift(t.bg));
                }
                let f = if b.icon { self.font(s(16), 400, true) } else { self.font(s(13), 600, false) };
                SelectObject(dc, f.into());
                let c = if !b.enabled {
                    t.faint
                } else if b.on {
                    t.accent
                } else {
                    t.fg
                };
                gcore::text(dc, &b.label, &b.rc, c, center);
            }
            Kind::Tab => {
                let f = self.font(s(15), if b.on { 600 } else { 400 }, false);
                SelectObject(dc, f.into());
                gcore::text(dc, &b.label, &b.rc, if b.on || hot { t.fg } else { t.dim }, center);
                if b.on {
                    let u = rect(b.rc.left + s(8), b.rc.bottom - s(5), b.rc.right - s(8), b.rc.bottom - s(2));
                    gcore::fill(dc, &u, t.accent);
                }
            }
            Kind::Row => {
                if hot {
                    gcore::fill(dc, &b.rc, lift(t.bg));
                }
                if b.on {
                    gcore::fill(dc, &rect(b.rc.left, b.rc.top + s(3), b.rc.left + s(3), b.rc.bottom - s(3)), t.accent);
                }
                let (name, value) = b.label.split_once('\t').unwrap_or((&b.label, ""));
                let f = self.font(s(12), 600, false);
                SelectObject(dc, f.into());
                let nr = rect(b.rc.left + s(14), b.rc.top, b.rc.left + s(52), b.rc.top + s(22));
                gcore::text(dc, name, &nr, if b.on { t.fg } else { t.dim }, DT_LEFT | DT_SINGLELINE | DT_VCENTER);
                let f = self.font(s(13), 400, false);
                SelectObject(dc, f.into());
                let mut vr = rect(b.rc.left + s(56), b.rc.top + s(2), b.rc.right - s(10), b.rc.bottom);
                gcore::text(dc, value, &mut vr, if b.on { t.fg } else { t.dim }, DT_LEFT | DT_WORDBREAK);
            }
            Kind::Item => {
                let saved = SaveDC(dc);
                IntersectClipRect(dc, self.panel.left, self.panel.top, self.panel.right, self.panel.bottom - s(40));
                if hot {
                    gcore::fill(dc, &b.rc, lift(t.bg));
                }
                let (expr, result) = b.label.split_once('\t').unwrap_or((&b.label, ""));
                let f = self.font(s(13), 400, false);
                SelectObject(dc, f.into());
                let r1 = rect(b.rc.left + s(12), b.rc.top + s(6), b.rc.right - s(12), b.rc.top + s(24));
                gcore::text(dc, &format!("{expr} ="), &r1, t.dim, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
                let r2 = rect(b.rc.left + s(12), b.rc.top + s(24), b.rc.right - s(12), b.rc.bottom - s(4));
                self.fit_font(dc, result, r2.right - r2.left, s(20));
                gcore::text(dc, result, &r2, t.fg, DT_RIGHT | DT_SINGLELINE | DT_VCENTER);
                let _ = RestoreDC(dc, saved);
            }
        }
    }

    fn apply_theme(&mut self) {
        gcore::dark_titlebar(self.hwnd, self.dark);
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

/// Resize (and optionally move) the window, keeping it inside its monitor's work area.
fn place(hwnd: HWND, pos: Option<(i32, i32)>, w: i32, h: i32) {
    unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let (mut x, mut y) = pos.unwrap_or((r.left, r.top));
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let (mut w, mut h) = (w, h);
        if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
            let wa = mi.rcWork;
            w = w.min(wa.right - wa.left);
            h = h.min(wa.bottom - wa.top);
            x = x.min(wa.right - w).max(wa.left);
            y = y.min(wa.bottom - h).max(wa.top);
        }
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn set_clipboard(hwnd: HWND, s: &str) {
    use gcore::windows::Win32::System::DataExchange::*;
    use gcore::windows::Win32::System::Memory::*;
    let wide = gcore::w(s);
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return;
        }
        let _ = EmptyClipboard();
        if let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2) {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
                let _ = GlobalUnlock(h);
                let _ = SetClipboardData(13, Some(HANDLE(h.0)));
            }
        }
        let _ = CloseClipboard();
    }
}

/// CF_UNICODETEXT from the clipboard, at most 1024 UTF-16 units.
fn get_clipboard(hwnd: HWND) -> Option<String> {
    use gcore::windows::Win32::System::DataExchange::*;
    use gcore::windows::Win32::System::Memory::*;
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let mut out = None;
        if let Ok(h) = GetClipboardData(13) {
            let g = HGLOBAL(h.0);
            let p = GlobalLock(g) as *const u16;
            if !p.is_null() {
                let max = (GlobalSize(g) / 2).min(1024);
                let mut n = 0;
                while n < max && *p.add(n) != 0 {
                    n += 1;
                }
                out = Some(String::from_utf16_lossy(std::slice::from_raw_parts(p, n)));
                let _ = GlobalUnlock(g);
            }
        }
        let _ = CloseClipboard();
        out
    }
}

fn user_locale() -> Locale {
    let get = |lctype: u32, default: char| {
        let mut buf = [0u16; 8];
        let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), lctype, Some(&mut buf)) };
        if n > 0 {
            gcore::from_w(&buf).chars().next().unwrap_or(default)
        } else {
            default
        }
    };
    // LOCALE_SDECIMAL = 0x0E, LOCALE_STHOUSAND = 0x0F
    let l = Locale { dec: get(0x0E, '.'), grp: get(0x0F, ',') };
    // a separator that is a digit or equal to the other one would make numbers unreadable
    if l.dec == l.grp || l.dec.is_alphanumeric() || l.grp.is_alphanumeric() {
        Locale { dec: '.', grp: ',' }
    } else {
        l
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(app) = gcore::state::<App>(hwnd) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        WM_PAINT => {
            app.paint();
            return LRESULT(0);
        }
        WM_ERASEBKGND => return LRESULT(1),
        WM_SIZE => {
            app.relayout();
            return LRESULT(0);
        }
        WM_GETMINMAXINFO => {
            let mm = lp.0 as *mut MINMAXINFO;
            let ((w, h), _) = sizes(app.mode);
            (*mm).ptMinTrackSize = POINT { x: sc(hwnd, w), y: sc(hwnd, h) };
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let r = &*(lp.0 as *const RECT);
            app.drop_fonts();
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            app.relayout();
            return LRESULT(0);
        }
        WM_SETTINGCHANGE => {
            if !app.forced_theme && gcore::is_dark() != app.dark {
                app.dark = !app.dark;
                app.apply_theme();
            }
        }
        WM_MOUSEMOVE => {
            if !app.tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                app.tracking = TrackMouseEvent(&mut t).is_ok();
            }
            let hit = app.hit(gcore::lo(lp.0), gcore::hi(lp.0));
            if hit != app.hot {
                app.invalidate_btn(app.hot);
                app.hot = hit;
                app.invalidate_btn(hit);
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            app.tracking = false;
            app.invalidate_btn(app.hot);
            app.hot = None;
            return LRESULT(0);
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            app.hot = app.hit(gcore::lo(lp.0), gcore::hi(lp.0));
            app.down = app.hot;
            SetCapture(hwnd);
            app.invalidate_btn(app.hot);
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let hit = app.hit(gcore::lo(lp.0), gcore::hi(lp.0));
            let down = app.down.take();
            app.invalidate_btn(down);
            if let (Some(i), true) = (hit, hit == down) {
                let b = &app.btns[i];
                if b.enabled {
                    let a = b.act;
                    app.act(a);
                    // the layout was rebuilt: restore hover under the cursor
                    app.hot = app.hit(gcore::lo(lp.0), gcore::hi(lp.0));
                    app.invalidate_btn(app.hot);
                }
            }
            return LRESULT(0);
        }
        WM_MOUSEWHEEL => {
            if app.show_hist {
                let delta = gcore::hi(wp.0 as isize);
                app.scroll -= delta * sc(hwnd, 58) / 120;
                app.relayout();
            }
            return LRESULT(0);
        }
        WM_CHAR => {
            if let Some(c) = char::from_u32(wp.0 as u32) {
                app.on_char(c);
            }
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
            let vk = VIRTUAL_KEY(wp.0 as u16);
            let key = wp.0 as u8 as char;
            if ctrl {
                match key {
                    'C' => app.copy(),
                    'V' => app.paste(),
                    'H' => app.act(Act::History),
                    'M' => app.act(Act::Ms),
                    'R' => app.act(Act::Mr),
                    'P' => app.act(Act::Mp),
                    'Q' => app.act(Act::Mm),
                    'L' => app.act(Act::Mc),
                    _ if vk == VK_INSERT => app.copy(),
                    _ => {}
                }
                return LRESULT(0);
            }
            match vk {
                VK_RETURN => app.act(Act::Eq),
                VK_ESCAPE => {
                    if app.show_hist {
                        app.act(Act::History)
                    } else {
                        app.act(Act::Clear)
                    }
                }
                VK_BACK => app.act(Act::Back),
                VK_DELETE => app.act(Act::ClearEntry),
                VK_F9 => app.act(Act::Sign),
                VK_INSERT if shift => app.paste(),
                _ => {}
            }
            return LRESULT(0);
        }
        WM_SYSKEYDOWN => {
            // Alt+1..3 switch modes, like Windows Calculator
            let m = match wp.0 as u8 {
                b'1' => Some(Mode::Std),
                b'2' => Some(Mode::Sci),
                b'3' => Some(Mode::Prog),
                _ => None,
            };
            if let Some(m) = m {
                app.set_mode(m);
                return LRESULT(0);
            }
        }
        WM_SYSCHAR => {
            if (b'1'..=b'3').contains(&(wp.0 as u8)) {
                return LRESULT(0); // no beep for Alt+1..3
            }
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return LRESULT(0);
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut mode = Mode::Std;
    let mut exprs: Vec<String> = Vec::new();
    let (mut enter, mut history, mut noactivate, mut second, mut hyp) = (false, false, false, false, false);
    let mut theme: Option<bool> = None;
    let mut lang: Option<String> = None;
    let (mut base, mut bits) = (10u32, 64u32);
    let mut angle = Angle::Deg;
    let mut size: Option<(i32, i32)> = None;
    let mut pos: Option<(i32, i32)> = None;
    let mut keys: Option<String> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().map(|s| s.as_str()).unwrap_or("");
        match a.as_str() {
            "--mode" => {
                mode = match val() {
                    "sci" => Mode::Sci,
                    "prog" => Mode::Prog,
                    _ => Mode::Std,
                }
            }
            "--expr" => exprs.push(val().to_string()),
            "--enter" => enter = true,
            "--keys" => keys = Some(val().to_string()),
            "--history" => history = true,
            "--noactivate" => noactivate = true,
            "--second" => second = true,
            "--hyp" => hyp = true,
            "--theme" => theme = Some(val() != "light"),
            "--lang" => lang = Some(val().to_string()),
            "--base" => {
                base = match val() {
                    "hex" => 16,
                    "oct" => 8,
                    "bin" => 2,
                    _ => 10,
                }
            }
            "--bits" => bits = val().parse().ok().filter(|b| [8, 16, 32, 64].contains(b)).unwrap_or(64),
            "--angle" => {
                angle = match val() {
                    "rad" => Angle::Rad,
                    "grad" => Angle::Grad,
                    _ => Angle::Deg,
                }
            }
            "--pos" => pos = val().split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?))),
            "--size" => size = val().split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))),
            _ => {}
        }
    }
    i18n::init(lang.as_deref());
    let loc = match lang.as_deref() {
        Some("pt") => Locale { dec: ',', grp: '.' },
        Some("en") => Locale { dec: '.', grp: ',' },
        _ => user_locale(),
    };

    gcore::register_class(CLASS, wnd_proc, WNDCLASS_STYLES(0));
    let hwnd = gcore::create_window(
        CLASS,
        tr("Calculator"),
        WS_OVERLAPPEDWINDOW,
        WINDOW_EX_STYLE(0),
        rect(CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT + 336, CW_USEDEFAULT + 560),
        None,
    );
    if hwnd.0.is_null() {
        return;
    }
    let app = Box::into_raw(Box::new(App {
        hwnd,
        dark: theme.unwrap_or_else(gcore::is_dark),
        forced_theme: theme.is_some(),
        mode,
        loc,
        expr: String::new(),
        just_eval: false,
        last_line: String::new(),
        val: Dec::zero(),
        ival: 0,
        err: None,
        stale: false,
        angle,
        fe: false,
        second,
        hyp,
        base,
        bits,
        mem: None,
        subst: Vec::new(),
        hist: Vec::new(),
        show_hist: history,
        scroll: 0,
        btns: Vec::new(),
        hot: None,
        down: None,
        tracking: false,
        fonts: Vec::new(),
        exprc: RECT::default(),
        disp: RECT::default(),
        panel: RECT::default(),
    }));
    unsafe {
        let app = &mut *app;
        gcore::set_state(hwnd, app as *mut App);
        gcore::dark_titlebar(hwnd, app.dark);
        let (_, def) = sizes(mode);
        let (w, h) = size.unwrap_or(def);
        place(hwnd, pos, sc(hwnd, w), sc(hwnd, h));
        let n = exprs.len();
        for (i, e) in exprs.into_iter().enumerate() {
            app.just_eval = false;
            app.expr = e.chars().take(MAX_EXPR).collect();
            app.recalc();
            if i + 1 < n || enter {
                app.commit();
            }
        }
        if let Some(k) = keys {
            app.run_keys(&k);
        }
        app.relayout();
        let _ = ShowWindow(hwnd, if noactivate { SW_SHOWNOACTIVATE } else { SW_SHOWNORMAL });
    }
    gcore::run_loop();
}
