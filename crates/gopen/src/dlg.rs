//! Gopher's "Open with" dialog: one custom-drawn window in the Windows 10 style.
use std::path::Path;

use gcore::windows::core::PWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Com::CoTaskMemFree;
use gcore::windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OPENFILENAMEW};
use gcore::windows::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::Shell::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{from_pw, from_w, pcw, rgb, w};

use crate::i18n::tr;
use crate::resolve::{self, Target};
use crate::types::*;

/// Test / theming switches (all hidden command-line options).
#[derive(Default)]
pub struct Opts {
    pub dark: Option<bool>,
    pub no_activate: bool,
    pub sel: Option<usize>,
    pub check: bool,
    /// Scroll the list by this many rows after building it.
    pub scroll: i32,
}

enum Kind {
    Exe(String),
    Handler(IAssocHandler),
    Header,
    Browse,
}

struct Item {
    name: String,
    icon: HICON,
    kind: Kind,
}

struct Pal {
    bg: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    hover: COLORREF,
    sel: COLORREF,
    line: COLORREF,
    link: COLORREF,
    btn: COLORREF,
}

struct Dlg {
    hwnd: HWND,
    file: String,
    ext: String,
    items: Vec<Item>,
    sel: Option<usize>,
    hot: Option<usize>,
    hot_ok: bool,
    scroll: i32,
    always: bool,
    pal: Pal,
    f_head: HFONT,
    f_row: HFONT,
    f_small: HFONT,
    f_icon: HFONT,
    tracking: bool,
}

const W: i32 = 420;
const PAD: i32 = 24;
const HEAD_H: i32 = 84;
const FOOT_H: i32 = 112;
const ROW: i32 = 52;
const HDR: i32 = 40;
const MAX_LIST: i32 = ROW * 6;

impl Dlg {
    fn s(&self, v: i32) -> i32 {
        gcore::sc(self.hwnd, v)
    }
    fn row_h(&self, i: usize) -> i32 {
        self.s(match self.items[i].kind {
            Kind::Header => HDR,
            _ => ROW,
        })
    }
    fn content_h(&self) -> i32 {
        (0..self.items.len()).map(|i| self.row_h(i)).sum()
    }
    fn list_rc(&self) -> RECT {
        let c = gcore::client(self.hwnd);
        RECT { left: 0, top: self.s(HEAD_H), right: c.right, bottom: c.bottom - self.s(FOOT_H) }
    }
    fn check_rc(&self) -> RECT {
        let c = gcore::client(self.hwnd);
        let top = c.bottom - self.s(FOOT_H) + self.s(14);
        RECT { left: self.s(PAD), top, right: c.right - self.s(PAD), bottom: top + self.s(28) }
    }
    fn ok_rc(&self) -> RECT {
        let c = gcore::client(self.hwnd);
        RECT { left: c.right - self.s(PAD + 120), top: c.bottom - self.s(20 + 32), right: c.right - self.s(PAD), bottom: c.bottom - self.s(20) }
    }
    /// Top of row `i` in list coordinates (before scrolling).
    fn row_top(&self, i: usize) -> i32 {
        (0..i).map(|k| self.row_h(k)).sum()
    }
    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        let l = self.list_rc();
        if !gcore::pt_in(&l, x, y) {
            return None;
        }
        let mut top = l.top - self.scroll;
        for i in 0..self.items.len() {
            let h = self.row_h(i);
            if y >= top && y < top + h {
                return (!matches!(self.items[i].kind, Kind::Header)).then_some(i);
            }
            top += h;
        }
        None
    }
    fn clamp(&mut self) {
        let l = self.list_rc();
        let max = (self.content_h() - (l.bottom - l.top)).max(0);
        self.scroll = self.scroll.clamp(0, max);
    }
    fn reveal(&mut self, i: usize) {
        let l = self.list_rc();
        let (top, h) = (self.row_top(i), self.row_h(i));
        if top < self.scroll {
            self.scroll = top;
        } else if top + h > self.scroll + (l.bottom - l.top) {
            self.scroll = top + h - (l.bottom - l.top);
        }
        self.clamp();
    }
    unsafe fn repaint(&self) {
        let _ = InvalidateRect(Some(self.hwnd), None, false);
    }
    fn can_open(&self) -> bool {
        self.sel.is_some_and(|i| matches!(self.items[i].kind, Kind::Exe(_) | Kind::Handler(_)))
    }
    unsafe fn move_sel(&mut self, d: i32) {
        let n = self.items.len() as i32;
        let mut i = self.sel.map(|i| i as i32).unwrap_or(if d > 0 { -1 } else { n });
        loop {
            i += d;
            if i < 0 || i >= n {
                return;
            }
            if !matches!(self.items[i as usize].kind, Kind::Header) {
                break;
            }
        }
        self.sel = Some(i as usize);
        self.reveal(i as usize);
        self.repaint();
    }

    unsafe fn paint(&self) {
        let p = gcore::Paint::begin(self.hwnd);
        let (dc, pal) = (p.dc, &self.pal);
        gcore::fill(dc, &p.rc, pal.bg);

        // List (drawn first; header and footer are painted over whatever scrolls under them).
        let l = self.list_rc();
        let mut top = l.top - self.scroll;
        for (i, it) in self.items.iter().enumerate() {
            let h = self.row_h(i);
            let r = RECT { left: 0, top, right: l.right, bottom: top + h };
            top += h;
            if r.bottom <= l.top || r.top >= l.bottom {
                continue;
            }
            let tx = RECT { left: self.s(PAD + 48), right: r.right - self.s(PAD), ..r };
            match &it.kind {
                Kind::Header => {
                    SelectObject(dc, self.f_small.into());
                    let hr = RECT { left: self.s(PAD), top: r.top + self.s(8), ..tx };
                    gcore::text(dc, &it.name, &hr, pal.dim, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
                }
                Kind::Browse => {
                    if self.sel == Some(i) || self.hot == Some(i) {
                        gcore::fill(dc, &r, pal.hover);
                    }
                    SelectObject(dc, self.f_row.into());
                    let br = RECT { left: self.s(PAD), ..tx };
                    gcore::text(dc, &it.name, &br, pal.link, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                }
                _ => {
                    let selected = self.sel == Some(i);
                    if selected {
                        gcore::fill(dc, &r, pal.sel);
                    } else if self.hot == Some(i) {
                        gcore::fill(dc, &r, pal.hover);
                    }
                    let sz = self.s(32);
                    if !it.icon.is_invalid() {
                        let _ = DrawIconEx(dc, self.s(PAD), r.top + (h - sz) / 2, it.icon, sz, sz, 0, None, DI_NORMAL);
                    }
                    SelectObject(dc, self.f_row.into());
                    gcore::text(dc, &it.name, &tx, pal.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
                }
            }
        }
        // Scroll thumb.
        let (ch, lh) = (self.content_h(), l.bottom - l.top);
        if ch > lh {
            let th = (lh * lh / ch).max(self.s(24));
            let ty = l.top + (lh - th) * self.scroll / (ch - lh);
            gcore::fill(dc, &RECT { left: l.right - self.s(5), top: ty, right: l.right - self.s(2), bottom: ty + th }, pal.dim);
        }

        // Header.
        gcore::fill(dc, &RECT { bottom: l.top, ..p.rc }, pal.bg);
        SelectObject(dc, self.f_head.into());
        let hr = RECT { left: self.s(PAD), top: self.s(14), right: p.rc.right - self.s(PAD), bottom: l.top - self.s(6) };
        gcore::text(dc, tr("How do you want to open this file?"), &hr, pal.text, DT_LEFT | DT_WORDBREAK);

        // Footer: checkbox + OK.
        gcore::fill(dc, &RECT { top: l.bottom, ..p.rc }, pal.bg);
        gcore::fill(dc, &RECT { top: l.bottom, bottom: l.bottom + 1, ..p.rc }, pal.line);
        if !self.ext.is_empty() {
            let c = self.check_rc();
            let bs = self.s(20);
            let b = RECT { left: c.left, top: c.top + (c.bottom - c.top - bs) / 2, right: c.left + bs, bottom: c.top + (c.bottom - c.top - bs) / 2 + bs };
            if self.always {
                gcore::fill(dc, &b, gcore::accent());
                SelectObject(dc, self.f_icon.into());
                gcore::text(dc, "\u{E73E}", &b, rgb(255, 255, 255), DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            } else {
                gcore::fill(dc, &b, pal.text);
                let t = self.s(1).max(1) + 1;
                gcore::fill(dc, &RECT { left: b.left + t, top: b.top + t, right: b.right - t, bottom: b.bottom - t }, pal.bg);
            }
            SelectObject(dc, self.f_small.into());
            let label = tr("Always use this app to open {} files").replace("{}", &format!(".{}", self.ext));
            let tr_ = RECT { left: b.right + self.s(10), ..c };
            gcore::text(dc, &label, &tr_, pal.text, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        }
        let ok = self.ok_rc();
        let on = self.can_open();
        let fill = if !on {
            pal.btn
        } else if self.hot_ok {
            gcore::blend(gcore::accent(), rgb(255, 255, 255), 30)
        } else {
            gcore::accent()
        };
        gcore::fill(dc, &ok, fill);
        SelectObject(dc, self.f_row.into());
        gcore::text(dc, "OK", &ok, if on { rgb(255, 255, 255) } else { pal.dim }, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    unsafe fn add_exe(&mut self, path: &str, name: Option<&str>, at: usize) {
        let name = name.map(String::from).unwrap_or_else(|| exe_title(path));
        let icon = load_icon(path, 0, self.s(32));
        self.items.insert(at, Item { name, icon, kind: Kind::Exe(path.to_string()) });
    }

    unsafe fn browse(&mut self) {
        let start = std::env::var("ProgramFiles").unwrap_or_default();
        let picked = match gcore::pick_files(Some(self.hwnd), false, &start, "*.exe") {
            gcore::Pick::Chosen(v) => v.into_iter().next(),
            gcore::Pick::Cancelled => None,
            gcore::Pick::Unavailable => system_pick(self.hwnd, &start),
        };
        let Some(exe) = picked.filter(|p| Path::new(p).is_file()) else { return };
        let known = self.items.iter().position(|it| matches!(&it.kind, Kind::Exe(p) if p.eq_ignore_ascii_case(&exe)));
        let i = match known {
            Some(i) => i,
            None => {
                self.add_exe(&exe, None, 0);
                0
            }
        };
        self.sel = Some(i);
        self.reveal(i);
        self.repaint();
    }

    unsafe fn accept(&mut self) {
        let Some(i) = self.sel else { return };
        let target = match &self.items[i].kind {
            Kind::Exe(p) => Target::Exe(p.clone()),
            Kind::Handler(h) => Target::Handler(resolve::handler_name(h)),
            Kind::Browse => return self.browse(),
            Kind::Header => return,
        };
        if self.always && !self.ext.is_empty() {
            resolve::set_user_choice(&self.ext, &target);
        }
        let _ = ShowWindow(self.hwnd, SW_HIDE);
        let ok = match &self.items[i].kind {
            Kind::Handler(h) => resolve::invoke(h, &self.file),
            _ => resolve::run(&target, &self.file),
        };
        if !ok {
            gcore::msg_box(None, tr("Can't open this file."), tr("Open with"), MB_OK | MB_ICONWARNING);
        }
        let _ = DestroyWindow(self.hwnd);
    }
}

/// "Paint" for C:\...\mspaint.exe: the file description, else the file name without extension.
fn exe_title(path: &str) -> String {
    let p = w(path);
    let mut fi = SHFILEINFOW::default();
    unsafe {
        SHGetFileInfoW(pcw(&p), Default::default(), Some(&mut fi), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_DISPLAYNAME);
    }
    let n = from_w(&fi.szDisplayName);
    let n = n.strip_suffix(".exe").or_else(|| n.strip_suffix(".EXE")).unwrap_or(&n).to_string();
    if n.is_empty() {
        Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
    } else {
        n
    }
}

/// Icon `index` of an exe / dll / ico, or a store app's logo (a PNG behind an "@{...}" reference).
unsafe fn load_icon(path: &str, index: i32, size: i32) -> HICON {
    let mut file = path.to_string();
    if file.starts_with('@') {
        let src = w(&file);
        let mut out = [0u16; 1024];
        if SHLoadIndirectString(pcw(&src), &mut out, None).is_ok() {
            file = from_w(&out);
        }
    }
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".png") {
        // A PNG is a valid icon image resource since Vista.
        if let Ok(bytes) = std::fs::read(&file) {
            if let Ok(h) = CreateIconFromResourceEx(&bytes, true, 0x0003_0000, size, size, LR_DEFAULTCOLOR) {
                return h;
            }
        }
        return HICON::default();
    }
    let f = w(&file);
    let mut large = HICON::default();
    if SHDefExtractIconW(pcw(&f), index, 0, Some(&mut large), None, size as u32).is_ok() && !large.is_invalid() {
        return large;
    }
    gcore::icon_for(&file, false)
}

unsafe fn take(p: gcore::windows::core::Result<PWSTR>) -> String {
    match p {
        Ok(p) => {
            let s = from_pw(p.0);
            CoTaskMemFree(Some(p.0 as *const _));
            s
        }
        Err(_) => String::new(),
    }
}

/// The Explorer dialog, only when gfiles.exe (our chooser) is not installed.
unsafe fn system_pick(owner: HWND, dir: &str) -> Option<String> {
    let mut buf = [0u16; 1024];
    let filter: Vec<u16> = "Programs\0*.exe\0\0".encode_utf16().collect();
    let d = w(dir);
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: pcw(&filter),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrInitialDir: pcw(&d),
        Flags: OFN_FILEMUSTEXIST | OFN_HIDEREADONLY,
        ..Default::default()
    };
    GetOpenFileNameW(&mut ofn).as_bool().then(|| from_w(&buf))
}

unsafe fn build(d: &mut Dlg) {
    let size = d.s(32);
    let mut seen: Vec<String> = Vec::new(); // lower-case handler names / exe paths already listed
    let file_name = |p: &str| p.rsplit('\\').next().unwrap_or(p).to_ascii_lowercase();
    let ours = |p: &str| APPS.iter().any(|a| a.exe == file_name(p)) || file_name(p) == "gopen.exe";

    // 1. Gopher apps for the type.
    let mut listed = Vec::new();
    for a in apps_for(&d.ext) {
        let exe = gcore::sibling(APPS[a].exe);
        if Path::new(&exe).is_file() {
            let at = d.items.len();
            d.add_exe(&exe, Some(APPS[a].name), at);
            listed.push(a);
        }
    }
    // 2. What Windows recommends, then 3. everything else it knows, under "More apps".
    let mut more: Vec<Item> = Vec::new();
    if !d.ext.is_empty() {
        for (pass, filter) in [ASSOC_FILTER_RECOMMENDED, ASSOC_FILTER_NONE].into_iter().enumerate() {
            for h in resolve::handlers(&d.ext, filter) {
                let id = resolve::handler_name(&h);
                let key = id.to_ascii_lowercase();
                if key.is_empty() || ours(&id) || seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                let mut name = take(h.GetUIName());
                if name.is_empty() {
                    name = exe_title(&id);
                }
                let mut ip = PWSTR::null();
                let mut idx = 0i32;
                let icon = if h.GetIconLocation(&mut ip, &mut idx).is_ok() && !ip.is_null() {
                    let s = from_pw(ip.0);
                    CoTaskMemFree(Some(ip.0 as *const _));
                    load_icon(&s, idx, size)
                } else {
                    load_icon(&id, 0, size)
                };
                let item = Item { name, icon, kind: Kind::Handler(h) };
                if pass == 0 {
                    d.items.push(item);
                } else {
                    more.push(item);
                }
            }
        }
    }
    // Gopher Notes opens anything as text: always on offer.
    if !listed.contains(&NOTE) {
        let exe = gcore::sibling(APPS[NOTE].exe);
        if Path::new(&exe).is_file() {
            let icon = load_icon(&exe, 0, size);
            more.insert(0, Item { name: APPS[NOTE].name.to_string(), icon, kind: Kind::Exe(exe) });
        }
    }
    if !more.is_empty() {
        let title = if d.items.is_empty() { "Other options" } else { "More apps" };
        d.items.push(Item { name: tr(title).to_string(), icon: HICON::default(), kind: Kind::Header });
        d.items.append(&mut more);
    }
    d.items.push(Item { name: tr("Look for another app on this PC").to_string(), icon: HICON::default(), kind: Kind::Browse });
}

unsafe extern "system" fn proc_(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(d) = gcore::state::<Dlg>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => d.paint(),
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE => {
            if !d.tracking {
                let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                d.tracking = TrackMouseEvent(&mut t).is_ok();
            }
            let (hot, ok) = (d.hit(x, y), gcore::pt_in(&d.ok_rc(), x, y));
            if hot != d.hot || ok != d.hot_ok {
                d.hot = hot;
                d.hot_ok = ok;
                d.repaint();
            }
        }
        0x02A3 => {
            // WM_MOUSELEAVE
            d.tracking = false;
            d.hot = None;
            d.hot_ok = false;
            d.repaint();
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            if let Some(i) = d.hit(x, y) {
                d.sel = Some(i);
                d.repaint();
                if matches!(d.items[i].kind, Kind::Browse) {
                    d.browse();
                } else if msg == WM_LBUTTONDBLCLK {
                    d.accept();
                }
            } else if !d.ext.is_empty() && gcore::pt_in(&d.check_rc(), x, y) {
                d.always = !d.always;
                d.repaint();
            } else if gcore::pt_in(&d.ok_rc(), x, y) && d.can_open() {
                d.accept();
            }
        }
        WM_MOUSEWHEEL => {
            d.scroll -= gcore::hi(wp.0 as isize) * d.s(ROW) / 120;
            d.clamp();
            d.repaint();
        }
        WM_KEYDOWN => match VIRTUAL_KEY(wp.0 as u16) {
            VK_ESCAPE => {
                let _ = DestroyWindow(hwnd);
            }
            VK_RETURN => d.accept(),
            VK_DOWN => d.move_sel(1),
            VK_UP => d.move_sel(-1),
            VK_NEXT => (0..5).for_each(|_| d.move_sel(1)),
            VK_PRIOR => (0..5).for_each(|_| d.move_sel(-1)),
            VK_HOME => {
                d.sel = None;
                d.move_sel(1);
            }
            VK_END => {
                d.sel = None;
                d.move_sel(-1);
            }
            VK_SPACE if !d.ext.is_empty() => {
                d.always = !d.always;
                d.repaint();
            }
            _ => {}
        },
        WM_DESTROY => {
            gcore::set_state::<Dlg>(hwnd, std::ptr::null_mut());
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

fn palette(dark: bool) -> Pal {
    let a = gcore::accent();
    if dark {
        let bg = rgb(43, 43, 43);
        Pal { bg, text: rgb(255, 255, 255), dim: rgb(160, 160, 160), hover: rgb(60, 60, 60), sel: gcore::blend(bg, a, 150), line: rgb(64, 64, 64), link: gcore::blend(a, rgb(255, 255, 255), 110), btn: rgb(64, 64, 64) }
    } else {
        let bg = rgb(255, 255, 255);
        Pal { bg, text: rgb(0, 0, 0), dim: rgb(110, 110, 110), hover: rgb(229, 229, 229), sel: gcore::blend(bg, a, 80), line: rgb(218, 218, 218), link: gcore::blend(a, rgb(0, 0, 0), 40), btn: rgb(225, 225, 225) }
    }
}

/// Show the dialog for `file` and run until it closes.
pub unsafe fn show(file: &str, o: &Opts) {
    let dark = o.dark.unwrap_or_else(gcore::is_dark);
    gcore::register_class("GopherOpenWith", proc_, CS_DBLCLKS);
    let style = WS_POPUP | WS_CAPTION | WS_SYSMENU;
    let ex = if o.no_activate { WS_EX_NOACTIVATE } else { WINDOW_EX_STYLE(0) };
    let hwnd = gcore::create_window("GopherOpenWith", tr("Open with"), style, ex, gcore::rect(0, 0, 100, 100), None);
    if hwnd.is_invalid() {
        return;
    }
    gcore::dark_titlebar(hwnd, dark);

    // Put it on the monitor under the pointer before measuring, so the DPI is the final one.
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let _ = GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi);
    let wa = mi.rcWork;
    let _ = SetWindowPos(hwnd, None, wa.left + 50, wa.top + 50, 100, 100, SWP_NOZORDER | SWP_NOACTIVATE);

    let mut d = Box::new(Dlg {
        hwnd,
        file: file.to_string(),
        ext: ext_of(file),
        items: Vec::new(),
        sel: None,
        hot: None,
        hot_ok: false,
        scroll: 0,
        always: o.check,
        pal: palette(dark),
        f_head: HFONT::default(),
        f_row: HFONT::default(),
        f_small: HFONT::default(),
        f_icon: HFONT::default(),
        tracking: false,
    });
    d.f_head = gcore::font(d.s(22), 400, gcore::UI_FACE);
    d.f_row = gcore::font(d.s(15), 400, gcore::UI_FACE);
    d.f_small = gcore::font(d.s(14), 400, gcore::UI_FACE);
    d.f_icon = gcore::font(d.s(14), 400, gcore::ICON_FACE);
    build(&mut d);

    let list_h = d.content_h().min(d.s(MAX_LIST));
    let mut r = gcore::rect(0, 0, d.s(W), d.s(HEAD_H) + list_h + d.s(FOOT_H));
    let _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, gcore::dpi(hwnd) as u32);
    let (ww, wh) = (r.right - r.left, r.bottom - r.top);
    let (px, py) = (wa.left + (wa.right - wa.left - ww) / 2, wa.top + (wa.bottom - wa.top - wh) / 2);
    let _ = SetWindowPos(hwnd, None, px, py.max(wa.top), ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);

    if let Some(i) = o.sel.filter(|&i| i < d.items.len()) {
        d.sel = Some(i);
        d.reveal(i);
    }
    d.scroll += o.scroll * d.s(ROW);
    d.clamp();
    let state = Box::into_raw(d);
    gcore::set_state(hwnd, state);
    if o.no_activate {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    } else {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
    }
    gcore::run_loop();
    drop(Box::from_raw(state));
}
