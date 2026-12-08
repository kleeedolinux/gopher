//! Notifications: the in-memory history and the toast popups.
//!
//! Sources: legacy balloons (Shell_NotifyIcon NIF_INFO, shell mode), modern toasts of other
//! applications (`toasts.rs`) and `gshell --notify-test`. Everything lives in memory only
//! (bounded, oldest dropped). Popups are Windows 10 style cards at the bottom right above the
//! taskbar, at most three at a time, the rest queued. Nothing here ticks at rest: a popup
//! owns a one-shot life timer and the fade timer only while it is on screen.
use crate::anim::{Fade, T_FADE};
use crate::icons::{self, Img};
use crate::toasts::{self, Batch, Cmd};
use crate::ui::*;
use crate::{center, taskbar, tray};
use gcore::windows::Win32::Foundation::*;
use gcore::windows::Win32::Graphics::Gdi::*;
use gcore::windows::Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD};
use gcore::windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use gcore::windows::Win32::UI::Controls::WM_MOUSELEAVE;
use gcore::windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use gcore::windows::Win32::UI::WindowsAndMessaging::*;
use gcore::{fill, pcw, rect, sc, text, w, Paint};
use std::rc::Rc;

/// Most notifications kept; the oldest is dropped beyond that.
const MAX: usize = 200;
const MAX_POPS: usize = 3;
/// One-shot: the popup has been shown long enough.
const T_LIFE: usize = 1;
// Popup metrics at 96 dpi.
const W: i32 = 364;
const PAD: i32 = 16;
const HEAD: i32 = 38;
const MARGIN: i32 = 12;

const NIN_BALLOONSHOW: u32 = 0x402;
const NIN_BALLOONHIDE: u32 = 0x403;
const NIN_BALLOONTIMEOUT: u32 = 0x404;
const NIN_BALLOONUSERCLICK: u32 = 0x405;

pub enum Src {
    /// A tray icon's balloon: who to tell what happened to it.
    Balloon { hwnd: HWND, uid: u32, callback: u32, version: u32 },
    /// A toast of the system's notification platform (its id there).
    Toast { id: u32 },
    Test,
}

pub struct Notif {
    /// Our own id (never 0).
    pub key: u32,
    pub src: Src,
    /// AppUserModelID of the sender (toasts) - how it is launched; empty otherwise.
    pub aumid: String,
    pub app: String,
    pub title: String,
    pub body: String,
    /// FILETIME units, UTC.
    pub time: u64,
    pub icon: Option<Rc<Img>>,
    pub unread: bool,
}

/// One popup window (they are created on demand and reused).
struct Pop {
    hwnd: HWND,
    /// The notification it shows; 0 = free.
    key: u32,
    fade: Fade,
    // What it shows is copied: the card stays intact while it fades out after its
    // notification was removed.
    app: String,
    title: String,
    body: String,
    icon: Option<Rc<Img>>,
    hover: bool,
    hover_x: bool,
    tracking: bool,
    h: i32,
    /// Order of appearance (older popups sit lower).
    seq: u32,
}

struct St {
    items: Vec<Notif>,
    next: u32,
    dnd: bool,
    pops: Vec<Pop>,
    /// Keys waiting for a free popup.
    queue: Vec<u32>,
    seq: u32,
    /// App name, title, body, glyph - made for `dpi`.
    fonts: Option<[HFONT; 4]>,
    dpi: i32,
}

static mut ST: Option<St> = None;
fn st() -> Option<&'static mut St> {
    unsafe { (*std::ptr::addr_of_mut!(ST)).as_mut() }
}

const KEY: &str = "Software\\Gopher\\Shell";
const DND: &str = "DoNotDisturb";

pub unsafe fn create() {
    gcore::register_class("GopherToast", wndproc, CS_DROPSHADOW);
    let (k, n) = (w(KEY), w(DND));
    let (mut v, mut len) = (0u32, 4u32);
    let dnd = RegGetValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut len)).is_ok() && v != 0;
    *std::ptr::addr_of_mut!(ST) = Some(St { items: Vec::new(), next: 1, dnd, pops: Vec::new(), queue: Vec::new(), seq: 0, fonts: None, dpi: 0 });
}

// ---------- the store ----------

pub fn items() -> &'static [Notif] {
    st().map(|s| s.items.as_slice()).unwrap_or(&[])
}

pub fn unread() -> usize {
    items().iter().filter(|n| n.unread).count()
}

pub fn dnd() -> bool {
    st().is_some_and(|s| s.dnd)
}

/// Do Not Disturb: no popups, notifications go straight to the center. Persisted.
pub unsafe fn set_dnd(on: bool) {
    let Some(s) = st() else { return };
    s.dnd = on;
    let (k, n) = (w(KEY), w(DND));
    let v = on as u32;
    let _ = RegSetKeyValueW(HKEY_CURRENT_USER, pcw(&k), pcw(&n), REG_DWORD.0, Some(&v as *const u32 as *const _), 4);
    changed();
}

/// The setting was changed from outside (the control center): read it again.
pub unsafe fn reload_dnd() {
    let Some(s) = st() else { return };
    let on = crate::ui::reg_dword(KEY, DND).is_some_and(|v| v != 0);
    if on != s.dnd {
        s.dnd = on;
        changed();
    }
}

fn now() -> u64 {
    let ft = unsafe { GetSystemTimeAsFileTime() };
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// "now", "5m", "2h", "3d".
pub fn ago(t: u64) -> String {
    let s = now().saturating_sub(t) / 10_000_000;
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86_400),
    }
}

/// The bar's badge and the open center follow the store.
unsafe fn changed() {
    taskbar::refresh_bar();
    center::refresh();
}

/// The center was opened: everything has been seen.
pub unsafe fn mark_read() {
    let Some(s) = st() else { return };
    s.items.iter_mut().for_each(|n| n.unread = false);
    taskbar::refresh_bar();
}

fn icon_px() -> i32 {
    sc(taskbar::bar_hwnd(), 16)
}

/// May a popup appear right now? Otherwise the notification only goes to the center.
fn may_popup() -> bool {
    !dnd() && !taskbar::is_fullscreen()
}

/// Add a notification; `popup` = also show it as a toast when that is allowed now.
/// Returns its key and whether a popup was queued for it.
unsafe fn add(mut n: Notif, popup: bool) -> (u32, bool) {
    let Some(s) = st() else { return (0, false) };
    n.key = s.next;
    s.next = s.next.wrapping_add(1).max(1);
    let key = n.key;
    s.items.push(n);
    while s.items.len() > MAX {
        let old = s.items.first().map(|n| n.key).unwrap_or(0);
        remove(old, false);
    }
    let pop = popup && may_popup();
    if pop {
        s.queue.push(key);
        pump();
    }
    changed();
    (key, pop)
}

unsafe fn balloon_cb(src: &Src, code: u32) {
    if let Src::Balloon { hwnd, uid, callback, version } = src {
        if IsWindow(Some(*hwnd)).as_bool() {
            tray::post_cb(*hwnd, *callback, *version, *uid, code, 0, 0);
        }
    }
}

/// Remove a notification (and its popup). `tell` = also remove a toast from the system's
/// list, so that it does not come back.
pub unsafe fn remove(key: u32, tell: bool) {
    let Some(s) = st() else { return };
    let Some(i) = s.items.iter().position(|n| n.key == key) else { return };
    let n = s.items.remove(i);
    if let (Src::Toast { id }, true) = (&n.src, tell) {
        toasts::send(Cmd::Remove(*id));
    }
    s.queue.retain(|k| *k != key);
    if let Some(p) = s.pops.iter().position(|p| p.key == key) {
        close_pop(p);
    }
    changed();
}

pub unsafe fn clear_all() {
    let Some(s) = st() else { return };
    if s.items.iter().any(|n| matches!(n.src, Src::Toast { .. })) {
        toasts::send(Cmd::Clear);
    }
    s.items.clear();
    s.queue.clear();
    for i in 0..s.pops.len() {
        close_pop(i);
    }
    changed();
}

/// The user clicked a notification: bring its sender forward.
pub unsafe fn activate(key: u32) {
    let Some(n) = items().iter().find(|n| n.key == key) else { return };
    match &n.src {
        Src::Balloon { .. } => {
            let _ = AllowSetForegroundWindow(u32::MAX);
            balloon_cb(&n.src, NIN_BALLOONUSERCLICK);
        }
        Src::Toast { .. } if !n.aumid.is_empty() => {
            // A running app is brought to the front; otherwise it is started.
            if !taskbar::show_app(&n.aumid) {
                gcore::open(&format!("shell:AppsFolder\\{}", n.aumid));
            }
        }
        _ => {}
    }
}

// ---------- sources ----------

unsafe fn stock(id: gcore::windows::core::PCWSTR, size: i32) -> Option<Rc<Img>> {
    Img::from_icon(LoadIconW(None, id).unwrap_or_default(), size).map(Rc::new)
}

/// Shell_NotifyIcon with NIF_INFO: `ic` shows a balloon. `flags` = dwInfoFlags, `user_icon` =
/// hBalloonIcon (may be null).
pub unsafe fn balloon(ic: &tray::TrayIcon, title: &str, body: &str, flags: u32, user_icon: HICON) {
    let size = icon_px();
    let own = || unsafe { Img::from_icon(ic.icon, size).map(Rc::new) };
    let icon = match flags & 0xf {
        1 => stock(IDI_INFORMATION, size),
        2 => stock(IDI_WARNING, size),
        3 => stock(IDI_ERROR, size),
        4 => Img::from_icon(user_icon, size).map(Rc::new).or_else(own), // NIIF_USER
        _ => own(),
    };
    let exe = exe_of(ic.hwnd);
    let app = exe.rsplit('\\').next().unwrap_or("").trim_end_matches(".exe").to_string();
    let src = Src::Balloon { hwnd: ic.hwnd, uid: ic.uid, callback: ic.callback, version: ic.version };
    let n = Notif { key: 0, src, aumid: String::new(), app, title: title.to_string(), body: body.to_string(), time: now(), icon, unread: true };
    let (key, shown) = add(n, true);
    if shown {
        if let Some(n) = items().iter().find(|n| n.key == key) {
            balloon_cb(&n.src, NIN_BALLOONSHOW);
        }
    }
}

/// The icon withdrew its balloon (empty text) or went away: take the balloon off the screen.
/// What already timed out into the center stays there.
pub unsafe fn balloon_remove(owner: HWND, id: u32, tell_owner: bool) {
    let Some(s) = st() else { return };
    let showing: Vec<u32> = s
        .items
        .iter()
        .filter(|n| matches!(n.src, Src::Balloon { hwnd, uid, .. } if hwnd == owner && uid == id))
        .filter(|n| s.queue.contains(&n.key) || s.pops.iter().any(|p| p.key == n.key))
        .map(|n| n.key)
        .collect();
    for key in showing {
        if let (Some(n), true) = (s.items.iter().find(|n| n.key == key), tell_owner) {
            balloon_cb(&n.src, NIN_BALLOONHIDE);
        }
        remove(key, false);
    }
}

/// `taskbar::WM_TOASTS`: the listener thread reports the system's toasts.
pub unsafe fn on_toasts(lp: LPARAM, shell_mode: bool) {
    if lp.0 == 0 {
        return;
    }
    let b = *Box::from_raw(lp.0 as *mut Batch);
    let Some(s) = st() else { return };
    // Gone from the system (dismissed elsewhere, expired): gone here too.
    let gone: Vec<u32> = s.items.iter().filter(|n| matches!(n.src, Src::Toast { id } if !b.ids.contains(&id))).map(|n| n.key).collect();
    gone.into_iter().for_each(|k| unsafe { remove(k, false) });
    let size = icon_px();
    for t in b.new {
        if s.items.iter().any(|n| matches!(n.src, Src::Toast { id } if id == t.id)) {
            continue;
        }
        // One rendered logo per application.
        let icon = s.items.iter().find(|n| !t.aumid.is_empty() && n.aumid == t.aumid).and_then(|n| n.icon.clone());
        let icon = icon.or_else(|| unsafe { Img::from_aumid(&t.aumid, size).map(Rc::new) }).or_else(|| unsafe { stock(IDI_APPLICATION, size) });
        let app = if t.app.is_empty() { aumid_name(&t.aumid).unwrap_or_else(|| t.aumid.clone()) } else { t.app };
        let (title, body) = if t.title.is_empty() { (app.clone(), t.body) } else { (t.title, t.body) };
        let n = Notif { key: 0, src: Src::Toast { id: t.id }, aumid: t.aumid, app, title, body, time: if t.time != 0 { t.time } else { now() }, icon, unread: !b.initial };
        // While explorer runs it shows these itself: no second popup, only the center entry.
        add(n, shell_mode && !b.initial);
    }
    if b.initial {
        want_trim(); // the WinRT machinery was loaded for the first look
    }
}

/// `gshell --notify-test "<title>" "<text>"`.
pub unsafe fn test(title: &str, body: &str) {
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let icon = Img::from_resource(&exe, 0, icon_px()).map(Rc::new).or_else(|| unsafe { stock(IDI_APPLICATION, icon_px()) });
    let n = Notif { key: 0, src: Src::Test, aumid: String::new(), app: "Gopher".into(), title: title.to_string(), body: body.to_string(), time: now(), icon, unread: true };
    add(n, true);
}

/// A fullscreen application came to the front / left.
pub unsafe fn on_fullscreen(fs: bool) {
    toasts::set_quiet(fs);
    if fs {
        hide_all();
    }
}

/// Take every popup off the screen at once (their notifications stay in the center).
pub unsafe fn hide_all() {
    let Some(s) = st() else { return };
    s.queue.clear();
    for p in s.pops.iter_mut().filter(|p| p.key != 0) {
        let _ = KillTimer(Some(p.hwnd), T_LIFE);
        p.fade.cancel();
        let _ = ShowWindow(p.hwnd, SW_HIDE);
        p.key = 0;
        p.icon = None;
    }
}

// ---------- popups ----------

unsafe fn fonts(s: &mut St) -> [HFONT; 4] {
    let dpi = gcore::dpi(taskbar::bar_hwnd());
    if let (Some(f), true) = (s.fonts, s.dpi == dpi) {
        return f;
    }
    if let Some(old) = s.fonts.take() {
        old.iter().for_each(|f| {
            let _ = DeleteObject((*f).into());
        });
    }
    let px = |v: i32| v * dpi / 96;
    let f = [gcore::font(px(12), 400, gcore::UI_FACE), gcore::font(px(15), 600, gcore::UI_FACE), gcore::font(px(14), 400, gcore::UI_FACE), gcore::font(px(10), 400, gcore::ICON_FACE)];
    s.fonts = Some(f);
    s.dpi = dpi;
    f
}

/// How long a popup stays: the system's message duration, at least 5 s.
unsafe fn life_ms() -> u32 {
    let mut secs = 5u32;
    let _ = SystemParametersInfoW(SPI_GETMESSAGEDURATION, 0, Some(&mut secs as *mut u32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    secs.clamp(5, 300) * 1000
}

fn close_rect(hwnd: HWND) -> RECT {
    let c = gcore::client(hwnd);
    rect(c.right - sc(hwnd, 36), 0, c.right, sc(hwnd, 36))
}

/// Show waiting notifications in free popups, then stack the popups.
unsafe fn pump() {
    let Some(s) = st() else { return };
    let f = fonts(s);
    while !s.queue.is_empty() && s.pops.iter().filter(|p| p.key != 0).count() < MAX_POPS {
        let key = s.queue.remove(0);
        let Some(n) = s.items.iter().find(|n| n.key == key) else { continue };
        let slot = match s.pops.iter().position(|p| p.key == 0) {
            Some(i) => i,
            None => {
                let hwnd = gcore::create_window("GopherToast", "", WS_POPUP, WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED, rect(0, 0, 10, 10), None);
                if hwnd.is_invalid() {
                    return;
                }
                let fade = Fade::new(hwnd).slide(48.0, 0.0); // slides in from the right
                s.pops.push(Pop { hwnd, key: 0, fade, app: String::new(), title: String::new(), body: String::new(), icon: None, hover: false, hover_x: false, tracking: false, h: 0, seq: 0 });
                s.pops.len() - 1
            }
        };
        s.seq = s.seq.wrapping_add(1);
        let seq = s.seq;
        let Some(p) = s.pops.get_mut(slot) else { return };
        let x = |v| sc(p.hwnd, v);
        let dc = GetDC(Some(p.hwnd));
        let bh = text_height(dc, f[2], &n.body, x(W - 2 * PAD), 3);
        let th = text_height(dc, f[1], &n.title, x(W - 2 * PAD), 1);
        ReleaseDC(Some(p.hwnd), dc);
        (p.key, p.seq, p.h) = (key, seq, x(HEAD) + th + bh + x(PAD));
        (p.app, p.title, p.body, p.icon) = (n.app.clone(), n.title.clone(), n.body.clone(), n.icon.clone());
        (p.hover, p.hover_x) = (false, false);
        SetTimer(Some(p.hwnd), T_LIFE, life_ms(), None);
        let _ = InvalidateRect(Some(p.hwnd), None, false);
    }
    reflow();
}

/// Stack the open popups above the taskbar at the right edge, oldest lowest.
unsafe fn reflow() {
    let Some(s) = st() else { return };
    let bar = taskbar::bar_hwnd();
    let mut br = RECT::default();
    let _ = GetWindowRect(bar, &mut br);
    let (right, mut y) = (GetSystemMetrics(SM_CXSCREEN) - sc(bar, MARGIN), br.top - sc(bar, MARGIN));
    let mut order: Vec<usize> = (0..s.pops.len()).filter(|&i| s.pops.get(i).is_some_and(|p| p.key != 0 && !p.fade.closing())).collect();
    order.sort_by_key(|&i| s.pops.get(i).map(|p| p.seq).unwrap_or(0));
    for i in order {
        let Some(p) = s.pops.get_mut(i) else { continue };
        let wd = sc(p.hwnd, W);
        y -= p.h;
        p.fade.show(right - wd, y, wd, p.h);
        y -= sc(p.hwnd, 8);
    }
}

/// Start taking popup `i` off the screen.
unsafe fn close_pop(i: usize) {
    let Some(p) = st().and_then(|s| s.pops.get_mut(i)) else { return };
    if p.key == 0 || p.fade.closing() {
        return;
    }
    let _ = KillTimer(Some(p.hwnd), T_LIFE);
    if p.fade.hide() {
        pop_closed(i); // no animation: gone at once
    } else {
        reflow(); // the ones above move down while it fades
    }
}

/// Popup `i` is hidden: free it for the next waiting notification.
unsafe fn pop_closed(i: usize) {
    if let Some(p) = st().and_then(|s| s.pops.get_mut(i)) {
        p.key = 0;
        p.icon = None;
        (p.app, p.title, p.body) = (String::new(), String::new(), String::new());
    }
    pump();
    want_trim();
}

unsafe fn paint(p: &Pop, f: [HFONT; 4]) {
    let pt = Paint::begin(p.hwnd);
    let dc = pt.dc;
    let x = |v| sc(p.hwnd, v);
    fill(dc, &pt.rc, gcore::rgb(70, 70, 70));
    fill(dc, &rect(1, 1, pt.rc.right - 1, pt.rc.bottom - 1), BG);
    // App line: icon + name.
    let isz = x(16);
    icons::draw_or_icon(dc, p.icon.as_deref(), HICON::default(), x(PAD), x(12), isz);
    let old = SelectObject(dc, f[0].into());
    text(dc, &p.app, &rect(x(PAD) + isz + x(8), x(8), pt.rc.right - x(40), x(32)), FG_DIM, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS);
    // Close button: appears on hover.
    if p.hover {
        let c = close_rect(p.hwnd);
        if p.hover_x {
            fill(dc, &rect(c.left, 1, c.right - 1, c.bottom), BG_HOVER);
        }
        SelectObject(dc, f[3].into());
        text(dc, "\u{E8BB}", &c, FG, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
    }
    let (l, r) = (x(PAD), pt.rc.right - x(PAD));
    let mut y = x(HEAD);
    if !p.title.is_empty() {
        SelectObject(dc, f[1].into());
        let h = text_height(dc, f[1], &p.title, r - l, 1);
        text(dc, &p.title, &rect(l, y, r, y + h), FG, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_END_ELLIPSIS);
        y += h;
    }
    SelectObject(dc, f[2].into());
    text(dc, &p.body, &rect(l, y, r, pt.rc.bottom - x(PAD)), gcore::rgb(204, 204, 204), DT_LEFT | DT_TOP | DT_WORDBREAK | DT_EDITCONTROL | DT_END_ELLIPSIS);
    SelectObject(dc, old);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(s) = st() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let Some(i) = s.pops.iter().position(|p| p.hwnd == hwnd) else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let f = fonts(s);
    let Some(p) = s.pops.get_mut(i) else { return LRESULT(0) };
    let (x, y) = (gcore::lo(lp.0), gcore::hi(lp.0));
    match msg {
        WM_PAINT => {
            paint(p, f);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_TIMER if wp.0 == T_FADE => {
            if p.fade.tick().1 {
                pop_closed(i);
            }
            LRESULT(0)
        }
        WM_TIMER if wp.0 == T_LIFE => {
            if p.hover {
                SetTimer(Some(hwnd), T_LIFE, 1000, None); // not while the mouse rests on it
            } else {
                // Shown long enough: it stays in the center.
                let key = p.key;
                if let Some(n) = s.items.iter().find(|n| n.key == key) {
                    balloon_cb(&n.src, NIN_BALLOONTIMEOUT);
                }
                close_pop(i);
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            if !p.tracking {
                let mut tme = TRACKMOUSEEVENT { cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut tme);
                p.tracking = true;
            }
            let on_x = gcore::pt_in(&close_rect(hwnd), x, y);
            if !p.hover || on_x != p.hover_x {
                (p.hover, p.hover_x) = (true, on_x);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            (p.tracking, p.hover, p.hover_x) = (false, false, false);
            let _ = InvalidateRect(Some(hwnd), None, false);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let key = p.key;
            if key != 0 && !p.fade.closing() {
                if gcore::pt_in(&close_rect(hwnd), x, y) {
                    // Dismissed by the user (what a balloon owner hears as "timed out").
                    if let Some(n) = s.items.iter().find(|n| n.key == key) {
                        balloon_cb(&n.src, NIN_BALLOONTIMEOUT);
                    }
                } else {
                    activate(key);
                }
                remove(key, true);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
