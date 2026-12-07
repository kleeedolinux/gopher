//! Thin wrappers around the system RichEdit control (Msftedit.dll, RICHEDIT50W).
//! Structures are declared locally: richedit.h packs them to 4 bytes, also on x64.
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_USER_: u32 = 0x400;
pub const EM_SETSEL: u32 = 0xB1;
pub const EM_SCROLLCARET: u32 = 0xB7;
pub const EM_GETMODIFY: u32 = 0xB8;
pub const EM_SETMODIFY: u32 = 0xB9;
pub const EM_GETLINECOUNT: u32 = 0xBA;
pub const EM_LINEINDEX: u32 = 0xBB;
pub const EM_REPLACESEL: u32 = 0xC2;
pub const EM_UNDO: u32 = 0xC7;
pub const EM_EMPTYUNDOBUFFER: u32 = 0xCD;
pub const EM_SETMARGINS: u32 = 0xD3;
pub const EM_SETCUEBANNER: u32 = 0x1501;
pub const EM_EXGETSEL: u32 = WM_USER_ + 52;
pub const EM_EXLIMITTEXT: u32 = WM_USER_ + 53;
pub const EM_EXLINEFROMCHAR: u32 = WM_USER_ + 54;
pub const EM_EXSETSEL: u32 = WM_USER_ + 55;
pub const EM_SETBKGNDCOLOR: u32 = WM_USER_ + 67;
pub const EM_SETCHARFORMAT: u32 = WM_USER_ + 68;
pub const EM_SETEVENTMASK: u32 = WM_USER_ + 69;
pub const EM_SETTARGETDEVICE: u32 = WM_USER_ + 72;
pub const EM_STREAMIN: u32 = WM_USER_ + 73;
pub const EM_STREAMOUT: u32 = WM_USER_ + 74;
pub const EM_GETTEXTRANGE: u32 = WM_USER_ + 75;
pub const EM_REDO: u32 = WM_USER_ + 84;
pub const EM_SETTEXTMODE: u32 = WM_USER_ + 89;
pub const EM_GETTEXTLENGTHEX: u32 = WM_USER_ + 95;
pub const EM_SETLANGOPTIONS: u32 = WM_USER_ + 120;
pub const EM_GETLANGOPTIONS: u32 = WM_USER_ + 121;
pub const EM_FINDTEXTEXW: u32 = WM_USER_ + 124;
pub const EM_SETZOOM: u32 = WM_USER_ + 225;

pub const ENM_CHANGE: isize = 1;
pub const ENM_SELCHANGE: isize = 0x80000;
pub const EN_CHANGE: usize = 0x300;
pub const EN_SELCHANGE: u32 = 0x702;
pub const FR_DOWN: usize = 1;
pub const FR_WHOLEWORD: usize = 2;
pub const FR_MATCHCASE: usize = 4;
pub const SF_TEXT_UNICODE: usize = 0x11;

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Range {
    pub min: i32,
    pub max: i32,
}

#[repr(C, packed(4))]
struct FindEx {
    chrg: Range,
    text: *const u16,
    found: Range,
}

#[repr(C, packed(4))]
struct TextRange {
    chrg: Range,
    buf: *mut u16,
}

#[repr(C, packed(4))]
struct CharFormat {
    size: u32,
    mask: u32,
    effects: u32,
    height: i32,
    offset: i32,
    color: u32,
    charset: u8,
    pitch: u8,
    face: [u16; 32],
}

pub type StreamCb = unsafe extern "system" fn(usize, *mut u8, i32, *mut i32) -> u32;

#[repr(C, packed(4))]
pub struct EditStream {
    pub cookie: usize,
    pub err: u32,
    pub cb: StreamCb,
}

pub fn sm(h: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe { SendMessageW(h, msg, Some(WPARAM(wp)), Some(LPARAM(lp))).0 }
}

pub fn sel(h: HWND) -> Range {
    let mut r = Range::default();
    sm(h, EM_EXGETSEL, 0, &mut r as *mut Range as isize);
    r
}

pub fn set_sel(h: HWND, a: i32, b: i32) {
    let r = Range { min: a, max: b };
    sm(h, EM_EXSETSEL, 0, &r as *const Range as isize);
}

/// Document length in UTF-16 units (a line break counts as one).
pub fn len(h: HWND) -> i32 {
    let g = [0u32, 1200];
    sm(h, EM_GETTEXTLENGTHEX, g.as_ptr() as usize, 0) as i32
}

/// Text of [a, b); line breaks are single '\r'.
pub fn range_text(h: HWND, a: i32, b: i32) -> Vec<u16> {
    if b <= a {
        return Vec::new();
    }
    let mut buf = vec![0u16; (b - a) as usize + 2];
    let tr = TextRange { chrg: Range { min: a, max: b }, buf: buf.as_mut_ptr() };
    let n = sm(h, EM_GETTEXTRANGE, 0, &tr as *const TextRange as isize).max(0) as usize;
    buf.truncate(n.min((b - a) as usize));
    buf
}

/// Replace the selection (undoable). `t` has no terminator.
pub fn replace_sel(h: HWND, t: &[u16]) {
    let mut v = Vec::with_capacity(t.len() + 1);
    v.extend_from_slice(t);
    v.push(0);
    sm(h, EM_REPLACESEL, 1, v.as_ptr() as isize);
}

/// `needle` must be NUL-terminated. Backward search: omit FR_DOWN and pass a > b.
pub fn find(h: HWND, needle: &[u16], a: i32, b: i32, flags: usize) -> Option<Range> {
    let mut f = FindEx { chrg: Range { min: a, max: b }, text: needle.as_ptr(), found: Range::default() };
    let r = sm(h, EM_FINDTEXTEXW, flags, &mut f as *mut FindEx as isize);
    if r < 0 {
        None
    } else {
        Some(f.found)
    }
}

/// Window text without terminator.
pub fn win_text(h: HWND) -> Vec<u16> {
    unsafe {
        let n = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; n + 1];
        let got = GetWindowTextW(h, &mut buf).max(0) as usize;
        buf.truncate(got.min(n));
        buf
    }
}

pub fn set_zoom(h: HWND, pct: i32) {
    sm(h, EM_SETZOOM, pct as usize, 100);
}

pub fn set_wrap(h: HWND, wrap: bool) {
    sm(h, EM_SETTARGETDEVICE, 0, if wrap { 0 } else { 1 });
}

/// Colors + Consolas 11pt for the whole (plain-text) document. Keeps the modified flag.
pub fn style(h: HWND, bg: COLORREF, fg: COLORREF) {
    let m = sm(h, EM_GETMODIFY, 0, 0);
    sm(h, EM_SETBKGNDCOLOR, 0, bg.0 as isize);
    let mut cf = CharFormat {
        size: std::mem::size_of::<CharFormat>() as u32,
        mask: 0x4000_0000 | 0x2000_0000 | 0x8000_0000, // CFM_COLOR | CFM_FACE | CFM_SIZE
        effects: 0,
        height: 220, // twips = 11pt
        offset: 0,
        color: fg.0,
        charset: 1,
        pitch: 0x31,
        face: [0; 32],
    };
    for (i, c) in "Consolas".encode_utf16().enumerate() {
        cf.face[i] = c;
    }
    let p = &cf as *const CharFormat as isize;
    sm(h, EM_SETCHARFORMAT, 0, p); // SCF_DEFAULT
    sm(h, EM_SETCHARFORMAT, 4, p); // SCF_ALL
    sm(h, EM_SETMODIFY, m as usize, 0);
}

/// Create one hidden plain-text editor child.
pub fn create(parent: HWND) -> HWND {
    // WS_CHILD | WS_VSCROLL | WS_HSCROLL | ES_MULTILINE | AUTOVSCROLL | AUTOHSCROLL | NOHIDESEL | WANTRETURN
    let style = WINDOW_STYLE(WS_CHILD.0 | WS_VSCROLL.0 | WS_HSCROLL.0 | 0x4 | 0x40 | 0x80 | 0x100 | 0x1000);
    let h = gcore::create_window("RICHEDIT50W", "", style, WINDOW_EX_STYLE(0), gcore::rect(0, 0, 10, 10), Some(parent));
    if h.0.is_null() {
        return h;
    }
    sm(h, EM_SETTEXTMODE, 1 | 8 | 32, 0); // TM_PLAINTEXT | TM_MULTILEVELUNDO | TM_MULTICODEPAGE
    sm(h, EM_EXLIMITTEXT, 0, 0x7FFF_FFF0);
    let lo = sm(h, EM_GETLANGOPTIONS, 0, 0);
    sm(h, EM_SETLANGOPTIONS, 0, lo & !3); // no auto keyboard / auto font switching
    let m = gcore::sc(parent, 6) as isize;
    sm(h, EM_SETMARGINS, 3, m | (m << 16));
    sm(h, EM_SETEVENTMASK, 0, ENM_CHANGE | ENM_SELCHANGE);
    h
}
