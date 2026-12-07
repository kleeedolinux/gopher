//! Line / selection editing commands. Every command is a single EM_REPLACESEL => one undo step.
use crate::re::{self, range_text, replace_sel, set_sel};
use gcore::windows::Win32::Foundation::HWND;
use gcore::windows::Win32::System::SystemInformation::GetLocalTime;
use gcore::windows::Win32::UI::WindowsAndMessaging::{CharLowerBuffW, CharUpperBuffW};

const BLK: i32 = 4096;

/// Start of the paragraph (real line, independent of word wrap) containing `pos`.
fn para_start(h: HWND, mut pos: i32) -> i32 {
    loop {
        let a = (pos - BLK).max(0);
        let t = range_text(h, a, pos);
        if let Some(i) = t.iter().rposition(|&c| c == 13) {
            return a + i as i32 + 1;
        }
        if a == 0 {
            return 0;
        }
        pos = a;
    }
}

/// Position of the line break ending the paragraph containing `pos` (or `len`).
fn para_end(h: HWND, mut pos: i32, len: i32) -> i32 {
    loop {
        let b = (pos + BLK).min(len);
        let t = range_text(h, pos, b);
        if let Some(i) = t.iter().position(|&c| c == 13) {
            return pos + i as i32;
        }
        if b >= len {
            return len;
        }
        pos = b;
    }
}

/// (start, end, selection, doc length) of the lines touched by the selection.
fn block(h: HWND) -> (i32, i32, re::Range, i32) {
    let s = re::sel(h);
    let len = re::len(h);
    let start = para_start(h, s.min);
    let mut last = s.max;
    if s.max > s.min && range_text(h, s.max - 1, s.max).first() == Some(&13) {
        last = s.max - 1; // selection ends at the start of the next line: do not include it
    }
    (start, para_end(h, last.max(s.min), len), s, len)
}

pub fn duplicate_line(h: HWND) {
    let (s, e, sel, _) = block(h);
    let mut ins = vec![13u16];
    ins.extend(range_text(h, s, e));
    let d = ins.len() as i32;
    set_sel(h, e, e);
    replace_sel(h, &ins);
    set_sel(h, sel.min + d, sel.max + d);
}

pub fn delete_line(h: HWND) {
    let (s, e, _, len) = block(h);
    let (a, b) = if e < len {
        (s, e + 1)
    } else if s > 0 {
        (s - 1, e)
    } else {
        (s, e)
    };
    set_sel(h, a, b);
    replace_sel(h, &[]);
}

pub fn move_line(h: HWND, up: bool) {
    let (s, e, sel, len) = block(h);
    let blk = range_text(h, s, e);
    if up {
        if s == 0 {
            return;
        }
        let p = para_start(h, s - 1);
        let prev = range_text(h, p, s - 1);
        let d = prev.len() as i32 + 1;
        let mut t = blk;
        t.push(13);
        t.extend(prev);
        set_sel(h, p, e);
        replace_sel(h, &t);
        set_sel(h, sel.min - d, sel.max - d);
    } else {
        if e >= len {
            return;
        }
        let n = para_end(h, e + 1, len);
        let mut t = range_text(h, e + 1, n);
        let d = t.len() as i32 + 1;
        t.push(13);
        t.extend(blk);
        set_sel(h, s, n);
        replace_sel(h, &t);
        set_sel(h, sel.min + d, sel.max + d);
    }
    re::sm(h, re::EM_SCROLLCARET, 0, 0);
}

pub fn change_case(h: HWND, upper: bool) {
    let s = re::sel(h);
    let mut t = range_text(h, s.min, s.max);
    if t.is_empty() {
        return;
    }
    unsafe {
        if upper {
            CharUpperBuffW(&mut t);
        } else {
            CharLowerBuffW(&mut t);
        }
    }
    replace_sel(h, &t);
    set_sel(h, s.min, s.max);
}

pub fn insert_datetime(h: HWND) {
    let t = unsafe { GetLocalTime() };
    let s = format!("{:02}:{:02} {:04}-{:02}-{:02}", t.wHour, t.wMinute, t.wYear, t.wMonth, t.wDay);
    let v: Vec<u16> = s.encode_utf16().collect();
    replace_sel(h, &v);
}
