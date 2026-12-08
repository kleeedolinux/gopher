//! Windows 10 style thumbnail flyout above a task button: one card per window with its icon,
//! title, a close button and a live preview drawn by DWM (it costs this process nothing).
//! The window and its thumbnails exist only while the flyout is open.
use crate::anim::{Fade, T_FADE};
use crate::icons::{self, Img};
use crate::taskbar;
use crate::ui::*;
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Dwm::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::WM_MOUSELEAVE;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, rect, sc, text, Paint};

struct Card {
    hwnd: HWND,
    title: String,
    /// 16 px header icon.
    small: Option<Img>,
    /// 32 px icon shown instead of a preview (minimized windows).
    big: Option<Img>,
    /// DWM thumbnail handle (0 = none).
    thumb: isize,
}

struct Th {
    hwnd: HWND,
    cards: Vec<Card>,
    /// Index of the task button the flyout belongs to.
    anchor: Option<usize>,
    /// Screen x of the button's centre and y of the bar's top edge.
    cx: i32,
    bottom: i32,
    /// Too many windows for a row of previews: a plain vertical list.
    list: bool,
    hover: Option<usize>,
    hover_x: bool,
    tracking: bool,
    f_text: HFONT,
    f_glyph: HFONT,
    fade: Fade,
}

static mut TH: Option<Th> = None;
fn st() -> Option<&'static mut Th> {
    unsafe { (*std::ptr::addr_of_mut!(TH)).as_mut() }
}

const CARD_W: i32 = 212;
const HEAD_H: i32 = 32;
const PREVIEW_H: i32 = 120;
const PAD: i32 = 8;
const LIST_W: i32 = 300;

fn card_rect(s: &Th, i: usize) -> RECT {
    let x = |v| sc(s.hwnd, v);
    let i = i as i32;
    if s.list {
        rect(0, i * x(HEAD_H), x(LIST_W), (i + 1) * x(HEAD_H))
    } else {
        rect(i * x(CARD_W), 0, (i + 1) * x(CARD_W), x(HEAD_H + PREVIEW_H + PAD))
    }
}

fn close_rect(s: &Th, r: &RECT) -> RECT {
    let x = |v| sc(s.hwnd, v);
    rect(r.right - x(HEAD_H), r.top, r.right, r.top + x(HEAD_H))
}

fn preview_rect(s: &Th, r: &RECT) -> RECT {
    let x = |v| sc(s.hwnd, v);
    rect(r.left + x(PAD), r.top + x(HEAD_H), r.right - x(PAD), r.bottom - x(PAD))
}

unsafe fn drop_thumb(c: &mut Card) {
    release(&mut c.thumb);
}

// ---------- live previews (shared with the task view) ----------

/// Start a live DWM preview of `src` inside the window `dest` (0 = not available).
pub unsafe fn register(dest: HWND, src: HWND) -> isize {
    DwmRegisterThumbnail(dest, src).unwrap_or(0)
}

/// End a live preview (no-op for 0).
pub unsafe fn release(thumb: &mut isize) {
    if *thumb != 0 {
        let _ = DwmUnregisterThumbnail(*thumb);
        *thumb = 0;
    }
}

/// Pixel size of what a preview shows (16:9 when DWM cannot tell).
pub unsafe fn source_size(thumb: isize) -> (i32, i32) {
    let s = DwmQueryThumbnailSourceSize(thumb).unwrap_or(SIZE { cx: 16, cy: 9 });
    (s.cx.max(1), s.cy.max(1))
}

/// The largest rectangle with the aspect ratio of `src` (width, height) that fits into
/// `area`, centred there. Never larger than the source: a small window is not enlarged.
pub fn fit(src: (i32, i32), area: &RECT) -> RECT {
    let (aw, ah) = ((area.right - area.left).max(1), (area.bottom - area.top).max(1));
    let (sw, sh) = (src.0.max(1), src.1.max(1));
    let (mut dw, mut dh) = (aw, (aw as i64 * sh as i64 / sw as i64) as i32);
    if dh > ah {
        dh = ah;
        dw = (ah as i64 * sw as i64 / sh as i64) as i32;
    }
    let (dw, dh) = (dw.min(sw).max(1), dh.min(sh).max(1));
    let (dx, dy) = (area.left + (aw - dw) / 2, area.top + (ah - dh) / 2);
    rect(dx, dy, dx + dw, dy + dh)
}

/// Aim a live preview at `dest` (client coordinates of its host window).
pub unsafe fn aim(thumb: isize, dest: &RECT, opacity: u8, visible: bool) {
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY | DWM_TNP_SOURCECLIENTAREAONLY,
        rcDestination: *dest,
        rcSource: RECT::default(),
        opacity,
        fVisible: visible.into(),
        fSourceClientAreaOnly: false.into(),
    };
    let _ = DwmUpdateThumbnailProperties(thumb, &props);
}

/// Change only the opacity of a live preview (it is composed on top of its host window, so
/// it has to fade along with it).
pub unsafe fn set_opacity(thumb: isize, opacity: u8) {
    let props = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_OPACITY, opacity, ..Default::default() };
    let _ = DwmUpdateThumbnailProperties(thumb, &props);
}

/// Size and place the window for the current cards and aim every live preview at its card.
unsafe fn arrange(s: &mut Th) {
    let x = |v| sc(s.hwnd, v);
    let n = s.cards.len() as i32;
    let sw = GetSystemMetrics(SM_CXSCREEN);
    s.list = n * x(CARD_W) > sw;
    if s.list {
        // As many rows as fit above the bar.
        let max = (s.bottom / x(HEAD_H)).max(1) as usize;
        while s.cards.len() > max {
            if let Some(mut c) = s.cards.pop() {
                drop_thumb(&mut c);
            }
        }
    }
    let n = s.cards.len() as i32;
    let (wd, ht) = if s.list { (x(LIST_W), n * x(HEAD_H)) } else { (n * x(CARD_W), x(HEAD_H + PREVIEW_H + PAD)) };
    let left = (s.cx - wd / 2).min(sw - wd).max(0);
    s.fade.show(left, s.bottom - ht, wd, ht); // slides up and fades in when it was closed
    for i in 0..s.cards.len() {
        let area = preview_rect(s, &card_rect(s, i));
        let list = s.list;
        let dest = s.hwnd;
        let Some(c) = s.cards.get_mut(i) else { continue };
        if list || IsIconic(c.hwnd).as_bool() {
            drop_thumb(c); // no live content: the card shows the app icon instead
            continue;
        }
        if c.thumb == 0 {
            c.thumb = register(dest, c.hwnd);
        }
        if c.thumb == 0 {
            continue;
        }
        aim(c.thumb, &fit(source_size(c.thumb), &area), 255, true);
    }
    let _ = InvalidateRect(Some(s.hwnd), None, false);
}

pub fn is_open() -> bool {
    st().is_some_and(|s| !s.cards.is_empty() && !s.fade.closing())
}

/// The task button the open flyout belongs to.
pub fn anchor() -> Option<usize> {
    st().filter(|s| !s.cards.is_empty() && !s.fade.closing()).and_then(|s| s.anchor)
}

/// Is the screen point over the open flyout?
pub unsafe fn contains(p: POINT) -> bool {
    let Some(s) = st() else { return false };
    let mut r = RECT::default();
    !s.cards.is_empty() && !s.fade.closing() && GetWindowRect(s.hwnd, &mut r).is_ok() && gcore::pt_in(&r, p.x, p.y)
}

/// Open (or re-target) the flyout. `cards` = (window, its executable, title) per window;
/// `cx` = screen x of the button centre, `bottom` = top edge of the bar.
pub unsafe fn show(anchor: usize, cx: i32, bottom: i32, cards: Vec<(HWND, String, String)>) {
    let Some(s) = st() else { return };
    s.cards.iter_mut().for_each(|c| unsafe { drop_thumb(c) });
    let (small, big) = (sc(s.hwnd, 16), sc(s.hwnd, 32));
    s.cards = cards
        .into_iter()
        .map(|(hwnd, exe, title)| unsafe {
            let iconic = IsIconic(hwnd).as_bool();
            Card { hwnd, title, small: Img::for_window(hwnd, &exe, small).0, big: if iconic { Img::for_window(hwnd, &exe, big).0 } else { None }, thumb: 0 }
        })
        .collect();
    s.anchor = Some(anchor);
    s.cx = cx;
    s.bottom = bottom;
    s.hover = None;
    s.hover_x = false;
    crate::set_flyout_open(true);
    arrange(s);
    taskbar::refresh_bar();
}

/// The window is hidden (or must be, now): release the previews and the card icons.
unsafe fn finish_hide(s: &mut Th) {
    s.cards.iter_mut().for_each(|c| drop_thumb(c));
    s.cards.clear();
    s.anchor = None;
    let _ = ShowWindow(s.hwnd, SW_HIDE);
    want_trim();
}

pub fn hide() {
    let Some(s) = st() else { return };
    if s.cards.is_empty() || s.fade.closing() {
        return;
    }
    unsafe {
        crate::set_flyout_open(false);
        taskbar::leave_timer(false);
        if s.fade.hide() {
            finish_hide(s); // no animation: gone at once
        }
        taskbar::refresh_bar();
    }
}

/// A window went away: drop its card (and the flyout with the last one).
pub fn remove(h: HWND) {
    let Some(s) = st() else { return };
    let Some(i) = s.cards.iter().position(|c| c.hwnd == h) else { return };
    unsafe {
        let mut c = s.cards.remove(i);
        drop_thumb(&mut c);
        s.hover = None;
        if s.cards.is_empty() {
            crate::set_flyout_open(false);
            taskbar::leave_timer(false);
            s.fade.cancel();
            finish_hide(s);
            taskbar::refresh_bar();
        } else if !s.fade.closing() {
            arrange(s);
        }
    }
}

fn hit(s: &Th, x: i32, y: i32) -> (Option<usize>, bool) {
    for i in 0..s.cards.len() {
        let r = card_rect(s, i);
        if gcore::pt_in(&r, x, y) {
            return (Some(i), gcore::pt_in(&close_rect(s, &r), x, y));
        }
    }
    (None, false)
}

unsafe fn paint(s: &mut Th) {
    let p = Paint::begin(s.hwnd);
    let dc = p.dc;
    let hw = s.hwnd;
    let x = |v| sc(hw, v);
    fill(dc, &p.rc, gcore::rgb(43, 43, 43));
    let old = SelectObject(dc, s.f_text.into());
    for i in 0..s.cards.len() {
        let r = card_rect(s, i);
        let hot = s.hover == Some(i);
        if hot {
            fill(dc, &r, BG_HOVER);
        }
        let (close, area) = (close_rect(s, &r), preview_rect(s, &r));
        let hover_x = s.hover_x;
        let (list, f_text, f_glyph) = (s.list, s.f_text, s.f_glyph);
        let Some(c) = s.cards.get(i) else { continue };
        let isz = x(16);
        icons::draw_or_icon(dc, c.small.as_ref(), HICON::default(), r.left + x(PAD), r.top + (x(HEAD_H) - isz) / 2, isz);
        let right = if hot { close.left } else { r.right - x(PAD) };
        text(dc, &c.title, &rect(r.left + x(PAD) + isz + x(8), r.top, right, r.top + x(HEAD_H)), FG, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        if hot {
            // Close button: appears on hover, red while the mouse is on it.
            if hover_x {
                fill(dc, &close, gcore::rgb(232, 17, 35));
            }
            SelectObject(dc, f_glyph.into());
            text(dc, "\u{E8BB}", &close, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(dc, f_text.into());
        }
        if !list && c.thumb == 0 {
            // Minimized (or no preview available): the app icon, centred.
            let bsz = x(32);
            icons::draw_or_icon(dc, c.big.as_ref().or(c.small.as_ref()), HICON::default(), (area.left + area.right - bsz) / 2, (area.top + area.bottom - bsz) / 2, bsz);
        }
    }
    SelectObject(dc, old);
}

unsafe fn close_card(s: &mut Th, i: usize) {
    if let Some(h) = s.cards.get(i).map(|c| c.hwnd) {
        taskbar::close_window(h);
        remove(h);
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
            let (alpha, hidden) = s.fade.tick();
            if hidden {
                finish_hide(s);
            } else {
                // The live previews are composed by DWM on top of the window: fade them along.
                for c in s.cards.iter().filter(|c| c.thumb != 0) {
                    set_opacity(c.thumb, alpha);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            if !s.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                s.tracking = true;
                taskbar::leave_timer(false); // the mouse made it from the button to the flyout
            }
            let (h, on_x) = hit(s, x, y);
            if h != s.hover || on_x != s.hover_x {
                s.hover = h;
                s.hover_x = on_x;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            s.hover = None;
            s.hover_x = false;
            let _ = InvalidateRect(Some(hwnd), None, false);
            taskbar::leave_timer(true);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            match hit(s, x, y) {
                (Some(i), true) => close_card(s, i),
                (Some(i), false) => {
                    if let Some(h) = s.cards.get(i).map(|c| c.hwnd) {
                        hide();
                        taskbar::show_window(h);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            if let (Some(i), _) = hit(s, x, y) {
                close_card(s, i);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub unsafe fn create() {
    gcore::register_class("GopherThumbs", wndproc, CS_DROPSHADOW);
    let hwnd = gcore::create_window("GopherThumbs", "", WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED, rect(0, 0, 10, 10), None);
    *std::ptr::addr_of_mut!(TH) = Some(Th {
        hwnd,
        cards: Vec::new(),
        anchor: None,
        cx: 0,
        bottom: 0,
        list: false,
        hover: None,
        hover_x: false,
        tracking: false,
        f_text: gcore::font(sc(hwnd, 12), 400, gcore::UI_FACE),
        f_glyph: gcore::font(sc(hwnd, 10), 400, gcore::ICON_FACE),
        fade: Fade::new(hwnd),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_aspect_and_never_enlarges() {
        let area = rect(10, 20, 210, 120); // 200 x 100
        // Wide source: limited by the width, centred vertically.
        assert_eq!(fit((1600, 400), &area), rect(10, 45, 210, 95));
        // Tall source: limited by the height, centred horizontally.
        assert_eq!(fit((500, 1000), &area), rect(85, 20, 135, 120));
        // Smaller than the area: shown 1:1 in the middle.
        assert_eq!(fit((40, 20), &area), rect(90, 60, 130, 80));
        // Degenerate input never yields an empty or inverted rectangle.
        let r = fit((0, 0), &rect(0, 0, 0, 0));
        assert!(r.right > r.left && r.bottom > r.top);
    }
}
