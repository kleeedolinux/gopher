//! The notification center: a panel at the right edge of the screen with the notification
//! history (grouped by application, newest first) and a block of quick-action tiles.
//! Opened by the bar's button or Win+A; closes on Esc, a click elsewhere or deactivation.
//! It has no timers of its own besides the fade.
use crate::anim::{Fade, T_FADE};
use crate::icons;
use crate::notify::{self, Notif};
use crate::ui::*;
use crate::{overflow, startmenu, taskbar, thumbs};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::WM_MOUSELEAVE;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, rect, sc, text, Paint};

// Metrics at 96 dpi.
const W: i32 = 380;
const PAD: i32 = 16;
const HEAD: i32 = 52;
const GROUP_H: i32 = 34;
const TILE_H: i32 = 64;
const TILE_GAP: i32 = 4;
const COLS: i32 = 4;

/// (glyph, label). Index 0 is the Do Not Disturb toggle; the others open something.
const TILES: [(&str, &str); 10] = [
    ("\u{E708}", "Do not disturb"),
    ("\u{E774}", "Network"),
    ("\u{E767}", "Volume"),
    ("\u{E706}", "Night light"),
    ("\u{E713}", "All settings"),
    ("\u{E8C6}", "Screenshot"),
    ("\u{E7F4}", "Project"),
    ("\u{E702}", "Bluetooth"),
    ("\u{E709}", "Airplane"),
    ("\u{E77F}", "Clipboard"),
];

#[derive(PartialEq, Clone, Copy)]
enum Hot {
    None,
    Clear,
    /// A notification (its key) and whether the mouse is on its close button.
    Item(u32, bool),
    Tile(usize),
}

enum Kind {
    /// Application header; the index of one of its notifications (icon and name).
    Group(usize),
    /// A notification: index into the store.
    Item(usize),
}

/// One line of the list. `top`/`bottom` are in list coordinates (before scrolling).
struct Row {
    top: i32,
    bottom: i32,
    kind: Kind,
}

struct Ce {
    hwnd: HWND,
    fade: Fade,
    rows: Vec<Row>,
    content_h: i32,
    scroll: i32,
    hot: Hot,
    tracking: bool,
    f_head: HFONT,
    f_text: HFONT,
    f_bold: HFONT,
    f_small: HFONT,
    f_glyph: HFONT,
    f_x: HFONT,
}

static mut CE: Option<Ce> = None;
fn st() -> Option<&'static mut Ce> {
    unsafe { (*std::ptr::addr_of_mut!(CE)).as_mut() }
}

pub fn is_open() -> bool {
    st().is_some_and(|s| unsafe { IsWindowVisible(s.hwnd).as_bool() } && !s.fade.closing())
}

pub fn hide() {
    let Some(s) = st() else { return };
    unsafe {
        if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
            s.fade.hide();
            s.hot = Hot::None;
            taskbar::refresh_bar();
            want_trim();
        }
    }
}

fn tiles_rect(s: &Ce) -> RECT {
    let c = gcore::client(s.hwnd);
    let x = |v| sc(s.hwnd, v);
    let rows = (TILES.len() as i32 + COLS - 1) / COLS;
    rect(0, c.bottom - (rows * x(TILE_H) + (rows - 1) * x(TILE_GAP) + 2 * x(8)), c.right, c.bottom)
}

fn tile_rect(s: &Ce, i: usize) -> RECT {
    let t = tiles_rect(s);
    let x = |v| sc(s.hwnd, v);
    let (col, row) = (i as i32 % COLS, i as i32 / COLS);
    let wd = (t.right - 2 * x(8) - (COLS - 1) * x(TILE_GAP)) / COLS;
    let (l, top) = (x(8) + col * (wd + x(TILE_GAP)), t.top + x(8) + row * (x(TILE_H) + x(TILE_GAP)));
    rect(l, top, l + wd, top + x(TILE_H))
}

/// The scrolling list between the header and the tiles.
fn list_rect(s: &Ce) -> RECT {
    let c = gcore::client(s.hwnd);
    rect(0, sc(s.hwnd, HEAD), c.right, tiles_rect(s).top)
}

fn clear_rect(s: &Ce) -> RECT {
    let c = gcore::client(s.hwnd);
    rect(c.right - sc(s.hwnd, 84), sc(s.hwnd, 14), c.right - sc(s.hwnd, 8), sc(s.hwnd, 42))
}

fn item_close_rect(s: &Ce, row: &RECT) -> RECT {
    rect(row.right - sc(s.hwnd, 36), row.top, row.right, row.top + sc(s.hwnd, 32))
}

/// Lay the notifications out: applications in the order of their newest notification, each
/// with its notifications newest first.
unsafe fn build(s: &mut Ce) {
    let items = notify::items();
    let x = |v| sc(s.hwnd, v);
    let dc = GetDC(Some(s.hwnd));
    let width = gcore::client(s.hwnd).right - 2 * x(PAD);
    let mut order: Vec<usize> = (0..items.len()).rev().collect(); // newest first
    order.sort_by_key(|&i| std::cmp::Reverse(items.get(i).map(|n| n.time).unwrap_or(0)));
    let same = |a: &Notif, b: &Notif| a.app == b.app && a.aumid == b.aumid;
    let mut rows = Vec::new();
    let mut y = 0;
    let mut done = vec![false; items.len()];
    for &i in &order {
        let Some(first) = items.get(i) else { continue };
        if done.get(i).copied().unwrap_or(true) {
            continue;
        }
        rows.push(Row { top: y, bottom: y + x(GROUP_H), kind: Kind::Group(i) });
        y += x(GROUP_H);
        for &k in &order {
            let Some(n) = items.get(k) else { continue };
            if done.get(k).copied().unwrap_or(true) || !same(first, n) {
                continue;
            }
            if let Some(d) = done.get_mut(k) {
                *d = true;
            }
            let h = x(8) + text_height(dc, s.f_bold, &n.title, width - x(44), 1) + text_height(dc, s.f_text, &n.body, width, 3) + x(10);
            rows.push(Row { top: y, bottom: y + h, kind: Kind::Item(k) });
            y += h;
        }
        y += x(6);
    }
    ReleaseDC(Some(s.hwnd), dc);
    s.rows = rows;
    s.content_h = y;
    let l = list_rect(s);
    s.scroll = s.scroll.clamp(0, (y - (l.bottom - l.top)).max(0));
}

/// The store changed: follow it while open.
pub unsafe fn refresh() {
    let Some(s) = st() else { return };
    if IsWindowVisible(s.hwnd).as_bool() {
        build(s);
        let _ = InvalidateRect(Some(s.hwnd), None, false);
    }
}

pub unsafe fn toggle() {
    let Some(s) = st() else { return };
    if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
        return hide();
    }
    startmenu::hide();
    thumbs::hide();
    overflow::hide();
    // Full height above the bar, at the right edge.
    let bar = taskbar::bar_hwnd();
    let mut br = RECT::default();
    let _ = GetWindowRect(bar, &mut br);
    let wd = sc(s.hwnd, W);
    let right = GetSystemMetrics(SM_CXSCREEN);
    s.scroll = 0;
    s.hot = Hot::None;
    s.fade.show(right - wd, 0, wd, br.top.max(100));
    build(s);
    let _ = InvalidateRect(Some(s.hwnd), None, false);
    // Take the foreground: the panel then closes by itself when it is deactivated.
    force_foreground(s.hwnd);
    let _ = SetFocus(Some(s.hwnd));
    notify::mark_read();
}

fn hit(s: &Ce, x: i32, y: i32) -> Hot {
    if let Some(i) = (0..TILES.len()).find(|&i| gcore::pt_in(&tile_rect(s, i), x, y)) {
        return Hot::Tile(i);
    }
    if gcore::pt_in(&clear_rect(s), x, y) && !notify::items().is_empty() {
        return Hot::Clear;
    }
    let l = list_rect(s);
    if gcore::pt_in(&l, x, y) {
        let ly = y - l.top + s.scroll;
        for r in &s.rows {
            if let (Kind::Item(k), true) = (&r.kind, ly >= r.top && ly < r.bottom) {
                let Some(n) = notify::items().get(*k) else { continue };
                let rc = rect(0, r.top - s.scroll + l.top, l.right, r.bottom - s.scroll + l.top);
                return Hot::Item(n.key, gcore::pt_in(&item_close_rect(s, &rc), x, y));
            }
        }
    }
    Hot::None
}

unsafe fn paint(s: &mut Ce) {
    let p = Paint::begin(s.hwnd);
    let dc = p.dc;
    let hw = s.hwnd;
    let x = |v| sc(hw, v);
    let items = notify::items();
    fill(dc, &p.rc, BG);
    fill(dc, &rect(0, 0, 1, p.rc.bottom), gcore::rgb(70, 70, 70));
    let accent = gcore::blend(gcore::accent(), FG, 110);

    // Header.
    let old = SelectObject(dc, s.f_head.into());
    text(dc, "Notifications", &rect(x(PAD), 0, p.rc.right, x(HEAD)), FG, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
    if !items.is_empty() {
        SelectObject(dc, s.f_small.into());
        let c = clear_rect(s);
        text(dc, "Clear all", &c, if s.hot == Hot::Clear { FG } else { accent }, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
    }

    // The list.
    let l = list_rect(s);
    let saved = SaveDC(dc);
    IntersectClipRect(dc, l.left, l.top, l.right, l.bottom);
    if items.is_empty() {
        SelectObject(dc, s.f_text.into());
        text(dc, "No new notifications", &l, FG_DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    let isz = x(16);
    for r in &s.rows {
        let rc = rect(1, r.top - s.scroll + l.top, l.right, r.bottom - s.scroll + l.top);
        if rc.bottom < l.top || rc.top > l.bottom {
            continue;
        }
        match r.kind {
            Kind::Group(i) => {
                let Some(n) = items.get(i) else { continue };
                icons::draw_or_icon(dc, n.icon.as_deref(), HICON::default(), x(PAD), rc.top + (rc.bottom - rc.top - isz) / 2, isz);
                SelectObject(dc, s.f_small.into());
                text(dc, &n.app, &rect(x(PAD) + isz + x(8), rc.top, rc.right - x(PAD), rc.bottom), FG_DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
            }
            Kind::Item(i) => {
                let Some(n) = items.get(i) else { continue };
                let hot = matches!(s.hot, Hot::Item(k, _) if k == n.key);
                fill(dc, &rc, if hot { BG_HOVER } else { gcore::rgb(43, 43, 43) });
                fill(dc, &rect(rc.left, rc.bottom - 1, rc.right, rc.bottom), BG);
                let close = item_close_rect(s, &rc);
                if hot {
                    // Close button instead of the time.
                    if matches!(s.hot, Hot::Item(_, true)) {
                        fill(dc, &close, BG_ACTIVE);
                    }
                    SelectObject(dc, s.f_x.into());
                    text(dc, "\u{E8BB}", &close, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                } else {
                    SelectObject(dc, s.f_small.into());
                    text(dc, &notify::ago(n.time), &rect(close.left - x(8), rc.top + x(8), rc.right - x(PAD), rc.top + x(28)), FG_DIM, DT_RIGHT | DT_TOP | DT_SINGLELINE);
                }
                let (left, right) = (x(PAD), rc.right - x(PAD));
                let mut y = rc.top + x(8);
                if !n.title.is_empty() {
                    let h = text_height(dc, s.f_bold, &n.title, right - left - x(44), 1);
                    SelectObject(dc, s.f_bold.into());
                    text(dc, &n.title, &rect(left, y, right - x(44), y + h), FG, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
                    y += h;
                }
                SelectObject(dc, s.f_text.into());
                text(dc, &n.body, &rect(left, y, right, rc.bottom - x(10)), gcore::rgb(204, 204, 204), DT_LEFT | DT_TOP | DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS);
            }
        }
    }
    let _ = RestoreDC(dc, saved);

    // Quick actions.
    let t = tiles_rect(s);
    fill(dc, &rect(1, t.top, t.right, t.top + 1), gcore::rgb(52, 52, 52));
    for (i, (glyph, label)) in TILES.iter().enumerate() {
        let r = tile_rect(s, i);
        let on = i == 0 && notify::dnd();
        let hot = s.hot == Hot::Tile(i);
        let bg = match (on, hot) {
            (true, false) => gcore::accent(),
            (true, true) => gcore::blend(gcore::accent(), FG, 40),
            (false, true) => BG_ACTIVE,
            (false, false) => BG_HOVER,
        };
        fill(dc, &r, bg);
        SelectObject(dc, s.f_glyph.into());
        text(dc, glyph, &rect(r.left + x(8), r.top + x(8), r.right, r.top + x(30)), FG, DT_LEFT | DT_TOP | DT_SINGLELINE);
        SelectObject(dc, s.f_small.into());
        text(dc, label, &rect(r.left + x(8), r.top, r.right - x(4), r.bottom - x(6)), FG, DT_LEFT | DT_BOTTOM | DT_SINGLELINE | DT_END_ELLIPSIS);
    }
    SelectObject(dc, old);
}

unsafe fn click_tile(i: usize) {
    if i == 0 {
        notify::set_dnd(!notify::dnd()); // repaints through center::refresh
        return;
    }
    hide();
    let open = |what: &str| {
        gcore::open(what);
    };
    match i {
        1 | 2 => {
            let kind = if i == 1 { "network" } else { "volume" };
            let (ax, ay) = taskbar::flyout_anchor(kind);
            if !flyout(kind, ax, ay) {
                open(if i == 1 { "ms-settings:network" } else { "sndvol.exe" });
            }
        }
        3 => open("ms-settings:nightlight"),
        4 => open_settings("", "ms-settings:"),
        5 => {
            if !run_sibling("gsnap.exe", "region") {
                open("ms-screenclip:");
            }
        }
        6 => open("displayswitch.exe"),
        7 => open("ms-settings:bluetooth"),
        8 => open("ms-settings:network-airplanemode"),
        9 => open_clipboard(), // the history popup of gclip.exe (nothing when it is not installed)
        _ => {}
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            paint(s);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wp.0 == T_FADE => {
            s.fade.tick();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wp.0 & 0xffff == 0 {
                hide();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                hide();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let l = list_rect(s);
            let max = (s.content_h - (l.bottom - l.top)).max(0);
            let to = (s.scroll - ((wp.0 >> 16) as i16 as i32) * sc(hwnd, 60) / 120).clamp(0, max);
            if to != s.scroll {
                s.scroll = to;
                s.hot = Hot::None;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !s.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                s.tracking = true;
            }
            let h = hit(s, x, y);
            if h != s.hot {
                s.hot = h;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            if s.hot != Hot::None {
                s.hot = Hot::None;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            match hit(s, x, y) {
                Hot::Clear => notify::clear_all(),
                Hot::Item(key, true) => notify::remove(key, true),
                Hot::Item(key, false) => {
                    hide();
                    notify::activate(key);
                    notify::remove(key, true);
                }
                Hot::Tile(i) => click_tile(i),
                Hot::None => {}
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub unsafe fn create() {
    gcore::register_class("GopherCenter", wndproc, CS_DROPSHADOW);
    let hwnd = gcore::create_window("GopherCenter", "", WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, rect(0, 0, 10, 10), None);
    let f = |px: i32, weight: i32, face: &str| gcore::font(sc(hwnd, px), weight, face);
    *std::ptr::addr_of_mut!(CE) = Some(Ce {
        hwnd,
        fade: Fade::new(hwnd).slide(96.0, 0.0), // slides in from the right
        rows: Vec::new(),
        content_h: 0,
        scroll: 0,
        hot: Hot::None,
        tracking: false,
        f_head: f(17, 600, gcore::UI_FACE),
        f_text: f(13, 400, gcore::UI_FACE),
        f_bold: f(14, 600, gcore::UI_FACE),
        f_small: f(12, 400, gcore::UI_FACE),
        f_glyph: f(16, 400, gcore::ICON_FACE),
        f_x: f(10, 400, gcore::ICON_FACE),
    });
}
