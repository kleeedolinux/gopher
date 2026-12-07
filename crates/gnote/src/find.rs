//! In-window find / replace / go-to-line bar (a child window with plain EDIT controls).
use crate::re::{self, sm, Range, FR_DOWN, FR_MATCHCASE, FR_WHOLEWORD};
use crate::{layout, theme, txt, App};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{pcw, rect, w};

pub const BAR_CLASS: &str = "GopherNoteBar";
/// Above this document size the match counter is skipped (a full scan per keystroke is too slow).
const COUNT_MAX_DOC: i32 = 16_000_000;
const COUNT_CAP: usize = 9999;

pub const HIDDEN: u8 = 0;
pub const FIND: u8 = 1;
pub const REPLACE: u8 = 2;
pub const GOTO: u8 = 3;

pub fn height(app: &App) -> i32 {
    match app.bar_mode {
        HIDDEN => 0,
        REPLACE => gcore::sc(app.hwnd, 63),
        _ => gcore::sc(app.hwnd, 34),
    }
}

/// 0 case, 1 word, 2 prev, 3 next, 4 count, 5 close, 6 replace, 7 replace all.
fn rects(app: &App) -> [RECT; 8] {
    let s = |v: i32| gcore::sc(app.hwnd, v);
    let rc = gcore::client(app.bar);
    let x0 = s(8 + 260 + 8);
    let (t, b) = (s(5), s(29));
    let mut r = [RECT::default(); 8];
    let mut x = x0;
    for (i, wd) in [30, 30, 28, 28, 130].into_iter().enumerate() {
        r[i] = rect(x, t, x + s(wd), b);
        x += s(wd + 4);
    }
    r[5] = rect(rc.right - s(32), t, rc.right - s(4), b);
    let (t2, b2) = (s(34), s(58));
    r[6] = rect(x0, t2, x0 + s(76), b2);
    r[7] = rect(x0 + s(80), t2, x0 + s(160), b2);
    r
}

fn edit_frame(app: &App, row: i32) -> RECT {
    let s = |v: i32| gcore::sc(app.hwnd, v);
    rect(s(8), s(5 + row * 29), s(268), s(29 + row * 29))
}

/// Create the bar and its edit controls (hidden).
pub fn create(app: &mut App) {
    app.bar = gcore::create_window(BAR_CLASS, "", WS_CHILD | WS_CLIPCHILDREN, WINDOW_EX_STYLE(0), rect(0, 0, 10, 10), Some(app.hwnd));
    let mk = |extra: u32| {
        gcore::create_window("EDIT", "", WINDOW_STYLE(WS_CHILD.0 | 0x80 | extra), WINDOW_EX_STYLE(0), rect(0, 0, 10, 10), Some(app.bar))
    };
    app.find_edit = mk(0);
    app.repl_edit = mk(0);
    app.goto_edit = mk(0x2000); // ES_NUMBER
    for (h, cue) in [(app.find_edit, "Find"), (app.repl_edit, "Replace with"), (app.goto_edit, "Go to line")] {
        let c = w(cue);
        sm(h, re::EM_SETCUEBANNER, 1, c.as_ptr() as isize);
    }
    set_fonts(app);
}

pub fn set_fonts(app: &App) {
    for h in [app.find_edit, app.repl_edit, app.goto_edit] {
        sm(h, WM_SETFONT, app.font.0 as usize, 1);
    }
}

/// Position the edit controls for the current mode.
pub fn arrange(app: &App) {
    let s = |v: i32| gcore::sc(app.hwnd, v);
    let place = |h: HWND, row: i32, show: bool| unsafe {
        let f = edit_frame(app, row);
        let _ = MoveWindow(h, f.left + s(5), f.top + s(3), f.right - f.left - s(10), f.bottom - f.top - s(6), true);
        let _ = ShowWindow(h, if show { SW_SHOW } else { SW_HIDE });
    };
    let m = app.bar_mode;
    place(app.find_edit, 0, m == FIND || m == REPLACE);
    place(app.repl_edit, 1, m == REPLACE);
    place(app.goto_edit, 0, m == GOTO);
}

pub fn show(app: &mut App, mode: u8) {
    app.bar_mode = mode;
    app.count.clear();
    let ed = app.edit();
    if mode != GOTO {
        let s = re::sel(ed);
        if s.max > s.min && s.max - s.min <= 200 {
            let mut t = re::range_text(ed, s.min, s.max);
            if !t.contains(&13) {
                t.push(0);
                unsafe {
                    let _ = SetWindowTextW(app.find_edit, pcw(&t));
                }
            }
        }
    }
    layout(app);
    arrange(app);
    let target = if mode == GOTO { app.goto_edit } else { app.find_edit };
    unsafe {
        let _ = ShowWindow(app.bar, SW_SHOW);
        let _ = SetFocus(Some(target));
        let _ = InvalidateRect(Some(app.bar), None, false);
    }
    sm(target, re::EM_SETSEL, 0, -1);
    if mode != GOTO {
        recount(app);
    }
}

pub fn hide(app: &mut App) {
    if app.bar_mode == HIDDEN {
        return;
    }
    app.bar_mode = HIDDEN;
    unsafe {
        let _ = ShowWindow(app.bar, SW_HIDE);
        layout(app);
        let _ = SetFocus(Some(app.edit()));
    }
}

fn needle(app: &App) -> Vec<u16> {
    let mut n = re::win_text(app.find_edit);
    n.push(0);
    n
}

fn flags(app: &App) -> usize {
    (if app.match_case { FR_MATCHCASE } else { 0 }) | (if app.whole_word { FR_WHOLEWORD } else { 0 })
}

fn set_count(app: &mut App, s: String) {
    if app.count != s {
        app.count = s;
        unsafe {
            let _ = InvalidateRect(Some(app.bar), None, false);
        }
    }
}

/// Recompute "n of m" for the current selection.
pub fn recount(app: &mut App) {
    if app.bar_mode != FIND && app.bar_mode != REPLACE {
        return;
    }
    let ed = app.edit();
    let n = needle(app);
    if n.len() <= 1 {
        return set_count(app, String::new());
    }
    if re::len(ed) > COUNT_MAX_DOC {
        let found = re::find(ed, &n, 0, -1, flags(app) | FR_DOWN).is_some();
        return set_count(app, if found { String::new() } else { "No matches".into() });
    }
    let sel = re::sel(ed);
    let (mut total, mut cur, mut pos) = (0usize, 0usize, 0);
    while let Some(r) = re::find(ed, &n, pos, -1, flags(app) | FR_DOWN) {
        if r.max <= r.min {
            break;
        }
        total += 1;
        if r == sel {
            cur = total;
        }
        pos = r.max;
        if total >= COUNT_CAP {
            break;
        }
    }
    let plus = if total >= COUNT_CAP { "+" } else { "" };
    let s = match (total, cur) {
        (0, _) => "No matches".to_string(),
        (_, 0) => format!("{total}{plus} matches"),
        _ => format!("{cur} of {total}{plus}"),
    };
    set_count(app, s);
}

/// Select the next / previous match, wrapping around. `incremental` keeps the current match
/// if it still matches (used while typing).
pub fn next(app: &mut App, forward: bool, incremental: bool) {
    let ed = app.edit();
    let n = needle(app);
    if n.len() <= 1 {
        return set_count(app, String::new());
    }
    let sel = re::sel(ed);
    let fl = flags(app);
    let hit = if forward {
        let from = if incremental { sel.min } else { sel.max };
        re::find(ed, &n, from, -1, fl | FR_DOWN).or_else(|| re::find(ed, &n, 0, -1, fl | FR_DOWN))
    } else {
        re::find(ed, &n, sel.min, 0, fl).or_else(|| re::find(ed, &n, re::len(ed), 0, fl))
    };
    if let Some(r) = hit {
        re::set_sel(ed, r.min, r.max);
        sm(ed, re::EM_SCROLLCARET, 0, 0);
    }
    recount(app);
}

pub fn replace_one(app: &mut App) {
    let ed = app.edit();
    let n = needle(app);
    if n.len() <= 1 {
        return;
    }
    let sel = re::sel(ed);
    if sel.max > sel.min && re::find(ed, &n, sel.min, sel.max, flags(app) | FR_DOWN) == Some(sel) {
        re::replace_sel(ed, &re::win_text(app.repl_edit));
    }
    next(app, true, false);
}

/// Replace every match with one EM_REPLACESEL over the span first..last match => one undo step.
pub fn replace_all(app: &mut App) {
    let ed = app.edit();
    let n = needle(app);
    if n.len() <= 1 {
        return;
    }
    let mut ms: Vec<Range> = Vec::new();
    let mut pos = 0;
    while let Some(r) = re::find(ed, &n, pos, -1, flags(app) | FR_DOWN) {
        if r.max <= r.min {
            break;
        }
        ms.push(r);
        pos = r.max;
    }
    let (a, b) = match (ms.first(), ms.last()) {
        (Some(f), Some(l)) => (f.min, l.max),
        _ => return set_count(app, "No matches".into()),
    };
    let src = re::range_text(ed, a, b);
    if src.len() != (b - a) as usize {
        return set_count(app, "Replace failed".into());
    }
    let rep = re::win_text(app.repl_edit);
    let mut out: Vec<u16> = Vec::with_capacity(src.len());
    let mut p = a;
    for m in &ms {
        out.extend_from_slice(&src[(p - a) as usize..(m.min - a) as usize]);
        out.extend_from_slice(&rep);
        p = m.max;
    }
    out.extend_from_slice(&src[(p - a) as usize..]);
    re::set_sel(ed, a, b);
    re::replace_sel(ed, &out);
    set_count(app, format!("Replaced {}", ms.len()));
}

pub fn goto_line(app: &mut App) {
    let ed = app.edit();
    let t = String::from_utf16_lossy(&re::win_text(app.goto_edit));
    if let Ok(n) = t.trim().parse::<i64>() {
        let lines = sm(ed, re::EM_GETLINECOUNT, 0, 0).max(1) as i64;
        let line = n.clamp(1, lines) - 1;
        let idx = sm(ed, re::EM_LINEINDEX, line as usize, 0);
        if idx >= 0 {
            re::set_sel(ed, idx as i32, idx as i32);
            sm(ed, re::EM_SCROLLCARET, 0, 0);
        }
    }
    hide(app);
}

unsafe fn paint(app: &App, hwnd: HWND) {
    let p = gcore::Paint::begin(hwnd);
    let t = theme(app.dark);
    gcore::fill(p.dc, &p.rc, t.strip);
    let old = SelectObject(p.dc, app.font.into());
    let c = DT_SINGLELINE | DT_VCENTER | DT_CENTER;
    let r = rects(app);
    gcore::fill(p.dc, &edit_frame(app, 0), t.input);
    txt(p.dc, "\u{00D7}", &r[5], t.dim, c);
    if app.bar_mode == GOTO {
        let lr = rect(r[0].left, r[0].top, r[5].left, r[0].bottom);
        txt(p.dc, "Enter: go to line    Esc: close", &lr, t.dim, DT_SINGLELINE | DT_VCENTER);
    } else {
        for (i, label, on) in [(0, "Aa", app.match_case), (1, "W", app.whole_word)] {
            if on {
                gcore::fill(p.dc, &r[i], t.accent);
            }
            txt(p.dc, label, &r[i], if on { gcore::rgb(255, 255, 255) } else { t.fg }, c);
        }
        txt(p.dc, "\u{2191}", &r[2], t.fg, c);
        txt(p.dc, "\u{2193}", &r[3], t.fg, c);
        txt(p.dc, &app.count, &r[4], t.dim, DT_SINGLELINE | DT_VCENTER);
        if app.bar_mode == REPLACE {
            gcore::fill(p.dc, &edit_frame(app, 1), t.input);
            for (i, label) in [(6, "Replace"), (7, "Replace all")] {
                gcore::fill(p.dc, &r[i], t.input);
                txt(p.dc, label, &r[i], t.fg, c);
            }
        }
    }
    let line = rect(0, p.rc.bottom - 1, p.rc.right, p.rc.bottom);
    gcore::fill(p.dc, &line, t.line);
    SelectObject(p.dc, old);
}

fn click(app: &mut App, x: i32, y: i32) {
    let r = rects(app);
    let hit = r.iter().position(|q| gcore::pt_in(q, x, y));
    let finding = app.bar_mode == FIND || app.bar_mode == REPLACE;
    match hit {
        Some(5) => hide(app),
        Some(0) if finding => {
            app.match_case = !app.match_case;
            toggled(app);
        }
        Some(1) if finding => {
            app.whole_word = !app.whole_word;
            toggled(app);
        }
        Some(2) if finding => next(app, false, false),
        Some(3) if finding => next(app, true, false),
        Some(6) if app.bar_mode == REPLACE => replace_one(app),
        Some(7) if app.bar_mode == REPLACE => replace_all(app),
        _ => {}
    }
}

fn toggled(app: &mut App) {
    unsafe {
        let _ = InvalidateRect(Some(app.bar), None, false);
    }
    next(app, true, true);
}

pub unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let app = match GetParent(hwnd).ok().and_then(|p| gcore::state::<App>(p)) {
        Some(a) => a,
        None => return DefWindowProcW(hwnd, msg, wp, lp),
    };
    match msg {
        WM_PAINT => {
            paint(app, hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_LBUTTONDOWN => {
            click(app, gcore::lo(lp.0), gcore::hi(lp.0));
            LRESULT(0)
        }
        WM_COMMAND => {
            if (wp.0 >> 16) & 0xffff == re::EN_CHANGE && lp.0 == app.find_edit.0 as isize && app.bar_mode != HIDDEN {
                next(app, true, true);
            }
            LRESULT(0)
        }
        WM_CTLCOLOREDIT => {
            let t = theme(app.dark);
            let dc = HDC(wp.0 as *mut core::ffi::c_void);
            SetTextColor(dc, t.fg);
            SetBkColor(dc, t.input);
            LRESULT(app.input_brush.0 as isize)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
