//! The window: navigation list on the left, search box + page title on top, the rows of the
//! current page (or the search results) below. Everything is drawn with GDI; nothing runs
//! while the window is idle (no timers).
use std::collections::HashMap;

use gcore::windows::core::PCWSTR;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::DataExchange::COPYDATASTRUCT;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{blend, fill, pcw, pt_in, rect, rgb, text, w};

use crate::actions::{self, After};
use crate::i18n::tr;
use crate::model::{self, Act, Kind, Row};
use crate::pages::{self, PAGES};

pub const CLASS: &str = "GopherControl";
/// WM_COPYDATA id of "show this page" sent by a second instance (UTF-16 page name).
pub const COPY_PAGE: usize = 0x4743_5031;
/// Same, without bringing the window to the front (tests).
pub const COPY_PAGE_QUIET: usize = 0x4743_5032;
/// Posted to ourselves: re-read the system state (never done inside another handler).
const WM_REFRESH: u32 = WM_APP + 2;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_DPICHANGED: u32 = 0x02E0;

#[derive(Default)]
pub struct Opts {
    pub page: usize,
    pub dark: Option<bool>,
    pub noactivate: bool,
    pub size: Option<(i32, i32)>,
    pub search: String,
    pub scroll: i32,
    /// Give the keyboard focus to the n-th focusable row (screenshots of the focus ring).
    pub focus: Option<usize>,
    /// Dry-run only: activate the n-th focusable row right after start (option / button `opt`).
    pub do_row: Option<usize>,
    pub opt: usize,
}

struct Pal {
    bg: COLORREF,
    nav: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    off: COLORREF,
    hot: COLORREF,
    press: COLORREF,
    field: COLORREF,
    border: COLORREF,
    ctl: COLORREF,
    card: COLORREF,
    accent: COLORREF,
    on_accent: COLORREF,
    warn: COLORREF,
}

fn pal(dark: bool) -> Pal {
    let a = gcore::accent();
    if dark {
        Pal {
            bg: rgb(25, 25, 25),
            nav: rgb(32, 32, 32),
            text: rgb(255, 255, 255),
            dim: rgb(166, 166, 166),
            off: rgb(96, 96, 96),
            hot: rgb(45, 45, 45),
            press: rgb(60, 60, 60),
            field: rgb(18, 18, 18),
            border: rgb(110, 110, 110),
            ctl: rgb(55, 55, 55),
            card: rgb(36, 36, 36),
            // Dark surfaces need a lighter accent to stay readable.
            accent: blend(a, rgb(255, 255, 255), 70),
            on_accent: rgb(0, 0, 0),
            warn: rgb(232, 82, 82),
        }
    } else {
        Pal {
            bg: rgb(255, 255, 255),
            nav: rgb(242, 242, 242),
            text: rgb(0, 0, 0),
            dim: rgb(96, 96, 96),
            off: rgb(170, 170, 170),
            hot: rgb(236, 236, 236),
            press: rgb(218, 218, 218),
            field: rgb(255, 255, 255),
            border: rgb(140, 140, 140),
            ctl: rgb(225, 225, 225),
            card: rgb(244, 244, 244),
            accent: a,
            on_accent: rgb(255, 255, 255),
            warn: rgb(200, 40, 40),
        }
    }
}

struct Fonts {
    title: HFONT,
    head: HFONT,
    hero: HFONT,
    row: HFONT,
    small: HFONT,
    icon: HFONT,
    icon_s: HFONT,
}

impl Fonts {
    fn new(dpi: i32) -> Fonts {
        let px = |v: i32| v * dpi / 96;
        Fonts {
            title: gcore::font(px(28), 300, gcore::UI_FACE),
            head: gcore::font(px(18), 600, gcore::UI_FACE),
            hero: gcore::font(px(20), 600, gcore::UI_FACE),
            row: gcore::font(px(15), 400, gcore::UI_FACE),
            small: gcore::font(px(12), 400, gcore::UI_FACE),
            icon: gcore::font(px(16), 400, gcore::ICON_FACE),
            icon_s: gcore::font(px(11), 400, gcore::ICON_FACE),
        }
    }
    unsafe fn free(&self) {
        for f in [self.title, self.head, self.hero, self.row, self.small, self.icon, self.icon_s] {
            let _ = DeleteObject(f.into());
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Focus {
    Search,
    Nav,
    Rows,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    None,
    Search,
    Nav(usize),
    /// Row index, button index (Entry rows) or usize::MAX for the row itself.
    Row(usize, usize),
    Scroll,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    None,
    Slider(usize),
    /// Mouse y and scroll offset when the drag started.
    Scroll(i32, i32),
}

const NOBTN: usize = usize::MAX;

struct App {
    hwnd: HWND,
    forced_dark: Option<bool>,
    dark: bool,
    pal: Pal,
    fonts: Fonts,
    dpi: i32,
    page: usize,
    query: String,
    rows: Vec<Row>,
    /// Top of each row in list coordinates, plus the bottom of the last row.
    tops: Vec<i32>,
    /// Rows of every page, built on the first search and dropped when something changes.
    all: Option<Vec<(String, Vec<Row>)>>,
    scroll: i32,
    focus: Focus,
    sel: usize,
    selbtn: usize,
    /// The keyboard was used last: show the focus rectangle.
    kbd: bool,
    hot: Hit,
    press: Hit,
    drag: Drag,
    tracking: bool,
    icons: HashMap<String, HICON>,
    app_icon: HICON,
    taskbar_created: u32,
}

impl App {
    fn s(&self, v: i32) -> i32 {
        v * self.dpi / 96
    }
    fn client(&self) -> RECT {
        gcore::client(self.hwnd)
    }
    fn compact(&self) -> bool {
        self.client().right < self.s(700)
    }
    fn nav_w(&self) -> i32 {
        self.s(if self.compact() { 48 } else { 250 })
    }
    fn nav_top(&self) -> i32 {
        self.s(if self.compact() { 8 } else { 60 })
    }
    /// Height of a navigation item: 40, squeezed when the window is too short for all pages.
    fn nav_item_h(&self) -> i32 {
        let room = (self.client().bottom - self.nav_top() - self.s(6)) / PAGES.len() as i32;
        room.clamp(self.s(24), self.s(40))
    }
    fn nav_rect(&self, i: usize) -> RECT {
        let h = self.nav_item_h();
        let y = self.nav_top() + i as i32 * h;
        rect(0, y, self.nav_w(), y + h)
    }
    /// The column the rows live in (below the search box and the title).
    fn list(&self) -> RECT {
        let c = self.client();
        let pad = self.s(if self.compact() { 12 } else { 28 });
        let left = self.nav_w() + pad;
        let right = (c.right - pad - self.s(6)).min(left + self.s(780)).max(left + self.s(120));
        rect(left, self.s(112), right, c.bottom)
    }
    fn search_rect(&self) -> RECT {
        let l = self.list();
        rect(l.left, self.s(16), l.right.min(l.left + self.s(460)), self.s(50))
    }
    fn searching(&self) -> bool {
        !self.query.trim().is_empty()
    }

    fn row_h(&self, r: &Row, first: bool) -> i32 {
        self.s(match r.kind {
            Kind::Header => {
                if first {
                    34
                } else {
                    56
                }
            }
            Kind::Hero => 100,
            Kind::Bar => 62,
            Kind::Slider => 48,
            _ if !r.desc.is_empty() => 60,
            _ => 46,
        })
    }

    fn layout(&mut self) {
        let mut y = 0;
        let mut tops = Vec::with_capacity(self.rows.len() + 1);
        let l = self.list();
        let wid = l.right - l.left - self.s(24);
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            let old = SelectObject(dc, self.fonts.small.into());
            for (i, r) in self.rows.iter().enumerate() {
                tops.push(y);
                y += if r.kind == Kind::Note {
                    // Notes wrap: as tall as their text needs at this width.
                    let mut t: Vec<u16> = r.title.encode_utf16().collect();
                    let mut rc = rect(0, 0, wid.max(40), 0);
                    let h = if t.is_empty() { 0 } else { DrawTextW(dc, &mut t, &mut rc, DT_WORDBREAK | DT_CALCRECT | DT_NOPREFIX) };
                    h + self.s(20)
                } else {
                    self.row_h(r, i == 0)
                };
            }
            SelectObject(dc, old);
            ReleaseDC(Some(self.hwnd), dc);
        }
        tops.push(y);
        self.tops = tops;
        self.clamp_scroll();
    }

    fn total(&self) -> i32 {
        self.tops.last().copied().unwrap_or(0) + self.s(24)
    }
    fn max_scroll(&self) -> i32 {
        let l = self.list();
        (self.total() - (l.bottom - l.top)).max(0)
    }
    fn clamp_scroll(&mut self) {
        self.scroll = self.scroll.clamp(0, self.max_scroll());
    }

    /// Screen rectangle of row `i` (may be outside the visible list).
    fn row_rect(&self, i: usize) -> RECT {
        let l = self.list();
        let top = self.tops.get(i).copied().unwrap_or(0);
        let bottom = self.tops.get(i + 1).copied().unwrap_or(top);
        rect(l.left, l.top + top - self.scroll, l.right, l.top + bottom - self.scroll)
    }

    fn btn_rect(&self, r: &RECT, k: usize, n: usize) -> RECT {
        let sz = self.s(34);
        let right = r.right - self.s(10) - (n - 1 - k) as i32 * (sz + self.s(4));
        let top = (r.top + r.bottom - sz) / 2;
        rect(right - sz, top, right, top + sz)
    }

    /// Slider geometry: (track left, track right).
    fn slider_track(&self, r: &RECT) -> (i32, i32) {
        let right = r.right - self.s(14) - self.s(44);
        let wid = self.s(240).min((r.right - r.left) / 2);
        (right - wid, right)
    }

    fn choice_rect(&self, r: &RECT) -> RECT {
        let wid = self.s(200).min((r.right - r.left) / 2);
        let h = self.s(32);
        let top = (r.top + r.bottom - h) / 2;
        rect(r.right - self.s(14) - wid, top, r.right - self.s(14), top + h)
    }

    fn scroll_thumb(&self) -> Option<RECT> {
        let max = self.max_scroll();
        if max <= 0 {
            return None;
        }
        let l = self.list();
        let c = self.client();
        let h = l.bottom - l.top;
        let th = (h as i64 * h as i64 / self.total().max(1) as i64).max(self.s(32) as i64) as i32;
        let y = l.top + ((h - th) as i64 * self.scroll as i64 / max as i64) as i32;
        Some(rect(c.right - self.s(9), y, c.right - self.s(3), y + th))
    }

    fn hit(&self, x: i32, y: i32) -> Hit {
        if x < self.nav_w() {
            for i in 0..PAGES.len() {
                if pt_in(&self.nav_rect(i), x, y) {
                    return Hit::Nav(i);
                }
            }
            return Hit::None;
        }
        if pt_in(&self.search_rect(), x, y) {
            return Hit::Search;
        }
        let l = self.list();
        if y < l.top {
            return Hit::None;
        }
        if x >= self.client().right - self.s(12) && self.max_scroll() > 0 {
            return Hit::Scroll;
        }
        if x < l.left || x >= l.right {
            return Hit::None;
        }
        let yy = y - l.top + self.scroll;
        // Rows are sorted by top: find the one that contains yy.
        let i = self.tops.partition_point(|&t| t <= yy);
        if i == 0 || i > self.rows.len() {
            return Hit::None;
        }
        let i = i - 1;
        let Some(row) = self.rows.get(i) else { return Hit::None };
        let r = self.row_rect(i);
        if !pt_in(&r, x, y) || !row.focusable() && row.kind != Kind::Bar {
            return Hit::None;
        }
        if row.kind == Kind::Entry {
            let n = row.btns.len();
            for k in 0..n {
                if pt_in(&self.btn_rect(&r, k, n), x, y) {
                    return if row.btns[k].2 { Hit::Row(i, k) } else { Hit::None };
                }
            }
            return Hit::None;
        }
        if row.kind == Kind::Bar && row.act == Act::None {
            return Hit::None;
        }
        Hit::Row(i, NOBTN)
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    // ---------- content ----------

    /// Rebuild the rows from the live system state (current page or search results).
    fn reload(&mut self) {
        if self.searching() {
            let all = self.all.get_or_insert_with(|| PAGES.iter().enumerate().map(|(i, p)| (tr(p.0).to_string(), pages::build(i))).collect());
            self.rows = model::search(all, &self.query);
            if self.rows.is_empty() {
                self.rows.push(Row::note("No settings found."));
            }
        } else {
            self.rows = pages::build(self.page);
        }
        self.layout();
        if self.sel >= self.rows.len() || !self.rows[self.sel].focusable() {
            self.sel = self.first_focusable().unwrap_or(0);
            self.selbtn = 0;
        }
        self.hot = Hit::None;
        self.invalidate();
    }

    fn set_page(&mut self, p: usize) {
        self.page = p.min(PAGES.len() - 1);
        self.query.clear();
        self.scroll = 0;
        self.sel = usize::MAX;
        self.reload();
    }

    fn set_query(&mut self, q: String) {
        self.query = q;
        self.scroll = 0;
        self.sel = usize::MAX;
        self.reload();
    }

    fn first_focusable(&self) -> Option<usize> {
        self.rows.iter().position(Row::focusable)
    }

    /// Next focusable row from `from` in direction `dir` (+1 / -1).
    fn step(&self, from: usize, dir: i32) -> Option<usize> {
        let mut i = from as i64 + dir as i64;
        while i >= 0 && (i as usize) < self.rows.len() {
            if self.rows[i as usize].focusable() {
                return Some(i as usize);
            }
            i += dir as i64;
        }
        None
    }

    fn ensure_visible(&mut self, i: usize) {
        let l = self.list();
        let (Some(&top), Some(&bottom)) = (self.tops.get(i), self.tops.get(i + 1)) else { return };
        // Keep the section header above the first row of a section in view too.
        let top = if i > 0 && self.rows[i - 1].kind == Kind::Header { self.tops[i - 1] } else { top };
        if top < self.scroll {
            self.scroll = top;
        } else if bottom > self.scroll + (l.bottom - l.top) {
            self.scroll = bottom - (l.bottom - l.top);
        }
        self.clamp_scroll();
    }

    fn after(&mut self, a: After) {
        match a {
            After::Nothing => {}
            After::Refresh => {
                self.all = None;
                self.reload();
            }
            After::Goto(p, anchor) => {
                self.set_page(p);
                if let Some(i) = self.rows.iter().position(|r| r.kind == Kind::Header && r.keys == anchor) {
                    self.scroll = self.tops[i];
                    self.clamp_scroll();
                    self.sel = self.step(i, 1).unwrap_or(0);
                }
                self.focus = Focus::Rows;
                self.invalidate();
            }
        }
    }

    /// Activate row `i` (its button `btn` for Entry rows).
    unsafe fn activate(&mut self, i: usize, btn: usize) {
        let Some(row) = self.rows.get(i) else { return };
        let act = match row.kind {
            Kind::Choice => {
                let r = self.choice_rect(&self.row_rect(i));
                match self.pick_option(i, r) {
                    Some(a) => a,
                    None => return,
                }
            }
            Kind::Entry => match row.btns.get(btn) {
                Some(b) if b.2 => b.1.clone(),
                _ => return,
            },
            Kind::Slider => return,
            _ => row.act.clone(),
        };
        // `perform` may run a modal loop (message box, file chooser): it gets nothing of ours.
        let after = actions::perform(Some(self.hwnd), &act);
        self.after(after);
        // A moved pin keeps the focus, so it can be moved again with the next key press.
        if let Act::PinMove(_, up) = act {
            if let Some(n) = self.step(self.sel, if up { -1 } else { 1 }).filter(|&n| self.rows[n].kind == Kind::Entry) {
                self.sel = n;
                self.ensure_visible(n);
                self.invalidate();
            }
        }
    }

    /// Show the options of a Choice row as a popup menu under its box.
    unsafe fn pick_option(&mut self, i: usize, r: RECT) -> Option<Act> {
        let options = self.rows.get(i)?.options.clone();
        let current = self.rows.get(i)?.value.clone();
        let m = CreatePopupMenu().ok()?;
        for (k, (label, act)) in options.iter().enumerate() {
            let t = w(label);
            let mut flags = MF_STRING;
            if *label == current {
                flags |= MF_CHECKED;
            }
            if *act == Act::None {
                flags |= MF_GRAYED;
            }
            let _ = AppendMenuW(m, flags, k + 1, pcw(&t));
        }
        let mut p = POINT { x: r.left, y: r.bottom };
        let _ = ClientToScreen(self.hwnd, &mut p);
        let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, p.x, p.y, None, self.hwnd, None).0 as usize;
        let _ = DestroyMenu(m);
        options.get(cmd.checked_sub(1)?).map(|o| o.1.clone()).filter(|a| *a != Act::None)
    }

    fn set_slider(&mut self, i: usize, level: i32) {
        let level = level.clamp(0, 100);
        let Some(row) = self.rows.get_mut(i) else { return };
        if row.level != level {
            row.level = level;
            actions::perform(None, &Act::Volume(level));
            self.invalidate();
        }
    }

    fn slider_from_x(&mut self, i: usize, x: i32) {
        let (x0, x1) = self.slider_track(&self.row_rect(i));
        let level = ((x - x0) as i64 * 100 / (x1 - x0).max(1) as i64) as i32;
        self.set_slider(i, level);
    }

    // ---------- painting ----------

    unsafe fn icon_of(&mut self, path: &str) -> HICON {
        if let Some(h) = self.icons.get(path) {
            return *h;
        }
        let h = if path.contains('\\') && std::path::Path::new(path).exists() { gcore::icon_for(path, true) } else { HICON::default() };
        self.icons.insert(path.to_string(), h);
        h
    }

    unsafe fn paint(&mut self) {
        let p = gcore::Paint::begin(self.hwnd);
        let dc = p.dc;
        let c = p.rc;
        fill(dc, &c, self.pal.bg);

        // rows, clipped to the list area
        let l = self.list();
        IntersectClipRect(dc, l.left - self.s(4), l.top, c.right, l.bottom);
        for i in 0..self.rows.len() {
            let r = self.row_rect(i);
            if r.bottom <= l.top || r.top >= l.bottom {
                continue;
            }
            self.paint_row(dc, i, &r);
        }
        SelectClipRgn(dc, None);
        if self.scroll > 0 {
            // Rows are scrolled under the title: a hairline shows where the list starts.
            fill(dc, &rect(l.left, l.top - 1, l.right, l.top), self.pal.press);
        }
        if let Some(t) = self.scroll_thumb() {
            let col = if self.hot == Hit::Scroll || matches!(self.drag, Drag::Scroll(..)) { self.pal.border } else { self.pal.press };
            fill(dc, &t, col);
        }

        // search box
        let sr = self.search_rect();
        let focused = self.focus == Focus::Search;
        fill(dc, &sr, if focused { self.pal.accent } else { self.pal.border });
        let inner = if focused { self.s(2) } else { 1 };
        let field = rect(sr.left + inner, sr.top + inner, sr.right - inner, sr.bottom - inner);
        fill(dc, &field, self.pal.field);
        SelectObject(dc, self.fonts.icon_s.into());
        text(dc, "\u{E721}", &rect(sr.right - self.s(34), sr.top, sr.right - self.s(8), sr.bottom), self.pal.dim, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        SelectObject(dc, self.fonts.row.into());
        let tr_ = rect(sr.left + self.s(12), sr.top, sr.right - self.s(38), sr.bottom);
        if self.query.is_empty() {
            text(dc, tr("Find a setting"), &tr_, self.pal.dim, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        } else {
            text(dc, &self.query, &tr_, self.pal.text, DT_SINGLELINE | DT_VCENTER);
        }
        if focused {
            let q: Vec<u16> = self.query.encode_utf16().collect();
            let mut sz = SIZE::default();
            if !q.is_empty() {
                let _ = GetTextExtentPoint32W(dc, &q, &mut sz);
            }
            let x = (tr_.left + sz.cx + 1).min(tr_.right);
            fill(dc, &rect(x, sr.top + self.s(8), x + 1.max(self.s(1)), sr.bottom - self.s(8)), self.pal.text);
        }

        // page title
        SelectObject(dc, self.fonts.title.into());
        let title = if self.searching() { tr("Search results") } else { tr(PAGES[self.page].0) };
        text(dc, title, &rect(l.left + self.s(12), self.s(58), c.right, l.top - self.s(6)), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);

        self.paint_nav(dc, &c);
    }

    unsafe fn paint_nav(&self, dc: HDC, c: &RECT) {
        let nw = self.nav_w();
        fill(dc, &rect(0, 0, nw, c.bottom), self.pal.nav);
        let compact = self.compact();
        if !compact {
            if !self.app_icon.is_invalid() {
                let _ = DrawIconEx(dc, self.s(16), self.s(20), self.app_icon, self.s(20), self.s(20), 0, None, DI_NORMAL);
            }
            SelectObject(dc, self.fonts.row.into());
            text(dc, tr("Control Center"), &rect(self.s(48), self.s(12), nw - self.s(8), self.s(48)), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        }
        for (i, pg) in PAGES.iter().enumerate() {
            let r = self.nav_rect(i);
            let current = i == self.page && !self.searching();
            if self.hot == Hit::Nav(i) || self.press == Hit::Nav(i) {
                fill(dc, &r, if self.press == Hit::Nav(i) { self.pal.press } else { self.pal.hot });
            }
            if current {
                fill(dc, &rect(0, r.top + self.s(8), self.s(4), r.bottom - self.s(8)), self.pal.accent);
            }
            SelectObject(dc, self.fonts.icon.into());
            let gx = if compact { 0 } else { self.s(8) };
            let col = if current { self.pal.accent } else { self.pal.text };
            text(dc, &pg.1.to_string(), &rect(gx, r.top, gx + self.s(48), r.bottom), col, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            if !compact {
                SelectObject(dc, self.fonts.row.into());
                text(dc, tr(pg.0), &rect(self.s(56), r.top, r.right - self.s(8), r.bottom), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            }
            if self.kbd && self.focus == Focus::Nav && i == self.page {
                frame(dc, &rect(r.left + self.s(2), r.top + self.s(2), r.right - self.s(2), r.bottom - self.s(2)), self.pal.text, self.s(2).max(1));
            }
        }
    }

    unsafe fn paint_row(&mut self, dc: HDC, i: usize, r: &RECT) {
        let row = self.rows[i].clone();
        let dpi = self.dpi;
        let s = move |v: i32| v * dpi / 96;
        let hot = matches!(self.hot, Hit::Row(h, _) if h == i);
        let pressed = matches!(self.press, Hit::Row(h, _) if h == i);
        let focused = self.kbd && self.focus == Focus::Rows && self.sel == i;
        let lx = r.left + s(12);

        match row.kind {
            Kind::Header => {
                SelectObject(dc, self.fonts.head.into());
                text(dc, &row.title, &rect(lx, r.top, r.right, r.bottom - s(8)), self.pal.text, DT_SINGLELINE | DT_BOTTOM | DT_END_ELLIPSIS);
                return;
            }
            Kind::Note => {
                SelectObject(dc, self.fonts.small.into());
                text(dc, &row.title, &rect(lx, r.top + s(8), r.right - s(12), r.bottom), self.pal.dim, DT_WORDBREAK);
                return;
            }
            Kind::Hero => {
                let card = rect(r.left, r.top, r.right, r.bottom - s(12));
                fill(dc, &card, self.pal.card);
                fill(dc, &rect(card.left, card.top, card.left + s(4), card.bottom), self.pal.accent);
                let isz = s(48);
                let iy = (card.top + card.bottom - isz) / 2;
                if !self.app_icon.is_invalid() {
                    let _ = DrawIconEx(dc, card.left + s(22), iy, self.app_icon, isz, isz, 0, None, DI_NORMAL);
                }
                let tx = card.left + s(22) + isz + s(18);
                SelectObject(dc, self.fonts.hero.into());
                text(dc, &row.title, &rect(tx, card.top + s(18), card.right - s(12), card.top + s(48)), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                SelectObject(dc, self.fonts.row.into());
                text(dc, &row.desc, &rect(tx, card.top + s(48), card.right - s(12), card.top + s(72)), self.pal.dim, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                return;
            }
            _ => {}
        }

        let whole = row.kind != Kind::Entry && row.kind != Kind::Slider && (row.focusable() || row.kind == Kind::Bar && row.act != Act::None);
        if whole && (hot || pressed) {
            fill(dc, r, if pressed { self.pal.press } else { self.pal.hot });
        }

        // glyph / icon column
        let gcol = rect(lx, r.top, lx + s(24), r.bottom);
        let mut drew_icon = false;
        if !row.icon.is_empty() {
            let h = self.icon_of(&row.icon);
            if !h.is_invalid() {
                let isz = s(20);
                let _ = DrawIconEx(dc, gcol.left + (s(24) - isz) / 2, (r.top + r.bottom - isz) / 2, h, isz, isz, 0, None, DI_NORMAL);
                drew_icon = true;
            }
        }
        if !drew_icon {
            let g = if row.glyph != '\0' {
                row.glyph
            } else if !row.icon.is_empty() {
                '\u{E7B8}'
            } else {
                '\0'
            };
            if g != '\0' {
                SelectObject(dc, self.fonts.icon.into());
                text(dc, &g.to_string(), &gcol, self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
            }
        }
        let tx = lx + s(40);

        // right-hand control; `tr_` = where the text column has to stop
        let cr = r.right - s(14);
        let mut text_right = cr;
        match row.kind {
            Kind::Toggle => {
                let (pw, ph) = (s(44), s(20));
                let pill = rect(cr - pw, (r.top + r.bottom - ph) / 2, cr, (r.top + r.bottom + ph) / 2);
                let kd = s(10);
                let ky = (pill.top + pill.bottom - kd) / 2;
                if row.on {
                    round(dc, &pill, ph, Some(self.pal.accent), None);
                    round(dc, &rect(pill.right - s(5) - kd, ky, pill.right - s(5), ky + kd), kd, Some(self.pal.on_accent), None);
                } else {
                    round(dc, &pill, ph, Some(if whole && hot { self.pal.hot } else { self.pal.bg }), Some((self.pal.text, s(2).max(1))));
                    round(dc, &rect(pill.left + s(5), ky, pill.left + s(5) + kd, ky + kd), kd, Some(self.pal.text), None);
                }
                text_right = pill.left - s(12);
                // The state in words, when there is room for it.
                if r.right - r.left >= s(460) {
                    SelectObject(dc, self.fonts.row.into());
                    let lab = rect(pill.left - s(100), r.top, pill.left - s(10), r.bottom);
                    text(dc, tr(if row.on { "On" } else { "Off" }), &lab, self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
                    text_right = lab.left;
                }
            }
            Kind::Button => {
                SelectObject(dc, self.fonts.row.into());
                let label: Vec<u16> = row.value.encode_utf16().collect();
                let mut sz = SIZE::default();
                if !label.is_empty() {
                    let _ = GetTextExtentPoint32W(dc, &label, &mut sz);
                }
                let bw = (sz.cx + s(32)).max(s(112)).min((r.right - r.left) / 2);
                let bh = s(32);
                let b = rect(cr - bw, (r.top + r.bottom - bh) / 2, cr, (r.top + r.bottom + bh) / 2);
                fill(dc, &b, if pressed { self.pal.off } else { self.pal.ctl });
                if hot && !pressed {
                    frame(dc, &b, self.pal.border, s(2).max(1));
                }
                text(dc, &row.value, &rect(b.left + s(6), b.top, b.right - s(6), b.bottom), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS);
                text_right = b.left - s(12);
            }
            Kind::Choice => {
                let b = self.choice_rect(r);
                fill(dc, &b, if hot { self.pal.text } else { self.pal.border });
                fill(dc, &rect(b.left + 1, b.top + 1, b.right - 1, b.bottom - 1), self.pal.field);
                SelectObject(dc, self.fonts.row.into());
                text(dc, &row.value, &rect(b.left + s(10), b.top, b.right - s(30), b.bottom), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                SelectObject(dc, self.fonts.icon_s.into());
                text(dc, "\u{E70D}", &rect(b.right - s(30), b.top, b.right - s(4), b.bottom), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                text_right = b.left - s(12);
            }
            Kind::Slider => {
                let (x0, x1) = self.slider_track(r);
                let cy = (r.top + r.bottom) / 2;
                let tx_ = x0 + ((x1 - x0) as i64 * row.level.clamp(0, 100) as i64 / 100) as i32;
                let th = s(2).max(2);
                fill(dc, &rect(x0, cy - th / 2, tx_, cy - th / 2 + th), self.pal.accent);
                fill(dc, &rect(tx_, cy - th / 2, x1, cy - th / 2 + th), self.pal.border);
                let dragging = self.drag == Drag::Slider(i);
                let tcol = if dragging { self.pal.dim } else if hot { self.pal.text } else { self.pal.accent };
                round(dc, &rect(tx_ - s(4), cy - s(12), tx_ + s(4), cy + s(12)), s(8), Some(tcol), None);
                SelectObject(dc, self.fonts.row.into());
                text(dc, &row.level.to_string(), &rect(x1 + s(6), r.top, cr, r.bottom), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
                text_right = x0 - s(16);
            }
            Kind::Info => {
                let left = tx + (cr - tx) * 2 / 5;
                let mut vr = rect(left, r.top, cr, r.bottom);
                SelectObject(dc, self.fonts.row.into());
                text(dc, &row.value, &vr, self.pal.dim, DT_SINGLELINE | DT_VCENTER | DT_RIGHT | DT_END_ELLIPSIS);
                if row.swatch >= 0 {
                    let v: Vec<u16> = row.value.encode_utf16().collect();
                    let mut sz = SIZE::default();
                    if !v.is_empty() {
                        let _ = GetTextExtentPoint32W(dc, &v, &mut sz);
                    }
                    vr.right = cr - sz.cx - s(10);
                    let q = s(18);
                    let sw = rect(vr.right - q, (r.top + r.bottom - q) / 2, vr.right, (r.top + r.bottom + q) / 2);
                    fill(dc, &sw, self.pal.border);
                    fill(dc, &rect(sw.left + 1, sw.top + 1, sw.right - 1, sw.bottom - 1), COLORREF(row.swatch as u32));
                }
                text_right = left - s(8);
            }
            Kind::Link => {
                SelectObject(dc, self.fonts.icon_s.into());
                let g = if matches!(row.act, Act::Goto(..)) { "\u{E76C}" } else { "\u{E8A7}" };
                text(dc, g, &rect(cr - s(24), r.top, cr, r.bottom), self.pal.dim, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                text_right = cr - s(30);
            }
            Kind::Entry => {
                let n = row.btns.len();
                for (k, b) in row.btns.iter().enumerate() {
                    let br = self.btn_rect(r, k, n);
                    let bhot = self.hot == Hit::Row(i, k);
                    let bpress = self.press == Hit::Row(i, k);
                    if b.2 && (bhot || bpress) {
                        fill(dc, &br, if bpress { self.pal.press } else { self.pal.hot });
                    }
                    SelectObject(dc, self.fonts.icon_s.into());
                    text(dc, &b.0.to_string(), &br, if b.2 { self.pal.text } else { self.pal.off }, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
                    if focused && self.selbtn == k {
                        frame(dc, &br, self.pal.text, s(2).max(1));
                    }
                }
                text_right = self.btn_rect(r, 0, n.max(1)).left - s(10);
            }
            Kind::Bar => {
                SelectObject(dc, self.fonts.small.into());
                text(dc, &row.value, &rect(tx, r.top + s(10), cr, r.top + s(30)), self.pal.dim, DT_SINGLELINE | DT_VCENTER | DT_RIGHT);
                let b = rect(tx, r.top + s(38), cr, r.top + s(44));
                fill(dc, &b, self.pal.ctl);
                let used = b.left + ((b.right - b.left) as i64 * row.level.clamp(0, 1000) as i64 / 1000) as i32;
                fill(dc, &rect(b.left, b.top, used, b.bottom), if row.level > 900 { self.pal.warn } else { self.pal.accent });
                SelectObject(dc, self.fonts.row.into());
                text(dc, &row.title, &rect(tx, r.top + s(8), cr - s(190), r.top + s(32)), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
                return;
            }
            _ => {}
        }

        // title + description
        let text_right = text_right.max(tx + s(40));
        SelectObject(dc, self.fonts.row.into());
        if row.desc.is_empty() {
            text(dc, &row.title, &rect(tx, r.top, text_right, r.bottom), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        } else {
            text(dc, &row.title, &rect(tx, r.top + s(9), text_right, r.top + s(31)), self.pal.text, DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
            SelectObject(dc, self.fonts.small.into());
            let fmt = if row.kind == Kind::Entry || row.kind == Kind::Button && row.desc.contains('\\') { DT_PATH_ELLIPSIS } else { DT_END_ELLIPSIS };
            text(dc, &row.desc, &rect(tx, r.top + s(31), text_right, r.top + s(51)), self.pal.dim, DT_SINGLELINE | DT_VCENTER | fmt);
        }
        if focused && row.kind != Kind::Entry {
            frame(dc, r, self.pal.text, s(2).max(1));
        }
    }

    // ---------- input ----------

    unsafe fn on_key(&mut self, vk: u16) {
        let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
        let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
        let key = VIRTUAL_KEY(vk);
        self.kbd = true;
        if (ctrl && (key == VK_F || key == VK_E)) || key == VK_F3 {
            self.focus = Focus::Search;
            self.invalidate();
            return;
        }
        if key == VK_F5 {
            self.all = None;
            self.reload();
            return;
        }
        if key == VK_TAB {
            let order = [Focus::Search, Focus::Nav, Focus::Rows];
            let at = order.iter().position(|f| *f == self.focus).unwrap_or(0);
            let mut next = order[(at + if shift { 2 } else { 1 }) % 3];
            if next == Focus::Rows {
                match self.first_focusable() {
                    None => next = if shift { Focus::Nav } else { Focus::Search },
                    Some(f) => {
                        if self.sel >= self.rows.len() {
                            self.sel = f;
                        }
                        self.ensure_visible(self.sel);
                    }
                }
            }
            self.focus = next;
            self.invalidate();
            return;
        }
        match self.focus {
            Focus::Search => match key {
                VK_DOWN | VK_RETURN => {
                    if let Some(f) = self.first_focusable() {
                        self.sel = f;
                        self.selbtn = 0;
                        self.focus = Focus::Rows;
                        self.ensure_visible(f);
                    }
                }
                VK_ESCAPE => {
                    if self.query.is_empty() {
                        self.focus = Focus::Nav;
                    } else {
                        self.set_query(String::new());
                    }
                }
                _ => {}
            },
            Focus::Nav => match key {
                VK_UP if self.page > 0 => self.set_page(self.page - 1),
                VK_DOWN if self.page + 1 < PAGES.len() => self.set_page(self.page + 1),
                VK_HOME => self.set_page(0),
                VK_END => self.set_page(PAGES.len() - 1),
                VK_RETURN | VK_RIGHT | VK_SPACE => {
                    if self.searching() {
                        self.set_page(self.page);
                    }
                    if let Some(f) = self.first_focusable() {
                        self.sel = f;
                        self.selbtn = 0;
                        self.focus = Focus::Rows;
                        self.ensure_visible(f);
                    }
                }
                _ => {}
            },
            Focus::Rows => {
                let kind = self.rows.get(self.sel).map(|r| r.kind);
                match key {
                    VK_UP => match self.step(self.sel, -1) {
                        Some(n) => {
                            self.sel = n;
                            self.selbtn = 0;
                            self.ensure_visible(n);
                        }
                        None => {
                            self.scroll = 0;
                            self.focus = Focus::Search;
                        }
                    },
                    VK_DOWN => {
                        if let Some(n) = self.step(self.sel, 1) {
                            self.sel = n;
                            self.selbtn = 0;
                            self.ensure_visible(n);
                        } else {
                            self.scroll = self.max_scroll();
                        }
                    }
                    VK_HOME => {
                        if let Some(f) = self.first_focusable() {
                            self.sel = f;
                            self.scroll = 0;
                        }
                    }
                    VK_END => {
                        if let Some(n) = self.step(self.rows.len(), -1) {
                            self.sel = n;
                            self.scroll = self.max_scroll();
                        }
                    }
                    VK_PRIOR | VK_NEXT => {
                        let l = self.list();
                        let page = (l.bottom - l.top - self.s(60)).max(self.s(60));
                        self.scroll += if key == VK_NEXT { page } else { -page };
                        self.clamp_scroll();
                    }
                    VK_LEFT | VK_RIGHT => {
                        let d = if key == VK_RIGHT { 1 } else { -1 };
                        match kind {
                            Some(Kind::Slider) => {
                                let cur = self.rows[self.sel].level;
                                self.set_slider(self.sel, cur + d * 2);
                            }
                            Some(Kind::Entry) => {
                                let n = self.rows[self.sel].btns.len() as i32;
                                self.selbtn = (self.selbtn as i32 + d).clamp(0, (n - 1).max(0)) as usize;
                            }
                            _ if d < 0 => self.focus = Focus::Nav,
                            _ => {}
                        }
                    }
                    VK_RETURN | VK_SPACE => {
                        let (i, b) = (self.sel, self.selbtn);
                        self.activate(i, b);
                    }
                    VK_ESCAPE => {
                        if self.searching() {
                            self.set_query(String::new());
                            self.focus = Focus::Search;
                        } else {
                            self.focus = Focus::Nav;
                        }
                    }
                    _ => {}
                }
            }
        }
        self.invalidate();
    }

    fn on_char(&mut self, c: u32) {
        match c {
            8 => {
                if self.focus == Focus::Search && !self.query.is_empty() {
                    let mut q = self.query.clone();
                    q.pop();
                    self.set_query(q);
                }
            }
            127 => {
                if self.focus == Focus::Search {
                    self.set_query(String::new());
                }
            }
            32 if self.focus != Focus::Search => {}
            c if c >= 32 => {
                if let Some(ch) = char::from_u32(c) {
                    // Typing anywhere starts a search, as in Windows Settings.
                    self.focus = Focus::Search;
                    if self.query.chars().count() < 64 {
                        let mut q = self.query.clone();
                        q.push(ch);
                        self.set_query(q);
                    }
                }
            }
            _ => {}
        }
    }

    unsafe fn on_mouse_move(&mut self, x: i32, y: i32) {
        match self.drag {
            Drag::Slider(i) => {
                self.slider_from_x(i, x);
                return;
            }
            Drag::Scroll(y0, s0) => {
                let l = self.list();
                let h = l.bottom - l.top;
                let th = self.scroll_thumb().map(|t| t.bottom - t.top).unwrap_or(h);
                let range = (h - th).max(1);
                self.scroll = s0 + ((y - y0) as i64 * self.max_scroll() as i64 / range as i64) as i32;
                self.clamp_scroll();
                self.invalidate();
                return;
            }
            Drag::None => {}
        }
        if !self.tracking {
            let mut t = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: self.hwnd, dwHoverTime: 0 };
            self.tracking = TrackMouseEvent(&mut t).is_ok();
        }
        let h = self.hit(x, y);
        if h != self.hot {
            self.hot = h;
            self.invalidate();
        }
    }

    unsafe fn on_down(&mut self, x: i32, y: i32) {
        self.kbd = false;
        let h = self.hit(x, y);
        match h {
            Hit::Search => self.focus = Focus::Search,
            Hit::Scroll => {
                // Clicking beside the thumb jumps there first.
                if let Some(t) = self.scroll_thumb() {
                    if !pt_in(&t, x, y) {
                        let l = self.list();
                        let hgt = (l.bottom - l.top).max(1);
                        self.scroll = ((y - l.top) as i64 * self.total() as i64 / hgt as i64) as i32 - hgt / 2;
                        self.clamp_scroll();
                    }
                }
                self.drag = Drag::Scroll(y, self.scroll);
                SetCapture(self.hwnd);
            }
            Hit::Row(i, b) => {
                self.focus = Focus::Rows;
                self.sel = i;
                self.selbtn = if b == NOBTN { 0 } else { b };
                if self.rows.get(i).is_some_and(|r| r.kind == Kind::Slider) {
                    let r = self.row_rect(i);
                    let (x0, x1) = self.slider_track(&r);
                    if x >= x0 - self.s(10) && x <= x1 + self.s(10) {
                        self.drag = Drag::Slider(i);
                        SetCapture(self.hwnd);
                        self.slider_from_x(i, x);
                    }
                } else {
                    self.press = h;
                    SetCapture(self.hwnd);
                }
            }
            Hit::Nav(_) => {
                self.press = h;
                SetCapture(self.hwnd);
            }
            Hit::None => {}
        }
        self.invalidate();
    }

    unsafe fn on_up(&mut self, x: i32, y: i32) {
        let press = std::mem::replace(&mut self.press, Hit::None);
        let dragging = self.drag != Drag::None;
        self.drag = Drag::None;
        let _ = ReleaseCapture();
        self.invalidate();
        if dragging || press == Hit::None || self.hit(x, y) != press {
            return;
        }
        match press {
            Hit::Nav(i) => {
                self.focus = Focus::Nav;
                self.set_page(i);
            }
            Hit::Row(i, b) => self.activate(i, b),
            _ => {}
        }
    }

    unsafe fn apply_theme(&mut self) {
        let dark = self.forced_dark.unwrap_or_else(gcore::is_dark);
        self.dark = dark;
        self.pal = pal(dark);
        gcore::dark_titlebar(self.hwnd, dark);
        gcore::modern_menus(dark);
    }

    fn show_page_by_name(&mut self, name: &str) {
        if let Some(p) = pages::page_by_name(name) {
            self.set_page(p);
        }
    }
}

/// Rounded rectangle (radius = `d` as ellipse diameter), optionally filled and / or outlined.
unsafe fn round(dc: HDC, r: &RECT, d: i32, fill_: Option<COLORREF>, edge: Option<(COLORREF, i32)>) {
    let brush = match fill_ {
        Some(c) => CreateSolidBrush(c),
        None => HBRUSH(GetStockObject(NULL_BRUSH).0),
    };
    let pen = match edge {
        Some((c, wid)) => CreatePen(PS_INSIDEFRAME, wid, c),
        None => CreatePen(PS_SOLID, 1, fill_.unwrap_or_default()),
    };
    let (ob, op) = (SelectObject(dc, brush.into()), SelectObject(dc, pen.into()));
    let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, d, d);
    SelectObject(dc, ob);
    SelectObject(dc, op);
    if fill_.is_some() {
        let _ = DeleteObject(brush.into());
    }
    let _ = DeleteObject(pen.into());
}

/// Rectangle outline of thickness `t`, drawn inside `r`.
unsafe fn frame(dc: HDC, r: &RECT, c: COLORREF, t: i32) {
    fill(dc, &rect(r.left, r.top, r.right, r.top + t), c);
    fill(dc, &rect(r.left, r.bottom - t, r.right, r.bottom), c);
    fill(dc, &rect(r.left, r.top, r.left + t, r.bottom), c);
    fill(dc, &rect(r.right - t, r.top, r.right, r.bottom), c);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(a) = gcore::state::<App>(hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    if msg == a.taskbar_created && msg != 0 {
        // A shell started: the shell card must show the new state.
        let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));
        return LRESULT(0);
    }
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            a.paint();
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            a.layout();
            a.invalidate();
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            if let Some(m) = (lp.0 as *mut MINMAXINFO).as_mut() {
                m.ptMinTrackSize = POINT { x: a.s(380), y: a.s(420) };
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            a.dpi = (wp.0 & 0xffff) as i32;
            a.fonts.free();
            a.fonts = Fonts::new(a.dpi);
            if let Some(r) = (lp.0 as *const RECT).as_ref() {
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            }
            a.layout();
            a.invalidate();
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            a.on_mouse_move(x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            a.tracking = false;
            if a.hot != Hit::None {
                a.hot = Hit::None;
                a.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            let _ = SetFocus(Some(hwnd));
            a.on_down(x, y);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            a.on_up(x, y);
            LRESULT(0)
        }
        WM_CAPTURECHANGED => {
            if a.drag != Drag::None || a.press != Hit::None {
                a.drag = Drag::None;
                a.press = Hit::None;
                a.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = gcore::hi(wp.0 as isize);
            a.scroll -= delta * a.s(46) * 3 / 120;
            a.clamp_scroll();
            a.hot = Hit::None;
            a.invalidate();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            a.on_key(wp.0 as u16);
            LRESULT(0)
        }
        WM_CHAR => {
            a.on_char(wp.0 as u32);
            LRESULT(0)
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            a.invalidate();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            // Coming back (for example from a Windows settings page): show the current state.
            if wp.0 & 0xffff != 0 {
                let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(0), LPARAM(0));
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_DWMCOLORIZATIONCOLORCHANGED => {
            let _ = PostMessageW(Some(hwnd), WM_REFRESH, WPARAM(1), LPARAM(0));
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_REFRESH => {
            // Collapse a burst (one broadcast per changed setting) into one rebuild.
            let mut m = MSG::default();
            let mut theme = wp.0 != 0;
            while PeekMessageW(&mut m, Some(hwnd), WM_REFRESH, WM_REFRESH, PM_REMOVE).as_bool() {
                theme |= m.wParam.0 != 0;
            }
            if theme {
                a.apply_theme();
            }
            if a.drag == Drag::None {
                a.all = None;
                a.reload();
            }
            LRESULT(0)
        }
        WM_COPYDATA => {
            if let Some(cds) = (lp.0 as *const COPYDATASTRUCT).as_ref() {
                if (cds.dwData == COPY_PAGE || cds.dwData == COPY_PAGE_QUIET) && !cds.lpData.is_null() && cds.cbData >= 2 && cds.cbData < 512 {
                    let sl = std::slice::from_raw_parts(cds.lpData as *const u16, cds.cbData as usize / 2);
                    let name = gcore::from_w(sl);
                    a.show_page_by_name(&name);
                    if cds.dwData == COPY_PAGE {
                        if IsIconic(hwnd).as_bool() {
                            let _ = ShowWindow(hwnd, SW_RESTORE);
                        }
                        let _ = SetForegroundWindow(hwnd);
                    }
                    return LRESULT(1);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Create the window and run until it is closed.
pub fn run(o: Opts) {
    unsafe {
        gcore::register_class(CLASS, wndproc, CS_DBLCLKS);
        let wa = {
            let mut r = RECT::default();
            let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut r as *mut RECT as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
            r
        };
        let hwnd = gcore::create_window(CLASS, tr("Control Center"), WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, WINDOW_EX_STYLE(0), rect(0, 0, 100, 100), None);
        if hwnd.is_invalid() {
            return;
        }
        let dpi = gcore::dpi(hwnd);
        let (cw, ch) = o.size.unwrap_or((1060, 720));
        let (ww, wh) = ((cw * dpi / 96).min(wa.right - wa.left), (ch * dpi / 96).min(wa.bottom - wa.top));
        let (wx, wy) = (wa.left + (wa.right - wa.left - ww) / 2, wa.top + (wa.bottom - wa.top - wh) / 2);
        let _ = SetWindowPos(hwnd, None, wx, wy, ww, wh, SWP_NOZORDER | SWP_NOACTIVATE);

        let tc = w("TaskbarCreated");
        let isz = 48 * dpi / 96;
        let app_icon = LoadImageW(Some(gcore::hinst()), PCWSTR(1 as *const u16), IMAGE_ICON, isz, isz, LR_DEFAULTCOLOR).map(|h| HICON(h.0)).unwrap_or_default();
        let app = Box::new(App {
            hwnd,
            forced_dark: o.dark,
            dark: false,
            pal: pal(false),
            fonts: Fonts::new(dpi),
            dpi,
            page: o.page.min(PAGES.len() - 1),
            query: o.search.clone(),
            rows: Vec::new(),
            tops: Vec::new(),
            all: None,
            scroll: 0,
            focus: if o.search.is_empty() { Focus::Nav } else { Focus::Search },
            sel: usize::MAX,
            selbtn: 0,
            kbd: false,
            hot: Hit::None,
            press: Hit::None,
            drag: Drag::None,
            tracking: false,
            icons: HashMap::new(),
            app_icon,
            taskbar_created: RegisterWindowMessageW(pcw(&tc)),
        });
        let a = Box::into_raw(app);
        gcore::set_state(hwnd, a);
        let a = &mut *a;
        a.apply_theme();
        a.reload();
        a.scroll = o.scroll * dpi / 96;
        a.clamp_scroll();
        if let Some(n) = o.focus {
            if let Some(i) = a.rows.iter().enumerate().filter(|(_, r)| r.focusable()).map(|(i, _)| i).nth(n) {
                a.sel = i;
                a.focus = Focus::Rows;
                a.kbd = true;
                a.ensure_visible(i);
            }
        }
        if let (Some(n), true) = (o.do_row, crate::fx::dry()) {
            if let Some(row) = a.rows.iter().filter(|r| r.focusable()).nth(n).cloned() {
                let act = match row.kind {
                    Kind::Choice => row.options.get(o.opt).map(|x| x.1.clone()),
                    Kind::Entry => row.btns.get(o.opt).filter(|b| b.2).map(|b| b.1.clone()),
                    Kind::Slider => Some(Act::Volume(o.opt as i32)),
                    _ => Some(row.act.clone()),
                };
                crate::fx::log(&format!("-- row {n} \"{}\" -> {act:?}", row.title));
                if let Some(act) = act {
                    let after = actions::perform(Some(hwnd), &act);
                    a.after(after);
                }
            }
            return; // a test run: nothing is shown
        }
        let _ = ShowWindow(hwnd, if o.noactivate { SW_SHOWNOACTIVATE } else { SW_SHOW });
        let _ = UpdateWindow(hwnd);
        gcore::run_loop();
    }
}
