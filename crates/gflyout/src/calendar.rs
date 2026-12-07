//! Calendar flyout: clock with seconds, long date, locale-aware month grid.
use crate::{txt, Panel, Ui, BG_ACTIVE, BG_HOVER, BORDER, FG, WM_MOUSELEAVE};
use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Globalization::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::SystemInformation::GetLocalTime;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_HOME, VK_NEXT, VK_PRIOR, VK_UP};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_w, pcw, pt_in, rect, w};

const W: i32 = 360;
const H: i32 = 452;
const PAD: i32 = 19;
const TIMER_TICK: usize = 1;

// 96-dpi layout (y positions).
const Y_TIME: i32 = 14;
const Y_DATE: i32 = 72;
const Y_SEP: i32 = 108;
const Y_HEAD: i32 = 118;
const HEAD_H: i32 = 36;
const Y_WEEK: i32 = 158;
const WEEK_H: i32 = 28;
const Y_GRID: i32 = 186;
const CELL_H: i32 = 42;

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    None,
    Header,
    Up,
    Down,
    Day(i32),
}

pub struct Calendar {
    year: i32,
    month: i32, // 1..=12, the month shown
    today: (i32, i32, i32),
    first_dow: i32, // 0 = Monday .. 6 = Sunday
    day_names: [String; 7],
    hot: Hit,
}

fn locale_str(lctype: u32) -> String {
    let mut b = [0u16; 96];
    unsafe {
        GetLocaleInfoEx(PCWSTR::null(), lctype, Some(&mut b));
    }
    from_w(&b)
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in(y: i32, m: i32) -> i32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap(y) {
                29
            } else {
                28
            }
        }
    }
}

/// Day of week, 0 = Monday .. 6 = Sunday (Sakamoto).
fn dow(y: i32, m: i32, d: i32) -> i32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    let sun0 = (y + y / 4 - y / 100 + y / 400 + T[(m - 1).clamp(0, 11) as usize] + d).rem_euclid(7);
    (sun0 + 6) % 7
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn now() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

impl Calendar {
    pub fn new() -> Self {
        let t = now();
        let first_dow = locale_str(LOCALE_IFIRSTDAYOFWEEK).trim().parse::<i32>().unwrap_or(6).clamp(0, 6);
        let day_names = std::array::from_fn(|i| {
            let mut s = locale_str(LOCALE_SSHORTESTDAYNAME1 + i as u32);
            if s.is_empty() {
                s = locale_str(LOCALE_SABBREVDAYNAME1 + i as u32);
            }
            capitalize(&s)
        });
        Calendar {
            year: t.wYear as i32,
            month: (t.wMonth as i32).clamp(1, 12),
            today: (t.wYear as i32, t.wMonth as i32, t.wDay as i32),
            first_dow,
            day_names,
            hot: Hit::None,
        }
    }

    fn shift(&mut self, delta: i32) {
        let n = self.year * 12 + (self.month - 1) + delta;
        let (y, m) = (n.div_euclid(12), n.rem_euclid(12) + 1);
        if (1601..=9999).contains(&y) {
            self.year = y;
            self.month = m;
        }
    }

    fn go_today(&mut self) {
        self.year = self.today.0;
        self.month = self.today.1.clamp(1, 12);
    }

    fn cell_w(ui: &Ui) -> i32 {
        (ui.s(W) - 2 * ui.s(PAD)) / 7
    }

    fn head_rects(ui: &Ui) -> (RECT, RECT, RECT) {
        let (l, r) = (ui.s(PAD), ui.s(W) - ui.s(PAD));
        let (t, b) = (ui.s(Y_HEAD), ui.s(Y_HEAD + HEAD_H));
        let bw = ui.s(40);
        (rect(l, t, r - 2 * bw, b), rect(r - 2 * bw, t, r - bw, b), rect(r - bw, t, r, b))
    }

    fn cell_rect(ui: &Ui, i: i32) -> RECT {
        let cw = Self::cell_w(ui);
        let (x, y) = (ui.s(PAD) + (i % 7) * cw, ui.s(Y_GRID) + (i / 7) * ui.s(CELL_H));
        rect(x, y, x + cw, y + ui.s(CELL_H))
    }

    fn hit(ui: &Ui, x: i32, y: i32) -> Hit {
        let (h, u, d) = Self::head_rects(ui);
        if pt_in(&h, x, y) {
            return Hit::Header;
        }
        if pt_in(&u, x, y) {
            return Hit::Up;
        }
        if pt_in(&d, x, y) {
            return Hit::Down;
        }
        (0..42).find(|&i| pt_in(&Self::cell_rect(ui, i), x, y)).map_or(Hit::None, Hit::Day)
    }

    /// (year, month, day, in_current_month) for grid cell `i`.
    fn cell_date(&self, i: i32) -> (i32, i32, i32, bool) {
        let lead = (dow(self.year, self.month, 1) - self.first_dow).rem_euclid(7);
        let d = i - lead + 1;
        let n = days_in(self.year, self.month);
        if d < 1 {
            let (y, m) = if self.month == 1 { (self.year - 1, 12) } else { (self.year, self.month - 1) };
            (y, m, days_in(y, m) + d, false)
        } else if d > n {
            let (y, m) = if self.month == 12 { (self.year + 1, 1) } else { (self.year, self.month + 1) };
            (y, m, d - n, false)
        } else {
            (self.year, self.month, d, true)
        }
    }

    fn month_title(&self) -> String {
        let st = SYSTEMTIME { wYear: self.year as u16, wMonth: self.month as u16, wDay: 1, ..Default::default() };
        let fmt = w("MMMM yyyy");
        let mut b = [0u16; 96];
        unsafe {
            GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), Some(&st), pcw(&fmt), Some(&mut b), PCWSTR::null());
        }
        let s = from_w(&b);
        if s.is_empty() {
            format!("{:02}/{}", self.month, self.year)
        } else {
            capitalize(&s)
        }
    }
}

impl Panel for Calendar {
    fn size(&self) -> (i32, i32) {
        (W, H)
    }

    fn link(&self) -> (&'static str, &'static str) {
        ("Date and time settings", "ms-settings:dateandtime")
    }

    fn created(&mut self, ui: &Ui) {
        unsafe {
            SetTimer(Some(ui.hwnd), TIMER_TICK, 1000, None);
        }
    }

    unsafe fn paint(&mut self, ui: &Ui, dc: HDC, rc: &RECT) {
        let (l, r) = (ui.s(PAD), rc.right - ui.s(PAD) + 1);
        let t = now();

        // clock + long date
        let mut b = [0u16; 64];
        GetTimeFormatEx(PCWSTR::null(), TIME_FORMAT_FLAGS(0), Some(&t), PCWSTR::null(), Some(&mut b));
        let mut time = from_w(&b);
        if time.is_empty() {
            time = format!("{:02}:{:02}:{:02}", t.wHour, t.wMinute, t.wSecond);
        }
        txt(dc, ui.f_huge, &time, &rect(l, ui.s(Y_TIME), r, ui.s(Y_DATE)), FG, DT_SINGLELINE | DT_VCENTER);
        let mut b = [0u16; 128];
        GetDateFormatEx(PCWSTR::null(), DATE_LONGDATE, Some(&t), PCWSTR::null(), Some(&mut b), PCWSTR::null());
        let date = capitalize(&from_w(&b));
        let c = gcore::blend(ui.accent, FG, 150);
        txt(dc, ui.f_text, &date, &rect(l, ui.s(Y_DATE), r, ui.s(Y_DATE + 24)), c, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        gcore::fill(dc, &rect(rc.left, ui.s(Y_SEP), rc.right, ui.s(Y_SEP) + 1), BORDER);

        // month header
        let (h, up, dn) = Self::head_rects(ui);
        let hc = if self.hot == Hit::Header { FG } else { rgb_dim(225) };
        txt(dc, ui.f_bold, &self.month_title(), &h, hc, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        for (rr, hit, glyph) in [(up, Hit::Up, "\u{E70E}"), (dn, Hit::Down, "\u{E70D}")] {
            if self.hot == hit {
                gcore::fill(dc, &rr, BG_HOVER);
            }
            txt(dc, ui.f_icon, glyph, &rr, FG, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        }

        // weekday names
        let cw = Self::cell_w(ui);
        for i in 0..7 {
            let x = ui.s(PAD) + i * cw;
            let name = &self.day_names[((self.first_dow + i) % 7) as usize];
            let wr = rect(x, ui.s(Y_WEEK), x + cw, ui.s(Y_WEEK + WEEK_H));
            txt(dc, ui.f_small, name, &wr, FG, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        }

        // day grid
        for i in 0..42 {
            let cr = Self::cell_rect(ui, i);
            let (y, m, d, cur) = self.cell_date(i);
            let today = (y, m, d) == self.today;
            let inner = rect(cr.left + 1, cr.top + 1, cr.right - 1, cr.bottom - 1);
            if today {
                gcore::fill(dc, &inner, ui.accent);
            }
            if self.hot == Hit::Day(i) {
                let c = if today { FG } else { BG_ACTIVE };
                let br = CreateSolidBrush(c);
                FrameRect(dc, &inner, br);
                FrameRect(dc, &rect(inner.left + 1, inner.top + 1, inner.right - 1, inner.bottom - 1), br);
                let _ = DeleteObject(br.into());
            }
            let c = if today || cur { FG } else { rgb_dim(118) };
            txt(dc, ui.f_text, &d.to_string(), &cr, c, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        }
    }

    unsafe fn msg(&mut self, ui: &Ui, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
        match msg {
            WM_TIMER if wp.0 == TIMER_TICK => {
                let t = now();
                let today = (t.wYear as i32, t.wMonth as i32, t.wDay as i32);
                if today != self.today {
                    self.today = today;
                    ui.invalidate();
                } else {
                    ui.invalidate_rect(&rect(0, ui.s(Y_TIME), ui.s(W), ui.s(Y_DATE)));
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE | WM_MOUSELEAVE => {
                let hit = if msg == WM_MOUSELEAVE { Hit::None } else { Self::hit(ui, gcore::lo(lp.0), gcore::hi(lp.0)) };
                if hit != self.hot {
                    self.hot = hit;
                    ui.invalidate();
                }
                None
            }
            WM_LBUTTONDOWN => {
                match Self::hit(ui, gcore::lo(lp.0), gcore::hi(lp.0)) {
                    Hit::Up => self.shift(-1),
                    Hit::Down => self.shift(1),
                    Hit::Header => self.go_today(),
                    Hit::Day(i) => {
                        // Clicking a dimmed day of a neighbour month shows that month.
                        let (y, m, _, cur) = self.cell_date(i);
                        if !cur && (1601..=9999).contains(&y) {
                            self.year = y;
                            self.month = m;
                        }
                    }
                    Hit::None => return None,
                }
                ui.invalidate();
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as i16;
                if delta != 0 {
                    self.shift(if delta > 0 { -1 } else { 1 });
                    ui.invalidate();
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let k = wp.0 as u16;
                if k == VK_UP.0 || k == VK_PRIOR.0 {
                    self.shift(-1);
                } else if k == VK_DOWN.0 || k == VK_NEXT.0 {
                    self.shift(1);
                } else if k == VK_HOME.0 {
                    self.go_today();
                } else {
                    return None;
                }
                ui.invalidate();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }
}

fn rgb_dim(v: u8) -> COLORREF {
    gcore::rgb(v, v, v)
}
