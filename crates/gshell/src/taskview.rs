//! Task view (Win+Tab): a dark overlay above the bar that shows every open window as a live
//! preview drawn by DWM, laid out as a justified grid (rows of equal height, each preview as
//! wide as its window's aspect ratio asks for), with the icon and title under each.
//! Arrow keys / Tab move, Enter or a click switches, Esc cancels, typing filters by title,
//! the X that appears under the hovered preview (or a middle click) closes that window.
//! The window list, the previews and the icons exist only while the view is open.
use crate::anim::{Fade, T_FADE};
use crate::icons::{self, Img};
use crate::ui::*;
use crate::{center, overflow, startmenu, taskbar, thumbs};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::UI::Controls::WM_MOUSELEAVE;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::*;
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, rect, sc, text, Paint};

struct Card {
    hwnd: HWND,
    title: String,
    /// Lowercase title, for the filter.
    ltitle: String,
    /// 16 px icon next to the title.
    small: Option<Img>,
    /// 32 px icon shown instead of a preview (minimized windows).
    big: Option<Img>,
    /// DWM thumbnail handle (0 = none).
    thumb: isize,
    /// Pixel size of the window (what the preview shows): gives the cell its aspect ratio.
    src: (i32, i32),
}

struct Tv {
    hwnd: HWND,
    cards: Vec<Card>,
    /// Indices into `cards` of the windows that match the filter, in view order.
    shown: Vec<usize>,
    /// Preview slot of every shown card (parallel to `shown`), in client coordinates.
    cells: Vec<RECT>,
    /// Selected and hovered card, as indices into `shown`.
    sel: usize,
    hover: Option<usize>,
    hover_x: bool,
    query: String,
    tracking: bool,
    f_text: HFONT,
    f_query: HFONT,
    f_glyph: HFONT,
    fade: Fade,
}

static mut TV: Option<Tv> = None;
fn st() -> Option<&'static mut Tv> {
    unsafe { (*std::ptr::addr_of_mut!(TV)).as_mut() }
}

/// One-shot: `gshell --taskview` closes the view again by itself.
const T_AUTO: usize = 1;
const AUTO_MS: u32 = 4000;

// Metrics at 96 dpi.
const MARGIN: i32 = 48;
const HEADER: i32 = 72;
const GAP: i32 = 28;
const LABEL: i32 = 30;
const PAD: i32 = 6;
const MAX_H: i32 = 360;

// ---------- layout (pure) ----------

/// How many cards each of `rows` rows gets: cards stay in order and every row takes about
/// its share of the total width. `rows` must be in 1..=aspects.len().
fn split_rows(aspects: &[f32], rows: usize) -> Vec<usize> {
    let n = aspects.len();
    let mut out = Vec::with_capacity(rows);
    let mut i = 0;
    for r in 0..rows {
        let left = rows - r;
        if left == 1 {
            out.push(n - i);
            break;
        }
        let rest: f32 = aspects.iter().skip(i).sum();
        let target = rest / left as f32;
        let most = (n - i).saturating_sub(left - 1).max(1); // one card at least for each later row
        let (mut take, mut acc) = (0usize, 0f32);
        for a in aspects.iter().skip(i).take(most) {
            // Stop when this card would overshoot the row's share by more than half of itself.
            if take > 0 && acc + a / 2.0 > target {
                break;
            }
            acc += a;
            take += 1;
        }
        out.push(take);
        i += take;
    }
    out
}

/// Common row height (unclamped) that makes the widest row of this split exactly fill `width`.
fn row_height(aspects: &[f32], split: &[usize], width: i32, gap: i32) -> f32 {
    let mut h = f32::MAX;
    let mut i = 0;
    for &k in split {
        let sum: f32 = aspects.iter().skip(i).take(k).sum();
        let free = (width - gap * (k as i32 - 1).max(0)).max(1) as f32;
        h = h.min(free / sum.max(0.01));
        i += k;
    }
    h
}

/// Justified grid: the preview slot of every card, in order, inside `area`.
/// `aspects` = width / height of each window. All slots have the same height (at most
/// `max_h`), each is as wide as its aspect ratio asks for, rows are centred, `gap` separates
/// neighbours and every row leaves `label` pixels under its slots for the icon and title.
/// The number of rows is the one that gives the largest previews.
pub fn layout(aspects: &[f32], area: &RECT, gap: i32, label: i32, max_h: i32) -> Vec<RECT> {
    let n = aspects.len();
    if n == 0 {
        return Vec::new();
    }
    // Extreme shapes (a thin toolbar window) would starve their neighbours.
    let aspects: Vec<f32> = aspects.iter().map(|a| if a.is_finite() { a.clamp(0.4, 3.0) } else { 1.6 }).collect();
    let (wd, ht) = ((area.right - area.left).max(1), (area.bottom - area.top).max(1));
    let mut best: (f32, Vec<usize>) = (0.0, vec![n]);
    for rows in 1..=n {
        let split = split_rows(&aspects, rows);
        let fit_h = (ht - rows as i32 * label - (rows as i32 - 1) * gap) as f32 / rows as f32;
        let h = row_height(&aspects, &split, wd, gap).min(fit_h).min(max_h as f32);
        if h > best.0 {
            best = (h, split);
        }
        if fit_h <= best.0 {
            break; // more rows can only be lower than what we have
        }
    }
    let (h, split) = best;
    let h = (h.floor() as i32).max(1);
    let rows = split.len() as i32;
    let block = rows * (h + label) + (rows - 1) * gap;
    let mut y = area.top + ((ht - block) / 2).max(0);
    let mut out = Vec::with_capacity(n);
    let mut i = 0;
    for &k in &split {
        let widths: Vec<i32> = aspects.iter().skip(i).take(k).map(|a| ((a * h as f32).floor() as i32).max(1)).collect();
        let total: i32 = widths.iter().sum::<i32>() + gap * (k as i32 - 1).max(0);
        let mut x = area.left + ((wd - total) / 2).max(0);
        for w in widths {
            out.push(rect(x, y, x + w, y + h));
            x += w + gap;
        }
        y += h + label + gap;
        i += k;
    }
    out
}

/// The card to go to from `from` when moving one row up (`dir` < 0) or down: the one in the
/// neighbouring row whose centre is horizontally closest. None at the first / last row.
pub fn row_neighbour(cells: &[RECT], from: usize, dir: i32) -> Option<usize> {
    let cur = cells.get(from)?;
    let cx = (cur.left + cur.right) / 2;
    // The neighbouring row is the closest different `top` in that direction.
    let row = cells.iter().map(|c| c.top).filter(|t| if dir < 0 { *t < cur.top } else { *t > cur.top }).min_by_key(|t| (t - cur.top).abs())?;
    cells.iter().enumerate().filter(|(_, c)| c.top == row).min_by_key(|(_, c)| ((c.left + c.right) / 2 - cx).abs()).map(|(i, _)| i)
}

/// Indices of the titles (lowercase) that contain the query (any case), in order.
pub fn filter(titles: &[&str], query: &str) -> Vec<usize> {
    let q = query.to_lowercase();
    titles.iter().enumerate().filter(|(_, t)| q.is_empty() || t.contains(&q)).map(|(i, _)| i).collect()
}

// ---------- geometry ----------

/// The whole card of shown item `k`: its slot and label, plus a margin for the highlight.
fn frame_rect(s: &Tv, k: usize) -> Option<RECT> {
    let c = s.cells.get(k)?;
    let (p, l) = (sc(s.hwnd, PAD), sc(s.hwnd, LABEL));
    Some(rect(c.left - p, c.top - p, c.right + p, c.bottom + l + p))
}

fn label_rect(s: &Tv, k: usize) -> Option<RECT> {
    let c = s.cells.get(k)?;
    Some(rect(c.left, c.bottom, c.right, c.bottom + sc(s.hwnd, LABEL)))
}

fn close_rect(s: &Tv, k: usize) -> Option<RECT> {
    let l = label_rect(s, k)?;
    Some(rect((l.right - sc(s.hwnd, LABEL)).max(l.left), l.top, l.right, l.bottom))
}

fn hit(s: &Tv, x: i32, y: i32) -> (Option<usize>, bool) {
    for k in 0..s.shown.len() {
        if frame_rect(s, k).is_some_and(|r| gcore::pt_in(&r, x, y)) {
            return (Some(k), close_rect(s, k).is_some_and(|r| gcore::pt_in(&r, x, y)));
        }
    }
    (None, false)
}

/// Apply the filter, lay the matching cards out and aim every live preview at its slot.
unsafe fn arrange(s: &mut Tv) {
    let x = |v| sc(s.hwnd, v);
    let titles: Vec<&str> = s.cards.iter().map(|c| c.ltitle.as_str()).collect();
    s.shown = filter(&titles, &s.query);
    let rc = gcore::client(s.hwnd);
    let area = rect(x(MARGIN), x(HEADER), rc.right - x(MARGIN), rc.bottom - x(MARGIN));
    let aspects: Vec<f32> = s.shown.iter().filter_map(|&i| s.cards.get(i)).map(|c| c.src.0 as f32 / c.src.1.max(1) as f32).collect();
    s.cells = layout(&aspects, &area, x(GAP), x(LABEL), x(MAX_H));
    s.sel = s.sel.min(s.shown.len().saturating_sub(1));
    s.hover = None;
    s.hover_x = false;
    for (i, c) in s.cards.iter().enumerate() {
        if c.thumb == 0 {
            continue;
        }
        match s.shown.iter().position(|&k| k == i).and_then(|k| s.cells.get(k)) {
            Some(slot) => thumbs::aim(c.thumb, &thumbs::fit(c.src, slot), 255, true),
            None => thumbs::aim(c.thumb, &RECT::default(), 255, false), // filtered out
        }
    }
    let _ = InvalidateRect(Some(s.hwnd), None, false);
}

/// Size of a window as it looks when it is not minimized.
unsafe fn window_size(h: HWND) -> (i32, i32) {
    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let mut r = RECT::default();
    if IsIconic(h).as_bool() && GetWindowPlacement(h, &mut wp).is_ok() {
        r = wp.rcNormalPosition;
    } else {
        let _ = GetWindowRect(h, &mut r);
    }
    let (w, ht) = (r.right - r.left, r.bottom - r.top);
    if w > 0 && ht > 0 {
        (w, ht)
    } else {
        (16, 10)
    }
}

// ---------- open / close ----------

pub fn is_open() -> bool {
    st().is_some_and(|s| unsafe { IsWindowVisible(s.hwnd).as_bool() } && !s.fade.closing())
}

/// The window is hidden (or must be, now): release the previews and the icons.
unsafe fn finish_hide(s: &mut Tv) {
    s.cards.iter_mut().for_each(|c| thumbs::release(&mut c.thumb));
    s.cards.clear();
    s.shown.clear();
    s.cells.clear();
    s.query.clear();
    let _ = ShowWindow(s.hwnd, SW_HIDE);
    want_trim();
}

pub fn hide() {
    let Some(s) = st() else { return };
    unsafe {
        if !IsWindowVisible(s.hwnd).as_bool() || s.fade.closing() {
            return;
        }
        let _ = KillTimer(Some(s.hwnd), T_AUTO);
        if s.fade.hide() {
            finish_hide(s); // no animation: gone at once
        }
    }
}

/// Open the view, or close it when it is open. `auto_close` (the `--taskview` check) opens
/// it for four seconds and then closes it by itself; it leaves an already open view alone.
pub unsafe fn toggle(auto_close: bool) {
    let Some(s) = st() else { return };
    if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
        if !auto_close {
            hide();
        }
        return;
    }
    startmenu::hide();
    thumbs::hide();
    overflow::hide();
    center::hide();
    // A fade-out still running holds the cards of the previous view.
    s.fade.cancel();
    s.cards.iter_mut().for_each(|c| thumbs::release(&mut c.thumb));
    let (small, big) = (sc(s.hwnd, 16), sc(s.hwnd, 32));
    let dest = s.hwnd;
    s.cards = taskbar::task_windows()
        .into_iter()
        .map(|(hwnd, key)| {
            let title = title_of(hwnd);
            let iconic = IsIconic(hwnd).as_bool();
            // A minimized window has no live content: its card shows the app icon instead.
            let thumb = if iconic { 0 } else { thumbs::register(dest, hwnd) };
            let src = if thumb != 0 { thumbs::source_size(thumb) } else { window_size(hwnd) };
            Card { hwnd, ltitle: title.to_lowercase(), title, small: Img::for_window(hwnd, &key, small).0, big: if thumb == 0 { Img::for_window(hwnd, &key, big).0 } else { None }, thumb, src }
        })
        .collect();
    s.query.clear();
    s.sel = 0;
    // Everything above the bar on the primary monitor.
    let mut br = RECT::default();
    let _ = GetWindowRect(taskbar::bar_hwnd(), &mut br);
    let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let bottom = if br.top > 100 && br.top < sh { br.top } else { sh };
    s.fade.show(0, 0, sw, bottom);
    arrange(s);
    // Take the keyboard; the view then closes by itself when it is deactivated.
    force_foreground(s.hwnd);
    let _ = SetFocus(Some(s.hwnd));
    if auto_close {
        SetTimer(Some(s.hwnd), T_AUTO, AUTO_MS, None);
    }
}

/// A window went away: drop its card.
pub fn remove(h: HWND) {
    let Some(s) = st() else { return };
    let Some(i) = s.cards.iter().position(|c| c.hwnd == h) else { return };
    unsafe {
        let mut c = s.cards.remove(i);
        thumbs::release(&mut c.thumb);
        if IsWindowVisible(s.hwnd).as_bool() && !s.fade.closing() {
            arrange(s);
        }
    }
}

unsafe fn switch_to(s: &mut Tv, k: usize) {
    if let Some(h) = s.shown.get(k).and_then(|&i| s.cards.get(i)).map(|c| c.hwnd) {
        hide();
        taskbar::show_window(h);
    }
}

unsafe fn close_card(s: &mut Tv, k: usize) {
    // The card goes when the window really is gone (it may ask to save first).
    if let Some(h) = s.shown.get(k).and_then(|&i| s.cards.get(i)).map(|c| c.hwnd) {
        taskbar::close_window(h);
    }
}

// ---------- painting ----------

unsafe fn paint(s: &mut Tv) {
    let p = Paint::begin(s.hwnd);
    let dc = p.dc;
    let hw = s.hwnd;
    let x = |v| sc(hw, v);
    fill(dc, &p.rc, gcore::rgb(18, 18, 18));
    let accent = gcore::blend(gcore::accent(), FG, 110);
    let old = SelectObject(dc, s.f_query.into());

    // Header: the filter text, or what the view is.
    let head = rect(x(MARGIN), 0, p.rc.right - x(MARGIN), x(HEADER));
    if s.query.is_empty() {
        text(dc, "Task view", &head, FG, DT_LEFT | DT_VCENTER | DT_SINGLELINE);
        SelectObject(dc, s.f_text.into());
        text(dc, "Type to filter   \u{2190}\u{2191}\u{2192}\u{2193} / Tab move   Enter switch   Esc cancel", &head, FG_DIM, DT_RIGHT | DT_VCENTER | DT_SINGLELINE);
    } else {
        let bw = x(360).min(head.right - head.left);
        let b = rect((p.rc.right - bw) / 2, x(18), (p.rc.right + bw) / 2, x(54));
        fill(dc, &b, gcore::rgb(255, 255, 255));
        text(dc, &s.query, &rect(b.left + x(10), b.top, b.right - x(10), b.bottom), gcore::rgb(0, 0, 0), DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    }
    SelectObject(dc, s.f_text.into());
    if s.shown.is_empty() {
        let msg = if s.cards.is_empty() { "No open windows" } else { "No window matches" };
        text(dc, msg, &rect(0, x(HEADER), p.rc.right, p.rc.bottom), FG_DIM, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }

    let isz = x(16);
    for k in 0..s.shown.len() {
        let (Some(frame), Some(label), Some(close)) = (frame_rect(s, k), label_rect(s, k), close_rect(s, k)) else { continue };
        let Some(slot) = s.cells.get(k).copied() else { continue };
        let Some(c) = s.shown.get(k).and_then(|&i| s.cards.get(i)) else { continue };
        let (selected, hot) = (s.sel == k, s.hover == Some(k));
        if selected {
            // Accent border around the whole card.
            fill(dc, &rect(frame.left - 2, frame.top - 2, frame.right + 2, frame.bottom + 2), accent);
        }
        if selected || hot {
            fill(dc, &frame, if selected { BG_ACTIVE } else { BG_HOVER });
        }
        // The slot: DWM composes the live preview on top of it.
        fill(dc, &slot, gcore::rgb(30, 30, 30));
        if c.thumb == 0 {
            let bsz = x(32).min(slot.right - slot.left).min(slot.bottom - slot.top);
            icons::draw_or_icon(dc, c.big.as_ref().or(c.small.as_ref()), HICON::default(), (slot.left + slot.right - bsz) / 2, (slot.top + slot.bottom - bsz) / 2, bsz);
        }
        // Icon and title; the close button takes the right end while the mouse is on the card.
        icons::draw_or_icon(dc, c.small.as_ref(), HICON::default(), label.left + x(2), label.top + (label.bottom - label.top - isz) / 2, isz);
        let right = if hot { close.left } else { label.right };
        text(dc, &c.title, &rect(label.left + isz + x(8), label.top, right, label.bottom), FG, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
        if hot {
            if s.hover_x {
                fill(dc, &close, gcore::rgb(232, 17, 35));
            }
            SelectObject(dc, s.f_glyph.into());
            text(dc, "\u{E8BB}", &close, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(dc, s.f_text.into());
        }
    }
    SelectObject(dc, old);
}

// ---------- window proc ----------

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    let redraw = || {
        let _ = InvalidateRect(Some(hwnd), None, false);
    };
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
                // The previews are composed by DWM on top of the window: fade them along.
                for c in s.cards.iter().filter(|c| c.thumb != 0) {
                    thumbs::set_opacity(c.thumb, alpha);
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == T_AUTO => {
            let _ = KillTimer(Some(hwnd), T_AUTO);
            hide();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if wp.0 & 0xffff == 0 {
                hide();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let (n, sel) = (s.shown.len(), s.sel);
            match VIRTUAL_KEY(wp.0 as u16) {
                VK_ESCAPE => hide(),
                VK_RETURN => switch_to(s, sel),
                VK_LEFT => s.sel = s.sel.saturating_sub(1),
                VK_RIGHT if n > 0 => s.sel = (s.sel + 1).min(n - 1),
                VK_TAB if n > 0 => {
                    // Tab / Shift+Tab go round.
                    s.sel = if GetKeyState(VK_SHIFT.0 as i32) < 0 { (s.sel + n - 1) % n } else { (s.sel + 1) % n };
                }
                VK_UP | VK_DOWN => {
                    let dir = if wp.0 as u16 == VK_UP.0 { -1 } else { 1 };
                    if let Some(k) = row_neighbour(&s.cells, s.sel, dir) {
                        s.sel = k;
                    }
                }
                VK_HOME => s.sel = 0,
                VK_END => s.sel = n.saturating_sub(1),
                _ => {}
            }
            redraw();
            LRESULT(0)
        }
        WM_CHAR => {
            let c = char::from_u32(wp.0 as u32).unwrap_or('\0');
            if c == '\u{8}' {
                if s.query.pop().is_some() {
                    arrange(s);
                }
            } else if !c.is_control() && s.query.chars().count() < 64 {
                s.query.push(c);
                s.sel = 0;
                arrange(s);
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !s.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                s.tracking = true;
            }
            let (h, on_x) = hit(s, x, y);
            if h != s.hover || on_x != s.hover_x {
                s.hover = h;
                s.hover_x = on_x;
                redraw();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            s.tracking = false;
            s.hover = None;
            s.hover_x = false;
            redraw();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            match hit(s, x, y) {
                (Some(k), true) => close_card(s, k),
                (Some(k), false) => switch_to(s, k),
                _ => hide(), // a click on the background cancels
            }
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            if let (Some(k), _) = hit(s, x, y) {
                close_card(s, k);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            hide(); // Alt+F4 cancels the view, the window itself stays for the next time
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

pub unsafe fn create() {
    gcore::register_class("GopherTaskView", wndproc, WNDCLASS_STYLES(0));
    let hwnd = gcore::create_window("GopherTaskView", "Task view", WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, rect(0, 0, 10, 10), None);
    *std::ptr::addr_of_mut!(TV) = Some(Tv {
        hwnd,
        cards: Vec::new(),
        shown: Vec::new(),
        cells: Vec::new(),
        sel: 0,
        hover: None,
        hover_x: false,
        query: String::new(),
        tracking: false,
        f_text: gcore::font(sc(hwnd, 13), 400, gcore::UI_FACE),
        f_query: gcore::font(sc(hwnd, 20), 400, gcore::UI_FACE),
        f_glyph: gcore::font(sc(hwnd, 10), 400, gcore::ICON_FACE),
        fade: Fade::new(hwnd).slide(0.0, 0.0), // fades in place
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: RECT = rect(48, 72, 1872, 992);

    fn check(aspects: &[f32], area: &RECT, gap: i32, label: i32, max_h: i32) -> Vec<RECT> {
        let cells = layout(aspects, area, gap, label, max_h);
        assert_eq!(cells.len(), aspects.len());
        let h = cells.first().map(|c| c.bottom - c.top).unwrap_or(0);
        for (i, c) in cells.iter().enumerate() {
            assert!(c.right > c.left && c.bottom > c.top, "cell {i} is empty: {c:?}");
            assert_eq!(c.bottom - c.top, h, "all rows have the same height");
            assert!(h <= max_h);
            assert!(c.left >= area.left && c.right <= area.right, "cell {i} leaves the area horizontally: {c:?}");
            assert!(c.top >= area.top && c.bottom + label <= area.bottom, "cell {i} (with its label) leaves the area vertically: {c:?}");
        }
        for (a, b) in cells.iter().zip(cells.iter().skip(1)) {
            if a.top == b.top {
                assert!(b.left >= a.right + gap, "neighbours overlap or touch: {a:?} {b:?}");
            } else {
                assert!(b.top >= a.bottom + label + gap, "rows overlap: {a:?} {b:?}");
            }
        }
        cells
    }

    #[test]
    fn empty_and_single() {
        assert!(layout(&[], &AREA, 28, 30, 360).is_empty());
        let cells = check(&[16.0 / 9.0], &AREA, 28, 30, 360);
        let c = cells[0];
        assert_eq!(c.bottom - c.top, 360); // limited by max_h, not by the screen
        assert_eq!(c.right - c.left, 640);
        // Centred both ways (the label counts as part of the block).
        assert_eq!(c.left - AREA.left, AREA.right - c.right);
        assert_eq!(c.top - AREA.top, AREA.bottom - (c.bottom + 30));
    }

    #[test]
    fn widths_follow_the_aspect_ratio() {
        let cells = check(&[2.0, 1.0, 0.5], &AREA, 28, 30, 360);
        let w: Vec<i32> = cells.iter().map(|c| c.right - c.left).collect();
        assert_eq!(w, vec![720, 360, 180]);
        assert!(cells.iter().all(|c| c.top == cells[0].top), "three windows fit one row");
    }

    #[test]
    fn many_windows_wrap_into_rows_and_stay_inside() {
        let aspects: Vec<f32> = (0..9).map(|i| [1.6, 0.75, 1.33, 2.2][i % 4]).collect();
        let cells = check(&aspects, &AREA, 28, 30, 360);
        let rows = cells.iter().map(|c| c.top).collect::<std::collections::BTreeSet<_>>().len();
        assert!(rows >= 2, "nine windows do not fit one row at a useful size");
        assert!(cells[0].bottom - cells[0].top >= 150, "previews stay large: {:?}", cells[0]);
        // Order is kept: row by row, left to right.
        for (a, b) in cells.iter().zip(cells.iter().skip(1)) {
            assert!(b.top > a.top || (b.top == a.top && b.left > a.left));
        }
        // A crowd still fits, on a small screen too.
        let crowd: Vec<f32> = (0..60).map(|i| [1.6, 0.75, 1.33, 2.2, 5.0, 0.1][i % 6]).collect();
        check(&crowd, &AREA, 28, 30, 360);
        check(&crowd, &rect(0, 0, 1024, 600), 20, 24, 300);
    }

    #[test]
    fn rows_split_in_order_and_cover_everything() {
        for n in 1..20usize {
            let aspects: Vec<f32> = (0..n).map(|i| 0.5 + (i % 5) as f32 * 0.4).collect();
            for rows in 1..=n {
                let split = split_rows(&aspects, rows);
                assert_eq!(split.len(), rows);
                assert_eq!(split.iter().sum::<usize>(), n);
                assert!(split.iter().all(|k| *k >= 1), "no empty row: {split:?}");
            }
        }
    }

    #[test]
    fn up_and_down_pick_the_closest_card_of_the_next_row() {
        // Row 1: three cards, row 2: two cards.
        let cells = [rect(0, 0, 100, 50), rect(120, 0, 220, 50), rect(240, 0, 340, 50), rect(40, 100, 160, 150), rect(180, 100, 300, 150)];
        assert_eq!(row_neighbour(&cells, 0, 1), Some(3));
        assert_eq!(row_neighbour(&cells, 2, 1), Some(4));
        assert_eq!(row_neighbour(&cells, 4, -1), Some(2));
        assert_eq!(row_neighbour(&cells, 3, -1), Some(0));
        assert_eq!(row_neighbour(&cells, 1, -1), None); // already in the first row
        assert_eq!(row_neighbour(&cells, 3, 1), None); // already in the last row
        assert_eq!(row_neighbour(&cells, 9, 1), None);
    }

    #[test]
    fn filter_matches_any_case_substring() {
        let titles = ["readme.md - notepad", "task manager", "files"];
        assert_eq!(filter(&titles, ""), vec![0, 1, 2]);
        assert_eq!(filter(&titles, "TA"), vec![1]);
        assert_eq!(filter(&titles, "e"), vec![0, 1, 2]);
        assert_eq!(filter(&titles, "zzz"), Vec::<usize>::new());
    }
}
